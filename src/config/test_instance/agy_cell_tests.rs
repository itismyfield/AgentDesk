use super::super::tests as fixture;
use super::super::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

const CHILD: &str = "ADK_AGY_CELL_CHILD";

pub(crate) use super::super::test_support::agy_fixture;

fn write_credential(root: &Path, name: &str) -> String {
    let value = format!("SYNTHETIC_GEMINI_{name}");
    let path = root.join("credential").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &value).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    value
}

fn spawn_agy() -> Result<(), String> {
    use crate::services::provider::ProviderKind;
    let overlay = crate::services::provider_auth_profile::resolve(
        ProviderKind::Antigravity,
        Some("test-antigravity"),
        None,
        &Default::default(),
    )
    .map_err(|error| format!("{error:?}"))?;
    let request = crate::services::stream_json_cli::request::ProviderTurnRequest {
        provider: ProviderKind::Antigravity,
        prompt: "hello".into(),
        system_prompt: None,
        tool_policy: crate::services::stream_json_cli::policy::ConfiguredToolPolicy::for_new_stream_json_provider(),
        model: None,
        working_directory: current()?.unwrap().root.join("tmp"),
        session: None,
        timeout: std::time::Duration::from_secs(10),
        cancel: None,
        auth_overlay: overlay,
    };
    let prepared = crate::services::stream_json_cli::dialects::agy::tests::prepare(&request)?;
    let (sender, _receiver) = std::sync::mpsc::channel();
    crate::services::stream_json_cli::runner::run_prepared(prepared, sender, request.timeout, None)
}

#[test]
fn agy_child_gets_only_declared_env_and_the_mcp_free_login_home() {
    let name = "config::test_instance::agy_cell::tests::agy_child_gets_only_declared_env_and_the_mcp_free_login_home";
    if std::env::var_os(CHILD).is_some() {
        initialize().unwrap();
        let _ = spawn_agy();
        return;
    }
    // agy itself leaves a zero-byte MCP config behind; the key file reaches only the turn.
    for case in ["plain", "mcp", "empty_mcp", "key"] {
        let with_mcp = case == "mcp";
        let (_temp, root, home) = agy_fixture();
        let login = home.join(".adk/dev/agy-login");
        if case.ends_with("mcp") {
            std::fs::create_dir_all(login.join(".gemini/config")).unwrap();
            std::fs::write(
                login.join(".gemini/config/mcp_config.json"),
                if with_mcp {
                    r#"{"mcpServers":{"memento":{"url":"http://127.0.0.1:1/mcp"}}}"#
                } else {
                    ""
                },
            )
            .unwrap();
        }
        let key = (case == "key").then(|| write_credential(&root, "gemini_api_key"));
        let mut child = fixture::command(&root);
        let output = child
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .env("SYNTHETIC_AMBIENT", "dcserver-only")
            .output()
            .unwrap();
        fixture::assert_single_test_passed(&output, name);
        let printed = [output.stdout.as_slice(), &output.stderr].concat();
        assert!(!String::from_utf8_lossy(&printed).contains("SYNTHETIC_GEMINI"));
        let mut runs: Vec<(String, std::collections::BTreeMap<String, String>)> = Vec::new();
        for line in std::fs::read_to_string(root.join("runtime/agy-env"))
            .unwrap_or_default()
            .lines()
        {
            if let Some(kind) = line.strip_prefix("ADK_CHILD ") {
                runs.push((kind.to_owned(), Default::default()));
            } else if let (Some((_, env)), Some((key, value))) =
                (runs.last_mut(), line.split_once('='))
            {
                env.insert(key.to_owned(), value.to_owned());
            }
        }
        let turns = runs.iter().filter(|(kind, _)| kind != "--version").count();
        assert!(turns < runs.len(), "version probe launch was not observed");
        assert_eq!(
            turns,
            usize::from(!with_mcp),
            "turn launches with MCP={with_mcp}"
        );
        assert!(!root.join("home/agy-probe.log").exists());
        assert!(login.join("agy-probe.log").is_file());
        let path = format!(
            "{}:/usr/bin:/bin",
            root.join("fixture-worktree/target/debug").display()
        );
        for (kind, env) in &runs {
            assert_eq!(
                env.get("HOME").map(String::as_str),
                login.to_str(),
                "{kind}"
            );
            assert_eq!(env.get("PATH"), Some(&path), "{kind}");
            let turn_key = key.as_ref().filter(|_| kind != "--version");
            assert_eq!(env.get("GEMINI_API_KEY"), turn_key, "{case} {kind}");
            assert!(
                !env.contains_key("SYNTHETIC_AMBIENT"),
                "dcserver env leaked into {kind}: {env:?}"
            );
        }
    }
}

