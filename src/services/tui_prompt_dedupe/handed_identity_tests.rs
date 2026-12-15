use super::*;
use crate::services::tui_input::human_frame::{self, history};
use history::append::{self, Admission};
use std::io::Write;
use std::path::Path;

fn frame(body: &str) -> String {
    human_frame::plain_inject("discord", "7504", "ann", "ignored", body)
}

fn register_append(
    path: &Path,
    tmux: &str,
    nonce: &str,
    target: &str,
    prompt: &str,
    separator: bool,
    message: Option<u64>,
) {
    append::register(
        (tmux, nonce, "7504"),
        path,
        std::fs::metadata(path).unwrap().len(),
        prompt,
        target,
        message,
        separator,
    )
    .unwrap();
    append::mark(nonce, path, Admission::Admitted).unwrap();
}

fn bind(path: &Path, tmux: &str, prompt: &str, row: &str, turn: &str, image: bool) {
    let mut content = vec![serde_json::json!({"type":"text", "text":prompt, "text_elements":[]})];
    if image {
        let image_at = prompt.find("[Image #1]").unwrap();
        content[0]["text_elements"] = serde_json::json!([
            {"byte_range":{"start":image_at,"end":image_at + 10},"placeholder":"[Image #1]"}
        ]);
        content.insert(
            0,
            serde_json::json!({"type":"local_image", "path":path.with_extension("png")}),
        );
    }
    let record = serde_json::json!({"type":"event_msg","payload":{
        "type":"item_completed","turn_id":turn,
        "item":{"type":"UserMessage","id":row,"content":content}
    }});
    let start = std::fs::metadata(path).unwrap().len();
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{record}").unwrap();
    assert!(append::bind_record(tmux, path, start, &record).is_some());
}

fn lifecycle(path: &Path, kind: &str, turn: &str) {
    let record = serde_json::json!({"type":"event_msg","payload":{
        "type":kind,"turn_id":turn,"root_turn_id":turn
    }});
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{record}").unwrap();
}

#[test]
fn distinct_plain_rows_each_hand_off_the_same_body_inside_the_recent_window() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let tmux = format!("handed-identity-{}", uuid::Uuid::new_v4());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    lifecycle(&path, "task_started", "t0");
    let prompt = frame("same words");
    let mut rx = subscribe_observed_prompts();
    let at = Utc::now();
    for (nonce, target, turn, row, message) in [
        ("aaaa7504", "t0", "t1", "row-a", 751),
        ("bbbb7504", "t1", "t2", "row-b", 752),
    ] {
        assert!(register_injected_steer(
            "codex",
            &tmux,
            nonce,
            target,
            Some(message)
        ));
        register_append(&path, &tmux, nonce, target, &prompt, false, Some(message));
        withdraw_injected_steer("codex", &tmux, nonce);
        lifecycle(&path, "task_complete", target);
        assert_eq!(
            crate::services::codex_tui::busy_inject::read_turn(&path),
            Some(crate::services::codex_tui::busy_inject::TurnVerdict::NotBusy)
        );
        lifecycle(&path, "task_started", turn);
        bind(&path, &tmux, &prompt, row, turn, false);
        assert_eq!(
            observe_codex_prompt_in_turn_at(&tmux, &prompt, Some(row), Some(turn), at),
            PromptObservation::PublishedSshDirect,
            "a new native row's first Handed must not merge with an earlier attempt's body"
        );
        let published: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|event| event.tmux_session_name == tmux)
            .collect();
        assert_eq!(published.len(), 1, "{row} must publish exactly once");
        assert_eq!(published[0].source_event_id.as_deref(), Some(row));
        assert_eq!(published[0].native_turn_id.as_deref(), Some(turn));
        assert!(native_turn_is_open("codex", &tmux, turn));
        adopt_native_turn(&published[0]);
        Instant::advance(Duration::from_secs(1));
    }
    for (row, turn) in [("row-a", "t1"), ("row-b", "t2")] {
        assert_eq!(
            observe_codex_prompt_in_turn_at(&tmux, &prompt, Some(row), Some(turn), at),
            PromptObservation::SuppressedRecentDuplicate
        );
    }
    assert_eq!(
        observe_codex_prompt_in_turn_at(&tmux, &prompt, Some("late-response-a"), Some("t1"), at),
        PromptObservation::InjectedDeferred
    );
    assert!(
        rx.try_recv().is_err(),
        "re-observation must publish nothing"
    );
}

