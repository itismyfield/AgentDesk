#[cfg(test)]
use super::*;
#[cfg(test)]
use crate::config::session_hosts::CoreConfig;
#[cfg(test)]
use crate::config::session_hosts::test_instance_validation::validate_cores;
#[cfg(test)]
use serde_json::json;

#[cfg(test)]
use super::test_support::write;
pub use super::test_support::{assert_single_test_passed, command, fixture};

pub fn instance_child(test_name: &str, marker: &str) -> bool {
    if std::env::var_os(marker).is_some() {
        return true;
    }
    let selector = test_name
        .split_once("::")
        .map_or(test_name, |(_, rest)| rest);
    let (_temporary, root) = fixture();
    let output = command(&root)
        .args(["--exact", selector, "--nocapture"])
        .env(marker, "1")
        .output()
        .unwrap();
    assert_single_test_passed(&output, selector);
    false
}

#[test]
fn instance_child_refuses_missing_selector() {
    let selector = "config::test_instance::tests::__i3a_missing_selector";
    let output = std::process::Output {
        status: std::process::ExitStatus::default(),
        stdout: b"\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.00s\n\n".to_vec(),
        stderr: Vec::new(),
    };
    assert!(output.status.success());
    assert!(std::panic::catch_unwind(|| assert_single_test_passed(&output, selector)).is_err());
}

#[test]
fn host_scope_rejects_foreign_receipt_socket_and_node() {
    let (_temp, root) = fixture();
    let manifest_path = root.join("manifest.json");
    let config_path = root.join("config/agentdesk.yaml");
    let scope = load_instance_declaration(&manifest_path, &root, &config_path).unwrap();
    assert_eq!(scope.tmux.socket, root.join("runtime/tmux/socket"));
    assert!(scope.core.home.starts_with(&root));
    let original = read_json(&manifest_path).unwrap();
    for relative in ["config/renamed.yaml", "agentdesk.yaml"] {
        let candidate = root.join(relative);
        write(&candidate, &read_json(&config_path).unwrap());
        let mut changed = original.clone();
        changed["config_path"] = json!(candidate);
        write(&manifest_path, &changed);
        assert!(load_instance_declaration(&manifest_path, &root, &candidate).is_err());
    }
    write(&manifest_path, &original);
    for (relative, key, value) in [
        (
            "receipt.json",
            "/instance_id",
            json!(uuid::Uuid::new_v4().to_string()),
        ),
        (
            "manifest.json",
            "/hosts/tmux/socket",
            json!("/synthetic/release/socket"),
        ),
        ("manifest.json", "/execution_node_id", json!("test-foreign")),
        (
            "config/agentdesk.yaml",
            "/cluster/instance_id",
            json!("foreign"),
        ),
    ] {
        let path = root.join(relative);
        let original = read_json(&path).unwrap();
        let mut changed = original.clone();
        *changed.pointer_mut(key).unwrap() = value;
        write(&path, &changed);
        assert!(
            load_instance_declaration(&manifest_path, &root, &config_path).is_err(),
            "{relative}:{key}"
        );
        write(&path, &original);
    }
}

#[test]
fn host_scope_rejects_linked_manifest_and_socket_ancestor() {
    use std::os::unix::fs::symlink;
    let (_temp, root) = fixture();
    let manifest = root.join("manifest.json");
    let config = root.join("config/agentdesk.yaml");
    let real = root.join("declaration.json");
    std::fs::rename(&manifest, &real).unwrap();
    symlink(&real, &manifest).unwrap();
    assert!(load_instance_declaration(&manifest, &root, &config).is_err());
    std::fs::remove_file(&manifest).unwrap();
    std::fs::rename(&real, &manifest).unwrap();
    let socket_dir = root.join("runtime/tmux");
    std::fs::remove_dir(&socket_dir).unwrap();
    symlink(root.join("runtime/hc"), &socket_dir).unwrap();
    assert!(load_instance_declaration(&manifest, &root, &config).is_err());
}

#[test]
fn a_test_instance_runs_session_cores_only_on_its_own_socket() {
    let id = "c48f4954-32b9-4d48-b2eb-bcf7eb2a35a1";
    let admitted = |execution_node: &str, socket_path: &str| {
        let mut config = super::super::Config::default();
        let core = CoreConfig {
            execution_node: execution_node.into(),
            socket_path: socket_path.into(),
        };
        let cores = &mut config.session_hosts.rex.endpoints;
        cores.insert("own".into(), core);
        validate_cores(&config, id, std::path::Path::new("/instance")).is_ok()
    };
    assert!(admitted(id, "/instance/runtime/rex/socket"));
    for (node, socket) in [
        ("release", "/instance/runtime/rex/socket"),
        (id, "/release/rex.sock"),
        (id, "/instance/../release/rex.sock"),
    ] {
        assert!(!admitted(node, socket), "{node} {socket}");
    }
}

