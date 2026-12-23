mod command_streaming;
mod effort;
pub(crate) mod fresh_start;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "codex/actual_submit_tests/source_io_tests.rs"]
pub mod source_io;
use crate::services::process::reaping::CommandReapExt;
mod direct_reader;
#[cfg(any(test, feature = "test-support"))]
pub use command_streaming::execute_command_streaming_with_launch;
pub use command_streaming::{CommandStreamingRequest, execute_command_streaming_request};
#[cfg(unix)]
pub mod herdr_turn;
#[cfg(test)]
mod startup_update_tests;
pub mod tui_session_launch;
use tui_session_launch::launch_policy::codex_tui_option_args;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(crate) use tui_session_launch::launch_policy::isolated_herdr_path_for_test;
#[cfg(unix)]
pub use tui_session_launch::validate_herdr_fresh_argv;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use tui_session_launch::{
    CodexHerdrLaunchable,
    launch_policy::{
        codex_tui_option_args_for_test, prepare_codex_herdr_launch_for_test,
        resolve_codex_binary_for_test,
    },
};

use crate::services::provider::session_prompt;
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::services::agent_protocol::{StreamMessage, is_valid_session_id};
use crate::services::claude_tui::hook_bundle::{
    HookBundleConfig, codex_hook_config_overrides, run_codex_hook_launch_self_check_with_exec_path,
};
use crate::services::claude_tui::hook_server::current_hook_endpoint;
use crate::services::process::{kill_child_tree, shell_escape};
use crate::services::provider::restart_report_env::{
    RESTART_REPORT_CHANNEL_ENV, RESTART_REPORT_PROVIDER_ENV,
};
use crate::services::provider::{
    CancelToken, ProviderKind, cancel_requested, is_readonly_tool_policy, register_child_pid,
    spawn_cancel_watchdog,
};
pub const CODEX_BACKGROUND_TASK_NOTIFICATION_ID: &str = "codex-background-event";
pub const CODEX_BACKGROUND_TASK_NOTIFICATION_STATUS: &str = "completed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexRuntimeKind {
    DirectHeadless,
    SimpleHeadless,
}

impl CodexRuntimeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::DirectHeadless => "direct-headless",
            Self::SimpleHeadless => "simple-headless",
        }
    }

    fn uses_codex_exec_json(self) -> bool {
        match self {
            Self::DirectHeadless | Self::SimpleHeadless => true,
        }
    }
}

fn log_codex_runtime_kind(entrypoint: &'static str, runtime_kind: CodexRuntimeKind) {
    tracing::info!(
        provider = "codex",
        runtime_kind = runtime_kind.as_str(),
        uses_codex_exec_json = runtime_kind.uses_codex_exec_json(),
        entrypoint,
        "codex runtime kind selected"
    );
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexLaunchOptions {
    pub(crate) prompt: String,
    pub(crate) developer_instructions: Option<String>,
    pub(crate) resume_session_id: Option<String>,
    pub(crate) model: Option<String>,
    #[cfg(any(test, feature = "test-support"))]
    pub reasoning_effort: Option<String>,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) compact_token_limit: Option<u64>,
    pub(crate) readonly_mode: bool,
    pub(crate) fast_mode_enabled: Option<bool>,
    pub(crate) goals_enabled: Option<bool>,
    pub(crate) cwd: Option<String>,
    pub(crate) add_dirs: Vec<String>,
}

