pub fn assert_completed_summary(summary: &str) {
    crate::services::turn_summary_line::assert_completed_footer(summary);
}

pub fn assert_body_and_summary(shown: &[String], body: &str, summary: bool) {
    assert_eq!(shown.len(), 1 + usize::from(summary), "{shown:?}");
    assert_eq!(shown[0], body, "{shown:?}");
    if summary {
        assert_completed_summary(&shown[1]);
    }
}

pub fn resumable_session() -> crate::services::discord::DiscordSession {
    crate::services::discord::DiscordSession {
        session_id: Some("sid-core".to_string()),
        memento_context_loaded: false,
        selector_generation: 0,
        memento_reflected: false,
        current_path: None,
        history: Vec::new(),
        pending_uploads: Vec::new(),
        cleared: false,
        channel_id: None,
        channel_name: None,
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: 0,
    }
}
