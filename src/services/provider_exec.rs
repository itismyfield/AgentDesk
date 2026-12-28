use std::sync::Arc;
use std::time::Duration;

use crate::domain::provider::{ProviderExecutionAdapter, ProviderKind};
use crate::services::platform::with_provider_execution_context;
use crate::services::provider::CancelToken;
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
        let run = || execute_simple_blocking(provider, prompt, Some(cancel_for_exec));
        match context {
            Some(context) => with_provider_execution_context(context, run),
            None => run(),
        }
    });

    tokio::select! {
        joined = &mut handle => joined.map_err(|e| format!("Task join error: {}", e))?,
        _ = tokio::time::sleep(timeout) => {
            cancel_for_timeout.cancel_with_tmux_cleanup();
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut handle).await;
            Err(format!("{stage_label} timed out after {}s", timeout.as_secs()))
        }
    }
}

fn execute_simple_blocking(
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