impl CodexLaunchOptions {
    fn with_tui_settings(
        self,
        model: Option<&str>,
        effort: Option<&str>,
        compact_token_limit: Option<u64>,
        fast_mode: Option<bool>,
        goals: Option<bool>,
        working_dir: &str,
    ) -> Self {
        self.with_model(model)
            .with_reasoning_effort(effort::resolve(effort, None).as_deref())
            .with_compact_token_limit(compact_token_limit)
            .with_fast_mode_enabled(fast_mode)
            .with_goals_enabled(goals)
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

    pub fn with_goals_enabled(mut self, value: Option<bool>) -> Self {
        self.goals_enabled = value;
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

/// Public so onboarding/health-check can use the exact same resolution contract.
pub fn resolve_codex_path() -> Option<String> {
    crate::services::platform::resolve_provider_binary("codex").resolved_path
}

#[cfg(any(test, feature = "test-support"))]
pub use crate::services::codex_tui::session::source_observation::SOURCE_MODE_TEST;
pub use crate::services::codex_tui::session::source_observation::{
    CodexSourceMode, codex_source_mode_snapshot,
};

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

fn build_tmux_launch_env_lines(
    exec_path: Option<&str>,
    report_channel_id: Option<u64>,
    report_provider: Option<ProviderKind>,
) -> String {
    let mut env_lines = String::from("unset CLAUDECODE\nunset AGENTDESK_BINDING_CONTEXT\n");
    if let Some(exec_path) = exec_path {
        env_lines.push_str(&format!(
            "export PATH='{}'\n",
            exec_path.replace('\'', "'\\''")
        ));
    }
    if let Ok(root_dir) = std::env::var("AGENTDESK_ROOT_DIR") {
        let trimmed = root_dir.trim();
        if !trimmed.is_empty() {
            env_lines.push_str(&format!(
                "export AGENTDESK_ROOT_DIR='{}'\n",
                trimmed.replace('\'', "'\\''")
            ));
        }
    }
    if let Some(channel_id) = report_channel_id {
        env_lines.push_str(&format!(
            "export {}={}\n",
            RESTART_REPORT_CHANNEL_ENV, channel_id
        ));
    }
    if let Some(provider) = report_provider {
        env_lines.push_str(&format!(
            "export {}={}\n",
            RESTART_REPORT_PROVIDER_ENV,
            provider.as_str()
        ));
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

/// Direct TUI hooks are on unless `AGENTDESK_CODEX_DIRECT_TUI_HOOKS` is "0", "false", "off" or "no".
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
    append_feature_override_args(args, "goals", options.goals_enabled);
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
    codex_bin: &str,
    exec_path: Option<&str>,
) -> Vec<String> {
    let Some(endpoint) = current_hook_endpoint() else {
        tracing::debug!(
            tmux_session_name,
            "Codex TUI hook receiver endpoint unavailable; launching without hook relays"
        );
        return Vec::new();
    };

    // Issue #2210: re-run the hook trust hash self-check against the binary
    // actually selected for this session. The startup-time check in
    // `server/mod.rs` only sees `resolve_codex_path()`; per-agent registry
    // channels / env overrides can resolve to a different binary here. The
    // launch-time check is deduped by (canonical_path, version-or-mtime) so
    // an in-place upgrade is still observed, and probes run with the same
    // PATH augmentation the launch will use so npm-shim installs probe ok.
    let _ = run_codex_hook_launch_self_check_with_exec_path(codex_bin, exec_path);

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
        F: FnOnce(std::sync::Arc<CancelToken>) -> Result<String, String> + Send + 'static,
    {
        let label_owned = label.to_string();
        let cancel_token = std::sync::Arc::new(CancelToken::new());
        let cancel_for_worker = std::sync::Arc::clone(&cancel_token);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = run_worker(std::sync::Arc::clone(&cancel_for_worker));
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
            |_cancel_token| {
                std::thread::sleep(Duration::from_millis(40));
                Ok("codex natural completion".to_string())
            },
        );

        assert_eq!(result.unwrap(), "codex natural completion");
    }
}

/// One headless `codex exec` call that returns the text answer. Blocking: call from spawn_blocking.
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
    log_codex_runtime_kind(
        "codex.execute_command_simple",
        CodexRuntimeKind::SimpleHeadless,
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
    // Own a process group so cancellation also terminates wrappers and grandchildren.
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

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub fn execute_command_streaming(
    prompt: &str,
    session_id: Option<&str>,
    working_dir: &str,
    sender: Sender<StreamMessage>,
    system_prompt: Option<&str>,
    allowed_tools: Option<&[String]>,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    tmux_session_name: Option<&str>,
    report_channel_id: Option<u64>,
    report_provider: Option<ProviderKind>,
    model: Option<&str>,
    fast_mode_enabled: Option<bool>,
    goals_enabled: Option<bool>,
    compact_token_limit: Option<u64>,
) -> Result<(), String> {
    execute_command_streaming_request(CommandStreamingRequest {
        prompt,
        session_id,
        working_dir,
        sender,
        system_prompt,
        allowed_tools,
        cancel_token,
        tmux_session_name,
        report_channel_id,
        report_provider,
        model,
        fast_mode_enabled,
        effort: None,
        goals_enabled,
        compact_token_limit,
    })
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

#[allow(clippy::too_many_arguments)]
fn execute_streaming_direct(
    prompt: &str,
    session_id: Option<&str>,
    model: Option<&str>,
    fast_mode_enabled: Option<bool>,
    effort: Option<&str>,
    goals_enabled: Option<bool>,
    working_dir: &str,
    sender: Sender<StreamMessage>,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    report_channel_id: Option<u64>,
    report_provider: Option<ProviderKind>,
    developer_instructions: Option<&str>,
    readonly_mode: bool,
    compact_token_limit: Option<u64>,
) -> Result<(), String> {
    let tap =
        crate::services::discord::replay_policy::live::RawTap::for_codex(cancel_token.as_deref());
    let resolution = resolve_codex_binary();
    let codex_bin = resolution
        .resolved_path
        .clone()
        .ok_or_else(|| "Codex CLI not found".to_string())?;
    let args = build_codex_exec_args(
        &CodexLaunchOptions::new(prompt)
            .with_resume_session_id(session_id)
            .with_developer_instructions(developer_instructions)
            .with_model(model)
            .with_reasoning_effort(effort::resolve(effort, Some("high")).as_deref())
            .with_compact_token_limit(compact_token_limit)
            .with_readonly_mode(readonly_mode)
            .with_fast_mode_enabled(fast_mode_enabled)
            .with_goals_enabled(goals_enabled)
            .with_cwd(Some(working_dir)),
    );

    let mut command = Command::new(&codex_bin);
    crate::services::platform::apply_binary_resolution(&mut command, &resolution);
    command
        .args(&args)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(channel_id) = report_channel_id {
        command.env(RESTART_REPORT_CHANNEL_ENV, channel_id.to_string());
    }
    if let Some(provider) = report_provider {
        command.env(RESTART_REPORT_PROVIDER_ENV, provider.as_str());
    }
    let overlay = crate::services::discord::org_schema::spawn_auth_overlay(
        ProviderKind::Codex,
        report_channel_id,
    )?;
    crate::services::provider_auth_profile::apply_overlay_to_command(&mut command, &overlay)?;
    crate::services::process::configure_child_process_group(&mut command);

    let mut child = command
        .spawn_reaping()
        .map_err(|e| format!("Failed to start Codex: {}", e))?;

    register_child_pid(cancel_token.as_deref(), child.id());
    child.track_cancel_token(cancel_token.as_ref());
    let _cancel_watchdog = spawn_cancel_watchdog(cancel_token.clone(), "codex-direct-stream");
    if cancel_requested(cancel_token.as_deref()) {
        kill_child_tree(&mut child);
        let _ = child.wait();
        return Ok(());
    }

    direct_reader::read(child, sender, session_id, tap, |child| {
        if cancel_requested(cancel_token.as_deref()) {
            kill_child_tree(child);
            true
        } else {
            false
        }
    })
}

fn normalize_codex_mcp_segment(value: &str) -> Option<String> {
    let normalized = value
        .trim()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn codex_mcp_invocation(json: &Value) -> Option<&Value> {
    json.get("invocation")
        .or_else(|| json.get("item").and_then(|item| item.get("invocation")))
}

fn codex_mcp_tool_name(invocation: &Value) -> Option<String> {
    let server = invocation.get("server").and_then(Value::as_str)?;
    let tool = invocation.get("tool").and_then(Value::as_str)?;
    Some(format!(
        "mcp__{}__{}",
        normalize_codex_mcp_segment(server)?,
        normalize_codex_mcp_segment(tool)?,
    ))
}

fn codex_mcp_arguments(invocation: &Value) -> String {
    match invocation.get("arguments") {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| serde_json::to_string(&value).ok())
            .unwrap_or_else(|| Value::String(text.clone()).to_string()),
        Some(value) => serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string()),
        None => "{}".to_string(),
    }
}

fn codex_mcp_error_text(value: &Value) -> String {
    value
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default())
}

fn codex_mcp_payload_content(payload: &Value) -> String {
    if let Some(structured) = payload
        .get("structuredContent")
        .or_else(|| payload.get("structured_content"))
        .filter(|value| !value.is_null())
    {
        return serde_json::to_string(structured).unwrap_or_default();
    }

    if let Some(content_items) = payload.get("content").and_then(Value::as_array) {
        let text_items = content_items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        if text_items.len() == 1 && serde_json::from_str::<Value>(&text_items[0]).is_ok() {
            return text_items[0].clone();
        }
        if !text_items.is_empty() {
            return text_items.join("\n\n");
        }
        if !content_items.is_empty() {
            return serde_json::to_string(content_items).unwrap_or_default();
        }
    }

    serde_json::to_string(payload).unwrap_or_default()
}

fn codex_mcp_result(result: &Value) -> (String, bool) {
    if let Some(error) = result.get("Err").or_else(|| result.get("err")) {
        return (codex_mcp_error_text(error), true);
    }

    let payload = result
        .get("Ok")
        .or_else(|| result.get("ok"))
        .unwrap_or(result);
    let is_error = payload
        .get("isError")
        .or_else(|| payload.get("is_error"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    (codex_mcp_payload_content(payload), is_error)
}

pub fn codex_background_event_summary(json: &Value) -> Option<&str> {
    if json.get("type").and_then(Value::as_str) != Some("background_event") {
        return None;
    }

    json.get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
}

fn handle_codex_json_line(
    line: &str,
    sender: &Sender<StreamMessage>,
    current_thread_id: &mut Option<String>,
    final_text: &mut String,
    started_at: std::time::Instant,
) -> Result<Option<bool>, String> {
    if line.trim().is_empty() {
        return Ok(None);
    }

    let json = serde_json::from_str::<Value>(line)
        .map_err(|e| format!("Failed to parse Codex JSON: {}", e))?;

    match json.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "thread.started" => {
            if let Some(thread_id) = json.get("thread_id").and_then(|v| v.as_str()) {
                *current_thread_id = Some(thread_id.to_string());
                let _ = sender.send(StreamMessage::Init {
                    session_id: thread_id.to_string(),
                    raw_session_id: None,
                });
            }
        }
        "item.started" => {
            if let Some(item) = json.get("item") {
                match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "command_execution" => {
                        let command = item.get("command").and_then(|v| v.as_str()).unwrap_or("");
                        let input = serde_json::json!({ "command": command }).to_string();
                        let tool_use_id =
                            item.get("id").and_then(|v| v.as_str()).map(str::to_string);
                        let _ = sender.send(StreamMessage::ToolUse {
                            name: "Bash".to_string(),
                            input,
                            tool_use_id,
                        });
                    }
                    "reasoning" => {
                        let _ = sender.send(StreamMessage::redacted_thinking());
                    }
                    _ => {}
                }
            }
        }
        "mcp_tool_call_begin" => {
            if let Some(invocation) = codex_mcp_invocation(&json)
                && let Some(name) = codex_mcp_tool_name(invocation)
            {
                let tool_use_id = json
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let _ = sender.send(StreamMessage::ToolUse {
                    name,
                    input: codex_mcp_arguments(invocation),
                    tool_use_id,
                });
            }
        }
        "mcp_tool_call_end" => {
            let (content, is_error) = codex_mcp_result(json.get("result").unwrap_or(&Value::Null));
            let tool_use_id = json
                .get("call_id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let _ = sender.send(StreamMessage::ToolResult {
                content,
                is_error,
                tool_use_id,
            });
        }
        "background_event" => {
            if let Some(summary) = codex_background_event_summary(&json) {
                let _ = sender.send(StreamMessage::TaskNotification {
                    task_id: CODEX_BACKGROUND_TASK_NOTIFICATION_ID.to_string(),
                    tool_use_id: None,
                    status: CODEX_BACKGROUND_TASK_NOTIFICATION_STATUS.to_string(),
                    summary: summary.to_string(),
                    kind: crate::services::agent_protocol::TaskNotificationKind::Background,
                });
            }
        }
        "item.completed" => {
            if let Some(item) = json.get("item") {
                match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "agent_message" => {
                        let text = item.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !text.is_empty() {
                            // #3431: each codex `agent_message` is a COMPLETE block
                            // (item.completed, never a mid-token delta), so a second+
                            // message must carry the SAME `\n\n` paragraph separator
                            // that `final_text` uses — otherwise the bridge consumer
                            // (`full_response.push_str`) butts two messages together
                            // (`완료했습니다.#3089`). Mirror the separator into the
                            // streamed `Text` so the relayed body matches `final_text`.
                            let separated = if final_text.is_empty() {
                                text.to_string()
                            } else {
                                final_text.push_str("\n\n");
                                format!("\n\n{text}")
                            };
                            final_text.push_str(text);
                            let _ = sender.send(StreamMessage::Text { content: separated });
                        }
                    }
                    "command_execution" => {
                        let content = item
                            .get("aggregated_output")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let is_error = item
                            .get("exit_code")
                            .and_then(|v| v.as_i64())
                            .map(|code| code != 0)
                            .unwrap_or(false);
                        let tool_use_id =
                            item.get("id").and_then(|v| v.as_str()).map(str::to_string);
                        let _ = sender.send(StreamMessage::ToolResult {
                            content,
                            is_error,
                            tool_use_id,
                        });
                    }
                    "reasoning" => {
                        let _ = sender.send(StreamMessage::redacted_thinking());
                    }
                    _ => {}
                }
            }
        }
        "turn.completed" => {
            let usage = json.get("usage").cloned().unwrap_or_default();
            let input_tokens = usage.get("input_tokens").and_then(|v| v.as_u64());
            let output_tokens = usage.get("output_tokens").and_then(|v| v.as_u64());
            let _ = sender.send(StreamMessage::StatusUpdate {
                model: Some("codex".to_string()),
                cost_usd: None,
                total_cost_usd: None,
                duration_ms: Some(started_at.elapsed().as_millis() as u64),
                num_turns: None,
                input_tokens,
                cache_create_tokens: None,
                cache_read_tokens: None,
                output_tokens,
            });
            let _ = sender.send(StreamMessage::Done {
                result: final_text.clone(),
                session_id: current_thread_id.clone(),
            });
            return Ok(Some(true));
        }
        "error" => {
            let message = json
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown Codex error");
            let _ = sender.send(StreamMessage::Error {
                message: message.to_string(),
                stdout: String::new(),
                stderr: String::new(),
                exit_code: None,
            });
            return Ok(Some(true));
        }
        _ => {}
    }

    Ok(Some(false))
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
        CodexLaunchOptions, CodexRuntimeKind, append_codex_config_overrides, build_codex_tui_args,
        codex_resume_help_mentions_hook_trust_bypass,
    };

