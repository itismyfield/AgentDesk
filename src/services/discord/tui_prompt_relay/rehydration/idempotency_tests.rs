use super::*;
use crate::services::discord::inflight::{
    GuardedSaveOutcome, InflightTurnIdentity, load_inflight_state_read_only, save_inflight_state,
    save_stream_tick_state_if_bridge_authority,
};
use crate::services::tui_prompt_dedupe as dedupe;
use std::sync::atomic::AtomicUsize;

const SESSION: &str = "AgentDesk-codex-5755-idempotency";
const CHANNEL: u64 = 5755;

thread_local! { static BOOTSTRAP_PAUSE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) }; }

pub(super) fn bootstrap_pause(_tmux: &str) {
    BOOTSTRAP_PAUSE.with(|pause| {
        if let Some(action) = pause.borrow_mut().take() {
            action();
        }
    });
}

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

fn rehydrate(observe: impl FnOnce()) -> Option<dedupe::TuiRuntimeBinding> {
    rehydrate_codex_tui_binding_transaction(
        (SESSION, &TmuxMirrorEpoch::capture(SESSION).unwrap()),
        CHANNEL,
        &claimed_codex_tui_rollout_paths(),
        &HashSet::new(),
        &HashSet::new(),
        false,
        observe,
    )
}

