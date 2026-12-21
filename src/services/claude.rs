use crate::services::process::reaping::CommandReapExt;
pub mod capability_probe;
mod headless_launch;

#[cfg(unix)]
pub mod tui_session_launch;

use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
#[cfg(unix)]
use std::time::Duration;

use crate::services::agent_protocol::{StreamMessage, is_valid_session_id};
use crate::services::claude_command::ClaudeCommandBuilder;
use crate::services::claude_compact_context::{
    apply_auto_compact_window_to_command, configured_launch_auto_compact_window,
};
use crate::services::claude_tui::session::LaunchEffort;
use crate::services::discord::replay_policy::live::{RawTap, Seen};
use crate::services::process::kill_child_tree;
use crate::services::provider::restart_report_env::{
    RESTART_REPORT_CHANNEL_ENV, RESTART_REPORT_PROVIDER_ENV,
};
use crate::services::provider::session_prompt;
use crate::services::provider::{
    CancelToken, ProviderKind, cancel_requested,
    register_child_pid, spawn_cancel_watchdog,
};
use crate::services::session_backend::{
    StreamLineState, emit_status_events_from_stream_json, observe_stream_context,
    parse_assistant_extra_tool_uses, parse_stream_message_with_state,
};
mod active_usage;
#[cfg(unix)]
pub mod fresh_notice;
#[cfg(unix)]
pub mod herdr_stop_restored;
#[cfg(unix)]
pub mod herdr_turn;
pub mod herdr_unanswered_stop;
#[cfg(unix)]
pub mod session_handoff;
mod stream_result;
use self::active_usage::{AssistantUsageState, observe_assistant_usage};
const CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV: &str = "AGENTDESK_CLAUDE_TUI_FOLLOWUP_REQUEUE";

/// Default ON; `0`, `false`, `off` or `no` disables follow-up requeue.
pub fn claude_tui_followup_requeue_enabled() -> bool {
    crate::utils::env_flag(CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV, true)
}

#[cfg(test)]
mod claude_tui_followup_requeue_flag_tests {
    use super::*;

    struct EnvRestore {
        previous: Option<String>,
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.previous.as_deref() {
                Some(value) => unsafe {
                    std::env::set_var(CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV, value);
                },
                None => unsafe {
                    std::env::remove_var(CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV);
                },
            }
        }
    }

    fn with_requeue_env<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _restore = EnvRestore {
            previous: std::env::var(CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV).ok(),
        };
        match value {
            Some(value) => unsafe {
                std::env::set_var(CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV, value);
            },
            None => unsafe {
                std::env::remove_var(CLAUDE_TUI_FOLLOWUP_REQUEUE_ENV);
            },
        }
        f()
    }

    #[test]
    fn followup_requeue_defaults_on_when_env_is_unset() {
        with_requeue_env(None, || assert!(claude_tui_followup_requeue_enabled()));
    }

    #[test]
    fn followup_requeue_respects_emergency_opt_out_values() {
        for value in ["0", "false", "FALSE", "off", "no"] {
            with_requeue_env(Some(value), || {
                assert!(
                    !claude_tui_followup_requeue_enabled(),
                    "{value} should disable follow-up requeue"
                );
            });
        }
    }
}

type ClaudeResolution = (
    crate::services::claude_command::ClaudeBinary,
    crate::services::platform::BinaryResolution,
);

fn resolve_claude_binary() -> Result<ClaudeResolution, String> {
    crate::services::claude_command::ClaudeBinary::resolve()
}

pub(crate) fn append_claude_mcp_config_arg(args: &mut Vec<String>, dispatch_type: Option<&str>) {
    if let Some(config_json) = crate::services::mcp_config::claude_mcp_config_arg(dispatch_type) {
        args.push("--mcp-config".to_string());
        args.push(config_json);
    }
}

fn apply_headless_launch_env(command: &mut Command, effort: LaunchEffort<'_>) {
    effort.apply_command_env(command);
    apply_auto_compact_window_to_command(command, configured_launch_auto_compact_window());
}

#[cfg(unix)]
const CLAUDE_TUI_TRANSCRIPT_INITIAL_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
#[cfg(unix)]
const CLAUDE_TUI_TRANSCRIPT_INITIAL_WAIT_MAX_INTERVAL: Duration = Duration::from_millis(500);

