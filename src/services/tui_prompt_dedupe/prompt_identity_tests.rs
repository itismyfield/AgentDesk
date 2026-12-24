use super::super::*;
use super::*;

/// A Claude input quoting a Codex `!cmd` record is a person's input: its transcript row yields
/// the prompt and its hook publishes it.
#[test]
fn claude_input_quoting_a_codex_shell_record_is_observed() {
    const QUOTED: &str = "<user_shell_command>\n<command>\nls\n</command>\n<result>\nok\n</result>\n</user_shell_command>";
    let row = serde_json::json!({"type": "user", "uuid": "U", "message": {
        "role": "user", "content": [{"type": "text", "text": QUOTED}]}});
    assert_eq!(
        crate::services::tui_prompt_dedupe::extract_claude_transcript_user_prompt_with_entry_id(
            &row
        ),
        Some((QUOTED.to_string(), Some("U".to_string())))
    );
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let (session, tmux) = (
        "session-quoted-shell",
        "AgentDesk-claude-prompt-id-quoted-shell",
    );
    runtime_binding::reset_state_for_tests();
    register_provider_session("claude", session, tmux);
    let mut rx = subscribe_observed_prompts();
    assert_eq!(
        observe_prompt_by_provider_session("claude", session, QUOTED),
        PromptObservation::PublishedSshDirect
    );
    let published: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|event| event.tmux_session_name == tmux)
        .map(|event| (event.source_event_id, event.prompt))
        .collect();
    assert_eq!(published, [(None, QUOTED.to_string())]);
}
