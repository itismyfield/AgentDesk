use adk_runtime::services::session_host::{
    ServerWitness,
    policy::{
        consent::{
            Consent, ConsentKey, ConsentStore, IntentRef, Preview, Question, QuestionResult, State,
            boot_recovery::BootState,
        },
        durable,
    },
};
use agentdesk::router_test_support::interrupt_local_for_test;

fn accepted(
    store: &ConsentStore,
    path: &std::path::Path,
    provider: &str,
    socket: &str,
) -> Consent {
    std::fs::write(path, "[session]\nresume_agents_on_restore = true\n").unwrap();
    let mut witness = ServerWitness::for_test(7);
    witness.socket = socket.into();
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { libc::geteuid() };
    let question = Question {
        key: ConsentKey {
            node: "node".into(),
            user,
            socket: socket.into(),
            named_session: "desk".into(),
            config: path.into(),
            target: path.into(),
        },
        preview: Preview {
            revision: 1,
            witness,
            target_hash: [1; 32],
            chain_hash: [2; 32],
            checker_hash: [3; 32],
        },
        owner: 1,
        bot: 2,
        provider: provider.into(),
        channel: 3,
        message: 4,
        intent: IntentRef {
            store: "mailbox".into(),
            id: provider.into(),
            provider: provider.into(),
            channel: 3,
            source_message: 9,
            fifo: 1,
        },
    };
    let held = store
        .hold(question, 100)
        .map(QuestionResult::into_consent)
        .unwrap();
    store.decide_for_test(&held, 1, true, 101).unwrap()
}

#[test]
fn startup_one_corrupt_snapshot_does_not_skip_valid_accepted_neighbors() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("consents");
    let store = ConsentStore::new(Some(directory.clone()));
    let broken = accepted(
        &store,
        &temp.path().join("broken.toml"),
        "claude",
        "/fixture/broken.sock",
    );
    let valid = accepted(
        &store,
        &temp.path().join("valid.toml"),
        "codex",
        "/fixture/valid.sock",
    );
    let filename = durable::key(&broken.key).unwrap();
    std::fs::write(
        directory.join(format!("{filename}.json")),
        b"{broken snapshot",
    )
    .unwrap();
    let endpoints = vec![
        (broken.key.socket, "desk".into()),
        (valid.key.socket.clone(), "desk".into()),
    ];
    let boot = BootState::new();
    assert!(
        interrupt_local_for_test(&store, "node".into(), endpoints, &boot).is_err(),
        "startup_corrupt_neighbor_failure_is_reported_contract"
    );
    assert!(
        !boot.is_ready(),
        "startup_corrupt_neighbor_keeps_apply_closed_contract"
    );
    assert_eq!(
        store.load(&valid.key).unwrap().unwrap().state,
        State::ApplyFailed,
        "startup_corrupt_neighbor_never_skips_valid_consent_contract"
    );
    assert!(
        store.load_all().is_err(),
        "startup_recovery_does_not_mask_corruption_contract"
    );
}
