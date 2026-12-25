use super::*;
use crate::services::tui_input::human_frame::{history, idle};
use std::io::Write;

#[test]
fn distinct_plain_rows_each_hand_off_the_same_body_inside_the_recent_window() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let tmux = format!("handed-identity-{}", uuid::Uuid::new_v4());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    let prompt = idle("ann", "7504", "same words");
    let mut rx = subscribe_observed_prompts();
    let mut published = || {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|event| event.tmux_session_name == tmux)
            .map(|event| event.source_event_id.unwrap())
            .collect::<Vec<_>>()
    };
    let observe = |row: &str| {
        observe_prompt_by_tmux_with_entry_id_at("claude", &tmux, &prompt, Some(row), Utc::now())
    };
    for (nonce, row) in [("aaaa7504", "row-a"), ("bbbb7504", "row-b")] {
        let offset = file.metadata().unwrap().len();
        let owner = ("claude", tmux.as_str(), nonce, "7504");
        history::v2::seed_old_entry(owner, &path, offset, &prompt).unwrap();
        let record = serde_json::json!({"type":"user","uuid":row,"message":{"content":prompt}});
        writeln!(file, "{record}").unwrap();
        assert_eq!(observe(row), PromptObservation::PublishedSshDirect);
        assert_eq!(published(), [row]);
    }
    for row in ["row-a", "row-b"] {
        assert_eq!(observe(row), PromptObservation::SuppressedRecentDuplicate);
    }
    assert!(published().is_empty());
}
