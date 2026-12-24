use crate::domain::bot_role::UtilityBotRole;
use std::path::{Path, PathBuf};

fn agentdesk_root() -> Option<PathBuf> {
    crate::config::runtime_root()
}

fn read_trimmed_token(path: &Path) -> Option<String> {
    if !crate::utils::secret_file::audit_or_harden_secret_file(path, "discord-bot-token") {
        return None;
    }
    let token = std::fs::read_to_string(path).ok()?;
    let trimmed = token.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        crate::utils::redact::register_known_secret(&trimmed);
        Some(trimmed)
    }
}

/// Validate a bot name as a safe path segment.
///
/// Issue #2047 Finding 8 — `name` is concatenated into a filesystem path inside
/// `runtime_layout::credential_token_path`, so an attacker (or buggy caller)
/// that smuggles `..`, `/`, NUL, or other separators could traverse outside
/// the credential directory and trick the loader into reading
/// (and later sending as `Bot <secret>`) an arbitrary file like
/// `../auth_token` or `../../etc/passwd`.
///
/// Restrict the alphabet to `[A-Za-z0-9_-]` and the length to 1..=32 so the
/// resulting path is always a child of `credential/`. Whitespace, empty
/// strings, and path separators are rejected.
pub fn is_valid_bot_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Read a bot token from the canonical runtime credential path.
///
/// Returns `None` (without touching disk) when `name` fails
/// [`is_valid_bot_name`] — see Issue #2047 Finding 8.
pub fn read_bot_token(name: &str) -> Option<String> {
    if !is_valid_bot_name(name) {
        tracing::warn!(
            bot_name = %name,
            "rejecting read_bot_token call with non-conforming bot name (Issue #2047 Finding 8)"
        );
        return None;
    }
    let root = agentdesk_root()?;
    let _ = crate::runtime_layout::ensure_credential_layout(&root);
    let path = crate::runtime_layout::credential_token_path(&root, name);
    read_trimmed_token(&path)
}

pub fn read_utility_bot_token(role: UtilityBotRole) -> Option<String> {
    let name = role.alias();
    if role == UtilityBotRole::Command
        && crate::config::runtime_config_optional().is_some_and(|config| {
            config
                .discord
                .bots
                .get(name)
                .is_some_and(crate::config::BotConfig::runs_provider)
        })
    {
        tracing::error!(
            bot = name,
            "utility bot credential refused: provider bot configured at command"
        );
        return None;
    }
    read_bot_token(name)
}

/// Prefer a nonblank configured token, then try the runtime credential file.
pub fn resolve_bot_token(name: &str, configured_token: Option<&str>) -> Option<String> {
    configured_token
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| read_bot_token(name))
}

