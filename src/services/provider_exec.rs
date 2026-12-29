use std::sync::Arc;
use std::time::Duration;

use crate::domain::provider::{ProviderExecutionAdapter, ProviderKind};
use crate::services::platform::with_provider_execution_context;
use crate::services::provider::CancelToken;
use crate::services::provider::registry::ProviderRegistryEntry;
use crate::services::provider::runtime::ProviderRuntimeExt;
use crate::services::provider_cli::ProviderExecutionContext;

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
    let entry = provider
        .registry_entry()
        .ok_or_else(|| format!("Provider '{}' is not installed", provider.as_str()))?;
    entry
        .simple_execution()
        .run(
            prompt,
            timeout,
            stage_label,
            context,
            Arc::new(CancelToken::new()),
        )
        .await
}

pub struct SimpleExecution {
    entry: ProviderRegistryEntry,
    #[cfg(any(test, feature = "test-support"))]
    command: Option<std::process::Command>,
}

impl ProviderRegistryEntry {
    pub fn simple_execution(self) -> SimpleExecution {
        SimpleExecution {
            entry: self,
            #[cfg(any(test, feature = "test-support"))]
            command: None,
        }
    }
}

impl SimpleExecution {
    pub async fn run(
        self,
        prompt: String,
        timeout: Duration,
        stage_label: String,
        context: Option<ProviderExecutionContext>,
        cancel: Arc<CancelToken>,
    ) -> Result<String, String> {
        let token = Arc::clone(&cancel);
        let mut handle = tokio::task::spawn_blocking(move || {
            let run = || self.execute(&prompt, token);
            match context {
                Some(context) => with_provider_execution_context(context, run),
                None => run(),
            }
        });

        tokio::select! {
            joined = &mut handle => joined.map_err(|e| format!("Task join error: {e}"))?,
            _ = tokio::time::sleep(timeout) => {
                cancel.cancel_with_tmux_cleanup();
                let _ = tokio::time::timeout(Duration::from_secs(3), &mut handle).await;
                Err(format!("{stage_label} timed out after {}s", timeout.as_secs()))
            }
        }
    }

    fn execute(self, prompt: &str, token: Arc<CancelToken>) -> Result<String, String> {
        match self.entry.execution_adapter {
            ProviderExecutionAdapter::Claude => {
                crate::services::claude::execute_command_simple_cancellable(prompt, Some(token))
            }
            ProviderExecutionAdapter::Codex => {
                crate::services::codex::execute_command_simple_cancellable(prompt, Some(token))
            }
            ProviderExecutionAdapter::StreamJsonCli(_) => {
                Err("Antigravity requires a registered ACP channel".into())
            }
            #[cfg(any(test, feature = "test-support"))]
            ProviderExecutionAdapter::SimpleCli { .. } => self.run_injected(prompt, token),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn run_injected(self, prompt: &str, token: Arc<CancelToken>) -> Result<String, String> {
        use crate::services::process::{
            configure_child_process_group, run_simple_cancellable_command,
        };
        use std::process::Stdio;
        let mut command = self.command.ok_or("missing test CLI")?;
        configure_child_process_group(&mut command);
        command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_simple_cancellable_command(
            command,
            Some(token),
            Some(prompt),
            self.entry.id,
            "Failed to read CLI output",
        )?;
        if !output.status.success() {
            return Err(format!("{} exited with {}", self.entry.id, output.status));
        }
        let text = std::str::from_utf8(&output.stdout).map_err(|error| error.to_string())?;
        let mut replies = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let first = replies.next().ok_or("missing final reply")?;
        if replies.any(|reply| reply != first) {
            return Err("conflicting final replies".into());
        }
        Ok(first.to_owned())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ProviderRegistryEntry {
    pub fn with_command(
        self,
        input: Option<crate::domain::provider::ProviderInput>,
        prepare: impl FnOnce() -> std::process::Command,
    ) -> crate::domain::provider::Feature<SimpleExecution> {
        if !matches!(
            self.execution_adapter,
            ProviderExecutionAdapter::SimpleCli { .. }
        ) {
            return Err("test command requires a simple CLI registration");
        }
        if let Some(input) = input {
            self.require(input)?;
        }
        Ok(SimpleExecution {
            entry: self,
            command: Some(prepare()),
        })
    }
}
