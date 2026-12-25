use super::DispatchProfile;
use super::runtime_guide::{Bindings, Rendered, render_section};
use crate::services::discord::response_sanitizer::PromptSection;

pub(super) fn context_compression_guidance() -> Option<Rendered> {
    render_section(PromptSection::Compression, &Bindings::default())
}

pub(super) fn api_friction_guidance(profile: DispatchProfile) -> Option<Rendered> {
    if profile != DispatchProfile::Full {
        return None;
    }
    render_section(PromptSection::Api, &Bindings::default())
}

pub(super) fn workspace_has_agentdesk_docs_with(
    current_path: &str,
    exists: impl Fn(&str) -> bool,
) -> bool {
    let base = current_path.trim().trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    exists(&format!("{base}/docs/source-of-truth.md"))
        && exists(&format!("{base}/docs/memory-scope.md"))
}

pub(super) fn shared_agent_rules_lookup(has_docs: bool) -> Option<Rendered> {
    render_section(
        PromptSection::Rules,
        &Bindings::default().flag("workspace.docs", has_docs),
    )
}
