use super::super::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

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
