use crate::config::{Config, TestEnvVarGuard as Guard, TestRuntimeRootGuard};
use crate::services::claude::execute_command_streaming;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn claude_headless_launch_paths_apply_effort_precedence() {
    crate::config::snapshot_reader_support::isolated(|| {
        let root = TestRuntimeRootGuard::new();
        let path = root.path();
        let mut config = Config::default();
        config
            .providers
            .entry("claude".into())
            .or_default()
            .tui_hosting = Some(false);
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        crate::config_live_reload::install(config);
        let claude = path.join("claude");
        script(
            &claude,
            r#"#!/bin/sh
if [ "${1:-}" = --version ]; then echo '2.1.0 (Claude Code)'; exit; fi
printf '%s\n' "${CLAUDE_CODE_EFFORT_LEVEL-unset}" "${CLAUDE_CODE_AUTO_COMPACT_WINDOW-unset}" "$@" > "$AGENTDESK_ROOT_DIR/launch.argv"
echo '{"type":"result","subtype":"success","result":"ok","session_id":"fixture"}'
"#,
        );
        let set = |key, value| Guard::set_value_after_shared_test_env_lock(key, value);
        let _env = [
            Guard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG"),
            Guard::prepend_path_after_shared_test_env_lock(path),
            set("AGENTDESK_CLAUDE_PATH", claude.as_os_str()),
            set("CLAUDE_CODE_EFFORT_LEVEL", "medium".as_ref()),
            set("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "900000".as_ref()),
            set("SHELL", "/bin/false".as_ref()),
        ];
        for driver in ["direct", "managed"] {
            for effort in [None, Some("high"), Some("ultra")] {
                let capture = path.join("launch.argv");
                let _ = fs::remove_file(&capture);
                let name = format!("fixture-effort-{}", uuid::Uuid::new_v4());
                let (tx, _rx) = std::sync::mpsc::channel();
                let result = execute_command_streaming(
                    "prompt",
                    None,
                    path.to_str().unwrap(),
                    tx,
                    None,
                    None,
                    None,
                    (driver != "direct").then_some(name.as_str()),
                    None,
                    None,
                    None,
                    Some("sonnet"),
                    Some(true),
                    effort,
                    Some(60),
                    300_000,
                    None,
                );
                if driver == "managed" {
                    let error = result.unwrap_err();
                    assert!(error.contains("requires the tui runtime"), "{error}");
                    assert!(!capture.exists(), "{effort:?}");
                    continue;
                }
                result.unwrap();
                let captured = fs::read_to_string(&capture).unwrap();
                let mut lines = captured.lines();
                assert_eq!(
                    lines.next(),
                    Some(if effort.is_some() { "unset" } else { "medium" }),
                    "{driver} {effort:?}"
                );
                assert_eq!(lines.next(), Some("unset"), "{driver} {effort:?}");
                let argv: Vec<_> = lines.collect();
                assert_eq!(
                    argv.windows(2)
                        .find(|pair| pair[0] == "--effort")
                        .map(|pair| pair[1]),
                    effort.filter(|level| *level != "ultra"),
                    "{driver} {effort:?}",
                );
                assert!(!argv.contains(&"--append-system-prompt"), "{driver}");
                assert!(!argv.contains(&"--input-format"));
                let settings: serde_json::Value = serde_json::from_str(
                    argv.windows(2)
                        .find(|pair| pair[0] == "--settings")
                        .unwrap()[1],
                )
                .unwrap();
                assert_eq!(settings["fastMode"], true);
                assert_eq!(
                    settings["ultracode"].as_bool(),
                    effort.map(|level| level == "ultra")
                );
            }
        }
    });
}