#[cfg(unix)]
fn wait_for_claude_tui_transcript_file_inner<Exists, Alive, Snapshot>(
    transcript_path: &str,
    start_offset: u64,
    cancel_token: Option<&CancelToken>,
    tmux_session_name: &str,
    timeout: Duration,
    mut exists: Exists,
    mut alive: Alive,
    mut snapshot: Snapshot,
) -> Result<Option<ReadOutputResult>, String>
where
    Exists: FnMut() -> bool,
    Alive: FnMut() -> bool,
    Snapshot: FnMut() -> crate::services::claude_tui::input::PromptReadinessSnapshot,
{
    if exists() {
        return Ok(None);
    }

    let started_at = std::time::Instant::now();
    let mut wait_interval = Duration::from_millis(10);
    loop {
        if cancel_requested(cancel_token) {
            return Ok(Some(ReadOutputResult::Cancelled {
                offset: start_offset,
            }));
        }
        if exists() {
            return Ok(None);
        }
        if !alive() {
            return Ok(Some(ReadOutputResult::SessionDied {
                offset: start_offset,
            }));
        }
        if started_at.elapsed() >= timeout {
            let snapshot = snapshot();
            tracing::warn!(
                tmux_session_name = %tmux_session_name,
                transcript_path = %transcript_path,
                timeout_secs = timeout.as_secs(),
                prompt_marker_detected = snapshot.prompt_marker_detected,
                tmux_pane_alive = snapshot.tmux_pane_alive,
                capture_available = snapshot.capture_available,
                pane_tail = %snapshot.pane_tail,
                "claude_tui transcript file did not appear after prompt submission"
            );
            return Err(format!(
                "timeout waiting for claude tui transcript file after {}s; capture_available={}; prompt_marker_detected={}",
                timeout.as_secs(),
                snapshot.capture_available,
                snapshot.prompt_marker_detected,
            ));
        }
        std::thread::sleep(wait_interval);
        wait_interval = std::cmp::min(
            Duration::from_millis((wait_interval.as_millis() as f64 * 1.5) as u64),
            CLAUDE_TUI_TRANSCRIPT_INITIAL_WAIT_MAX_INTERVAL,
        );
    }
}

/// Global runtime debug flag — set by COKACDIR_DEBUG=1 at startup.
static DEBUG_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Initialize debug flag from environment variable (call once at startup).
pub fn init_debug_from_env() {
    let enabled = crate::utils::env_flag("COKACDIR_DEBUG", false);
    if enabled {
        DEBUG_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Debug logging helper — active when DEBUG_ENABLED is true.
pub(crate) fn debug_log(msg: &str) {
    if !DEBUG_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    debug_log_to("claude.log", msg);
}

/// Write a debug message to a specific log file under $AGENTDESK_ROOT_DIR/debug/.
pub fn debug_log_to(filename: &str, msg: &str) {
    let debug_dir = crate::config::runtime_root().map(|r| r.join("debug"));
    if let Some(debug_dir) = debug_dir {
        let _ = std::fs::create_dir_all(&debug_dir);
        let log_path = debug_dir.join(filename);
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
            let timestamp = chrono::Local::now().format("%H:%M:%S%.3f");
            let _ = writeln!(file, "[{}] {}", timestamp, msg);
        }
    }
}

/// SDK→bridge mpsc disconnect diagnostics (#1589 follow-up). Emits a single
/// structured WARN line at every `execute_command_streaming` exit path so the
/// operator can see *why* the producer task ended whenever the bridge
/// subsequently observes `TryRecvError::Disconnected`. Pair-tracking against
/// the bridge-side handoff log line lets us classify each disconnect as
/// cancel / IO error / CLI crash / synthetic-done / normal-done without
/// guessing.
pub(crate) fn log_producer_exit(
    kind: &'static str,
    session_id: Option<&str>,
    channel_id: Option<u64>,
    line_count: usize,
    extra: serde_json::Value,
) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] 🔚 claude producer exit kind={} channel={:?} session={:?} lines={} extra={}",
        kind,
        channel_id,
        session_id,
        line_count,
        extra
    );
}