#[test]
fn cold_handed_pending_does_not_claim_external_completion_or_republish() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let tmux = format!("cold-handoff-{}", uuid::Uuid::new_v4());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let prompt = frame("a late queued input");
    register_append(
        &path,
        &tmux,
        "eeee7504",
        "old-target",
        &prompt,
        false,
        Some(751),
    );
    bind(&path, &tmux, &prompt, "handoff-row", "new-turn", false);
    let mut rx = subscribe_observed_prompts();
    assert_eq!(
        observe_codex_prompt_in_turn_at(
            &tmux,
            &prompt,
            Some("handoff-row"),
            Some("new-turn"),
            Utc::now()
        ),
        PromptObservation::PublishedSshDirect
    );
    assert!(rx.try_recv().is_ok());
    {
        let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        let key = PromptKey::new("codex", &tmux);
        state.injected_steer_by_tmux.remove(&key);
        state.native_turn_by_tmux.remove(&key);
        state.relayed_entry_ids_by_tmux.remove(&key);
        state.recent_observed_by_tmux.remove(&key);
    }
    assert_eq!(
        observe_codex_prompt_in_turn_at(
            &tmux,
            &prompt,
            Some("handoff-row"),
            Some("new-turn"),
            Utc::now()
        ),
        PromptObservation::InjectedDeferred
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(
        append::projection("codex", &tmux, "eeee7504")
            .unwrap()
            .decision,
        Some(append::Decision::HandedPending)
    );
}

/// A bound append whose row landed in a new turn, migrated before any decision, is handed off
/// exactly once by the first observer; a cold re-observation publishes nothing more.
#[cfg(unix)]
#[test]
fn a_migrated_undecided_append_in_a_new_turn_hands_off_exactly_once() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let tmux = format!("migrated-handoff-{}", uuid::Uuid::new_v4());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let prompt = frame("a migrated late input");
    register_append(&path, &tmux, "hhhh7504", "t0", &prompt, false, Some(764));
    bind(&path, &tmux, &prompt, "row-h", "t1", false);
    let snapshot = history::v2::Registry::runtime().unwrap().json().unwrap();
    let entry = &snapshot["passive"][0]["entry"];
    let ledger = runtime.path().join("runtime/legacy.json");
    let legacy = serde_json::json!({"entries":[entry]}).to_string();
    std::fs::write(&ledger, &legacy).unwrap();
    let _ledger = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "ADK_TEST_FRAME_LEDGER_PATH",
        &ledger,
    );
    let empty = serde_json::json!({"namespace":"migration","head_injection":null,
        "retained_inputs":[],"terminal_identities":[]});
    history::v2::Registry::runtime()
        .unwrap()
        .project(&empty)
        .unwrap();
    assert_ne!(std::fs::read_to_string(&ledger).unwrap(), legacy);
    let migrated = history::v2::Registry::at(ledger).json().unwrap();
    assert_eq!(&migrated["passive"][0]["entry"], entry);
    let before = append::projection("codex", &tmux, "hhhh7504").unwrap();
    assert!(before.bound && before.decision.is_none());
    let mut rx = subscribe_observed_prompts();
    let mut published = || {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|event| event.tmux_session_name == tmux)
            .count()
    };
    let observe =
        || observe_codex_prompt_in_turn_at(&tmux, &prompt, Some("row-h"), Some("t1"), Utc::now());
    assert_eq!(observe(), PromptObservation::PublishedSshDirect);
    assert_eq!(published(), 1);
    {
        let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        let key = PromptKey::new("codex", &tmux);
        state.injected_steer_by_tmux.remove(&key);
        state.native_turn_by_tmux.remove(&key);
        state.relayed_entry_ids_by_tmux.remove(&key);
        state.recent_observed_by_tmux.remove(&key);
    }
    assert_eq!(observe(), PromptObservation::InjectedDeferred);
    assert_eq!(published(), 0);
    assert_eq!(
        append::projection("codex", &tmux, "hhhh7504")
            .unwrap()
            .decision,
        Some(append::Decision::HandedPending)
    );
}
