use crate::services::process::reaping::CommandReapExt;
pub mod capability_probe;

#[cfg(unix)]
pub mod tui_session_launch;

use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

use crate::services::agent_protocol::{StreamMessage, is_valid_session_id};
use crate::services::claude_command::ClaudeCommandBuilder;
use crate::services::claude_compact_context::{
    apply_auto_compact_window_to_command, configured_launch_auto_compact_window,
};
use crate::services::claude_tui::session::LaunchEffort;
use crate::services::process::kill_child_tree;
use crate::services::provider::restart_report_env::{
    RESTART_REPORT_CHANNEL_ENV, RESTART_REPORT_PROVIDER_ENV,
};
use crate::services::provider::session_prompt;
use crate::services::provider::{
    CancelToken, ProviderKind, cancel_requested, register_child_pid, spawn_cancel_watchdog,
};
#[cfg(unix)]
pub mod fresh_notice;
#[cfg(unix)]
pub mod herdr_stop_restored;
#[cfg(unix)]
pub mod herdr_turn;
pub mod herdr_unanswered_stop;
#[cfg(unix)]
pub mod session_handoff;

type ClaudeResolution = (
    crate::services::claude_command::ClaudeBinary,
    crate::services::platform::BinaryResolution,
);

fn resolve_claude_binary() -> Result<ClaudeResolution, String> {
    crate::services::claude_command::ClaudeBinary::resolve()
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

/// Execute a simple Claude CLI call with `--print` flag (no tools, text-only response).
/// This is a blocking function — call from tokio::task::spawn_blocking.
pub fn execute_command_simple_cancellable(
    prompt: &str,
    cancel_token_arc: Option<std::sync::Arc<CancelToken>>,
) -> Result<String, String> {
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
    let command = builder.into_command()?;
    let output = crate::services::process::run_simple_cancellable_command(
        command,
        cancel_token_arc,
        Some(prompt),
        "Claude",
        "Failed to read output",
    )?;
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

#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct ClaudeTuiSessionResolution {
    pub session_id: String,
    pub transcript_path: std::path::PathBuf,
    pub resume: bool,
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn resolve_claude_tui_session_for_launch(
    working_dir: &std::path::Path,
    requested_session_id: Option<&str>,
    claude_home: Option<&std::path::Path>,
) -> Result<ClaudeTuiSessionResolution, String> {
    tui_session_launch::prepared::resolve(working_dir, requested_session_id, claude_home)
        .map(|(resolution, _)| resolution)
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

#[cfg(unix)]
fn host_poll_probe(
    runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    transcript: &str,
) -> crate::services::provider::SessionProbe {
    let transcript = std::path::PathBuf::from(transcript);
    crate::services::provider::SessionProbe::new(
        || true,
        move || {
            crate::services::tui_turn_state::jsonl_ready_for_input(
                &ProviderKind::Claude,
                runtime_kind,
                &transcript,
                None,
            )
            .is_some_and(crate::services::tui_turn_state::TuiReadyState::is_ready)
        },
    )
}
