mod effort;
pub(crate) mod fresh_start;
#[cfg(unix)]
pub mod hosted_turn;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "codex/actual_submit_tests/source_io_tests.rs"]
pub mod source_io;
#[cfg(test)]
mod startup_update_tests;
pub mod tui_session_launch;
use tui_session_launch::launch_policy::codex_tui_option_args;
#[cfg(unix)]
pub use tui_session_launch::validate_hosted_fresh_argv;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use tui_session_launch::{
    CodexHostedLaunchable,
    launch_policy::{
        codex_tui_option_args_for_test, prepare_codex_hosted_launch_for_test,
        resolve_codex_binary_for_test,
    },
};

use crate::services::provider::session_prompt;
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::services::agent_protocol::is_valid_session_id;
use crate::services::claude_tui::hook_bundle::{HookBundleConfig, codex_hook_config_overrides};
use crate::services::claude_tui::hook_server::current_hook_endpoint;
use crate::services::process::shell_escape;
use crate::services::provider::restart_report_env::{
    RESTART_REPORT_CHANNEL_ENV, RESTART_REPORT_PROVIDER_ENV,
};
use crate::services::provider::{CancelToken, ProviderKind};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexLaunchOptions {
    pub(crate) prompt: String,
    pub(crate) developer_instructions: Option<String>,
    pub(crate) resume_session_id: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) compact_token_limit: Option<u64>,
    pub(crate) readonly_mode: bool,
    pub(crate) fast_mode_enabled: Option<bool>,
    pub(crate) cwd: Option<String>,
    pub(crate) add_dirs: Vec<String>,
    pub(crate) host_args: &'static [&'static str],
}

impl CodexLaunchOptions {
    fn with_tui_settings(
        self,
        model: Option<&str>,
        effort: Option<&str>,
        compact_token_limit: Option<u64>,
        fast_mode: Option<bool>,
        working_dir: &str,
    ) -> Self {
        self.with_model(model)
            .with_reasoning_effort(effort::resolve(effort, None).as_deref())
            .with_compact_token_limit(compact_token_limit)
            .with_fast_mode_enabled(fast_mode)
            .with_cwd(Some(working_dir))
    }
}

impl CodexLaunchOptions {
    pub fn new(prompt: &str) -> Self {
        Self {
            prompt: prompt.to_string(),
            ..Self::default()
        }
    }

    pub fn with_resume_session_id(mut self, value: Option<&str>) -> Self {
        self.resume_session_id =
            clean_nonempty(value).filter(|session_id| is_valid_session_id(session_id));
        self
    }

    pub fn with_developer_instructions(mut self, value: Option<&str>) -> Self {
        self.developer_instructions = clean_nonempty(value);
        self
    }

    pub fn with_model(mut self, value: Option<&str>) -> Self {
        self.model = clean_nonempty(value);
        self
    }

    pub fn with_reasoning_effort(mut self, value: Option<&str>) -> Self {
        self.reasoning_effort = clean_nonempty(value);
        self
    }

    pub fn with_compact_token_limit(mut self, value: Option<u64>) -> Self {
        self.compact_token_limit = value.filter(|limit| *limit > 0);
        self
    }

    pub fn with_readonly_mode(mut self, value: bool) -> Self {
        self.readonly_mode = value;
        self
    }

    pub fn with_fast_mode_enabled(mut self, value: Option<bool>) -> Self {
        self.fast_mode_enabled = value;
        self
    }

    pub fn with_cwd(mut self, value: Option<&str>) -> Self {
        self.cwd = clean_nonempty(value);
        self
    }

    pub fn with_add_dirs(mut self, values: &[&str]) -> Self {
        self.add_dirs = values
            .iter()
            .filter_map(|value| clean_nonempty(Some(value)))
            .collect();
        self
    }
}

fn clean_nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub fn resolve_codex_path() -> Option<String> {
    crate::services::platform::resolve_provider_binary("codex").resolved_path
}

pub fn resolve_codex_binary() -> crate::services::platform::BinaryResolution {
    let probe = crate::services::platform::probe_provider_binary_version("codex");
    log_codex_binary_probe(&probe);
    probe.resolution
}