#[test]
fn second_rehydration_is_noop_and_preserves_stream_row_identity() {
    fixture(|root| {
        let path = rollout(root, "first");
        let first = rehydrate(|| {}).expect("initial restore");
        let mut progressed = first.clone();
        progressed.last_offset = std::fs::metadata(&path).unwrap().len();
        progressed.relay_last_offset = Some(11);
        dedupe::register_tmux_runtime_binding(SESSION, progressed.clone());
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            CHANNEL,
            None,
            123,
            456,
            789,
            "working".into(),
            Some("first".into()),
            Some(SESSION.into()),
            Some(path.display().to_string()),
            None,
            progressed.last_offset,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        state.full_response = "partial answer".into();
        save_inflight_state(&state).unwrap();
        let before = load_inflight_state_read_only(&ProviderKind::Codex, CHANNEL).unwrap();
        let second = rehydrate(|| panic!("valid binding must not be re-registered"));
        let after = load_inflight_state_read_only(&ProviderKind::Codex, CHANNEL)
            .expect("active stream row must survive rehydration");
        assert_eq!(
            InflightTurnIdentity::from_state(&after),
            InflightTurnIdentity::from_state(&before)
        );
        assert_eq!(
            serde_json::to_value(&after).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
        assert_eq!(
            dedupe::runtime_binding_for_tmux_session(SESSION),
            Some(progressed)
        );
        assert!(
            second.is_none(),
            "second successful observation must be a no-op, not another rehydration"
        );
        let identity = InflightTurnIdentity::from_state(&before);
        let (msg, len) = (before.current_msg_id, before.current_msg_len);
        let mut baseline = before.clone();
        let mut streaming = before;
        streaming.full_response.push_str(" continues");
        assert_eq!(
            save_stream_tick_state_if_bridge_authority(
                &mut baseline,
                &mut streaming,
                &identity,
                msg,
                len,
                "rehydration::idempotency_tests::streaming_edit",
            ),
            GuardedSaveOutcome::Saved,
            "the active bridge must retain its guarded streaming save authority"
        );
    });
}

#[derive(Clone, Default)]
struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = LogSink;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Pins the Codex periodic pass's tmux view for this thread and clears it on unwind.
struct PinnedTmuxView;

impl PinnedTmuxView {
    fn live(sessions: &[&str]) -> Self {
        CODEX_PASS_TMUX_VIEW.set(Some(sessions.iter().map(ToString::to_string).collect()));
        Self
    }
}

impl Drop for PinnedTmuxView {
    fn drop(&mut self) {
        CODEX_PASS_TMUX_VIEW.set(None);
    }
}

#[test]
fn codex_6903_truncate_and_conflicting_custody_source_stay_pending() {
    fixture(|root| {
        let path = rollout(root, "source-pending");
        let replace = path.clone();
        BOOTSTRAP_PAUSE.with(|pause| {
            *pause.borrow_mut() = Some(Box::new(move || {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(replace)
                    .unwrap()
                    .set_len(0)
                    .unwrap();
            }))
        });
        assert!(rehydrate(|| {}).is_none());
        assert!(dedupe::runtime_binding_for_tmux_session(SESSION).is_none());
    });
    fixture(|root| {
        let path = rollout(root, "source-conflict");
        std::mem::forget(dedupe::reserve_discord_handoff("codex", SESSION, "origin"));
        dedupe::observe_codex_prompt_in_turn_at(
            SESSION,
            "parked",
            None,
            Some("turn-p"),
            chrono::Utc::now(),
        );
        let other = root.join("other.jsonl");
        std::fs::copy(&path, &other).unwrap();
        let row = crate::services::discord::inflight::InflightTurnState::new(
            ProviderKind::Codex,
            CHANNEL,
            None,
            123,
            456,
            789,
            "origin".into(),
            Some("source-conflict".into()),
            Some(SESSION.into()),
            Some(other.display().to_string()),
            None,
            0,
        );
        save_inflight_state(&row).unwrap();
        assert!(
            rehydrate(|| {}).is_none(),
            "another known custody source cannot bind this rollout"
        );
        assert!(dedupe::runtime_binding_for_tmux_session(SESSION).is_none());
        assert!(dedupe::durable_handoff_present_for_tests("codex", SESSION));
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
fn codex_append_cold_boot_without_parked_custody_joins_and_releases_same_frame() {
    use crate::services::tui_input::human_frame::{self, history};
    use history::append::{self, Admission, Decision};

    fixture(|root| {
        let path = rollout(root, "append-cold-boot");
        let frame = human_frame::plain_inject("discord", "7504", "ann", "cold-a", "same body");
        append_cold_boot_completion(
            &path,
            "historical-human",
            "old-human",
            "earlier human input",
        );
        append_cold_boot_completion(&path, "historical-frame", "old-frame", &frame);
        let registration = std::fs::metadata(&path).unwrap().len();
        append::register(
            (SESSION, "cold-a", "7504"),
            &path,
            registration,
            &frame,
            "target-a",
            Some(750401),
            false,
        )
        .unwrap();
        assert!(dedupe::register_injected_steer(
            "codex",
            SESSION,
            "cold-a",
            "target-a",
            Some(750401)
        ));
        append::mark("cold-a", &path, Admission::Admitted).unwrap();

        dedupe::reset_state_for_tests();
        assert!(!dedupe::codex_restore_has_custody(SESSION).unwrap());
        let mut rx = dedupe::subscribe_observed_prompts();
        assert_eq!(
            append_cold_boot_completion(&path, "row-a", "target-a", &frame),
            registration
        );
        let source = std::fs::read(&path).unwrap();
        assert_eq!(
            super::codex_marker::bootstrap(SESSION, &path, Some("append-cold-boot".into())),
            Some(registration),
            "the append's own offset is a limited restore admission floor"
        );

        let a = append::projection("codex", SESSION, "cold-a").expect("original durable attempt");
        assert_eq!(a.id, "cold-a");
        assert_eq!(a.target_turn, "target-a");
        assert_eq!(a.message_id, Some(750401));
        assert!(a.admitted && a.bound);
        assert_eq!(a.row.as_deref(), Some("row-a"));
        assert_eq!(a.decision, Some(Decision::Joined));
        assert_eq!(
            history::receipt_row("cold-a", &path).as_deref(),
            Some("row-a")
        );
        assert_eq!(std::fs::read(&path).unwrap(), source);
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|event| event.tmux_session_name == SESSION)
                .count(),
            0,
            "bootstrap must not echo the injected or historical inputs"
        );
        assert!(!dedupe::codex_restore_has_custody(SESSION).unwrap());

        let b_offset = std::fs::metadata(&path).unwrap().len();
        append::register(
            (SESSION, "cold-b", "7504"),
            &path,
            b_offset,
            &frame,
            "target-b",
            Some(750402),
            false,
        )
        .expect("bound A no longer blocks an identical frame B");
        append::mark("cold-b", &path, Admission::Admitted).unwrap();
        dedupe::reset_state_for_tests();
        let mut rx = dedupe::subscribe_observed_prompts();
        assert!(
            super::codex_marker::bootstrap(SESSION, &path, Some("append-cold-boot".into()))
                .is_some()
        );
        let a = append::projection("codex", SESSION, "cold-a").unwrap();
        let b = append::projection("codex", SESSION, "cold-b").unwrap();
        assert_eq!(a.row.as_deref(), Some("row-a"));
        assert_eq!(a.decision, Some(Decision::Joined));
        assert_eq!(b.target_turn, "target-b");
        assert_eq!(b.message_id, Some(750402));
        assert!(b.admitted && !b.bound);
        assert_eq!(b.row, None);
        assert_eq!(b.decision, None);
        assert_eq!(history::receipt_row("cold-b", &path), None);
        assert_eq!(std::fs::read(&path).unwrap(), source);
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|event| event.tmux_session_name == SESSION)
                .count(),
            0,
            "replaying row-a must not publish or move it to B"
        );
    });
}
