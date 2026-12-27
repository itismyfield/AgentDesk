use super::*;
#[cfg(test)]
use crate::services::session_host::session_temp_path;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_launch_selector_keeps_its_context_when_the_live_nonce_changes() {
        use crate::services::tui_prompt_dedupe::binding_context::{
            CapturedContext, HookBindingEnvelope, PreparedIncarnation, SpawnNonceMarker,
            observe_spawn_nonce_marker,
            tests::{fixture, prepared},
        };
        let (_root, _env) = fixture();
        let previous = prepared();
        let mut next = previous.context.clone();
        next.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
        let next = PreparedIncarnation::create(next).unwrap();
        let marker = session_temp_path(&previous.context.tmux_session, "spawn_nonce");
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, &next.context.execution_nonce).unwrap();
        let captured = HookBindingEnvelope::capture_from_env("claude", |key| {
            (key == "AGENTDESK_BINDING_CONTEXT").then(|| previous.path.clone().into_os_string())
        });
        assert_eq!(
            captured.context,
            CapturedContext::Captured(previous.context.clone().into())
        );
        assert_eq!(
            observe_spawn_nonce_marker(&previous.context.tmux_session),
            SpawnNonceMarker::Known(next.context.execution_nonce),
        );
    }
}