fn log_codex_binary_probe(probe: &crate::services::platform::binary_resolver::BinaryVersionProbe) {
    let resolution = &probe.resolution;
    let candidate_diagnostics = resolution
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.starts_with("selected_candidate_version:")
                || attempt.starts_with("skipped_candidate_success:")
                || attempt.starts_with("skipped_candidate_failure:")
        })
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    tracing::info!(
        provider = "codex",
        codex_bin = resolution.resolved_path.as_deref().unwrap_or("unknown"),
        codex_cli_version = probe.version_output.as_deref().unwrap_or("unknown"),
        source = resolution.source.as_deref().unwrap_or("unknown"),
        probe_failure_kind = probe.probe_failure_kind.as_deref().unwrap_or("none"),
        candidate_diagnostics = candidate_diagnostics.as_str(),
        "codex launch binary resolved"
    );
}

fn deploy_report_env(
    channel: Option<u64>,
    provider: Option<ProviderKind>,
) -> impl Iterator<Item = (String, String)> {
    let root = std::env::var("AGENTDESK_ROOT_DIR").ok();
    let root = root.map(|root| root.trim().to_owned());
    [
        ("AGENTDESK_ROOT_DIR", root.filter(|root| !root.is_empty())),
        (RESTART_REPORT_CHANNEL_ENV, channel.map(|id| id.to_string())),
        (
            RESTART_REPORT_PROVIDER_ENV,
            provider.map(|provider| provider.as_str().to_owned()),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key.to_owned(), value?)))
}

fn build_tmux_launch_env_lines(
    exec_path: Option<&str>,
    report_channel_id: Option<u64>,
    report_provider: Option<ProviderKind>,
) -> String {
    let mut env_lines = String::from("unset CLAUDECODE\nunset AGENTDESK_BINDING_CONTEXT\n");
    let path = exec_path.map(|path| ("PATH".to_owned(), path.to_owned()));
    for (key, value) in path
        .into_iter()
        .chain(deploy_report_env(report_channel_id, report_provider))
    {
        env_lines.push_str(&format!("export {key}={}\n", shell_escape(&value)));
    }
    env_lines
}

fn append_feature_override_args(args: &mut Vec<String>, feature: &str, enabled: Option<bool>) {
    let Some(enabled) = enabled else {
        return;
    };

    args.push(if enabled {
        "--enable".to_string()
    } else {
        "--disable".to_string()
    });
    args.push(feature.to_string());
}

fn append_codex_config_overrides(
    args: &mut Vec<String>,
    overrides: impl IntoIterator<Item = String>,
) {
    let insert_at = match args.iter().position(|arg| arg == "--") {
        Some(delimiter_index)
            if args.first().map(String::as_str) == Some("resume") && delimiter_index > 0 =>
        {
            delimiter_index - 1
        }
        Some(delimiter_index) => delimiter_index,
        None => args.len(),
    };
    let mut override_args = Vec::new();
    for override_value in overrides {
        override_args.push("-c".to_string());
        override_args.push(override_value);
    }
    args.splice(insert_at..insert_at, override_args);
}

fn insert_codex_resume_option_before_other_options(args: &mut Vec<String>, option: &str) {
    args.insert(0, option.to_string());
}

fn codex_resume_help_mentions_hook_trust_bypass(help_text: &str) -> bool {
    help_text.contains("--dangerously-bypass-hook-trust")
}

pub(crate) fn codex_direct_tui_hook_overrides_enabled() -> bool {
    crate::utils::env_flag("AGENTDESK_CODEX_DIRECT_TUI_HOOKS", true)
}

fn codex_config_overrides(options: &CodexLaunchOptions) -> Vec<String> {
    session_prompt::codex_options(options);
    let mut overrides = Vec::new();
    if let Some(effort) = options.reasoning_effort.as_deref() {
        overrides.push(format!("model_reasoning_effort={effort:?}"));
    }
    if let Some(limit) = options.compact_token_limit.filter(|limit| *limit > 0) {
        overrides.push(format!("model_auto_compact_token_limit={limit}"));
    }
    if let Some(instructions) = options.developer_instructions.as_deref() {
        overrides.push(format!("developer_instructions={instructions:?}"));
    }
    overrides
}

