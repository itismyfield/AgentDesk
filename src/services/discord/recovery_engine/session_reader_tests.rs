use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedLookup, HostedObservation, HostedOwner, HostedRecord,
    HostedState, SourceRef,
};
use crate::services::discord::recovery_engine::host_reconcile::reconnect_batches;
use crate::services::discord::recovery_engine::session_reader::{
    Reconnect, reconnect_unless_pending,
};
use crate::services::session_host::session_fixture_tests::{
    KEY, NODE, PANE, SESSION, SessionFixture,
};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_prompt_dedupe::binding_events as events;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

const NONCE: &str = "0123456789abcdef0123456789abcdef";

#[path = "session_reader_missing_tests.rs"]
mod missing;

fn record(rig: &SessionFixture) -> HostedExecution {
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: "AgentDesk-claude-p9c-reader".into(),
        owner_node: NODE.into(),
        runtime_root: "/adk/runtime".into(),
    };
    HostedExecution {
        ownership: Default::default(),
        direct: false,
        launch: None,
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: NONCE.into(),
        location: Some(HostedLocation {
            host: "herdr_core".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(NONCE)),
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: "claude".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: NONCE.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    }
}

struct BindingRoot(tempfile::TempDir);

impl BindingRoot {
    fn new() -> Self {
        let root = Self(tempfile::tempdir().unwrap());
        events::set_test_root(Some(root.0.path()));
        root
    }
}

impl Drop for BindingRoot {
    fn drop(&mut self) {
        events::set_test_root(None);
    }
}

fn boot_row(
    rig: &SessionFixture,
    state: HostedState,
    [id, channel, pane]: [u64; 3],
) -> HostedObservation {
    let mut row = record(rig);
    row.state = state;
    row.owner.channel_id = channel.to_string();
    row.owner.logical_key = format!("fixture-{id}");
    row.execution_nonce = format!("{id:032x}");
    row.expected = Some(rig.expected(&row.execution_nonce));
    row.location.as_mut().unwrap().pane_id = format!("pane-{pane}");
    row.source_ref.channel = row.owner.channel_id.clone();
    row.source_ref.logical_key = row.owner.logical_key.clone();
    row.source_ref.execution_nonce = row.execution_nonce.clone();
    let log = events::log_path(channel).unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let native = log.with_file_name(format!("native-{id}.jsonl"));
    std::fs::write(&native, "{}\n").unwrap();
    let source = source_id_for(&format!("00000000-0000-0000-0000-{id:012x}"), &native).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    let event = serde_json::json!({
        "seq": logged.lines().count() + 1, "channel_id": channel, "provider": row.owner.provider,
        "tmux_session": row.owner.logical_key, "execution_nonce": row.execution_nonce,
        "old": null, "new": {"source": source}, "cause": "startup", "parent_hint": null,
        "evidence": {"hook_event": null, "received_at": chrono::Utc::now()},
        "committed_at": chrono::Utc::now(),
    });
    std::fs::write(&log, format!("{logged}{event}\n")).unwrap();
    HostedObservation::for_test(id as i64, Some(serde_json::to_value(row).unwrap()))
}

#[test]
fn bound_rows_scattered_among_retired_rows_reconnect_together() {
    let _root = BindingRoot::new();
    let rig = SessionFixture::start();
    let rows: Vec<_> = (1..=16)
        .map(|id| {
            let state = [HostedState::Retired, HostedState::Bound][id as usize % 2];
            boot_row(&rig, state, [id; 3])
        })
        .collect();
    let (gate, opened) = (Mutex::new((0, false)), Condvar::new());
    let finished = Mutex::new(Vec::new());
    let clean = reconnect_batches(&rows.iter().collect::<Vec<_>>(), &|row| {
        let id = row.session_id();
        if id % 2 == 1 {
            let mut state = gate.lock().unwrap();
            state.0 += 1;
            opened.notify_all();
            let (mut state, wait) = opened
                .wait_timeout_while(state, Duration::from_secs(6), |s| s.0 < 8 && !s.1)
                .unwrap();
            state.1 |= wait.timed_out();
        }
        assert_ne!(id, 1, "fixture row panics");
        finished.lock().unwrap().push(id);
    });
    let mut finished = finished.into_inner().unwrap();
    finished.sort_unstable();
    assert_eq!(finished, (2..=16).collect::<Vec<_>>());
    assert!(!clean, "a panicked row cannot authorize startup");
    assert!(!gate.into_inner().unwrap().1, "eight bound rows must meet");
}

#[test]
fn rows_sharing_a_channel_or_a_pane_reconnect_one_at_a_time_in_order() {
    let _root = BindingRoot::new();
    let rig = SessionFixture::start();
    let rows = [
        boot_row(&rig, HostedState::Retired, [1, 1, 1]),
        boot_row(&rig, HostedState::Bound, [2, 1, 2]),
        boot_row(&rig, HostedState::Bound, [3, 3, 3]),
        boot_row(&rig, HostedState::Bound, [4, 4, 3]),
    ];
    let (running, order) = (Mutex::new(()), Mutex::new(Vec::new()));
    assert!(reconnect_batches(
        &rows.iter().collect::<Vec<_>>(),
        &|row| {
            let _alone = running.try_lock().expect("overlapping rows ran together");
            std::thread::sleep(Duration::from_millis(20));
            order.lock().unwrap().push(row.session_id());
        }
    ));
    assert_eq!(order.into_inner().unwrap(), vec![1, 2, 3, 4]);
}
