use super::*;
use crate::services::tui_prompt_dedupe as dedupe;

const SESSION: &str = "AgentDesk-codex-5755-idempotency";

fn fixture(test: impl FnOnce(&Path)) {
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(temp.path());
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    dedupe::reset_state_for_tests();
    test(temp.path());
    dedupe::reset_state_for_tests();
}

fn rollout(root: &Path, id: &str) -> PathBuf {
    let path = root.join(format!("{id}.jsonl"));
    std::fs::write(
        &path,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
    )
    .unwrap();
    crate::services::codex_tui::session::write_codex_tui_rollout_marker(SESSION, &path, Some(id))
        .unwrap();
    path
}

#[test]
fn codex_bootstrap_rereading_the_same_source_gives_the_same_binding() {
    fixture(|root| {
        let path = rollout(root, "native-first");
        let read = || {
            codex_tui_rehydrated_binding_from_rollout_path(
                SESSION,
                &path,
                Some("native-first".into()),
            )
        };
        let first = read().unwrap();
        assert_eq!(read().unwrap(), first);
    });
}

fn append_cold_boot_completion(path: &Path, row: &str, turn: &str, prompt: &str) -> u64 {
    use std::io::Write;
    let start = std::fs::metadata(path).unwrap().len();
    let record = serde_json::json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "type": "event_msg",
        "payload": {
            "type": "item_completed",
            "turn_id": turn,
            "item": {
                "type": "UserMessage",
                "id": row,
                "content": [{"type": "text", "text": prompt, "text_elements": []}]
            }
        }
    });
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path).unwrap(),
        "{record}"
    )
    .unwrap();
    start
}

#[test]
fn codex_cold_boot_starts_after_recorded_inputs_without_echoing_them() {
    use crate::services::tui_input::human_frame::plain_inject;

    fixture(|root| {
        let path = rollout(root, "append-cold-boot");
        let frame = plain_inject("discord", "7504", "ann", "ca7504aa", "same body");
        append_cold_boot_completion(&path, "typed", "old-human", "earlier human input");
        append_cold_boot_completion(&path, "injected", "old-frame", &frame);
        let end = std::fs::metadata(&path).unwrap().len();
        let mut rx = dedupe::subscribe_observed_prompts();
        assert_eq!(
            super::codex_marker::bootstrap(SESSION, &path, Some("append-cold-boot".into())),
            Some(end)
        );
        let echoed = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|event| event.tmux_session_name == SESSION)
            .count();
        assert_eq!(echoed, 0);
    });
}