    fn base_tui_args(
        resume_session_id: Option<&str>,
        prompt: &str,
        model: Option<&str>,
        model_reasoning_effort: Option<&str>,
        readonly_mode: bool,
        fast_mode_enabled: Option<bool>,
        goals_enabled: Option<bool>,
    ) -> Vec<String> {
        let options = CodexLaunchOptions::new(prompt)
            .with_resume_session_id(resume_session_id)
            .with_model(model)
            .with_reasoning_effort(model_reasoning_effort)
            .with_readonly_mode(readonly_mode)
            .with_fast_mode_enabled(fast_mode_enabled)
            .with_goals_enabled(goals_enabled);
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
            None,
        );

        assert_eq!(args.first().map(String::as_str), Some("resume"));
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
            None,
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

    #[test]
    fn codex_runtime_kind_records_exec_json_policy() {
        assert!(CodexRuntimeKind::DirectHeadless.uses_codex_exec_json());
        assert!(CodexRuntimeKind::SimpleHeadless.uses_codex_exec_json());
    }

    #[test]
    fn managed_non_tui_request_is_refused_before_any_launch() {
        let (tx, rx) = std::sync::mpsc::channel();
        let result = super::execute_command_streaming(
            "prompt",
            None,
            "/missing/codex-managed-refusal",
            tx,
            None,
            None,
            None,
            Some("adk-codex-managed-refusal"),
            Some(584_534),
            None,
            None,
            None,
            None,
            None,
        );
        let error = result.unwrap_err();
        assert!(error.contains("require a configured Herdr host"), "{error}");
        assert!(rx.try_iter().next().is_none());
    }
}

