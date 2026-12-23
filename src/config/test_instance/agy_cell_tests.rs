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
    let slot = super::super::slots::directory(&home, "claude", 2);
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
    assert!(loads(login(super::super::slots::MODE, &data)));
    assert!(loads(login("default_active", &data)));
    for operating in [
        home.join(".claude"),
        home.join(".claude-swap-backup"),
        slot.clone(),
        super::super::slots::directory(&home, "claude", 3),
    ] {
        assert!(
            !loads(login(super::super::slots::MODE, &operating)),
            "{operating:?}"
        );
    }
    assert!(!loads(login("default_active", &slot)));

    std::fs::create_dir_all(&slot).unwrap();
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!super::super::slots::claude_logged_in(&slot));
    let credentials = slot.join(".credentials.json");
    std::fs::write(&credentials, "SYNTHETIC_SLOT_LOGIN").unwrap();
    // Write-only bytes: admission succeeds without any read of the login material.
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o200)).unwrap();
    assert!(super::super::slots::claude_logged_in(&slot));
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!super::super::slots::claude_logged_in(&slot));
    codex_slot_declaration_rejects_mismatched_metadata_and_receipt();
}

fn codex_slot_declaration_rejects_mismatched_metadata_and_receipt() {
    let (_temp, root, host) = super::super::login_test_support::claude_login_fixture(false);
    let login_home = super::super::slots::directory(&host, "codex", 2);
    let codex_home = root.join("home/.adk/profiles/codex/test-codex");
    let cli = host.join(".local/bin/codex");
    std::fs::write(&cli, "synthetic executable").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    for dir in [&login_home, &codex_home] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let auth = dir.join("auth.json");
        std::fs::write(&auth, "synthetic").unwrap();
        std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let manifest_path = root.join("manifest.json");
    let receipt_path = root.join("receipt.json");
    let config_path = root.join("config/agentdesk.yaml");
    let mut manifest = read_json(&manifest_path).unwrap();
    let mut receipt = read_json(&receipt_path).unwrap();
    let login = json!({"mode":"test_slot","account_slot":2,
        "login_home":login_home,"codex_home":codex_home,"cli":cli});
    manifest["codex_login"] = login.clone();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    let load = || load_instance_declaration(&manifest_path, &root, &config_path);
    assert!(load().is_err());
    receipt["codex_login"] = login.clone();
    std::fs::write(&receipt_path, receipt.to_string()).unwrap();
    assert!(load().is_ok());
    let release = ".codex/packages/standalone/releases/0.179.0/bin/codex";
    for (path, valid) in [
        (host.join(release), true),
        (host.join("other").join(release), false),
        (host.join(".codex/tmp/codex"), false),
        (host.join(release).with_file_name("codex-wrapper"), false),
        (
            host.join(".codex/packages/standalone/releases/.cache/bin/codex"),
            false,
        ),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy(&cli, &path).unwrap();
        manifest["codex_login"]["cli"] = json!(path);
        receipt["codex_login"]["cli"] = json!(path);
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        std::fs::write(&receipt_path, receipt.to_string()).unwrap();
        assert_eq!(load().is_ok(), valid, "{path:?}");
    }
    manifest["codex_login"] = login.clone();
    receipt["codex_login"] = login.clone();
    for (field, value) in [
        ("login_home", json!(host.join(".codex"))),
        ("codex_home", json!(login_home)),
        ("account_slot", json!(4)),
    ] {
        manifest["codex_login"][field] = value.clone();
        receipt["codex_login"][field] = value;
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        std::fs::write(&receipt_path, receipt.to_string()).unwrap();
        assert!(load().is_err(), "accepted {field}");
        manifest["codex_login"] = login.clone();
        receipt["codex_login"] = login.clone();
    }
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    std::fs::write(&receipt_path, receipt.to_string()).unwrap();

    let copy = codex_home.join("auth.json");
    let source = login_home.join("auth.json");
    std::fs::remove_file(&copy).unwrap();
    std::fs::hard_link(&source, &copy).unwrap();
    assert!(load().is_err());
    std::fs::remove_file(&copy).unwrap();
    std::os::unix::fs::symlink(&source, &copy).unwrap();
    assert!(load().is_err());
}
