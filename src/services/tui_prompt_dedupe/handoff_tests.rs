use super::*;
use std::time::Duration;

const TMUX: &str = "AgentDesk-codex-handoff-unit";
const ORIGIN: &str = "[User: probe (ID: 5845)] discord prompt";
const INPUT: &str = "typed while the discord prompt was submitted";

fn locked() -> std::sync::MutexGuard<'static, ()> {
    let guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    reset_state_for_tests();
    guard
}

fn hook(prompt: &str, turn: &str) -> PromptObservation {
    observe_codex_prompt_in_turn_at(TMUX, prompt, None, Some(turn), Utc::now())
}

fn record(turn: Option<&str>, created: Option<DateTime<Utc>>) -> RecordEvidence {
    RecordEvidence {
        turn_id: turn.map(str::to_string),
        create_time: created,
    }
}

/// Events published on this test's session, kept so each prompt can be asked for in turn.
struct Published {
    rx: tokio::sync::broadcast::Receiver<ObservedTuiPrompt>,
    seen: Vec<ObservedTuiPrompt>,
}

impl Published {
    fn new() -> Self {
        let rx = subscribe_observed_prompts();
        Self {
            rx,
            seen: Vec::new(),
        }
    }

    /// `(steer_echo, source_event_id)` of each event published for `prompt` so far.
    fn of(&mut self, prompt: &str) -> Vec<(bool, Option<String>)> {
        while let Ok(event) = self.rx.try_recv() {
            self.seen.push(event);
        }
        self.seen
            .iter()
            .filter(|event| event.tmux_session_name == TMUX && event.prompt == prompt)
            .map(|event| (event.steer_echo, event.source_event_id.clone()))
            .collect()
    }
}

fn slot(turn: &str) -> Option<NativeTurnOwner> {
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state
        .native_turn_by_tmux
        .get(&PromptKey::new("codex", TMUX))
        .filter(|slot| slot.value.turn == turn)
        .map(|slot| slot.value.owner)
}

/// A hook that names no entry id is held, then observed exactly once with no id when its
/// handoff ends unbound; a second copy with an id merges into the held one.
#[test]
fn a_held_input_is_observed_once_when_its_handoff_ends_unbound() {
    let _lock = locked();
    let mut rx = Published::new();
    let guard = reserve_discord_handoff("codex", TMUX, ORIGIN);
    assert_eq!(hook(INPUT, "t1"), PromptObservation::ParkedForHandoff);
    assert_eq!(held_handoff_inputs_for_tests("codex", TMUX), Some(1));
    assert!(rx.of(INPUT).is_empty(), "held, not published");
    drop(guard);
    assert_eq!(held_handoff_inputs_for_tests("codex", TMUX), None);
    assert_eq!(rx.of(INPUT), vec![(false, None)]);

    let guard = reserve_discord_handoff("codex", TMUX, ORIGIN);
    let now = Utc::now();
    let seen =
        |id| observe_codex_prompt_in_turn_at(TMUX, "second input", Some(id), Some("t2"), now);
    assert_eq!(seen("e1"), PromptObservation::ParkedForHandoff);
    assert_eq!(seen("e2"), PromptObservation::ParkedForHandoff);
    assert_eq!(held_handoff_inputs_for_tests("codex", TMUX), Some(1));
    drop(guard);
    assert_eq!(rx.of("second input"), vec![(false, Some("e1".to_string()))]);
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at("codex", TMUX, "second input", Some("e2"), now),
        PromptObservation::SuppressedReplayedEntry,
        "the merged copy's id is recorded too"
    );
}

/// A reservation that outlives its TTL still publishes what it held, exactly once.
#[test]
fn an_expired_handoff_publishes_its_held_input_once() {
    let _lock = locked();
    let mut rx = Published::new();
    std::mem::forget(reserve_discord_handoff("codex", TMUX, ORIGIN));
    assert_eq!(hook(INPUT, "t1"), PromptObservation::ParkedForHandoff);
    Instant::advance(PROMPT_ANCHOR_SUBMIT_TTL - Duration::from_secs(1));
    drain_expired_handoffs();
    assert!(rx.of(INPUT).is_empty(), "still held before the TTL");
    Instant::advance(Duration::from_secs(2));
    drain_expired_handoffs();
    drain_expired_handoffs();
    assert_eq!(held_handoff_inputs_for_tests("codex", TMUX), None);
    assert_eq!(rx.of(INPUT), vec![(false, None)]);
}

#[test]
fn durable_path_requires_an_explicit_normalized_non_release_root() {
    use crate::config::TestEnvVarGuard;
    let _env = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _state = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let root = tempfile::tempdir().unwrap();
    let release = dirs::home_dir().unwrap().join(".adk/release");
    let expected = root
        .path()
        .join("runtime/codex_handoff_held/codex-test_pane.json");
    let key = "AGENTDESK_ROOT_DIR";
    let _unset = TestEnvVarGuard::remove_after_shared_test_env_lock(key);
    assert_eq!(durable_path("codex", "test:pane"), None);
    for (value, path) in [
        (
            format!("  {}  ", root.path().display()),
            Some(expected.clone()),
        ),
        (String::new(), None),
        ("  ".into(), None),
        (format!("  {}  ", release.display()), None),
        (root.path().display().to_string(), Some(expected)),
    ] {
        let _guard = TestEnvVarGuard::set_value_after_shared_test_env_lock(key, value.as_ref());
        assert_eq!(durable_path("codex", "test:pane"), path);
    }
}

#[test]
fn durable_write_failure_preserves_the_previous_held_input_snapshot() {
    use crate::domain::atomic_write::{Stage, tests::FaultGuard};

    let env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::tempdir().unwrap();
    let root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let state_lock = locked();
    std::mem::forget(reserve_discord_handoff("codex", TMUX, ORIGIN));
    assert_eq!(hook(INPUT, "t1"), PromptObservation::ParkedForHandoff);
    let path = durable_path("codex", TMUX).unwrap();
    let old = std::fs::read(&path).unwrap();
    for stage in [
        Stage::CreateTemp,
        Stage::Write,
        Stage::FileSync,
        Stage::Rename,
    ] {
        let fault = FaultGuard::new(&path, stage, 28);
        sync_durable("codex", TMUX);
        assert_eq!(std::fs::read(&path).unwrap(), old);
        assert!(crate::services::disk_monitor::enospc_recent());
        drop(fault);
    }
    sync_durable("codex", TMUX);
    let saved: DurableHandoff = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved.reservation.parked.len(), 1);
    reset_state_for_tests();
    drop(state_lock);
    drop(root_guard);
    drop(env_lock);
}