#[cfg(test)]
mod relay_separator_tests {
    use super::handle_codex_json_line;
    use crate::services::agent_protocol::StreamMessage;

    fn agent_message_line(text: &str) -> String {
        format!(r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{text}"}}}}"#)
    }

    #[test]
    fn codex_second_agent_message_carries_paragraph_separator_3431() {
        // #3431: the bridge accumulates streamed `Text` via `push_str` with NO
        // separator, so a 2nd+ codex agent_message must itself carry the `\n\n`
        // paragraph separator that `final_text` uses — otherwise two complete
        // messages butt together in the relayed body (`완료했습니다.#3089`). The
        // FIRST message emits raw text (no leading separator); the SECOND carries
        // a `\n\n` prefix. `final_text` keeps its own joined form unchanged.
        let (tx, rx) = std::sync::mpsc::channel();
        let mut thread_id = None;
        let mut final_text = String::new();
        let started = std::time::Instant::now();

        handle_codex_json_line(
            &agent_message_line("first"),
            &tx,
            &mut thread_id,
            &mut final_text,
            started,
        )
        .unwrap();
        handle_codex_json_line(
            &agent_message_line("second"),
            &tx,
            &mut thread_id,
            &mut final_text,
            started,
        )
        .unwrap();
        drop(tx);

        let texts: Vec<String> = rx
            .iter()
            .filter_map(|m| match m {
                StreamMessage::Text { content } => Some(content),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["first".to_string(), "\n\nsecond".to_string()]);
        assert_eq!(final_text, "first\n\nsecond");
    }
}

#[cfg(all(test, unix))]
mod verified_admission_tests {
    use super::herdr_turn::{
        CodexHerdrPorts, CodexHerdrTurn, execute,
        verified_support::{verified_composer_for_test, verified_read_for_test},
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedOwner, HostedRecord,
    };
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::claude::herdr_turn::gate;
    use crate::services::herdr_launch::{
        EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunch, HerdrLaunchEndpoint,
        HerdrLaunchHost, OwnerPort, launch_herdr_session,
    };
    use crate::services::provider::CancelToken;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, IdleCodex, KEY, NODE, PANE, SESSION,
    };
    use crate::services::session_host::{EvidenceGap, HerdrTarget, RestoreResume, ServerWitness};
    use crate::services::tui_prompt_dedupe::binding_context::{self, PreparedIncarnation};
    use std::{path::Path, sync::Arc, time::Duration};

    struct NoEffects;

    impl HerdrLaunchHost for NoEffects {
        fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
            crate::config::session_hosts::EndpointMode::LegacyDedicated
        }

        fn restore_resume(&self, _: &HerdrLaunchEndpoint) -> RestoreResume {
            RestoreResume::Off {
                witness: ServerWitness::for_test(1),
            }
        }

        fn create(&self, _: &HerdrCreateRequest) -> HerdrCreateOutcome {
            panic!("refusal must precede any create")
        }

        fn launch_evidence(&self, _: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
            panic!("refusal must precede any provider probe")
        }
    }