#[test]
fn agy_login_declaration_refuses_foreign_homes_and_profile_mismatch() {
    let load = |root: &Path| {
        load_instance_declaration(
            &root.join("manifest.json"),
            root,
            &root.join("config/agentdesk.yaml"),
        )
    };
    let (_temp, root, _) = agy_fixture();
    load(&root).unwrap();
    for (case, profile) in [
        ("dedicated_home", "agy-acp"),
        ("real_home", "agy-acp"),
        ("symlink_home", "agy-headless"),
        ("no_login", "agy-acp"),
        ("dedicated_home", "tui-live"),
    ] {
        let (_temp, root, home) = agy_fixture();
        if case == "symlink_home" {
            let login = home.join(".adk/dev/agy-login");
            std::fs::remove_dir(&login).unwrap();
            std::os::unix::fs::symlink(&home, &login).unwrap();
        }
        for name in ["manifest.json", "receipt.json"] {
            let path = root.join(name);
            let mut value = read_json(&path).unwrap();
            if name == "manifest.json" {
                value["profile"]["name"] = json!(profile);
            }
            match case {
                "real_home" => value["agy_login"]["login_home"] = json!(home),
                "no_login" => drop(value.as_object_mut().unwrap().remove("agy_login")),
                _ => {}
            }
            std::fs::write(path, value.to_string()).unwrap();
        }
        assert_eq!(
            load(&root).is_ok(),
            (case, profile) == ("dedicated_home", "agy-acp"),
            "{case}/{profile}"
        );
    }
}

#[test]
fn test_slot_binds_only_its_dedicated_directory_and_admits_by_metadata() {
    let (_temp, root, home) = super::super::login_test_support::claude_login_fixture(false);
    let slot = super::super::claude_slot::directory(&home, 2);
    let login = |mode: &str, dir: &std::path::Path| {
        json!({"mode": mode, "account_slot": 2, "login_home": home, "config_dir": dir,
               "cli": home.join(".local/bin/claude")})
    };
    let loads = |value: serde_json::Value| {
        let mut manifest = super::super::read_json(&root.join("manifest.json")).unwrap();
        manifest["claude_login"] = value.clone();
        let path = root.join("config/org.yaml");
        let mut org = super::super::read_json(&path).unwrap();
        org["provider_auth_profiles"]["test-claude"]["home"] = value["config_dir"].clone();
        std::fs::write(&path, org.to_string()).unwrap();
        let config = super::super::read_json(&root.join("config/agentdesk.yaml")).unwrap();
        super::super::environment::load_for_test(&root, &manifest, &config).is_ok()
    };
    let data = root.join("home/.adk/profiles/claude/test-claude");
    assert!(loads(login(super::super::claude_slot::MODE, &data)));
    assert!(loads(login("default_active", &data)));
    for operating in [
        home.join(".claude"),
        home.join(".claude-swap-backup"),
        slot.clone(),
        super::super::claude_slot::directory(&home, 3),
    ] {
        assert!(
            !loads(login(super::super::claude_slot::MODE, &operating)),
            "{operating:?}"
        );
    }
    assert!(!loads(login("default_active", &slot)));

    std::fs::create_dir_all(&slot).unwrap();
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!super::super::claude_slot::logged_in(&slot));
    let credentials = slot.join(".credentials.json");
    std::fs::write(&credentials, "SYNTHETIC_SLOT_LOGIN").unwrap();
    // Write-only bytes: admission succeeds without any read of the login material.
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o200)).unwrap();
    assert!(super::super::claude_slot::logged_in(&slot));
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!super::super::claude_slot::logged_in(&slot));
}