/// Execute a simple Claude CLI call with `--print` flag (no tools, text-only response).
/// This is a blocking function — call from tokio::task::spawn_blocking.
pub fn execute_command_simple_cancellable(
    prompt: &str,
    cancel_token_arc: Option<std::sync::Arc<CancelToken>>,
) -> Result<String, String> {
    let cancel_token = cancel_token_arc.as_deref();
    let session_selection =
        crate::services::provider_hosting::resolve_provider_session_selection_with_capability(
            &ProviderKind::Claude,
            false,
        );
    session_selection.log_start("claude.execute_command_simple");

    let (claude_bin, resolution) = resolve_claude_binary()?;

    let args = [
        "-p".to_string(),
        "--tools".to_string(),
        "".to_string(),
        "--output-format".to_string(),
        "text".to_string(),
    ];

    let mut builder = ClaudeCommandBuilder::for_simple(&claude_bin, &resolution);
    configure_execute_command_simple(builder.command_mut(), &args);
    let mut command = builder.into_command()?;
    let mut child = command
        .spawn()
        .map_err(|e| format!("Failed to start Claude: {}", e))?;

    let child_pid = child.id();
    register_child_pid(cancel_token, child_pid);
    if cancel_requested(cancel_token) {
        kill_child_tree(&mut child);
        return Err("Claude request cancelled".to_string());
    }

    // Issue #2335 (d): arm the mid-flight cancel watcher BEFORE writing to
    // stdin. Previously the watcher was spawned after the (potentially
    // blocking) `stdin.write_all`, leaving a short window where an
    // immediate cancel arriving between `spawn` and stdin completion would
    // not be honoured. The Codex counterpart has no stdin so it is not
    // affected. ADR #2175.
    let cancel_watcher =
        crate::services::process::spawn_simple_cancel_watcher(cancel_token_arc.clone(), child_pid);

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
    }

    let output_result = child.wait_with_output();
    cancel_watcher.disarm();
    let was_cancelled = cancel_requested(cancel_token);
    let output = output_result.map_err(|e| format!("Failed to read output: {}", e))?;

    if was_cancelled {
        return Err("Claude request cancelled".to_string());
    }

    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.is_empty() {
            Err("Empty response from Claude".to_string())
        } else {
            Ok(text)
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        Err(if stderr.is_empty() {
            format!("Process exited with code {:?}", output.status.code())
        } else {
            stderr
        })
    }
}

fn configure_execute_command_simple(command: &mut Command, args: &[String]) {
    // Binary resolution (PATH) and the gateway launch env are applied
    // by-construction by `ClaudeCommandBuilder::for_simple`; this helper only
    // adds the non-gateway launch config.
    // #2250: put Claude in its own process group so the simple-cancel
    // watcher can terminate any wrapper / grandchild via
    // `kill_pid_tree(child_pid)`. Without this, descendants survive cancel.
    crate::services::process::configure_child_process_group(command);
    command
        .args(args)
        .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "4096")
        .env_remove("CLAUDECODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Compact-window overlay (#4591): this legacy/simple entrypoint does not
    // receive the authoritative compact policy inputs, so it must never inherit
    // an absolute window from dcserver or a parent Claude process. (The gateway
    // env is applied by-construction at the `ClaudeCommandBuilder::for_simple`
    // call site, so it is not re-applied here.)
    apply_auto_compact_window_to_command(command, None);
}

#[cfg(test)]
mod simple_launch_env_tests {
    use super::configure_execute_command_simple;
    use crate::services::claude_command::ClaudeCommandBuilder;

    fn claude_resolution() -> crate::services::platform::BinaryResolution {
        crate::services::platform::BinaryResolution {
            requested_binary: "claude".to_string(),
            resolved_path: Some("claude".to_string()),
            canonical_path: None,
            source: Some("test".to_string()),
            attempts: Vec::new(),
            failure_kind: None,
            exec_path: None,
        }
    }

    fn simple_command_env() -> std::collections::HashMap<String, Option<String>> {
        let resolution = claude_resolution();
        let binary = crate::services::claude_command::ClaudeBinary::from_fixture_path("claude");
        // Route through the chokepoint exactly as the production simple `-p`
        // spawn site does, then let `configure_execute_command_simple` add the
        // site-specific config.
        let mut builder = ClaudeCommandBuilder::for_simple(&binary, &resolution);
        configure_execute_command_simple(builder.command_mut(), &[]);
        builder
            .into_command()
            .unwrap()
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    /// The legacy/simple `-p` spawn site receives no compact policy inputs, so
    /// it must clear any absolute window inherited from dcserver or a parent
    /// Claude process rather than silently reusing it.
    #[test]
    fn simple_command_clears_an_inherited_absolute_compact_window() {
        let envs = simple_command_env();
        assert_eq!(envs.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), Some(&None));
    }
}