    impl CodexHerdrPorts for NoEffects {
        fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
            panic!("cancelled turn cannot request a launch host")
        }

        fn attach(
            &self,
            _: &HostedOwner,
            _: &HostedExecution,
            _: &crate::services::tui_prompt_dedupe::binding_events::SourceId,
            _: &HerdrTarget,
        ) -> Result<bool, String> {
            panic!("cancelled turn cannot attach a transcript")
        }

        fn confirm_bound(
            &self,
            _: &HostedOwner,
            _: &HostedExecution,
            _: &HerdrTarget,
        ) -> Result<(), String> {
            panic!("cancelled turn cannot inspect its pane")
        }

        fn owner_port(&self) -> OwnerPort {
            panic!("cancelled turn cannot retire a pane")
        }
    }

    fn endpoint(rig: &HerdrRig) -> HerdrLaunchEndpoint {
        HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        }
    }

    fn request<'a>(
        pool: &'a sqlx::PgPool,
        idle: &'a IdleCodex,
        rig: &HerdrRig,
        row: &'a HostedRecord,
        cancel: Arc<CancelToken>,
    ) -> CodexHerdrTurn<'a> {
        CodexHerdrTurn {
            pool,
            owner: idle.row.owner.clone(),
            channel_id: idle.row.owner.channel_id.parse().unwrap(),
            endpoint: endpoint(rig),
            row: Some(row),
            prompt: "must not reach the pane",
            working_dir: "/missing/verified-workspace",
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            goals: None,
            compact_token_limit: None,
            cancel: Some(cancel),
            bootstrap: false,
        }
    }

    fn no_pane_mutation(rig: &HerdrRig) {
        assert!(rig.sends().is_empty());
        assert!(!rig.requests().iter().any(|rpc| {
            rpc["method"]
                .as_str()
                .is_some_and(|method| method.ends_with(".close") || method.ends_with(".create"))
        }));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn verified_existing_ingress_holds_before_auth_lookup_cleanup_or_launch() {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let token = Arc::new(CancelToken::new());
        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE
                    .set(self.0);
            }
        }
        let _settle = Restore(
            crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE
                .replace(true),
        );
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://fixture:fixture@127.0.0.1:1/refused")
            .unwrap();
        let row = HostedRecord::Known(idle.row.clone());
        let before = std::fs::read(&idle.context).unwrap();
        let calls = rig.requests().len();
        let (sender, receiver) = std::sync::mpsc::channel();
        let result = execute(request(&pool, &idle, &rig, &row, token), &NoEffects, sender);
        assert_eq!(
            result.unwrap_err(),
            crate::services::codex_tui::input::PROMPT_READY_CANCELLED_ERROR
        );
        assert_eq!(rig.requests().len(), calls);
        assert_eq!(std::fs::read(&idle.context).unwrap(), before);
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn verified_preflight_and_archive_fail_before_any_pane_effect_pg() {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let owner = idle.row.owner.clone();
        let channel = owner.channel_id.parse().unwrap();
        let key = format!(
            "codex/{}/{}:{}",
            owner.discord_token_hash, owner.owner_node, owner.logical_key
        );
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1,'codex','idle','discord_channel',$2,$3)")
            .bind(&key).bind(&owner.discord_token_hash).bind(&owner.channel_id)
            .execute(&pool).await.unwrap();
        let before = std::fs::read(&idle.context).unwrap();
        let launch = || HerdrLaunch {
            child: None,
            endpoint: Some(endpoint(&rig)),
            owner: owner.clone(),
            channel_id: Some(channel),
            expected_native_session_id: None,
            resume: false,
            provider_root: idle.rollout.parent().map(Path::to_path_buf),
            resume_start: None,
        };
        for fault in ["file", "link", "parent"] {
            struct ClearFault;
            impl Drop for ClearFault {
                fn drop(&mut self) {
                    binding_context::CREATE_FAULT.set(None);
                }
            }
            let _fault = ClearFault;
            binding_context::CREATE_FAULT.set(Some(fault));
            let result = launch_herdr_session(
                &pool,
                launch(),
                |_| panic!("durable preflight failed before rendering"),
                Arc::new(NoEffects),
            )
            .await;
            assert!(
                matches!(result, Err(error) if format!("{error:?}").contains(&format!("injected {fault}")))
            );
            let row: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key = $1")
                    .bind(&key)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!(row.is_none());
        }
        for fault in ["archive_directory", "archive_link", "archive_parent"] {
            binding_context::CREATE_FAULT.set(Some(fault));
            let mut context: binding_context::BindingContext =
                serde_json::from_slice(&before).unwrap();
            context.source_policy = Some("verified".into());
            context.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
            let actual = PreparedIncarnation::create(context);
            binding_context::CREATE_FAULT.set(None);
            assert!(matches!(actual, Err(error) if error.to_string().contains(fault)));
        }
        assert_eq!(std::fs::read(&idle.context).unwrap(), before);
        no_pane_mutation(&rig);
        pool.close().await;
        db.drop().await;
    }

    #[test]
    fn verified_startup_dialog_error_returns_reason_without_teardown() {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let target = gate(&idle.row).unwrap();
        let before = std::fs::read(&idle.context).unwrap();
        rig.answer("pane.read", serde_json::json!({"type":"pane_read","read":{
            "pane_id":PANE, "source":"recent_unwrapped", "revision":1, "truncated":false,
            "text":"Do you trust the files in this folder?\n› 1. Yes, continue\n  2. No, quit\nEnter to confirm"
        }}));
        assert_eq!(
            verified_composer_for_test(&target, Duration::from_millis(250)).unwrap_err(),
            "herdr turn: a codex modal holds the composer"
        );
        assert_eq!(std::fs::read(&idle.context).unwrap(), before);
        no_pane_mutation(&rig);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn verified_tail_error_preserves_live_and_ended_herdr_panes() {
        for live in [true, false] {
            let rig = HerdrRig::start();
            let idle = rig.idle_codex();
            let _registry = rig.registry_on_this_thread();
            let target = gate(&idle.row).unwrap();
            if !live {
                rig.provider_seen(&idle.context, false);
            }
            let before = std::fs::read(&idle.context).unwrap();
            let rollout = std::fs::read(&idle.rollout).unwrap();
            let token = Arc::new(CancelToken::new());
            let row = HostedRecord::Known(idle.row.clone());
            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://fixture:fixture@127.0.0.1:1/refused")
                .unwrap();
            let turn = request(&pool, &idle, &rig, &row, token.clone());
            let (sender, receiver) = std::sync::mpsc::channel();
            let _fault = crate::services::provider::read_fault::after_offset(&idle.rollout, 0);
            let error = verified_read_for_test(&turn, &target, &idle.rollout, sender).unwrap_err();
            assert!(error.contains("scoped transcript read failure"), "{error}");
            assert!(
                !receiver
                    .try_iter()
                    .any(|event| matches!(event, StreamMessage::RuntimeReady { .. }))
            );
            assert!(!token.cancelled.load(std::sync::atomic::Ordering::Acquire));
            assert_eq!(std::fs::read(&idle.context).unwrap(), before);
            assert_eq!(std::fs::read(&idle.rollout).unwrap(), rollout);
            no_pane_mutation(&rig);
        }
    }
}
