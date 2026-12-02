use super::truncate_str;

pub(super) enum ProviderErrorPresentation {
    PromptTooLong(String),
    Failure(String),
}

pub(super) fn provider_error_detail(message: &str, stderr: &str) -> String {
    if stderr.trim().is_empty() {
        format!("Error: {message}")
    } else {
        format!("Error: {message}\nstderr: {}", truncate_str(stderr, 500))
    }
}

pub(super) fn provider_error_presentation(
    message: &str,
    stderr: &str,
) -> ProviderErrorPresentation {
    let combined = format!("{message} {stderr}").to_lowercase();
    let prompt_too_long = combined.contains("prompt is too long")
        || combined.contains("prompt too long")
        || combined.contains("context_length_exceeded")
        || combined.contains("max_tokens")
        || combined.contains("context window")
        || combined.contains("token limit");
    let detail = provider_error_detail(message, stderr);

    if prompt_too_long {
        ProviderErrorPresentation::PromptTooLong(
            super::super::super::response_delivery::prompt_too_long_guidance(&detail),
        )
    } else {
        let summary = format!(
            "{}\n같은 요청을 다시 시도해 주세요. 문제가 반복되면 `!clear`로 세션을 초기화한 뒤 다시 보내 주세요.",
            crate::services::discord::turn_bridge::status_panel::provider_failure::PROVIDER_FAILURE_SUMMARY
        );
        ProviderErrorPresentation::Failure(
            crate::services::discord::formatting::owner_error_response(&summary, &detail),
        )
    }
}