fn append_codex_common_launch_args(args: &mut Vec<String>, options: &CodexLaunchOptions) {
    append_codex_config_overrides(args, codex_config_overrides(options));
    if let Some(model) = options.model.as_deref() {
        args.push("-m".to_string());
        args.push(model.to_string());
    }
    append_feature_override_args(args, "fast_mode", options.fast_mode_enabled);
    if let Some(cwd) = options.cwd.as_deref() {
        args.push("-C".to_string());
        args.push(cwd.to_string());
    }
    for add_dir in &options.add_dirs {
        args.push("--add-dir".to_string());
        args.push(add_dir.to_string());
    }
}

fn append_codex_sandbox_args(args: &mut Vec<String>, readonly_mode: bool) {
    if readonly_mode {
        args.extend(["--sandbox".to_string(), "read-only".to_string()]);
    } else {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
}

pub fn build_codex_tui_args(options: &CodexLaunchOptions) -> Vec<String> {
    let mut args = codex_tui_option_args(options);
    args.extend(["--".to_string(), options.prompt.to_string()]);
    args
}

pub fn build_codex_exec_args(options: &CodexLaunchOptions) -> Vec<String> {
    let mut args = Vec::new();
    append_codex_common_launch_args(&mut args, options);
    args.push("exec".to_string());
    if let Some(existing_thread_id) = options.resume_session_id.as_deref() {
        args.push("resume".to_string());
        args.push(existing_thread_id.to_string());
    }
    args.extend(["--skip-git-repo-check".to_string(), "--json".to_string()]);
    append_codex_sandbox_args(&mut args, options.readonly_mode);
    args.extend(["--".to_string(), options.prompt.to_string()]);
    args
}

#[cfg(unix)]
fn current_agentdesk_exe_for_hook_bundle() -> String {
    std::env::current_exe()
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "agentdesk".to_string())
}

#[cfg(unix)]
fn prepare_codex_tui_hook_overrides(
    tmux_session_name: &str,
    session_id: Option<&str>,
) -> Vec<String> {
    let Some(endpoint) = current_hook_endpoint() else {
        tracing::debug!(
            tmux_session_name,
            "Codex TUI hook receiver endpoint unavailable; launching without hook relays"
        );
        return Vec::new();
    };

    let hook_session_id = session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(tmux_session_name);
    let config = HookBundleConfig {
        endpoint,
        provider: ProviderKind::Codex.as_str().to_string(),
        session_id: hook_session_id.to_string(),
        agentdesk_exe: current_agentdesk_exe_for_hook_bundle(),
    };
    crate::services::tui_prompt_dedupe::register_provider_session(
        ProviderKind::Codex.as_str(),
        hook_session_id,
        tmux_session_name,
    );
    codex_hook_config_overrides(&config)
}

#[cfg(test)]
mod simple_timeout_2387_tests {
    use super::CancelToken;
    use std::time::Duration;