fn acp_request(
    root: &Path,
    profile: Option<&str>,
) -> crate::services::stream_json_cli::ProviderTurnRequest {
    use crate::services::provider::ProviderKind;
    use crate::services::stream_json_cli::{ProviderTurnRequest, policy::ConfiguredToolPolicy};
    ProviderTurnRequest {
        provider: ProviderKind::Antigravity,
        prompt: "hello".into(),
        system_prompt: None,
        tool_policy: ConfiguredToolPolicy::for_new_stream_json_provider(),
        model: None,
        working_directory: root.join("tmp"),
        session: None,
        timeout: std::time::Duration::from_secs(10),
        cancel: None,
        auth_overlay: crate::services::provider_auth_profile::resolve(
            ProviderKind::Antigravity,
            profile,
            None,
            &Default::default(),
        )
        .unwrap(),
    }
}

fn acp_plan(root: &Path) -> crate::services::agy_acp::plan::RecordedStdio {
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
    use crate::services::{
        agy_acp::plan::RecordedStdio, herdr_launch::HerdrLaunchEndpoint,
        session_host::ServerWitness,
    };
    RecordedStdio {
        logical_channel: 41,
        endpoint: HerdrLaunchEndpoint {
            execution_node: "test".into(),
            config_key: "fixture".into(),
            socket_addr: root.join("herdr.sock").display().to_string(),
            herdr_session: "fixture".into(),
        },
        owner: HostedOwner {
            provider: "antigravity".into(),
            runtime_root: root.display().to_string(),
            ..owner("41")
        },
        identity: SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: ServerWitness::for_test(1),
    }
}

