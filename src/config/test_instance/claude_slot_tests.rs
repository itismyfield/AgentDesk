use super::super::environment;
use super::super::login_test_support::claude_login_fixture;
use super::super::read_json;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[test]
fn test_slot_binds_only_its_dedicated_directory_and_admits_by_metadata() {
    let (_temp, root, home) = claude_login_fixture(false);
    let slot = super::directory(&home, 2);
    let login = |mode: &str, dir: &Path| {
        json!({"mode": mode, "account_slot": 2, "login_home": home, "config_dir": dir,
               "cli": home.join(".local/bin/claude")})
    };
    let loads = |value: Value| {
        let mut manifest = read_json(&root.join("manifest.json")).unwrap();
        manifest["claude_login"] = value.clone();
        let path = root.join("config/org.yaml");
        let mut org = read_json(&path).unwrap();
        org["provider_auth_profiles"]["test-claude"]["home"] = value["config_dir"].clone();
        std::fs::write(&path, org.to_string()).unwrap();
        let config = read_json(&root.join("config/agentdesk.yaml")).unwrap();
        environment::load_for_test(&root, &manifest, &config).is_ok()
    };
    assert!(loads(login(super::MODE, &slot)));
    for operating in [
        home.join(".claude"),
        home.join(".claude-swap-backup"),
        root.join("home/.adk/profiles/claude/test-claude"),
        super::directory(&home, 3),
    ] {
        assert!(!loads(login(super::MODE, &operating)), "{operating:?}");
    }
    assert!(!loads(login("default_active", &slot)));

    std::fs::create_dir_all(&slot).unwrap();
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!super::logged_in(&slot));
    let credentials = slot.join(".credentials.json");
    std::fs::write(&credentials, "SYNTHETIC_SLOT_LOGIN").unwrap();
    // Write-only bytes: admission succeeds without any read of the login material.
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o200)).unwrap();
    assert!(super::logged_in(&slot));
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!super::logged_in(&slot));
}
