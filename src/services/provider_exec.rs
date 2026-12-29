use std::sync::Arc;
use std::time::Duration;

use crate::domain::provider::ProviderKind;
use crate::services::provider::CancelToken;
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