async fn check_recorded_acp(root: &Path) {
    use crate::services::agy_acp::{
        installed,
        relay::{
            Prefix, Record,
            launch::{RelayLaunch, serve},
        },
    };
    let request = acp_request(root, Some("test-antigravity"));
    let provider = installed(&request, 41).unwrap();
    assert!(provider.unset_env.iter().any(|key| key == "NVIDIA_API_KEY"));
    let tmp = root.join("agy_acp/41/tmp");
    let mut overlay = request.auth_overlay;
    overlay
        .env
        .insert("TMPDIR".into(), tmp.display().to_string());
    assert!(
        environment::validate_overlay(
            "antigravity",
            &overlay.profile_id,
            overlay.home.as_deref(),
            &overlay.env
        )
        .is_err()
    );

    for legacy in [true, false] {
        let launch = RelayLaunch::prepare(
            &root.join("ar"),
            acp_plan(root),
            &provider,
            "fixture".into(),
            &std::env::current_exe().unwrap(),
        )
        .unwrap();
        let path = launch.dir().parent().unwrap().join("spec.json");
        let mut spec = read_json(&path).unwrap();
        assert!(
            spec["unset_env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|key| key == "NVIDIA_API_KEY")
        );
        if legacy {
            spec["env"]
                .as_array_mut()
                .unwrap()
                .push(json!(["TMPDIR", tmp]));
            std::fs::write(&path, spec.to_string()).unwrap();
        }
        let result = serve(&path).await;
        let mut prefix = Prefix::open(launch.dir(), launch.header()).unwrap();
        let end = prefix.durable_end().unwrap();
        let mut next = || prefix.next_until(end).unwrap().map(|entry| entry.record);
        if legacy {
            assert_eq!(
                result.unwrap_err().to_string(),
                "test instance host declaration rejected"
            );
            assert!(
                matches!(next(), Some(Record::Intent { body, .. }) if body["kind"] == "spawn_failed")
            );
            let log = std::fs::read_to_string(root.join("runtime/agy-env")).unwrap();
            assert!(!log.lines().any(|line| line == "ADK_CHILD acp"));
        } else {
            result.unwrap();
            assert!(matches!(
                next(),
                Some(Record::Exit {
                    code: Some(0),
                    signal: None
                })
            ));
        }
        assert!(matches!(next(), Some(Record::Seal)));
        assert!(next().is_none());
    }
    assert!(!tmp.exists());
}

#[tokio::test]
async fn test_instance_recorded_acp_spawn_uses_declared_tmpdir() {
    let name = "config::test_instance::agy_cell::tests::test_instance_recorded_acp_spawn_uses_declared_tmpdir";
    if std::env::var_os(CHILD).is_some() {
        initialize().unwrap();
        check_recorded_acp(&current().unwrap().unwrap().root).await;
        return;
    }
    let (_temp, root, home) = agy_fixture();
    let path = root.join("manifest.json");
    let mut manifest = read_json(&path).unwrap();
    manifest["profile"]["name"] = json!("agy-acp");
    std::fs::write(path, manifest.to_string()).unwrap();
    let mut child = fixture::command(&root);
    let output = child
        .current_dir(&root)
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1")
        .env("SYNTHETIC_AMBIENT", "dcserver-only")
        .env("HERDR_PANE_ID", "fixture")
        .env("AGENTDESK_AGY_ACP_RELAY_SPEC", "fixture")
        .output()
        .unwrap();
    fixture::assert_single_test_passed(&output, name);
    let log = std::fs::read_to_string(root.join("runtime/agy-env")).unwrap();
    let mut runs = log
        .split("ADK_CHILD ")
        .filter_map(|run| run.strip_prefix("acp\n"));
    let env: std::collections::BTreeMap<_, _> = runs
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect();
    assert!(runs.next().is_none());
    assert_eq!(env["TMPDIR"], root.join("tmp").to_str().unwrap());
    assert_eq!(
        env["HOME"],
        home.join(".adk/dev/agy-login").to_str().unwrap()
    );
    assert_eq!(
        env["PATH"],
        format!(
            "{}:/usr/bin:/bin",
            root.join("fixture-worktree/target/debug").display()
        )
    );
    assert_eq!(env["AGENTDESK_TEST_AGY_LOGIN"], "1");
    assert_eq!(env["AGY_CLI_DISABLE_AUTO_UPDATE"], "1");
    for key in [
        "SYNTHETIC_AMBIENT",
        "HERDR_PANE_ID",
        "AGENTDESK_AGY_ACP_RELAY_SPEC",
        "NVIDIA_API_KEY",
        "GEMINI_API_KEY",
    ] {
        assert!(!env.contains_key(key), "{key}");
    }
}

#[test]
fn agy_installed_non_instance_keeps_channel_tmpdir() {
    let name =
        "config::test_instance::agy_cell::tests::agy_installed_non_instance_keeps_channel_tmpdir";
    if std::env::var_os(CHILD).is_some() {
        assert!(!requested());
        let root = crate::config::runtime_root().unwrap();
        let request = acp_request(&root, None);
        for channel in [41, 42] {
            let launch = crate::services::agy_acp::installed(&request, channel).unwrap();
            let tmp = root.join(format!("agy_acp/{channel}/tmp"));
            assert!(tmp.is_dir());
            assert_eq!(launch.program, root.join("agy"));
            assert_eq!(
                launch.args,
                [
                    "acp",
                    "--dangerously-skip-permissions",
                    "--app-data-dir",
                    "antigravity-acp"
                ]
            );
            assert_eq!(launch.cwd, request.working_directory);
            assert!(launch.unset_env.is_empty());
            assert_eq!(
                launch.env,
                [
                    ("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned()),
                    ("TMPDIR".to_owned(), tmp.display().to_string())
                ]
            );
        }
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("tmp")).unwrap();
    let cli = root.join("agy");
    std::fs::write(&cli, "#!/bin/sh\necho 1.0.0\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .current_dir(&root)
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1")
        .env("AGENTDESK_ROOT_DIR", &root)
        .env("AGENTDESK_AGY_PATH", cli)
        .output()
        .unwrap();
    fixture::assert_single_test_passed(&output, name);
}
