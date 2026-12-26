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
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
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

#[cfg(unix)]
#[test]
fn provider_files_get_the_key_privately_without_running_a_cli() {
    use std::os::unix::fs::PermissionsExt;
    isolated(|home| {
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        let calls = home.join("calls");
        for name in ["claude", "codex"] {
            let cli = home.join(format!(".local/bin/{name}"));
            let script = format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\necho 9.9.9\n",
                calls.display()
            );
            write(&cli, &script);
            mode(&cli, 0o700);
            let variable = format!("AGENTDESK_{}_PATH", name.to_uppercase());
            // SAFETY: isolated() runs this body in a dedicated child process.
            unsafe { std::env::set_var(variable, &cli) };
        }
        let key = ["fixture", "access", "value"].join("-");
        let root = crate::config::runtime_root().unwrap();
        let token = crate::runtime_layout::credential_token_path(&root, "FIXTURE_ACCESS");
        write(&token, &key);
        let claude = home.join(".claude.json");
        let codex = home.join(".codex/config.toml");
        write(
            &claude,
            r#"{"mcpServers":{"mine":{"command":"mine"},"memento":{"url":"http://old.test/mcp","headers":{"X-Mine":"kept"}}},"projects":{"/p":{"a":1}}}"#,
        );
        write(
            &codex,
            "# my note\nmodel = \"m\"\n\n[mcp_servers.mine]\ncommand = \"mine\"\n",
        );
        mode(&claude, 0o644);
        let mut config = Config::default();
        let server: McpServerConfig = serde_json::from_value(json!({
            "url": "http://new.test/mcp",
            "auth": {"type": "bearer", "token_env_var": "FIXTURE_ACCESS"}
        }))
        .unwrap();
        for name in ["memento", "anchormind"] {
            config.mcp_servers.insert(name.into(), server.clone());
        }
        sync_claude_mcp_servers(&config).unwrap();
        sync_codex_mcp_servers(&config).unwrap();

        let bearer = format!("Bearer {key}");
        let saved: Value = serde_json::from_slice(&std::fs::read(&claude).unwrap()).unwrap();
        let servers = &saved["mcpServers"];
        assert_eq!(servers["memento"]["url"], "http://new.test/mcp");
        assert_eq!(servers["memento"]["headers"]["X-Mine"], "kept");
        assert_eq!(servers["memento"]["headers"]["Authorization"], bearer);
        assert_eq!(servers["anchormind"]["type"], "http");
        assert_eq!(servers["mine"]["command"], "mine");
        assert_eq!(saved["projects"]["/p"]["a"], 1);
        let saved = std::fs::read_to_string(&codex).unwrap();
        assert!(saved.starts_with("# my note\nmodel = \"m\"\n"), "{saved}");
        let saved = saved.parse::<toml_edit::DocumentMut>().unwrap();
        let server = &saved["mcp_servers"]["memento"];
        assert_eq!(server["url"].as_str(), Some("http://new.test/mcp"));
        assert_eq!(
            server["http_headers"]["Authorization"].as_str(),
            Some(bearer.as_str())
        );
        for path in [&claude, &codex] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{}", path.display());
        }

        sync_claude_mcp_servers(&Config::default()).unwrap();
        sync_codex_mcp_servers(&Config::default()).unwrap();
        for (path, known) in [
            (
                &claude,
                json_mcp_config_contains_server as fn(&Path, &str) -> bool,
            ),
            (&codex, toml_mcp_config_contains_server),
        ] {
            assert!(known(path, "mine"));
            assert!(!known(path, "anchormind"));
        }
        assert!(json_mcp_config_contains_server(&claude, "memento"));
        let calls = std::fs::read_to_string(calls).unwrap_or_default();
        assert!(!calls.contains("mcp") && !calls.contains(&key), "{calls}");
    });
}
