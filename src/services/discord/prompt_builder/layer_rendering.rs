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

pub(super) fn workspace_has_agentdesk_docs(current_path: &str) -> bool {
    let base = current_path.trim().trim_end_matches('/');
    !base.is_empty()
        && std::path::Path::new(&format!("{base}/docs/source-of-truth.md")).exists()
        && std::path::Path::new(&format!("{base}/docs/memory-scope.md")).exists()
}

pub(super) fn shared_agent_rules_lookup(has_docs: bool) -> Option<Rendered> {
    render_section(
        PromptSection::Rules,
        &Bindings::default().flag("workspace.docs", has_docs),
    )
}
