//! A restarted Herdr channel through the restart pass rehydration runs: only the pass's own
//! reconnect of the Bound pane admits the run whose transcript then lets the queue gate drain.

use super::*;
use crate::services::discord::recovery_engine::herdr_reader::{
    ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
};
use crate::services::discord::turn_presence::activity::tests::{BindingRoot, log_turn_source};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::supervisor::{
    tests::LiveSupervisor, unknown_snapshots,
};
use crate::services::session_host;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

/// The restart pass rehydration runs for Claude, on a fresh thread with no earlier pass, carrying
/// this node's hosts, the binding log root and the rig as the channel's configured endpoint.
async fn restart_pass(rig: &Rig, herdr: HerdrRig) -> ReconnectCounts {
    let (id, shared) = (rig.channel.get(), rig.shared.clone());
    let root = rig.root.path().to_owned();
    let runtime = tokio::runtime::Handle::current();
    let pass = move || {
        let _runtime = runtime.enter();
        let _binding = BindingRoot::enter(&root);
        let _hosts =
            crate::config::session_hosts::force_for_test(Some("test-node"), &[(id, "test-node")]);
        let at = crate::config::session_hosts::herdr_endpoint(id).unwrap();
        let socket = at.socket_path.as_path();
        let node = at.execution_node.as_str();
        let _registry = herdr.registry_as_on_this_thread(node, &at.key, socket, &at.herdr_session);
        reconnect_restarted_herdr_with_shared(&shared, &ProviderKind::Claude);
        assert!(herdr.sends().is_empty());
        reconnect_counts()
    };
    let joined = tokio::task::spawn_blocking(|| std::thread::spawn(pass).join());
    joined.await.unwrap().unwrap()
}

async fn hosted_channel(id: u64) -> Rig {
    Rig::new_on(
        crate::services::discord::make_shared_data_for_tests_with_storage,
        id,
        true,
        false,
    )
    .await
}