pub fn resolved_config_bot_name(config: &crate::config::Config, token: &str) -> Option<String> {
    let mut bots = config.discord.bots.iter().collect::<Vec<_>>();
    bots.sort_unstable_by_key(|(name, _)| *name);
    bots.into_iter()
        .find(|(name, bot)| resolve_bot_token(name, bot.token.as_deref()).as_deref() == Some(token))
        .map(|(name, _)| name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    use std::sync::MutexGuard;

    // A helper to safely manage environment variables in tests.
    struct EnvVarGuard {
        key: String,
        previous_value: Option<std::ffi::OsString>,
        _lock: MutexGuard<'static, ()>,
    }

    impl EnvVarGuard {
        fn set_path(key: &str, path: &Path) -> Self {
            let lock = crate::config::shared_test_env_lock()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let previous_value = std::env::var_os(key);
            unsafe { std::env::set_var(key, path) };
            Self {
                key: key.to_string(),
                previous_value,
                _lock: lock,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous_value {
                Some(val) => unsafe { std::env::set_var(&self.key, val) },
                None => unsafe { std::env::remove_var(&self.key) },
            }
        }
    }

    #[test]
    fn configured_bot_token_takes_precedence_over_file() {
        let source = include_str!("services/discord/agentdesk_config.rs");
        assert!(
            source.contains("adk_runtime::credential::resolve_bot_token(")
                && !source.contains("fn resolve_bot_token("),
            "discord/agentdesk_config.rs must use the shared bot token resolver without a local copy"
        );
        let source = include_str!("services/discord/settings.rs");
        assert!(
            source.contains("use adk_runtime::credential::resolved_config_bot_name;")
                && !source.contains("fn resolved_config_bot_name("),
            "discord/settings.rs must use the shared bot name resolver without a local copy"
        );

        let temp = TempDir::new().expect("create credential test root");
        let _guard = crate::config::set_agentdesk_root_for_test(temp.path());
        crate::runtime_layout::ensure_credential_layout(temp.path())
            .expect("create credential layout");
        let path = crate::runtime_layout::credential_token_path(temp.path(), "fixture_bot");
        fs::write(path, "  fixture-file-token\n").expect("write fixture token");

        for (name, configured, expected) in [
            (
                "fixture_bot",
                Some("  fixture-config-token\t"),
                Some("fixture-config-token"),
            ),
            ("fixture_bot", Some(" \t\n"), Some("fixture-file-token")),
            ("fixture_bot", None, Some("fixture-file-token")),
            ("missing_bot", None, None),
        ] {
            assert_eq!(resolve_bot_token(name, configured).as_deref(), expected);
        }

        let mut config = crate::config::Config::default();
        for (name, configured) in [
            ("zeta", "fixture-config-token"),
            ("alpha", "  fixture-config-token\t"),
            ("fixture_bot", " \t\n"),
        ] {
            config
                .discord
                .bots
                .entry(name.to_owned())
                .or_default()
                .token = Some(configured.to_owned());
        }
        for (token, expected) in [
            ("fixture-config-token", Some("alpha")),
            ("fixture-file-token", Some("fixture_bot")),
            (" fixture-config-token ", None),
            ("missing-token", None),
        ] {
            assert_eq!(
                resolved_config_bot_name(&config, token).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn command_credential_uses_only_its_own_non_provider_slot() {
        crate::config::snapshot_reader_support::isolated(|| {
            let fixture = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let root = fixture.path();
            crate::runtime_layout::ensure_credential_layout(root).unwrap();
            let path = |name| crate::runtime_layout::credential_token_path(root, name);
            let read = || read_utility_bot_token(UtilityBotRole::Command);
            fs::write(path("announce"), "former").unwrap();
            assert_eq!(read(), None);
            fs::write(path("command"), "current").unwrap();
            assert_eq!(read().as_deref(), Some("current"));
            let file = crate::runtime_layout::config_file_path(root);
            crate::config::test_env::assert_test_config_write_within_root(root, &file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(
                file,
                "server: {}\ndiscord: {bots: {command: {provider: claude}}}\n",
            )
            .unwrap();
            assert_eq!(read(), None);
        });
    }

    #[test]
    fn test_read_bot_token_success() {
        let temp = TempDir::new().expect("create TempDir for credential test");
        let _guard = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());

        let root = temp.path();
        let _ = crate::runtime_layout::ensure_credential_layout(root);
        let path = crate::runtime_layout::credential_token_path(root, "my_bot");
        fs::create_dir_all(
            path.parent()
                .expect("credential_token_path returns a child of credential dir"),
        )
        .expect("mkdir credential dir for my_bot");
        fs::write(&path, "  my_secret_token  ").expect("write my_bot credential file");

        assert_eq!(
            read_bot_token("my_bot"),
            Some("my_secret_token".to_string())
        );
    }

    #[test]
    fn test_read_bot_token_not_found() {
        let temp = TempDir::new().expect("create TempDir for credential test");
        let _guard = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());

        let root = temp.path();
        let _ = crate::runtime_layout::ensure_credential_layout(root);

        assert_eq!(read_bot_token("missing_bot"), None);
    }

    #[test]
    fn is_valid_bot_name_accepts_canonical_names() {
        assert!(is_valid_bot_name("command"));
        assert!(is_valid_bot_name("notify"));
        assert!(is_valid_bot_name("agent_alpha-7"));
        assert!(is_valid_bot_name("A"));
        assert!(is_valid_bot_name(&"a".repeat(32)));
    }

    #[test]
    fn is_valid_bot_name_rejects_traversal_attempts() {
        // Issue #2047 Finding 8 — none of these should be allowed to reach the
        // filesystem layer.
        assert!(!is_valid_bot_name(""));
        assert!(!is_valid_bot_name(".."));
        assert!(!is_valid_bot_name("../auth_token"));
        assert!(!is_valid_bot_name("nested/notify"));
        assert!(!is_valid_bot_name("notify\\windows"));
        assert!(!is_valid_bot_name("notify\0"));
        assert!(!is_valid_bot_name("notify.token"));
        assert!(!is_valid_bot_name(" command"));
        assert!(!is_valid_bot_name("command "));
        assert!(!is_valid_bot_name(&"a".repeat(33)));
    }

    #[test]
    fn read_bot_token_rejects_traversal_without_touching_disk() {
        let temp = TempDir::new().expect("create TempDir for credential test");
        let _guard = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        // Even if the caller controls AGENTDESK_ROOT, an invalid name must be
        // refused before the path join happens.
        assert_eq!(read_bot_token("../auth_token"), None);
        assert_eq!(read_bot_token(""), None);
        assert_eq!(read_bot_token("nested/notify"), None);
    }

    #[test]
    fn test_read_bot_token_empty_or_whitespace() {
        let temp = TempDir::new().expect("create TempDir for credential test");
        let _guard = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());

        let root = temp.path();
        let _ = crate::runtime_layout::ensure_credential_layout(root);
        let path = crate::runtime_layout::credential_token_path(root, "empty_bot");
        fs::create_dir_all(
            path.parent()
                .expect("credential_token_path returns a child of credential dir"),
        )
        .expect("mkdir credential dir for empty_bot");
        fs::write(&path, "   \n \t ").expect("write empty_bot credential file");

        assert_eq!(read_bot_token("empty_bot"), None);
    }

    #[cfg(unix)]
    #[test]
    fn read_bot_token_rejects_symlink_without_chmoding_target() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().expect("create TempDir for credential test");
        let _guard = EnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let outside = temp.path().join("outside-token");
        fs::write(&outside, "outside_secret\n").expect("write outside token");
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644))
            .expect("make outside token world-readable for fixture");

        let root = temp.path();
        let _ = crate::runtime_layout::ensure_credential_layout(root);
        let path = crate::runtime_layout::credential_token_path(root, "symlink_bot");
        fs::create_dir_all(
            path.parent()
                .expect("credential_token_path returns a child of credential dir"),
        )
        .expect("mkdir credential dir for symlink_bot");
        std::os::unix::fs::symlink(&outside, &path).expect("symlink credential token");

        assert_eq!(read_bot_token("symlink_bot"), None);

        let outside_mode = fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(outside_mode, 0o644);
    }
}
