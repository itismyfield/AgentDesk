//! Tui session launch.

pub mod launch_policy;
mod project_trust;
#[cfg(unix)]
pub use launch_policy::{prepare_codex_herdr_launch, successor_hooks_ready, validate_herdr_fresh_argv};

use super::*;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

#[cfg(unix)]
fn verified_hook_eligibility(resume_root: Option<&std::path::Path>) -> Result<(), &'static str> {
    let hooks = codex_direct_tui_hook_overrides_enabled();
    if (!hooks && resume_root.is_none()) || (hooks && current_hook_endpoint().is_none()) {
        return Err("hooks_unavailable");
    }
    Ok(())
}

/// Why a Codex Herdr launch is refused, judged from reads before its Pending row.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodexHerdrLaunchRefused {
    CliMissing,
    SourceModeInvalid(&'static str),
    /// Without hooks no Source of the launch is ever recorded, so its first prompt has no commit.
    HooksUnavailable,
    /// Without `--no-daemon` a shared app-server keeps the first launch's binding context.
    DaemonIsolationUnavailable,
}

/// What an admitted Codex Herdr launch runs: the binary, its source mode and its hook endpoint.
#[cfg(unix)]
pub struct CodexHerdrLaunchable {
    codex_bin: String,
    resolution: crate::services::platform::BinaryResolution,
    policy: &'static str,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
impl CodexHerdrLaunchable {
    /// A launchable built field by field, for tests outside this module.
    pub fn from_parts_for_test(
        codex_bin: String,
        resolution: crate::services::platform::BinaryResolution,
        policy: &'static str,
    ) -> Self {
        Self {
            codex_bin,
            resolution,
            policy,
        }
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
impl CodexHerdrLaunchable {
    /// A verified launchable that runs `bin`, for tests that render a pane command.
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
            policy: "verified",
        }
    }
}

/// Both hooks and daemon isolation are required, read from the binary's `--version` and
/// `resume --help` before anything is written.
#[cfg(unix)]
pub(super) fn codex_herdr_launch_admissible()
-> Result<CodexHerdrLaunchable, CodexHerdrLaunchRefused> {
    use crate::services::claude_tui::hook_bundle::{
        codex_hook_capability, probe_codex_cli_version_with_path,
    };
    // Herdr launches are outside the tmux canary.
    let policy = crate::services::codex_tui::canary::launch_policy("", None)
        .map_err(CodexHerdrLaunchRefused::SourceModeInvalid)?;
    let resolution = resolve_codex_binary();
    let codex_bin = resolution.resolved_path.clone();
    let codex_bin = codex_bin.ok_or(CodexHerdrLaunchRefused::CliMissing)?;
    if !codex_direct_tui_hook_overrides_enabled() || current_hook_endpoint().is_none() {
        return Err(CodexHerdrLaunchRefused::HooksUnavailable);
    }
    let help = codex_resume_help(&codex_bin, &resolution).unwrap_or_default();
    let version = probe_codex_cli_version_with_path(&codex_bin, resolution.exec_path.as_deref());
    let bypass = codex_resume_help_mentions_hook_trust_bypass(&help);
    if !codex_hook_capability(version.as_deref(), bypass).hooks_available() {
        return Err(CodexHerdrLaunchRefused::HooksUnavailable);
    }
    if !help.contains("--no-daemon") {
        return Err(CodexHerdrLaunchRefused::DaemonIsolationUnavailable);
    }
    Ok(CodexHerdrLaunchable {
        codex_bin,
        resolution,
        policy,
    })
}

/// The Codex home a Herdr launch exports and its hooks verify sources under: the auth
/// profile's, else this host's.
#[cfg(unix)]
pub(super) fn codex_herdr_home(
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

fn codex_resume_supports_hook_trust_bypass(
    codex_bin: &str,
    resolution: &crate::services::platform::BinaryResolution,
) -> bool {
    codex_resume_help(codex_bin, resolution)
        .is_some_and(|help| codex_resume_help_mentions_hook_trust_bypass(&help))
}

/// `codex resume --help` within two seconds, when it exits successfully.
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

/// Hook overrides enter the argv only together with the trust bypass; trust hashes alone never do.
fn add_codex_tui_hooks(
    args: &mut Vec<String>,
    capability: crate::services::claude_tui::hook_bundle::CodexHookCapability,
    overrides: impl FnOnce() -> Vec<String>,
) -> bool {
    if !capability.hooks_available() {
        return false;
    }
    let overrides = overrides();
    if overrides.is_empty() {
        return false;
    }
    append_codex_config_overrides(args, overrides);
    insert_codex_resume_option_before_other_options(args, "--dangerously-bypass-hook-trust");
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;


    #[test]
    fn source_mode_snapshot_is_immutable_and_invalid_launches_write_nothing() {
        use crate::config::TestEnvVarGuard as Guard;
        use crate::services::codex_tui::session::source_observation::{
            CodexSourceMode, SOURCE_MODE_TEST, codex_source_mode_snapshot,
        };

        if std::env::var_os("ADK_SOURCE_SNAPSHOT_CHILD").is_some() {
            assert_eq!(codex_source_mode_snapshot(), CodexSourceMode::Shadow);
            let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
            let _mode = Guard::set_value_after_shared_test_env_lock(
                "AGENTDESK_CODEX_DIRECT_TUI_SOURCE_MODE", std::ffi::OsStr::new("legacy"),
            );
            assert_eq!(codex_source_mode_snapshot(), CodexSourceMode::Shadow);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "services::codex::tui_session_launch::tests::source_mode_snapshot_is_immutable_and_invalid_launches_write_nothing"])
            .env("ADK_SOURCE_SNAPSHOT_CHILD", "1")
            .env("AGENTDESK_CODEX_DIRECT_TUI_SOURCE_MODE", "shadow")
            .output().unwrap();
        assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stdout));
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));

        struct Restore(Option<CodexSourceMode>);
        impl Drop for Restore {
            fn drop(&mut self) { SOURCE_MODE_TEST.set(self.0); }
        }
        let _mode = Restore(SOURCE_MODE_TEST.get());
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let (root, _env) =
            crate::services::tui_prompt_dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        for text in ["typo", "", "SHADOW"] {
            SOURCE_MODE_TEST.set(Some(CodexSourceMode::parse(Some(text))));
            assert!(matches!(codex_herdr_launch_admissible(),
                Err(CodexHerdrLaunchRefused::SourceModeInvalid("SourceModeInvalid"))
            ));
            assert!(!root.path().join("runtime/binding_contexts").exists());
        }
    }


    #[test]
    fn test_instance_codex_herdr_refuses_unpinned_and_foreign_home() {
        crate::services::provider_auth_profile::instance_env_tests::with_instance(
            concat!(
                module_path!(),
                "::test_instance_codex_herdr_refuses_unpinned_and_foreign_home"
            ),
            || {
                use crate::services::provider_auth_profile::{
                    self as profiles, ProviderAuthOverlay,
                };
                let catalog = profiles::queries::provider_auth_catalog();
                let named =
                    profiles::resolve(ProviderKind::Codex, Some("test-codex"), None, &catalog)
                        .unwrap();
                assert_eq!(codex_herdr_home(&named), named.home);
                let mut foreign = named;
                foreign
                    .env
                    .insert("CODEX_HOME".into(), "/synthetic/foreign/home".into());
                assert!(codex_herdr_home(&foreign).is_none());
                assert!(
                    codex_herdr_home(&ProviderAuthOverlay::default_for(ProviderKind::Codex))
                        .is_none()
                );
            },
        );
    }
}
