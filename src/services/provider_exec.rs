//! One-shot provider dispatch (#1100 boundary doc).
//!
//! This module is the single execution dispatch point for short-lived,
//! prompt-in / text-out provider invocations (`execute_simple_with_timeout`).
//! It deliberately does NOT own:
//! - JSONL stream parsing — also in `session_backend`
//!   (`parse_stream_message`, `process_stream_line`, …).
//!
//! See `docs/config-domains.md` for the domain boundaries this dispatch
//! consumes (runtime-config), and `docs/source-of-truth.md` for canonical
//! provider/session config write paths.

use std::sync::Arc;
use std::time::Duration;

use crate::services::platform::with_provider_execution_context;
use crate::services::provider::{CancelToken, ProviderExecutionAdapter, ProviderKind};
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::{claude, codex};

pub async fn execute_simple_with_timeout(
    provider: ProviderKind,
    prompt: String,
    timeout: Duration,
    stage_label: String,
) -> Result<String, String> {
    execute_simple_with_timeout_and_context(provider, prompt, timeout, stage_label, None).await
}

pub async fn execute_simple_with_timeout_and_context(
    provider: ProviderKind,
    prompt: String,
    timeout: Duration,
    stage_label: String,
    context: Option<ProviderExecutionContext>,
) -> Result<String, String> {
    let cancel_for_timeout = Arc::new(CancelToken::new());
    let cancel_for_exec = Arc::clone(&cancel_for_timeout);
    let mut handle = tokio::task::spawn_blocking(move || {
        execute_simple_blocking(provider, prompt, Some(cancel_for_exec), context)
    });

    tokio::select! {
        joined = &mut handle => joined.map_err(|e| format!("Task join error: {}", e))?,
        _ = tokio::time::sleep(timeout) => {
            cancel_for_timeout.cancel_with_tmux_cleanup();
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut handle).await;
            Err(simple_timeout_error(&stage_label, timeout))
        }
    }
}

fn execute_simple_blocking(
    provider: ProviderKind,
    prompt: String,
    cancel_token: Option<Arc<CancelToken>>,
    context: Option<ProviderExecutionContext>,
) -> Result<String, String> {
    let run = || execute_simple_blocking_inner(provider, prompt, cancel_token);
    if let Some(context) = context {
        with_provider_execution_context(context, run)
    } else {
        run()
    }
}

fn execute_simple_blocking_inner(
    provider: ProviderKind,
    prompt: String,
    cancel_token: Option<Arc<CancelToken>>,
) -> Result<String, String> {
    let Some(adapter) = provider.execution_adapter() else {
        return Err(format!("Provider '{}' is not installed", provider.as_str()));
    };
    match adapter {
        ProviderExecutionAdapter::Claude => {
            claude::execute_command_simple_cancellable(&prompt, cancel_token)
        }
        ProviderExecutionAdapter::Codex => {
            codex::execute_command_simple_cancellable(&prompt, cancel_token)
        }
        ProviderExecutionAdapter::StreamJsonCli(_) => {
            Err("Antigravity requires a registered ACP channel".into())
        }
    }
}

pub(crate) fn simple_timeout_error(stage_label: &str, timeout: Duration) -> String {
    format!("{stage_label} timed out after {}s", timeout.as_secs())
}