    fn execute_command_simple_with_timeout_worker<F>(
        timeout: Duration,
        label: &str,
        provider_name: &'static str,
        run_worker: F,
    ) -> Result<String, String>
    where
        F: FnOnce(
                std::sync::Arc<CancelToken>,
                std::sync::mpsc::Receiver<()>,
            ) -> Result<String, String>
            + Send
            + 'static,
    {
        let label_owned = label.to_string();
        let cancel_token = std::sync::Arc::new(CancelToken::new());
        let cancel_for_worker = std::sync::Arc::clone(&cancel_token);
        let (tx, rx) = std::sync::mpsc::channel();
        let (snapshot, taken) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = run_worker(std::sync::Arc::clone(&cancel_for_worker), taken);
            cancel_for_worker.clear_child_pid();
            let _ = tx.send(result);
        });

        match rx.recv_timeout(timeout) {
            Ok(result) => {
                let _ = worker.join();
                result
            }
            Err(_) => {
                if let Ok(result) = rx.try_recv() {
                    tracing::debug!(
                        provider = provider_name,
                        stage = %label_owned,
                        "execute_command_simple_with_timeout completed in race with timeout; skipping kill"
                    );
                    let _ = worker.join();
                    return result;
                }

                tracing::warn!(
                    provider = provider_name,
                    stage = %label_owned,
                    timeout_secs = timeout.as_secs(),
                    "execute_command_simple_with_timeout timed out; cancelling and killing child"
                );
                cancel_token.cancel_with_tmux_cleanup();
                let child_pid = cancel_token.child_pid_value();
                let child_pid_was_none = child_pid.is_none();
                snapshot.send(()).unwrap();
                if let Some(pid) = child_pid {
                    tracing::warn!(
                        provider = provider_name,
                        stage = %label_owned,
                        child_pid = pid,
                        "execute_command_simple_with_timeout cleanup signal dispatched for child process group"
                    );
                } else {
                    tracing::warn!(
                        provider = provider_name,
                        stage = %label_owned,
                        "execute_command_simple_with_timeout had no registered child PID at cancel time"
                    );
                }
                if let Ok(result) = rx.recv_timeout(Duration::from_secs(3)) {
                    let _ = worker.join();
                    if child_pid_was_none {
                        tracing::debug!(
                            provider = provider_name,
                            stage = %label_owned,
                            "execute_command_simple_with_timeout drained natural result after no child PID snapshot"
                        );
                        return result;
                    }
                } else {
                    tracing::warn!(
                        provider = provider_name,
                        stage = %label_owned,
                        "execute_command_simple_with_timeout worker did not drain within 3s; abandoning join"
                    );
                }
                Err(format!(
                    "{label_owned} timeout after {}s",
                    timeout.as_secs()
                ))
            }
        }
    }

    #[test]
    fn timeout_drain_prefers_late_result_when_child_pid_snapshot_is_none() {
        let result = execute_command_simple_with_timeout_worker(
            Duration::from_millis(10),
            "codex 2387 regression",
            "codex",
            |cancel_token, taken| {
                taken.recv_timeout(Duration::from_millis(40)).unwrap();
                assert!(
                    cancel_token
                        .cancelled
                        .load(std::sync::atomic::Ordering::Acquire)
                );
                Ok("codex natural completion".to_string())
            },
        );

        assert_eq!(result.unwrap(), "codex natural completion");
    }
}

pub fn execute_command_simple_cancellable(
    prompt: &str,
    cancel_token_arc: Option<std::sync::Arc<CancelToken>>,
) -> Result<String, String> {
    let session_selection =
        crate::services::provider_hosting::resolve_provider_session_selection_with_capability(
            &ProviderKind::Codex,
            false,
        );
    session_selection.log_start("codex.execute_command_simple");
    tracing::info!(
        provider = "codex",
        runtime_kind = "simple-headless",
        uses_codex_exec_json = true,
        entrypoint = "codex.execute_command_simple",
        "codex runtime kind selected"
    );

    let resolution = resolve_codex_binary();
    let codex_bin = resolution
        .resolved_path
        .clone()
        .ok_or_else(|| "Codex CLI not found".to_string())?;
    let working_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let working_dir_arg = working_dir.to_string_lossy().to_string();
    let args = build_codex_exec_args(
        &CodexLaunchOptions::new(prompt)
            .with_reasoning_effort(Some("low"))
            .with_cwd(Some(&working_dir_arg)),
    );

    let mut command = Command::new(&codex_bin);
    crate::services::platform::apply_binary_resolution(&mut command, &resolution);
    crate::services::process::configure_child_process_group(&mut command);
    command
        .args(&args)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = crate::services::process::run_simple_cancellable_command(
        command,
        cancel_token_arc,
        None,
        "Codex",
        "Failed to read Codex output",
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("Codex exited with code {:?}", output.status.code())
        } else {
            stderr
        });
    }

    let mut final_text = String::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(json) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if json.get("type").and_then(|v| v.as_str()) != Some("item.completed") {
            continue;
        }
        let Some(item) = json.get("item") else {
            continue;
        };
        if item.get("type").and_then(|v| v.as_str()) != Some("agent_message") {
            continue;
        }
        let text = item
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            continue;
        }
        if !final_text.is_empty() {
            final_text.push_str("\n\n");
        }
        final_text.push_str(text);
    }

    let final_text = final_text.trim().to_string();
    if final_text.is_empty() {
        Err("Empty response from Codex".to_string())
    } else {
        Ok(final_text)
    }
}