async fn restarted_pane(rig: &Rig, closed: bool) -> (HerdrRig, std::path::PathBuf) {
    let name = rig.name();
    let herdr = HerdrRig::start();
    herdr.run_provider(&herdr.context(NONCE), false);
    herdr.show_panes(&[PANE]);
    let expected = herdr.expected(NONCE);
    seed_row_with(rig, &name, Case::Admitted, NONCE, |execution| {
        execution.location.as_mut().unwrap().pane_id = PANE.into();
        execution.expected = Some(expected);
    })
    .await;
    let path = rig.root.path().join("parent.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    writeln!(
        file,
        r#"{{"type":"user","uuid":"a","message":{{"content":"turn"}}}}"#
    )
    .unwrap();
    if closed {
        writeln!(file, r#"{{"type":"system","subtype":"turn_duration"}}"#).unwrap();
    }
    let marker = session_host::session_temp_path(&name, "host_kind");
    std::fs::write(marker, session_host::HostKind::Herdr.as_str()).unwrap();
    (herdr, path)
}

async fn restarted(
    id: u64,
    reconnect: bool,
    closed: bool,
) -> (ReconnectCounts, &'static str, bool) {
    let rig = hosted_channel(id).await;
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    let name = rig.name();
    let (herdr, path) = restarted_pane(&rig, closed).await;
    log_turn_source(&ProviderKind::Claude, id, &name, NONCE, &path);
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    assert!(
        crate::services::tui_prompt_dedupe::herdr_claim_admission(&name, true).is_err(),
        "nothing admits the run before the pass"
    );
    let counts = match reconnect {
        true => restart_pass(&rig, herdr).await,
        false => ReconnectCounts::default(),
    };
    assert!(
        rig.shared
            .tmux_watchers
            .channel_binding(&rig.channel)
            .is_none()
    );
    let (reason, taken) = settle_and_take(&rig, (reconnect, closed)).await;
    (counts, reason, taken)
}

// After a restart only the pass's own reconnect admits the Bound run: the same channel without
// it stays held, and an open turn stays held after it.
#[tokio::test(flavor = "current_thread")]
async fn a_restarted_herdr_channel_drains_its_queue_only_after_the_restart_pass_reconnects_it_pg() {
    let published = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    let none = ReconnectCounts::default();
    let cases = [
        (true, true, (published, "closed", true)),
        (false, true, (none, "session_identity_unresolved", false)),
        (true, false, (published, "open", false)),
    ];
    let mut wrong = Vec::new();
    for (index, (reconnect, closed, expected)) in cases.into_iter().enumerate() {
        let observed = restarted(71_340_200 + index as u64, reconnect, closed).await;
        if observed != expected {
            wrong.push((reconnect, closed, observed));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

fn health_held(id: u64) -> bool {
    unknown_snapshots().iter().any(|row| row.channel_id == id)
}

async fn boot_hold(rig: &Rig) -> LiveSupervisor {
    let id = rig.channel.get();
    let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    let boot = tokio::time::Instant::now() - std::time::Duration::from_secs(61);
    supervisor.tick_at(boot).await;
    let before = unknown_snapshots()
        .into_iter()
        .find(|row| row.channel_id == id)
        .expect("unadmitted execution must be visible in health");
    assert_eq!(before.reason, "session_identity_unresolved");
    assert_eq!(
        before.hold_leaf.as_deref(),
        Some("hosted_active_or_unknown")
    );
    supervisor
}

#[tokio::test(flavor = "current_thread")]
async fn quiet_claude_presence_clears_boot_hold_after_same_source_herdr_reconnect_pg() {
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_prompt_dedupe::binding_events as events;

    let id = 71_340_203;
    let rig = hosted_channel(id).await;
    let name = rig.name();
    let (herdr, path) = restarted_pane(&rig, true).await;
    std::fs::write(marker_path(&name, "spawn_nonce"), NONCE).unwrap();
    let source = source_id_for("parent", &path).unwrap();
    let proposal = events::Proposal {
        channel_id: id,
        provider: "claude",
        tmux_session: &name,
        session_id: Some("parent"),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: events::CauseSource::Hook(events::BindingCause::Startup),
        hook: None,
    };
    assert_eq!(
        events::record_verified(&proposal, &source).unwrap(),
        events::Committed::Appended
    );
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let supervisor = boot_hold(&rig).await;
    assert_eq!(restart_pass(&rig, herdr).await.published, 1);
    assert!(events::binding_events_since(id, 1).unwrap().is_empty());
    assert!(
        rig.shared
            .tmux_watchers
            .channel_binding(&rig.channel)
            .is_none()
    );
    let refresh = tokio::time::Instant::now();
    supervisor.tick_at(refresh).await;
    let after = supervisor.state();
    assert_eq!(
        settled_reason(&rig.shared, &ProviderKind::Claude, id).await,
        "closed"
    );
    assert_eq!(after["session"].as_str(), Some(name.as_str()), "{after}");
    supervisor
        .tick_at(refresh + LiveSupervisor::SUPERVISOR_TICK)
        .await;
    assert_eq!(supervisor.state()["reason"], "closed");
    assert!(!health_held(id));
}

#[tokio::test(flavor = "current_thread")]
async fn quiet_herdr_hold_skips_recollection_for_an_admitted_name_on_another_node_pg() {
    use crate::services::discord::turn_presence::activity::lock;
    use crate::services::discord::turn_presence::activity::unbound::live::live_snapshot_hook_test_support::{
        PAUSES, Pause, PauseGuard,
    };

    let id = 71_340_206;
    let rig = hosted_channel(id).await;
    let name = rig.name();
    seed_row(&rig, &name, Case::OtherExecutionNode).await;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    let reads = Arc::new(Pause {
        at: usize::MAX,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(id, reads.clone());
    let _guard = PauseGuard(id);
    let initial = tokio::time::Instant::now();
    supervisor.tick_at(initial).await;
    let collected = reads.count.load(Ordering::SeqCst);
    assert!(collected > 0);
    assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
    admit_herdr_execution(&name, "restarted");
    for elapsed in [
        LiveSupervisor::SUPERVISOR_TICK,
        LiveSupervisor::SUPERVISOR_TICK * 2,
        LiveSupervisor::UNBOUND_REFRESH,
    ] {
        supervisor.tick_at(initial + elapsed).await;
        assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
        assert_eq!(reads.count.load(Ordering::SeqCst), collected, "{elapsed:?}");
    }
}

async fn restart_with_shell_foreground(id: u64, provider_alive: bool) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::db::dispatched_sessions::rebind_session_provider_pg;

    let rig = hosted_channel(id).await;
    let name = rig.name();
    let (herdr, path) = restarted_pane(&rig, true).await;
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let key = adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        &name,
    );
    let saved = "saved-before-restart";
    let cwd = rig.root.path().to_str().unwrap();
    assert_eq!(
        rebind_session_provider_pg(pool, &key, cwd, saved)
            .await
            .unwrap(),
        1
    );
    std::fs::write(marker_path(&name, "spawn_nonce"), NONCE).unwrap();
    log_turn_source(&ProviderKind::Claude, id, &name, NONCE, &path);
    herdr.show_unobserved_shell(provider_alive);

    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let supervisor = boot_hold(&rig).await;
    let counts = restart_pass(&rig, herdr).await;
    supervisor.tick().await;
    let after = supervisor.state();
    let (activity, reason, state) = if provider_alive {
        ("unknown", "session_identity_unresolved", HostedState::Bound)
    } else {
        ("idle", "no_session", HostedState::Retired)
    };
    assert_eq!(after["activity"], activity, "{counts:?} {after}");
    assert_eq!(after["reason"], reason);
    assert_eq!(health_held(id), provider_alive);
    assert_eq!(counts.unknown, usize::from(provider_alive));
    let HostedLookup::Found(row) =
        load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
    else {
        panic!("lost the stored session");
    };
    assert_eq!(row.claude_session_id(), Some(Some(saved)));
    let HostedRecord::Known(record) = row.record else {
        panic!("lost the hosted execution");
    };
    assert_eq!(record.state, state);
    assert_eq!(record.execution_nonce, NONCE);
    assert_eq!(
        settle_and_take(&rig, provider_alive).await,
        (reason, !provider_alive)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn herdr_restart_releases_presence_and_queue_when_only_the_shell_survives_pg() {
    restart_with_shell_foreground(71_340_204, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn herdr_restart_keeps_presence_held_while_live_claude_is_unobserved_pg() {
    restart_with_shell_foreground(71_340_205, true).await;
}
