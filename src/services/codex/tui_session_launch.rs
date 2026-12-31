pub mod launch_policy;
#[cfg(unix)]
pub use launch_policy::{prepare_codex_hosted_launch, validate_hosted_fresh_argv};

use super::*;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodexHostedLaunchRefused {
    CliMissing,
    HooksUnavailable,
    DaemonIsolationUnavailable,
}

#[cfg(unix)]
pub struct CodexHostedLaunchable {
    codex_bin: String,
    resolution: crate::services::platform::BinaryResolution,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
impl CodexHostedLaunchable {
    pub fn for_tests(bin: &str) -> Self {
        Self {
            codex_bin: bin.into(),
            resolution: crate::services::platform::BinaryResolution {
                resolved_path: Some(bin.into()),
                requested_binary: "codex".into(),
                canonical_path: None,
                source: None,
                attempts: vec![],
                failure_kind: None,
                exec_path: None,
            },
        }
    }
}

#[cfg(unix)]
pub(super) fn codex_hosted_launch_admissible()
-> Result<CodexHostedLaunchable, CodexHostedLaunchRefused> {
    let resolution = resolve_codex_binary();
    let codex_bin = resolution.resolved_path.clone();
    let codex_bin = codex_bin.ok_or(CodexHostedLaunchRefused::CliMissing)?;
    if !codex_direct_tui_hook_overrides_enabled() || current_hook_endpoint().is_none() {
        return Err(CodexHostedLaunchRefused::HooksUnavailable);
    }
    let help = codex_resume_help(&codex_bin, &resolution).unwrap_or_default();
    if !codex_resume_help_mentions_hook_trust_bypass(&help) {
        return Err(CodexHostedLaunchRefused::HooksUnavailable);
    }
    if !help.contains("--no-daemon") {
        return Err(CodexHostedLaunchRefused::DaemonIsolationUnavailable);
    }
    Ok(CodexHostedLaunchable {
        codex_bin,
        resolution,
    })
}

pub(super) fn codex_hosted_home(
    auth_overlay: &crate::services::provider_auth_profile::ProviderAuthOverlay,
) -> Option<PathBuf> {
    crate::config::test_instance::environment::validate_overlay(
        "codex",
        &auth_overlay.profile_id,
        auth_overlay.home.as_deref(),
        &auth_overlay.env,
    )
    .ok()?;
    match auth_overlay.env.get("CODEX_HOME") {
        Some(home) => Some(PathBuf::from(home)),
        None => crate::services::codex_tui::rollout_tail::default_codex_home(),
    }
}

pub fn official_env(
    overlay: &crate::services::provider_auth_profile::ProviderAuthOverlay,
    channel: u64,
    compact_token_limit: Option<u64>,
    lane: Option<(&std::path::Path, bool)>,
) -> Result<Vec<(String, String)>, String> {
    let home = codex_hosted_home(overlay).ok_or("no Codex home")?;
    let home = ("CODEX_HOME".to_owned(), home.to_string_lossy().into_owned());
    let mut config = serde_json::Map::new();
    if let Some(limit) = compact_token_limit.filter(|limit| *limit > 0) {
        config.insert("model_auto_compact_token_limit".into(), limit.into());
    }
    if let Some((cwd, false)) = lane
        && let Some(roots) = crate::services::project_trust::commit_dirs(cwd)
    {
        config.insert(
            "sandbox_workspace_write".into(),
            serde_json::json!({"writable_roots": roots}),
        );
    }
    let settings = (!config.is_empty()).then(|| {
        (
            "CODEX_CONFIG".to_owned(),
            serde_json::Value::Object(config).to_string(),
        )
    });
    Ok(deploy_report_env(Some(channel), Some(ProviderKind::Codex))
        .chain([home])
        .chain(settings)
        .collect())
}

fn codex_resume_help(
    codex_bin: &str,
    resolution: &crate::services::platform::BinaryResolution,
) -> Option<String> {
    let mut command = Command::new(codex_bin);
    crate::services::platform::apply_binary_resolution(&mut command, resolution);
    command
        .args(["resume", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match command.spawn() {
        Ok(mut child) => {
            let deadline = Instant::now() + Duration::from_secs(2);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            tracing::warn!(
                                codex_bin,
                                "timed out inspecting Codex resume help for hook trust bypass support"
                            );
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        tracing::warn!(
                            codex_bin,
                            error = %error,
                            "could not wait for Codex resume help probe"
                        );
                        return None;
                    }
                }
            };
            let mut help_text = String::new();
            if let Some(mut stdout) = child.stdout.take() {
                let _ = stdout.read_to_string(&mut help_text);
            }
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut help_text);
            }
            status.success().then_some(help_text)
        }
        Err(error) => {
            tracing::warn!(
                codex_bin,
                error = %error,
                "could not inspect Codex resume help for hook trust bypass support"
            );
            None
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn hosted_launch_requires_cli_bypass_and_daemon_isolation_and_exports_selected_home() {
        use crate::config::TestEnvVarGuard as Guard;
        use std::os::unix::fs::PermissionsExt;

        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let (root, _env) = crate::services::tui_prompt_dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        let dir = root.path();
        let _endpoint_lock = crate::services::claude_tui::hook_server::ENDPOINT_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
            "http://127.0.0.1:9".into(),
        );
        let _hooks = Guard::set_value_after_shared_test_env_lock(
            "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
            std::ffi::OsStr::new("1"),
        );
        let server_home = dir.join("server");
        let profile_home = dir.join("profile");
        std::fs::create_dir_all(&server_home).unwrap();
        std::fs::create_dir_all(&profile_home).unwrap();
        let _home = Guard::set_path_after_shared_test_env_lock("CODEX_HOME", &server_home);
        let cli = dir.join("codex");
        let _cli = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &cli);
        let logical = "test-native-launch";
        let path = crate::services::session_host::session_temp_path(logical, "sh");
        let publish_cli = |help: &str| {
            std::fs::write(&cli, format!(
                "#!/bin/sh\ncase \"$*\" in\n--version) echo 'codex-cli 0.157.1';;\n'resume --help') echo '{help}';;\n*) exit 77;;\nesac\n"
            )).unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        for (help, refusal) in [
            ("--no-daemon", CodexHostedLaunchRefused::HooksUnavailable),
            (
                "--dangerously-bypass-hook-trust",
                CodexHostedLaunchRefused::DaemonIsolationUnavailable,
            ),
        ] {
            publish_cli(help);
            assert!(matches!(codex_hosted_launch_admissible(), Err(actual) if actual == refusal));
            assert!(!std::path::Path::new(&path).exists());
        }
        publish_cli("--dangerously-bypass-hook-trust --no-daemon");
        {
            let _hooks_disabled = Guard::set_value_after_shared_test_env_lock(
                "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
                std::ffi::OsStr::new("0"),
            );
            assert!(matches!(
                codex_hosted_launch_admissible(),
                Err(CodexHostedLaunchRefused::HooksUnavailable)
            ));
            assert!(!std::path::Path::new(&path).exists());
        }
        let launchable = codex_hosted_launch_admissible().unwrap();
        let options = CodexLaunchOptions {
            cwd: Some(dir.display().to_string()),
            ..CodexLaunchOptions::new("prompt must not enter launch argv")
        };
        for selected in [&server_home, &profile_home] {
            let mut overlay =
                crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
                    ProviderKind::Codex,
                );
            if selected == &profile_home {
                overlay
                    .env
                    .insert("CODEX_HOME".into(), profile_home.display().to_string());
            }
            let home = codex_hosted_home(&overlay).unwrap();
            assert_eq!(&home, selected);
            let prepared = PreparedIncarnation::prepare_at(
                "codex",
                logical,
                Some(1),
                None,
                false,
                Some(home.join("sessions")),
            )
            .unwrap();
            let context_before = std::fs::read(&prepared.path).unwrap();
            let command =
                prepare_codex_hosted_launch(&prepared, &launchable, &options, &overlay, &home)
                    .unwrap();
            assert_eq!(command.cwd, dir);
            let script = std::fs::read_to_string(&path).unwrap();
            let exec = script
                .lines()
                .find(|line| line.starts_with("exec "))
                .unwrap();
            assert!(exec.contains("--dangerously-bypass-hook-trust"));
            assert!(exec.contains("--no-daemon"));
            assert!(!exec.contains("tui.animations"));
            assert!(exec.contains("hooks"));
            assert!(!exec.contains("prompt must not enter launch argv"));
            assert!(
                script
                    .lines()
                    .filter(|line| line.starts_with("export CODEX_HOME="))
                    .next_back()
                    .unwrap()
                    .contains(home.to_str().unwrap())
            );
            assert_eq!(std::fs::read(&prepared.path).unwrap(), context_before);
        }
    }

    #[test]
    fn test_instance_codex_hosted_refuses_unpinned_and_foreign_home() {
        crate::services::provider_auth_profile::instance_env_tests::with_instance(
            concat!(
                module_path!(),
                "::test_instance_codex_hosted_refuses_unpinned_and_foreign_home"
            ),
            || {
                use crate::services::provider_auth_profile::{
                    self as profiles, ProviderAuthOverlay,
                };
                let catalog = profiles::queries::provider_auth_catalog();
                let named =
                    profiles::resolve(ProviderKind::Codex, Some("test-codex"), None, &catalog)
                        .unwrap();
                assert_eq!(codex_hosted_home(&named), named.home);
                let mut foreign = named;
                foreign
                    .env
                    .insert("CODEX_HOME".into(), "/synthetic/foreign/home".into());
                assert!(codex_hosted_home(&foreign).is_none());
                assert!(
                    codex_hosted_home(&ProviderAuthOverlay::default_for(ProviderKind::Codex))
                        .is_none()
                );
            },
        );
    }
}
