pub(crate) mod evidence;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::codex::CodexLaunchOptions;

    struct EnvRestore {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn capture(key: &'static str) -> Self {
            Self {
                key,
                previous: std::env::var_os(key),
            }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    fn isolated_launch_evidence_env() -> (
        std::sync::MutexGuard<'static, ()>,
        tempfile::TempDir,
        [EnvRestore; 3],
    ) {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let restore = [
            EnvRestore::capture("AGENTDESK_ROOT_DIR"),
            EnvRestore::capture("HOSTNAME"),
            EnvRestore::capture("AGENTDESK_CODEX_DIRECT_TUI_HOOKS"),
        ];
        unsafe {
            std::env::set_var("AGENTDESK_ROOT_DIR", dir.path());
            std::env::set_var("HOSTNAME", "codex-warm-evidence-host");
            std::env::remove_var("AGENTDESK_CODEX_DIRECT_TUI_HOOKS");
        }
        (lock, dir, restore)
    }

    fn launched_options(prompt: &str) -> CodexLaunchOptions {
        CodexLaunchOptions::new(prompt)
            .with_model(Some("gpt-6-luna"))
            .with_compact_token_limit(Some(217_600))
            .with_cwd(Some("/tmp/work"))
    }

    #[test]
    fn launch_options_mismatch_names_missing_and_each_changed_field() {
        let (_lock, dir, _restore) = isolated_launch_evidence_env();
        let _codex_home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CODEX_HOME",
            dir.path(),
        );
        std::fs::write(
            dir.path().join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-6-luna"},{"slug":"gpt-6.3-astra"}]}"#,
        )
        .unwrap();
        let key = "AgentDesk-codex-warm-evidence";
        let nonce = "hosted-launch";

        use evidence::{LaunchOptionsMismatch, LaunchOptionsSnapshot};
        let judge = |options: &CodexLaunchOptions, nonce: &str| {
            evidence::judge_snapshot(key, &LaunchOptionsSnapshot::of(options), nonce)
        };
        let first = launched_options("turn one")
            .with_developer_instructions(Some("initial"))
            .with_add_dirs(&["/fixture/private-dir-before"]);
        let next = launched_options("turn two")
            .with_resume_session_id(Some("session-one"))
            .with_add_dirs(&["/fixture/private-dir-before"]);
        assert_eq!(judge(&first, nonce), Err(LaunchOptionsMismatch::Missing));
        super::super::session::write_codex_tui_launch_options_fingerprint(key, "").unwrap();
        assert_eq!(judge(&first, nonce).unwrap_err().kind(), "unreadable");
        evidence::write_snapshot(key, &LaunchOptionsSnapshot::of(&first), nonce).unwrap();
        assert_eq!(judge(&next, nonce), Ok(()));
        assert_eq!(judge(&next, "other"), Err(LaunchOptionsMismatch::Foreign));
        let changed = next
            .clone()
            .with_model(Some("gpt-6.3-astra"))
            .with_reasoning_effort(Some("high"))
            .with_compact_token_limit(Some(272_000))
            .with_readonly_mode(true)
            .with_fast_mode_enabled(Some(false))
            .with_cwd(Some("/tmp/another"))
            .with_add_dirs(&["/fixture/private-dir-after"]);
        let mismatch = judge(&changed, nonce).unwrap_err();
        assert_eq!(mismatch.kind(), "changed");
        assert_eq!(
            mismatch.changed_field_names(),
            Some(vec![
                "add_dir",
                "compact_token_limit",
                "cwd",
                "fast_mode_enabled",
                "model",
                "readonly_mode",
                "reasoning_effort"
            ])
        );
        let detail = mismatch.detail_log();
        for expected in [
            "add_dir: <redacted> -> <redacted>",
            "compact_token_limit: 217600 -> 272000",
            "cwd: <redacted> -> <redacted>",
            "model: gpt-6-luna -> gpt-6.3-astra",
            "reasoning_effort: <none> -> high",
            "readonly_mode: false -> true",
        ] {
            assert!(detail.contains(expected), "{detail}");
        }
        for hidden in [
            "/fixture/private-dir-before",
            "/fixture/private-dir-after",
            "/tmp/work",
            "/tmp/another",
        ] {
            assert!(!detail.contains(hidden), "{detail}");
            assert!(!format!("{mismatch:?}").contains(hidden));
        }

        let custom = next
            .clone()
            .with_model(Some("private-model-selector"))
            .with_reasoning_effort(Some("private-effort-value"));
        let custom = judge(&custom, nonce).unwrap_err();
        assert_eq!(
            custom.detail_log(),
            "model: gpt-6-luna -> <redacted>; reasoning_effort: <none> -> <redacted>"
        );
    }
}