#[cfg(unix)]
#[test]
fn initialized_test_scope_names_sessions() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    if std::env::var_os(MARKER).is_none() {
        let (_temp, root) = fixture();
        let output = command(&root)
            .args([
                "--exact",
                concat!(module_path!(), "::initialized_test_scope_names_sessions")
                    .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
                    .unwrap(),
                "--nocapture",
            ])
            .env(MARKER, root.join("manifest.json"))
            .env("AGENTDESK_ROOT_DIR", &root)
            .env("AGENTDESK_CONFIG", root.join("config/agentdesk.yaml"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        return;
    }
    initialize().unwrap();
    let instance = current().unwrap().unwrap();
    let _marker = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock(MARKER);
    assert!(requested());
    assert_eq!(
        current().unwrap().unwrap().instance_id,
        instance.instance_id
    );
    let provider = crate::domain::provider::ProviderKind::Claude;
    let parse = crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
    let name = provider.build_tmux_session_name("lane-t41");
    assert_eq!(name, format!("{}-claude-lane-t41", instance.tmux.prefix));
    assert_eq!(parse(&name), Some((provider, "lane-t41".into())));
    assert!(parse("AgentDesk-claude-lane-t41").is_none());
    assert!(parse("AdkTest-633db1b8-a92b-4169-a22a-23e9173dbeaa-claude-lane-t41").is_none());
}
#[test]
fn test_slot_binds_only_its_dedicated_directory_and_admits_by_metadata() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, root, home) = login_test_support::claude_login_fixture(false);
    let slot = slots::directory(&home, "claude", 2);
    let login = |mode: &str, dir: &std::path::Path| {
        json!({"mode": mode, "account_slot": 2, "login_home": home, "config_dir": dir,
               "cli": home.join(".local/bin/claude")})
    };
    let load = |value: serde_json::Value| {
        for name in ["manifest.json", "receipt.json"] {
            let path = root.join(name);
            let mut declaration = read_json(&path).unwrap();
            declaration["claude_login"] = value.clone();
            std::fs::write(path, declaration.to_string()).unwrap();
        }
        let path = root.join("config/org.yaml");
        let mut org = read_json(&path).unwrap();
        org["provider_auth_profiles"]["test-claude"]["home"] = value["config_dir"].clone();
        std::fs::write(&path, org.to_string()).unwrap();
        load_instance_declaration(
            &root.join("manifest.json"),
            &root,
            &root.join("config/agentdesk.yaml"),
        )
    };
    let data = login_test_support::claude_profile(&home, 2);
    for mode in [slots::MODE, "default_active"] {
        let instance = load(login(mode, &data)).unwrap();
        assert_eq!(instance.claude_login_slot(), Some(slot.as_path()), "{mode}");
    }
    for operating in [
        home.join(".claude"),
        home.join(".claude-swap-backup"),
        slot.clone(),
        root.join("home/.adk/profiles/claude/test-claude"),
        login_test_support::claude_profile(&home, 3),
    ] {
        assert!(
            load(login(slots::MODE, &operating)).is_err(),
            "{operating:?}"
        );
    }
    assert!(load(login("default_active", &slot)).is_err());

    std::fs::create_dir_all(&slot).unwrap();
    std::os::unix::fs::symlink(home.join(".claude"), &data).unwrap();
    assert!(load(login(slots::MODE, &data)).is_err());
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!slots::claude_logged_in(&slot));
    let credentials = slot.join(".credentials.json");
    std::fs::write(&credentials, "SYNTHETIC_SLOT_LOGIN").unwrap();
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o200)).unwrap();
    assert!(slots::claude_logged_in(&slot));
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!slots::claude_logged_in(&slot));
    codex_slot_declaration_rejects_mismatched_metadata_and_receipt();
}

#[cfg(test)]
fn codex_slot_declaration_rejects_mismatched_metadata_and_receipt() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, root, host) = login_test_support::claude_login_fixture(false);
    let login_home = slots::directory(&host, "codex", 2);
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
