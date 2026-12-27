use super::*;

pub(super) fn claude_tui_rehydrated_binding(
    session_id: &str,
    transcript_path: &Path,
) -> crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
    crate::services::tui_prompt_dedupe::TuiRuntimeBinding::claude(
        transcript_path.display().to_string(),
        Some(session_id.to_owned()),
        std::fs::metadata(transcript_path).map_or(0, |meta| meta.len()),
    )
}
