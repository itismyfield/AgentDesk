use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

pub(in crate::services::discord) mod store;

pub(in crate::services::discord) fn render(context: &RetryPromptContext) -> Option<String> {
    if !context.may_select() {
        return context.raw.clone();
    }
    let wip = context
        .selected
        .wip
        .as_deref()
        .map(str::trim)
        .filter(|warning| !warning.is_empty())
        .map(|warning| {
            format!("[WIP 리마인더 — 이전 턴 종료 시 커밋되지 않은 변경사항 감지]\n\n{warning}")
        });
    let parts: Vec<_> = wip.into_iter().chain(context.raw.clone()).collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}
