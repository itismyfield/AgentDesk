use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedLookup, HostedObservation, HostedOwner, HostedRecord,
    HostedState, SourceRef,
};
use crate::services::discord::recovery_engine::herdr_reader::{
    Reconnect, reconnect_unless_pending,
};
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, KEY, NODE, PANE, SESSION, SHELL,
};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

#[path = "herdr_reader_missing_tests.rs"]
mod missing;

fn record(rig: &HerdrRig) -> HostedExecution {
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
        launch: None,
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: NONCE.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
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

#[test]
fn startup_reconnect_batches_overlap_only_independent_reads_and_join_all_rows() {
    use crate::services::discord::recovery_engine::herdr_reader::reconnect_batches;
    use crate::services::discord::tui_prompt_relay::herdr_source::independent_reconnects;
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_prompt_dedupe::binding_events as events;
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    };
    use std::time::Duration;

    struct BindingRoot(Option<std::path::PathBuf>);
    impl Drop for BindingRoot {
        fn drop(&mut self) {
            events::set_test_root(self.0.as_deref());
        }
    }

    let root = tempfile::tempdir().unwrap();
    let _binding_root = BindingRoot(events::test_root());
    events::set_test_root(Some(root.path()));
    let rig = HerdrRig::start();
    let make_row = |id: u64, source: u64| {
        let mut row = record(&rig);
        row.owner.channel_id = id.to_string();
        row.owner.logical_key = format!("fixture-pane-{id}");
        row.execution_nonce = format!("{id:032x}");
        row.expected = Some(rig.expected(&row.execution_nonce));
        row.location.as_mut().unwrap().pane_id = format!("fixture-location-{id}");
        row.source_ref.channel = row.owner.channel_id.clone();
        row.source_ref.logical_key = row.owner.logical_key.clone();
        row.source_ref.execution_nonce = row.execution_nonce.clone();
        let path = root.path().join(format!("native-{source}.jsonl"));
        std::fs::write(&path, b"{}\n").unwrap();
        let source =
            source_id_for(&format!("00000000-0000-0000-0000-{source:012x}"), &path).unwrap();
        let event = serde_json::json!({
            "seq": 1, "channel_id": id, "provider": row.owner.provider,
            "tmux_session": row.owner.logical_key, "execution_nonce": row.execution_nonce,
            "old": null, "new": {"source": source}, "cause": "startup", "parent_hint": null,
            "evidence": {"hook_event": null, "received_at": chrono::Utc::now()},
            "committed_at": chrono::Utc::now(),
        });
        let log = events::log_path(id).unwrap().unwrap();
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(log, format!("{event}\n")).unwrap();
        let row = HostedObservation::for_test(id as i64, Some(serde_json::to_value(row).unwrap()));
        assert!(matches!(&row.record, HostedRecord::Known(_)));
        row
    };
    let rows: Vec<_> = (1..=9).map(|id| make_row(id, id)).collect();
    let selected: Vec<_> = rows.iter().collect();
    assert!(independent_reconnects(&selected[..8]));

    let gate = (Mutex::new(false), Condvar::new());
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let (entered, reads) = mpsc::channel();
    let completed = Mutex::new(Vec::new());
    let (arrivals, boot_ready) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            events::set_test_root(Some(root.path()));
            reconnect_batches(&selected, independent_reconnects, |row| {
                let id = row.session_id();
                peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
                entered.send(id).unwrap();
                drop(
                    gate.1
                        .wait_while(gate.0.lock().unwrap(), |ready| !*ready)
                        .unwrap(),
                );
                active.fetch_sub(1, SeqCst);
                if id == 1 {
                    panic!("fixture read failed by panic");
                }
                completed.lock().unwrap().push((id, id != 2));
            })
        });
        let arrivals = (0..8)
            .map(|_| reads.recv_timeout(Duration::from_secs(6)))
            .collect::<Result<Vec<_>, _>>();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        (arrivals, worker.join().unwrap())
    });
    let mut arrivals = arrivals.expect("all eight reads must enter before release");
    arrivals.sort_unstable();
    assert_eq!(arrivals, (1..=8).collect::<Vec<_>>());
    assert_eq!(peak.load(SeqCst), 8);
    assert_eq!(active.load(SeqCst), 0);
    assert!(!boot_ready, "a panicked row cannot authorize startup");
    let mut completed = completed.into_inner().unwrap();
    completed.sort_unstable();
    assert_eq!(
        completed,
        (2..=9).map(|id| (id, id != 2)).collect::<Vec<_>>()
    );

    let alias = make_row(10, 1);
    let pair = [&rows[0], &alias];
    assert!(!independent_reconnects(&pair));
    assert!(!independent_reconnects(&[&rows[0], &rows[0]]));
    let in_read = AtomicUsize::new(0);
    let writes = Mutex::new(Vec::new());
    assert!(reconnect_batches(&pair, independent_reconnects, |row| {
        assert_eq!(in_read.fetch_add(1, SeqCst), 0);
        writes.lock().unwrap().push(row.session_id());
        assert_eq!(in_read.fetch_sub(1, SeqCst), 1);
    }));
    assert_eq!(writes.into_inner().unwrap(), vec![1, 10]);
}