pub fn compose_codex_developer_instructions(
    system_prompt: Option<&str>,
    _allowed_tools: Option<&[String]>,
) -> Option<String> {
    system_prompt
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|system_prompt| {
            format!(
                "{system_prompt}\n\nThese instructions are authoritative for this turn. Follow them over any generic assistant persona unless the user explicitly asks to inspect or compare them."
            )
        })
}

#[cfg(test)]
mod tui_hosting_tests {
    #[cfg(unix)]
    #[test]
    fn binding_context_t3b_wrapper_clears_inherited_context() {
        use crate::services::tui_prompt_dedupe::binding_context::tests::*;
        let (_root, _env) = fixture();
        child_context(&super::build_tmux_launch_env_lines(None, None, None), None);
    }

    use super::{
        CodexLaunchOptions, append_codex_config_overrides, build_codex_tui_args,
        codex_resume_help_mentions_hook_trust_bypass,
    };

    fn base_tui_args(
        resume_session_id: Option<&str>,
        prompt: &str,
        model: Option<&str>,
        model_reasoning_effort: Option<&str>,
        readonly_mode: bool,
        fast_mode_enabled: Option<bool>,
    ) -> Vec<String> {
        let options = CodexLaunchOptions::new(prompt)
            .with_resume_session_id(resume_session_id)
            .with_model(model)
            .with_reasoning_effort(model_reasoning_effort)
            .with_readonly_mode(readonly_mode)
            .with_fast_mode_enabled(fast_mode_enabled);
        build_codex_tui_args(&options)
    }

    #[test]
    fn codex_tui_resume_args_include_session_id_before_prompt() {
        let args = base_tui_args(
            Some("session-123"),
            "resume prompt",
            Some("gpt-5-codex"),
            Some("high"),
            false,
            Some(true),
        );

        assert_eq!(args.first().map(String::as_str), Some("resume"));
        assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-m" && pair[1] == "gpt-5-codex")
        );
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[separator - 1], "session-123");
        assert_eq!(args[separator + 1], "resume prompt");
    }

    #[test]
    fn codex_tui_resume_args_reject_flag_like_session_id() {
        let args = base_tui_args(
            Some("--config"),
            "fresh prompt",
            Some("gpt-5-codex"),
            Some("high"),
            false,
            Some(true),
        );

        assert!(!args.iter().any(|arg| arg == "resume"));
        assert!(!args.iter().any(|arg| arg == "--config"));
        assert_eq!(args.last().map(String::as_str), Some("fresh prompt"));
    }

    #[test]
    fn codex_tui_config_overrides_preserve_resume_session_position() {
        let mut args = base_tui_args(
            Some("session-123"),
            "resume prompt",
            Some("gpt-5-codex"),
            None,
            false,
            None,
        );

        append_codex_config_overrides(&mut args, vec!["features.hooks=true".to_string()]);

        let delimiter_index = args
            .iter()
            .position(|arg| arg == "--")
            .expect("expected prompt delimiter");
        assert_eq!(args[delimiter_index - 1], "session-123");
        assert!(
            args[..delimiter_index - 1]
                .windows(2)
                .any(|pair| pair[0] == "-c" && pair[1] == "features.hooks=true")
        );
    }

    #[test]
    fn codex_tui_hook_trust_bypass_support_is_detected_from_resume_help() {
        assert!(codex_resume_help_mentions_hook_trust_bypass(
            "Usage: codex resume [OPTIONS]\n      --dangerously-bypass-hook-trust\n"
        ));
        assert!(!codex_resume_help_mentions_hook_trust_bypass(
            "Usage: codex resume [OPTIONS]\n      --dangerously-bypass-approvals-and-sandbox\n"
        ));
    }

    #[test]
    fn codex_tui_config_overrides_are_inserted_before_prompt_delimiter() {
        let mut args = base_tui_args(
            None,
            "hello from tui",
            Some("gpt-5-codex"),
            None,
            false,
            None,
        );

        append_codex_config_overrides(&mut args, vec!["features.hooks=true".to_string()]);

        let override_index = args
            .windows(2)
            .position(|pair| pair[0] == "-c" && pair[1] == "features.hooks=true")
            .expect("expected hook feature override");
        let delimiter_index = args
            .iter()
            .position(|arg| arg == "--")
            .expect("expected prompt delimiter");
        assert!(override_index < delimiter_index);
    }
}