/// Execute a command using Claude CLI with streaming output
/// A nonempty system prompt is appended to Claude's own system prompt.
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
    model_override: Option<&str>,
    fast_mode_enabled: Option<bool>,
    effort: Option<&str>,
    _compact_percent: Option<u64>,
    _compact_lower_bound_tokens: u64,
    dispatch_type: Option<&str>,
) -> Result<(), String> {
    debug_log("========================================");
    debug_log("=== execute_command_streaming START ===");
    debug_log("========================================");
    debug_log(&format!("prompt_len: {} chars", prompt.len()));
    let prompt_preview: String = prompt.chars().take(200).collect();
    debug_log(&format!("prompt_preview: {:?}", prompt_preview));
    debug_log(&format!("session_id: {:?}", session_id));
    debug_log(&format!("working_dir: {}", working_dir));
    debug_log(&format!("timestamp: {:?}", std::time::SystemTime::now()));
    if tmux_session_name.is_some() {
        return Err("Claude interactive turns require a configured Herdr host".into());
    }
    crate::services::provider_hosting::resolve_provider_session_selection_with_channel(
        &ProviderKind::Claude,
        false,
        report_channel_id,
    )
    .log_start("claude.execute_command_streaming");

    // Tool whitelist policy deprecated (#794): Claude CLI is invoked without
    // `--allowed-tools` so all currently-available tools (e.g. `Monitor`) are exposed.
    // The `allowed_tools` parameter still flows through for logging/context only.
    let _ = allowed_tools;
    let effective_prompt = system_prompt.filter(|prompt| !prompt.is_empty());
    let launch_effort = LaunchEffort::parse(effort)?;
    let mut args = headless_launch::args(
        dispatch_type,
        fast_mode_enabled,
        model_override,
        effective_prompt,
        launch_effort,
    );

    // Resume session if available
    if let Some(sid) = session_id {
        if !is_valid_session_id(sid) {
            debug_log("ERROR: Invalid session ID format");
            return Err("Invalid session ID format".to_string());
        }
        args.push("--resume".to_string());
        args.push(sid.to_string());
    }

    let (claude_bin, resolution) = resolve_claude_binary().map_err(|error| {
        debug_log("ERROR: Claude CLI not found");
        error
    })?;

    debug_log("--- Spawning claude process ---");
    debug_log("Command: resolved Claude binary");
    debug_log(&format!("Args count: {}", args.len()));
    for (i, arg) in args.iter().enumerate() {
        if arg.len() > 100 {
            debug_log(&format!(
                "  arg[{}]: {}... (truncated, {} chars total)",
                i,
                &arg[..100],
                arg.len()
            ));
        } else {
            debug_log(&format!("  arg[{}]: {}", i, arg));
        }
    }

    let spawn_start = std::time::Instant::now();
    let mut builder = ClaudeCommandBuilder::for_legacy(&claude_bin, &resolution);
    {
        let command = builder.command_mut();
        command
            .args(&args)
            .current_dir(working_dir)
            .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "64000")
            .env("BASH_DEFAULT_TIMEOUT_MS", "86400000") // 24 hours (no practical timeout)
            .env("BASH_MAX_TIMEOUT_MS", "86400000") // 24 hours (no practical timeout)
            .env_remove("CLAUDECODE") // Allow running from within Claude Code sessions
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(channel_id) = report_channel_id {
            command.env(RESTART_REPORT_CHANNEL_ENV, channel_id.to_string());
        }
        if let Some(provider) = report_provider {
            command.env(RESTART_REPORT_PROVIDER_ENV, provider.as_str());
        }
        crate::services::process::configure_child_process_group(command);
    }
    let mut command = builder.into_command()?;
    let overlay = crate::services::discord::org_schema::spawn_auth_overlay(
        ProviderKind::Claude,
        report_channel_id,
    )?;
    crate::services::provider_auth_profile::apply_overlay_to_command(&mut command, &overlay)?;
    apply_headless_launch_env(&mut command, launch_effort);

    let mut child = command.spawn_reaping().map_err(|e| {
        debug_log(&format!(
            "ERROR: Failed to spawn after {:?}: {}",
            spawn_start.elapsed(),
            e
        ));
        format!("Failed to start Claude: {}. Is Claude CLI installed?", e)
    })?;
    debug_log(&format!(
        "Claude process spawned successfully in {:?}, pid={:?}",
        spawn_start.elapsed(),
        child.id()
    ));

    session_prompt::claude_args(&args);
    register_child_pid(cancel_token.as_deref(), child.id());
    child.track_cancel_token(cancel_token.as_ref());
    let _cancel_watchdog = spawn_cancel_watchdog(cancel_token.clone(), "claude-direct-stream");

    if let Some(mut stdin) = child.stdin.take() {
        debug_log(&format!(
            "Writing prompt to stdin ({} bytes)...",
            prompt.len()
        ));
        let write_start = std::time::Instant::now();
        let write_result = stdin.write_all(prompt.as_bytes());
        debug_log(&format!(
            "stdin.write_all completed in {:?}, result={:?}",
            write_start.elapsed(),
            write_result.is_ok()
        ));
        debug_log("stdin handle dropped (closed)");
    } else {
        debug_log("WARNING: Could not get stdin handle!");
    }

    // Read stdout line by line for streaming
    debug_log("Taking stdout handle...");
    let stdout = child.stdout.take().ok_or_else(|| {
        debug_log("ERROR: Failed to capture stdout");
        "Failed to capture stdout".to_string()
    })?;
    let reader = BufReader::new(stdout);
    debug_log("BufReader created, ready to read lines...");

    let mut last_session_id: Option<String> = None;
    let mut last_model: Option<String> = None;
    // #1918: context-window usage uses the LAST API call's input/cache totals,
    // not the sum across a multi-call (tool-use loop) turn (which inflates
    // past the window size). output_tokens stays cumulative because turn
    // analytics expect the cumulative output. Cost accounting flows through
    // the CLI's own `cost_usd` field, untouched here.
    let mut last_call_input_tokens: u64 = 0;
    let mut last_call_cache_create_tokens: u64 = 0;
    let mut last_call_cache_read_tokens: u64 = 0;
    let mut cumulative_output_tokens: u64 = 0;
    let mut saw_per_message_usage = false;
    let mut final_result: Option<String> = None;
    let mut stdout_error: Option<(String, String)> = None; // (message, raw_line)
    let mut line_count = 0;
    let mut stream_state = StreamLineState::new();
    // Raw facts of a protected attempt, recorded before any parsing decision.
    let tap = RawTap::for_token(cancel_token.as_deref());

    debug_log("Entering lines loop - will block until first line arrives...");
    for line in reader.lines() {
        // Check cancel token before processing each line
        if cancel_requested(cancel_token.as_deref()) {
            debug_log("Cancel detected — killing child process tree");
            kill_child_tree(&mut child);
            tap.see(Seen::Broken);
            log_producer_exit(
                "cancel_during_read",
                last_session_id.as_deref(),
                report_channel_id,
                line_count,
                serde_json::json!({}),
            );
            return Ok(());
        }

        debug_log(&format!("Line {} - read started", line_count + 1));
        let line = match line {
            Ok(l) => {
                debug_log(&format!(
                    "Line {} - read completed: {} chars",
                    line_count + 1,
                    l.len()
                ));
                l
            }
            Err(e) => {
                debug_log(&format!("ERROR: Failed to read line: {}", e));
                tap.see(Seen::Broken);
                let send_ok = sender
                    .send(StreamMessage::Error {
                        message: format!("Failed to read output: {}", e),
                        stdout: String::new(),
                        stderr: String::new(),
                        exit_code: None,
                    })
                    .is_ok();
                log_producer_exit(
                    "io_error_read",
                    last_session_id.as_deref(),
                    report_channel_id,
                    line_count,
                    serde_json::json!({
                        "error": e.to_string(),
                        "error_message_send_ok": send_ok,
                    }),
                );
                break;
            }
        };

        line_count += 1;
        debug_log(&format!("Line {}: {} chars", line_count, line.len()));

        if line.trim().is_empty() {
            debug_log("  (empty line, skipping)");
            continue;
        }

        let line_preview: String = line.chars().take(200).collect();
        debug_log(&format!("  Raw line preview: {}", line_preview));

        if let Ok(json) = serde_json::from_str::<Value>(&line) {
            let msg_type = json
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let msg_subtype = json.get("subtype").and_then(|v| v.as_str()).unwrap_or("-");
            debug_log(&format!(
                "  JSON parsed: type={}, subtype={}",
                msg_type, msg_subtype
            ));

            // Log more details for specific message types
            if msg_type == "assistant" {
                if let Some(content) = json.get("message").and_then(|m| m.get("content")) {
                    debug_log(&format!("  Assistant content array: {}", content));
                }
                if let Some(msg_obj) = json.get("message")
                    && !observe_assistant_usage(
                        msg_obj,
                        &sender,
                        AssistantUsageState {
                            last_model: &mut last_model,
                            last_call_input_tokens: &mut last_call_input_tokens,
                            last_call_cache_create_tokens: &mut last_call_cache_create_tokens,
                            last_call_cache_read_tokens: &mut last_call_cache_read_tokens,
                            cumulative_output_tokens: &mut cumulative_output_tokens,
                            saw_per_message_usage: &mut saw_per_message_usage,
                        },
                    )
                {
                    tap.see(Seen::Broken);
                    break;
                }
            }

            // Extract statusline info from result events
            if msg_type == "result" {
                let cost_usd = json.get("cost_usd").and_then(|v| v.as_f64());
                let total_cost_usd = json.get("total_cost_usd").and_then(|v| v.as_f64());
                let duration_ms = json.get("duration_ms").and_then(|v| v.as_u64());
                let num_turns = json
                    .get("num_turns")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);

                // #1918: for Claude CLI the assistant-message branch already
                // captured the LAST API call's prompt and the cumulative
                // output_tokens. result.usage in multi-call turns is itself
                // turn-cumulative, so overwriting input/cache here would re-
                // introduce the context-window inflation. Only fall back to
                // result.usage when no per-message usage was observed (defensive
                // — Claude CLI always emits per-message usage today, but the
                // fallback keeps token analytics intact if a future variant
                // skips it).
                if !saw_per_message_usage && let Some(usage) = json.get("usage") {
                    last_call_input_tokens = usage
                        .get("input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    last_call_cache_read_tokens = usage
                        .get("cache_read_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    last_call_cache_create_tokens = usage
                        .get("cache_creation_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    cumulative_output_tokens = usage
                        .get("output_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                }

                if cost_usd.is_some() || total_cost_usd.is_some() || last_model.is_some() {
                    let _ = sender.send(StreamMessage::StatusUpdate {
                        model: last_model.clone(),
                        cost_usd,
                        total_cost_usd,
                        duration_ms,
                        num_turns,
                        input_tokens: if last_call_input_tokens > 0 {
                            Some(last_call_input_tokens)
                        } else {
                            None
                        },
                        cache_create_tokens: if last_call_cache_create_tokens > 0 {
                            Some(last_call_cache_create_tokens)
                        } else {
                            None
                        },
                        cache_read_tokens: if last_call_cache_read_tokens > 0 {
                            Some(last_call_cache_read_tokens)
                        } else {
                            None
                        },
                        output_tokens: if cumulative_output_tokens > 0 {
                            Some(cumulative_output_tokens)
                        } else {
                            None
                        },
                    });
                }
            }

            observe_stream_context(&json, &mut stream_state);
            if !emit_status_events_from_stream_json(&json, &sender) {
                tap.see(Seen::Broken);
                break;
            }

            debug_log("  Calling parse_stream_message...");
            let parsed = parse_stream_message_with_state(&json, &stream_state);
            tap.record_line(msg_type, parsed.as_ref());
            if let Some(msg) = parsed {
                debug_log(&format!(
                    "  Parsed message variant: {:?}",
                    std::mem::discriminant(&msg)
                ));

                // Track session_id and final result for Done message
                match &msg {
                    StreamMessage::Init { session_id, .. } => {
                        debug_log(&format!("  >>> Init: session_id={}", session_id));
                        last_session_id = Some(session_id.clone());
                    }
                    StreamMessage::Text { content } => {
                        let preview: String = content.chars().take(100).collect();
                        debug_log(&format!(
                            "  >>> Text: {} chars, preview: {:?}",
                            content.len(),
                            preview
                        ));
                    }
                    StreamMessage::ToolUse { name, input, .. } => {
                        let input_preview: String = input.chars().take(200).collect();
                        debug_log(&format!(
                            "  >>> ToolUse: name={}, input_preview={:?}",
                            name, input_preview
                        ));
                    }
                    StreamMessage::ToolResult {
                        content, is_error, ..
                    } => {
                        let content_preview: String = content.chars().take(200).collect();
                        debug_log(&format!(
                            "  >>> ToolResult: is_error={}, content_len={}, preview={:?}",
                            is_error,
                            content.len(),
                            content_preview
                        ));
                    }
                    StreamMessage::Done { result, session_id }
                    | StreamMessage::CodexTuiTerminalDone {
                        result, session_id, ..
                    }
                    | StreamMessage::ClaudeTuiTerminalDone {
                        result, session_id, ..
                    } => {
                        stream_result::capture_terminal_result(
                            result,
                            session_id,
                            &mut final_result,
                            &mut last_session_id,
                        );
                    }
                    StreamMessage::Error { message, .. } => {
                        debug_log(&format!("  >>> Error: {}", message));
                        stdout_error = Some((message.clone(), line.clone()));
                        continue; // don't send yet; will combine with stderr after process exits
                    }
                    StreamMessage::TaskNotification {
                        task_id,
                        status,
                        summary,
                        kind,
                        ..
                    } => {
                        debug_log(&format!(
                            "  >>> TaskNotification: task_id={task_id}, status={status}, kind={}, summary={summary}",
                            kind.as_str()
                        ));
                    }
                    StreamMessage::StatusUpdate {
                        model,
                        cost_usd,
                        total_cost_usd,
                        cache_create_tokens,
                        cache_read_tokens,
                        ..
                    } => {
                        debug_log(&format!(
                            "  >>> StatusUpdate: model={:?}, cost={:?}, total_cost={:?}, cache_create={:?}, cache_read={:?}",
                            model, cost_usd, total_cost_usd, cache_create_tokens, cache_read_tokens
                        ));
                    }
                    StreamMessage::StatusEvents { events } => {
                        debug_log(&format!("  >>> StatusEvents: {} event(s)", events.len()));
                    }
                    StreamMessage::ActiveUsageSnapshot {
                        model,
                        input_tokens,
                        cache_create_tokens,
                        cache_read_tokens,
                    } => {
                        debug_log(&format!(
                            "  >>> ActiveUsageSnapshot: model={model:?}, input={input_tokens}, cache_create={cache_create_tokens}, cache_read={cache_read_tokens}"
                        ));
                    }
                    StreamMessage::RuntimeReady { .. }
                    | StreamMessage::ProviderProcessResumed { .. } => {
                        debug_log(
                            "  >>> RuntimeReady/ProviderProcessResumed (ignored in direct execution)",
                        );
                    }
                    StreamMessage::OutputOffset { offset } => {
                        debug_log(&format!("  >>> OutputOffset: {offset}"));
                    }
                    StreamMessage::Thinking { .. } => debug_log("  >>> Thinking block received"),
                }

                // Send message to channel
                debug_log("  Sending message to channel...");
                let send_result = sender.send(msg);
                if send_result.is_err() {
                    debug_log("  ERROR: Channel send failed (receiver dropped)");
                    tap.see(Seen::Broken);
                    break;
                }
                debug_log("  Message sent to channel successfully");

                // Send any extra tool_use messages from the same content array.
                // An assistant message can contain [text, tool_use, ...] but
                // parse_stream_message only returns the first text block.
                for extra in parse_assistant_extra_tool_uses(&json) {
                    debug_log(&format!(
                        "  >>> Extra ToolUse from same assistant message: {:?}",
                        std::mem::discriminant(&extra)
                    ));
                    tap.record_line(msg_type, Some(&extra));
                    if sender.send(extra).is_err() {
                        debug_log("  ERROR: Channel send failed on extra ToolUse");
                        tap.see(Seen::Broken);
                        break;
                    }
                }
            } else {
                debug_log(&format!(
                    "  parse_stream_message returned None for type={}",
                    msg_type
                ));
            }
        } else {
            let invalid_preview: String = line.chars().take(200).collect();
            debug_log(&format!("  NOT valid JSON: {}", invalid_preview));
            tap.see(Seen::Broken);
        }
    }
    tap.see(Seen::StdoutEof);

    debug_log("--- Exited lines loop ---");
    debug_log(&format!("Total lines read: {}", line_count));
    debug_log(&format!("final_result present: {}", final_result.is_some()));
    debug_log(&format!("last_session_id: {:?}", last_session_id));

    // Check cancel token after exiting the loop
    if cancel_requested(cancel_token.as_deref()) {
        debug_log("Cancel detected after loop — killing child process tree");
        kill_child_tree(&mut child);
        tap.see(Seen::Broken);
        log_producer_exit(
            "cancel_after_loop",
            last_session_id.as_deref(),
            report_channel_id,
            line_count,
            serde_json::json!({}),
        );
        return Ok(());
    }

    // Wait for process to finish
    debug_log("Waiting for child process to finish (child.wait())...");
    let wait_start = std::time::Instant::now();
    let status = match child.wait() {
        Ok(status) => {
            tap.see(Seen::Exited { waited: true });
            status
        }
        Err(e) => {
            tap.see(Seen::Exited { waited: false });
            debug_log(&format!(
                "ERROR: Process wait failed after {:?}: {}",
                wait_start.elapsed(),
                e
            ));
            log_producer_exit(
                "child_wait_error",
                last_session_id.as_deref(),
                report_channel_id,
                line_count,
                serde_json::json!({
                    "error": e.to_string(),
                    "elapsed_ms": wait_start.elapsed().as_millis() as u64,
                }),
            );
            return Err(format!("Process error: {}", e));
        }
    };
    debug_log(&format!(
        "Process finished in {:?}, status: {:?}, exit_code: {:?}",
        wait_start.elapsed(),
        status,
        status.code()
    ));

    // Handle stdout error or non-zero exit code
    if stdout_error.is_some() || !status.success() {
        let (stderr_msg, drained) = tap.read_stderr(child.stderr.take());

        let (message, stdout_raw) = if let Some((msg, raw)) = stdout_error {
            (msg, raw)
        } else {
            (
                format!("Process exited with code {:?}", status.code()),
                String::new(),
            )
        };
        debug_log(&format!(
            "Sending error: message={}, exit_code={:?}",
            message,
            status.code()
        ));
        let exit_code = status.code();
        #[cfg(unix)]
        let exit_signal = {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        };
        #[cfg(not(unix))]
        let exit_signal: Option<i32> = None;
        tap.error(&message, &stderr_msg);
        let send_ok = sender
            .send(StreamMessage::Error {
                message: message.clone(),
                stdout: stdout_raw,
                stderr: stderr_msg.clone(),
                exit_code,
            })
            .is_ok();
        tap.finish_error(send_ok, drained, &message, &stderr_msg);
        log_producer_exit(
            "child_exit_error",
            last_session_id.as_deref(),
            report_channel_id,
            line_count,
            serde_json::json!({
                "exit_code": exit_code,
                "exit_signal": exit_signal,
                "message_truncated": message.chars().take(160).collect::<String>(),
                "stderr_truncated": stderr_msg.chars().take(160).collect::<String>(),
                "error_message_send_ok": send_ok,
            }),
        );
        return Ok(());
    }

    // A protected attempt's observation completes only once stderr is drained after its Done.
    let drained = tap.active().then(|| tap.read_stderr(child.stderr.take()).1);
    let mut delivered = true;

    // If we didn't get a proper Done message, send one now
    if final_result.is_none() {
        debug_log("No Done message received, sending synthetic Done message...");
        let send_result = sender.send(StreamMessage::Done {
            result: String::new(),
            session_id: last_session_id.clone(),
        });
        delivered = send_result.is_ok();
        log_producer_exit(
            "synthetic_done",
            last_session_id.as_deref(),
            report_channel_id,
            line_count,
            serde_json::json!({
                "send_ok": send_result.is_ok(),
                "child_exit_code": status.code(),
            }),
        );
        debug_log(&format!(
            "Synthetic Done message sent, result={:?}",
            send_result.is_ok()
        ));
    } else {
        debug_log("Done message was already received, not sending synthetic one");
        log_producer_exit(
            "natural_done",
            last_session_id.as_deref(),
            report_channel_id,
            line_count,
            serde_json::json!({
                "child_exit_code": status.code(),
            }),
        );
    }

    if let Some(drained) = drained {
        tap.finish(delivered, drained);
    }
    debug_log("========================================");
    debug_log("=== execute_command_streaming END (success) ===");
    debug_log("========================================");
    Ok(())
}

#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct ClaudeTuiSessionResolution {
    pub session_id: String,
    pub transcript_path: std::path::PathBuf,
    pub resume: bool,
}

#[cfg(unix)]
pub fn resolve_claude_tui_session_for_launch(
    working_dir: &std::path::Path,
    requested_session_id: Option<&str>,
    claude_home: Option<&std::path::Path>,
) -> Result<ClaudeTuiSessionResolution, String> {
    let (resolution, substitution) =
        tui_session_launch::prepared::resolve(working_dir, requested_session_id, claude_home)?;
    if let Some(substitution) = substitution {
        debug_log(&format!(
            "Claude TUI resume transcript missing for session {}; forcing fresh session (expected {})",
            substitution.requested,
            substitution.missing_transcript.display()
        ));
    }
    Ok(resolution)
}

#[cfg(unix)]
pub(crate) fn fresh_claude_tui_session_resolution(
    working_dir: &std::path::Path,
    claude_home: Option<&std::path::Path>,
) -> Result<ClaudeTuiSessionResolution, String> {
    let session_id = uuid::Uuid::new_v4().to_string();
    let transcript_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        working_dir,
        &session_id,
        claude_home,
    )?;
    Ok(ClaudeTuiSessionResolution {
        session_id,
        transcript_path,
        resume: false,
    })
}

#[cfg(all(test, unix))]
mod claude_tui_session_resolution_tests {
    use super::*;

    #[test]
    fn preserves_existing_resume_transcript() {
        let cwd = tempfile::tempdir().unwrap();
        let claude_home = tempfile::tempdir().unwrap();
        let session_id = uuid::Uuid::new_v4().to_string();
        let transcript_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &session_id,
            Some(claude_home.path()),
        )
        .unwrap();
        std::fs::create_dir_all(transcript_path.parent().unwrap()).unwrap();
        std::fs::write(&transcript_path, "").unwrap();

        let resolution = resolve_claude_tui_session_for_launch(
            cwd.path(),
            Some(&session_id),
            Some(claude_home.path()),
        )
        .unwrap();

        assert!(resolution.resume);
        assert_eq!(resolution.session_id, session_id);
        assert_eq!(resolution.transcript_path, transcript_path);
    }

    #[test]
    fn fresh_resolution_forces_non_resume_session() {
        let cwd = tempfile::tempdir().unwrap();
        let claude_home = tempfile::tempdir().unwrap();
        let stale_session_id = uuid::Uuid::new_v4().to_string();
        let stale_transcript =
            crate::services::claude_tui::transcript_tail::claude_transcript_path(
                cwd.path(),
                &stale_session_id,
                Some(claude_home.path()),
            )
            .unwrap();
        std::fs::create_dir_all(stale_transcript.parent().unwrap()).unwrap();
        std::fs::write(&stale_transcript, "old transcript").unwrap();

        let resolution =
            fresh_claude_tui_session_resolution(cwd.path(), Some(claude_home.path())).unwrap();

        assert!(!resolution.resume);
        assert_ne!(resolution.session_id, stale_session_id);
        assert_ne!(resolution.transcript_path, stale_transcript);
        assert!(uuid::Uuid::parse_str(&resolution.session_id).is_ok());
    }
}
