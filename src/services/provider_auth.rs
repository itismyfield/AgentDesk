use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderAuthSpec {
    pub credential_paths: &'static [&'static str],
    pub env_keys: &'static [&'static str],
    pub auth_check_argv: Option<&'static [&'static str]>,
}

impl ProviderAuthSpec {
    pub fn has_credential_detector(&self) -> bool {
        !self.credential_paths.is_empty()
            || !self.env_keys.is_empty()
            || self.auth_check_argv.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderCredentialStatus {
    pub credential_present: bool,
    pub source: Option<String>,
}

impl ProviderCredentialStatus {
    fn present(source: impl Into<String>) -> Self {
        Self {
            credential_present: true,
            source: Some(source.into()),
        }
    }

    fn missing() -> Self {
        Self {
            credential_present: false,
            source: None,
        }
    }
}

/// Operator-facing hint for verifying provider auth. Falls back to env/settings
/// guidance for CLIs that have no auth subcommand.
pub fn auth_check_hint(auth_check_argv: Option<&[&str]>, binary_name: &str) -> String {
    auth_check_argv
        .map(|argv| argv.join(" "))
        .unwrap_or_else(|| {
            format!(
                "{binary_name}: no auth subcommand in current CLI — configure provider env keys/settings or run the interactive /auth flow"
            )
        })
}

pub fn detect_provider_credentials(
    provider_id: &str,
    spec: &ProviderAuthSpec,
) -> ProviderCredentialStatus {
    detect_provider_credentials_with_overlay(provider_id, spec, None)
}

pub fn detect_provider_credentials_with_overlay(
    provider_id: &str,
    spec: &ProviderAuthSpec,
    overlay: Option<&crate::services::provider_auth_profile::ProviderAuthOverlay>,
) -> ProviderCredentialStatus {
    if let Some(overlay) = overlay.filter(|overlay| !overlay.is_default()) {
        return detect_named_overlay_credentials(overlay, spec);
    }
    let provider = provider_id.trim().to_ascii_lowercase();
    let file_source = detect_provider_file_auth(&provider, read_claude_keychain_token);
    if let Some(source) = file_source {
        return ProviderCredentialStatus::present(source);
    }

    if let Some(env_key) = spec
        .env_keys
        .iter()
        .copied()
        .find(|key| env_value_present(key))
    {
        return ProviderCredentialStatus::present(format!("env:{env_key}"));
    }

    ProviderCredentialStatus::missing()
}

fn detect_named_overlay_credentials(
    overlay: &crate::services::provider_auth_profile::ProviderAuthOverlay,
    spec: &ProviderAuthSpec,
) -> ProviderCredentialStatus {
    if let Some(home) = overlay.home.as_ref() {
        for relative in
            crate::services::provider_auth_profile::detect_relative_paths(&overlay.provider)
        {
            let path = home.join(relative);
            if path.is_file() {
                return ProviderCredentialStatus::present(format!("file:{}", path.display()));
            }
        }
    }
    if let Some(env_key) = spec.env_keys.iter().copied().find(|key| {
        overlay
            .env
            .get(*key)
            .is_some_and(|value| !value.trim().is_empty())
    }) {
        return ProviderCredentialStatus::present(format!("env:{env_key}"));
    }
    ProviderCredentialStatus::missing()
}

pub fn claude_oauth_token_from_home(home: &std::path::Path) -> Option<String> {
    let path = home.join(".credentials.json");
    read_json_path(&path)
        .and_then(|creds| {
            creds
                .get("claudeAiOauth")
                .and_then(|oauth| oauth.get("accessToken"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
        .filter(|token| !token.trim().is_empty())
}

pub fn codex_access_token_from_home(home: &std::path::Path) -> Option<String> {
    let path = home.join("auth.json");
    read_json_path(&path)
        .and_then(|auth| {
            auth.get("tokens")
                .and_then(|tokens| tokens.get("access_token"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
        .filter(|token| !token.trim().is_empty())
}

fn detect_provider_file_auth(
    provider: &str,
    keychain: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match provider {
        "claude" => detect_claude_oauth_source(keychain),
        "codex" => detect_codex_access_token_source(),
        _ => None,
    }
}

pub fn claude_oauth_token() -> Option<String> {
    read_claude_keychain_token().or_else(|| {
        let path = expanded_auth_path("~/.claude/.credentials.json")?;
        read_json_path(&path)
            .and_then(|creds| {
                creds
                    .get("claudeAiOauth")
                    .and_then(|oauth| oauth.get("accessToken"))
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            })
            .filter(|token| !token.trim().is_empty())
    })
}

pub async fn claude_oauth_token_blocking() -> Option<String> {
    tokio::task::spawn_blocking(claude_oauth_token)
        .await
        .ok()
        .flatten()
}

pub fn codex_access_token() -> Option<String> {
    let path = expanded_auth_path("~/.codex/auth.json")?;
    read_json_path(&path)
        .and_then(|auth| {
            auth.get("tokens")
                .and_then(|tokens| tokens.get("access_token"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
        .filter(|token| !token.trim().is_empty())
}

fn detect_claude_oauth_source(keychain: impl FnOnce() -> Option<String>) -> Option<String> {
    if keychain().is_some() {
        return Some("keychain:Claude Code-credentials".to_string());
    }
    detect_json_token_source(
        "~/.claude/.credentials.json",
        &["claudeAiOauth.accessToken"],
    )
}

fn detect_codex_access_token_source() -> Option<String> {
    codex_access_token().map(|_| "file:~/.codex/auth.json".to_string())
}

fn detect_json_token_source(path: &str, keys: &[&str]) -> Option<String> {
    let expanded = expanded_auth_path(path)?;
    let value = read_json_path(&expanded)?;
    if keys.iter().any(|key| json_token_present(&value, key)) {
        Some(format!("file:{path}"))
    } else {
        None
    }
}

fn claude_keychain_command() -> Option<std::process::Command> {
    let user = crate::utils::home_path::env_first_login_user()?;
    let mut command = std::process::Command::new("/usr/bin/security");
    command.args([
        "find-generic-password",
        "-s",
        "Claude Code-credentials",
        "-a",
        &user,
        "-w",
    ]);
    Some(command)
}

pub(crate) fn readiness_credential_present(
    provider: &str,
    spec: &ProviderAuthSpec,
    capture: impl FnOnce(std::process::Command) -> Result<Option<Vec<u8>>, ()>,
) -> Result<bool, ()> {
    let mut failed = false;
    let file = detect_provider_file_auth(provider, || match capture(claude_keychain_command()?) {
        Ok(bytes) => bytes.and_then(parse_claude_keychain_token),
        Err(()) => {
            failed = true;
            None
        }
    });
    if file.is_some() || spec.env_keys.iter().any(|key| env_value_present(key)) {
        Ok(true)
    } else if failed {
        Err(())
    } else {
        Ok(false)
    }
}

fn read_claude_keychain_token() -> Option<String> {
    let output = claude_keychain_command()?.output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_claude_keychain_token(output.stdout)
}

fn parse_claude_keychain_token(stdout: Vec<u8>) -> Option<String> {
    let raw = String::from_utf8(stdout).ok()?;
    let raw = raw.trim();
    let creds: serde_json::Value = serde_json::from_str(raw).ok()?;
    creds
        .get("claudeAiOauth")
        .and_then(|oauth| oauth.get("accessToken"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .filter(|token| !token.trim().is_empty())
}

pub(crate) fn read_json_path(path: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn json_token_present(value: &serde_json::Value, dotted_key: &str) -> bool {
    let mut current = value;
    for segment in dotted_key.split('.') {
        current = match current.get(segment) {
            Some(next) => next,
            None => return false,
        };
    }
    current
        .as_str()
        .is_some_and(|token| !token.trim().is_empty())
}

fn env_value_present(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
}

fn expanded_auth_path(raw: &str) -> Option<PathBuf> {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        return crate::runtime_layout::expand_user_path(raw);
    }
    Some(PathBuf::from(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn env_guard() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    #[cfg(unix)]
    #[test]
    fn claude_keychain_lookup_reads_the_user_env_account_or_the_os_one() {
        use crate::config::{TestEnvVarGuard, test_env_lock};
        use std::process::Command;

        const FAKE_SECURITY: &str = r#"
            account= print=no
            while [ "$#" -gt 0 ]; do
                case "$1" in
                    -a) shift; account="$1" ;;
                    -w) print=yes ;;
                esac
                shift
            done
            [ "$print" = yes ] || { echo 'keychain: "metadata"'; exit 0; }
            [ -n "$account" ] || { echo; exit 0; }
            [ "$account" = "$LOGIN" ] || exit 44
            printf '{"claudeAiOauth":{"accessToken":"%s"}}' synthetic-fixture
        "#;
        let _lock = test_env_lock::acquire_shared_test_env_lock();
        let home = tempfile::tempdir().unwrap();
        let _home = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", home.path());
        let _user = TestEnvVarGuard::capture_after_shared_test_env_lock("USER");
        let spec = ProviderAuthSpec {
            credential_paths: &[],
            env_keys: &[],
            auth_check_argv: None,
        };
        let id = Command::new("/usr/bin/id").arg("-un").output().unwrap();
        let os_user = String::from_utf8(id.stdout).unwrap().trim().to_owned();
        let env_user = format!("not-{os_user}");
        for (env, login) in [
            (Some(env_user.as_str()), &env_user),
            (Some(""), &os_user),
            (None, &os_user),
        ] {
            unsafe {
                match env {
                    Some(user) => std::env::set_var("USER", user),
                    None => std::env::remove_var("USER"),
                }
            }
            let present = readiness_credential_present("claude", &spec, |command| {
                let output = Command::new("/bin/sh")
                    .args(["-c", FAKE_SECURITY, "fake-security"])
                    .args(command.get_args())
                    .env_clear()
                    .env("LOGIN", login)
                    .output()
                    .unwrap();
                Ok(output.status.success().then_some(output.stdout))
            });
            assert_eq!(present, Ok(true), "USER={env:?}");
        }
    }

    #[test]
    fn json_token_present_supports_nested_keys() {
        let value = serde_json::json!({
            "tokens": { "access_token": "abc" },
            "empty": ""
        });
        assert!(json_token_present(&value, "tokens.access_token"));
        assert!(!json_token_present(&value, "empty"));
        assert!(!json_token_present(&value, "tokens.missing"));
    }

    #[test]
    fn detect_provider_credentials_reports_env_presence_without_auth_claim() {
        let _guard = env_guard();
        let original = std::env::var_os("AGENTDESK_PROVIDER_AUTH_TEST_KEY");
        unsafe {
            std::env::set_var("AGENTDESK_PROVIDER_AUTH_TEST_KEY", "token");
        }
        let spec = ProviderAuthSpec {
            credential_paths: &[],
            env_keys: &["AGENTDESK_PROVIDER_AUTH_TEST_KEY"],
            auth_check_argv: None,
        };

        let status = detect_provider_credentials("test-provider", &spec);

        assert!(status.credential_present);
        assert_eq!(
            status.source.as_deref(),
            Some("env:AGENTDESK_PROVIDER_AUTH_TEST_KEY")
        );
        unsafe {
            match original {
                Some(value) => std::env::set_var("AGENTDESK_PROVIDER_AUTH_TEST_KEY", value),
                None => std::env::remove_var("AGENTDESK_PROVIDER_AUTH_TEST_KEY"),
            }
        }
    }

    #[test]
    fn test_006_named_codex_overlay_detects_home_auth_without_global() {
        let dir = tempfile::tempdir().expect("overlay home");
        let auth_path = dir.path().join("auth.json");
        std::fs::write(&auth_path, r#"{"tokens":{"access_token":"overlay-token"}}"#).unwrap();
        let overlay = crate::services::provider_auth_profile::ProviderAuthOverlay {
            profile_id: "work".into(),
            provider: crate::services::provider::ProviderKind::Codex,
            env: Default::default(),
            unset: Default::default(),
            home: Some(dir.path().to_path_buf()),
        };
        let spec = ProviderAuthSpec {
            credential_paths: &["~/.codex/auth.json"],
            env_keys: &["OPENAI_API_KEY"],
            auth_check_argv: None,
        };
        let status = detect_provider_credentials_with_overlay("codex", &spec, Some(&overlay));
        assert!(status.credential_present);
        let source = status.source.expect("source");
        assert!(source.contains("auth.json"));
        assert!(!source.contains("/.codex/"));
    }
}
