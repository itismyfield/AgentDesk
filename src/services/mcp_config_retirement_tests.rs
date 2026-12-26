use super::*;
use std::process::Command;

pub(super) fn isolated(run: impl FnOnce(&Path)) {
    let name = std::thread::current().name().unwrap().to_string();
    if std::env::var("ADK_PROVIDER_SYNC_TEST").as_deref() == Ok(&name) {
        run(&PathBuf::from(std::env::var_os("HOME").unwrap()));
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env("ADK_PROVIDER_SYNC_TEST", &name)
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path())
        .env("AGENTDESK_ROOT_DIR", temp.path().join("runtime"))
        .env_remove("AGENTDESK_CONFIG")
        .env_remove("MEMENTO_ACCESS_KEY")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn write(path: &Path, value: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value).unwrap();
}

#[test]
fn claude_user_scope_fallback_excludes_projects_and_respects_legacy_source() {
    isolated(|home| {
        write(
            &home.join(".claude.json"),
            r#"{"mcpServers":{"user":{"url":"http://user.test/mcp"}},"projects":{"/project":{"mcpServers":{"project":{"url":"http://project.test/mcp"}}}}}"#,
        );
        assert!(claude_global_mcp_config_contains_server("user"));
        assert!(!claude_global_mcp_config_contains_server("project"));
        write(
            &home.join(".claude/.mcp.json"),
            r#"{"mcpServers":{"legacy":{"url":"http://legacy.test/mcp"}}}"#,
        );
        assert!(claude_global_mcp_config_contains_server("legacy"));
        assert!(!claude_global_mcp_config_contains_server("user"));
    });
}
