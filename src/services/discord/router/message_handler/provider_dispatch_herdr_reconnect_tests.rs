//! A dcserver restart between two turns of a launched Herdr pane: the restart pass reconnects the
//! execution only through a matched read of its pane, and the next turn takes its prompt once.

use super::*;
use crate::services::discord::recovery_engine::herdr_reader::{
    ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
};
use crate::services::session_host;

#[path = "root_replaced_recovery_tests.rs"]
mod root_replaced_recovery_tests;

#[test]
fn session_strategy_lifecycle_reports_cold_resumes_pg() {
    use crate::config::session_hosts::{force_config_for_test, force_for_test};
    use crate::services::discord::router::turn_start::emit_planned_session_strategy;
    use crate::services::observability::turn_lifecycle::load_latest_session_lifecycle_event;
    use crate::services::session_host::test_support::InjectedPresenceGuard;
    use crate::services::session_host::{HostPresence, HostSessionRef};
    use crate::services::turn_host;
    use poise::serenity_prelude::ChannelId;

    let fx = Fixture::new("strategy-lifecycle", None);
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let channel = ChannelId::new(CHANNEL);
    let key = session_key(&fx.owner);
    let cached = "runtime_cached_provider_session";
    let restored = "db_provider_session_restored";
    let resumed = Some("session_resumed");
    let native = Some("stored-provider-session");
    let check = |turn, reason, session: Option<&str>, name, expected| {
        fx.rt.block_on(async {
            let provider = ProviderKind::Claude;
            let host =
                turn_host::for_observation(Some(&fx.pool), &provider, channel.get(), Some(&key))
                    .await;
            let selection = (session.map(str::to_owned), reason, None);
            emit_planned_session_strategy(
                &shared,
                channel,
                turn,
                Some(&key),
                None,
                (&selection, &host, &provider, name),
            )
            .await;
            let event = load_latest_session_lifecycle_event(&fx.pool, &CHANNEL.to_string(), turn)
                .await
                .unwrap();
            assert_eq!(
                event.as_ref().map(|event| event.kind.as_str()),
                expected,
                "{turn}"
            );
        });
    };
    let tmux = HostSessionRef::tmux(fx.logical());
    let name = Some(fx.logical());
    let _hosts = force_for_test(Some(NODE), &[]);
    for (turn, state, expected) in [
        ("tmux-warm", HostPresence::Present, None),
        ("tmux-cold", HostPresence::Missing, resumed),
        ("tmux-probe-failed", HostPresence::ProbeFailed, resumed),
    ] {
        let _presence = InjectedPresenceGuard::set(tmux, state);
        check(turn, cached, native, name, expected);
    }
    {
        let _presence = InjectedPresenceGuard::set(tmux, HostPresence::Present);
        check("tmux-no-name", cached, native, None, resumed);
        check("tmux-db-restore", restored, native, name, resumed);
        check("fresh", cached, None, name, Some("session_fresh"));
    }

    let config = serde_json::from_value(json!({
        "server": {}, "cluster": {"instance_id": NODE},
        "agents": [{"id":"strategy", "name":"Strategy", "channels": {
            "claude": {"id": CHANNEL.to_string(), "runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(KEY): {"execution_node": NODE, "socket_path": fx.rig.socket(),
                "herdr_home":"/adk/herdr", "herdr_session": SESSION}},
            "channels": {(CHANNEL.to_string()): KEY}}}
    }))
    .unwrap();
    let _hosts = force_config_for_test(&config);
    let _registry = fx.rig.registry_on_this_thread();
    fx.store_bound();
    fx.rig.show_panes(&[PANE]);
    {
        let _presence = InjectedPresenceGuard::set(tmux, HostPresence::Missing);
        check("herdr-warm", cached, native, name, None);
        check("herdr-db-restore", restored, native, name, None);
        fx.rig.answer("session.snapshot", json!({"type":"ok"}));
        check("herdr-unreadable", cached, native, name, None);
    }
    let _presence = InjectedPresenceGuard::set(tmux, HostPresence::Present);
    fx.rig.show_panes(&[]);
    check("herdr-cold", cached, native, name, None);
}

/// A first turn launches the pane and binds it, as T-E1 does; returns the launched nonce and
/// session.
pub(super) fn launch(fx: &Fixture, launcher: &Arc<Launcher>) -> (String, Started) {
    launch_with(fx, launcher, || {
        let started = fx.start_provider(launcher, true)?;
        fx.answer(&started);
        Some(started)
    })
}

/// A provider start with composer readiness and no timestamped source evidence to replay.
pub(super) fn launch_pinless(fx: &Fixture, launcher: &Arc<Launcher>) -> (String, Started) {
    launch_with(fx, launcher, || {
        let started = fx.start_provider(launcher, false)?;
        crate::services::claude_tui::readiness::test_support::pre_source(
            fx.logical(),
            &started.path,
        );
        fx.started.store(true, Ordering::SeqCst);
        let (status, _) = fx.ingress.send_envelope(
            &format!("/hooks/claude/SessionStart?session_id={}", started.session),
            &json!({"session_id": started.session, "source": "startup",
                "transcript_path": started.path}),
            None,
            Some(&started.envelope),
        );
        assert_eq!(status, 202);
        fx.answer_with_submit_before_transcript(&started);
        Some(started)
    })
}

pub(super) fn launch_with(
    fx: &Fixture,
    launcher: &Arc<Launcher>,
    play: impl FnOnce() -> Option<Started>,
) -> (String, Started) {
    let started = Mutex::new(None);
    let (result, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(launcher), || {
        *started.lock().unwrap() = play();
    });
    assert_eq!(result, Ok(()));
    assert_eq!(fx.row(), Some(HostedState::Bound));
    let nonce = launcher.nonces.lock().unwrap()[0].clone();
    (nonce, started.into_inner().unwrap().unwrap())
}

/// What a dcserver restart forgets, then its rehydrate pass on this node's endpoint.
fn restart_and_reconnect(fx: &Fixture) -> ReconnectCounts {
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
    crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(CHANNEL);
    let _runtime = fx.rt.enter();
    let _registry = fx.rig.registry_on_this_thread();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
    fx.rig.show_panes(&[PANE]);
    reconnect_restarted_herdr_with_shared(
        &crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone())),
        &crate::services::provider::ProviderKind::Claude,
    );
    reconnect_counts()
}

/// The second turn's provider answers its prompt once paste and Enter arrived.
fn second_turn(fx: &Fixture, launcher: &Arc<Launcher>, started: &Started) -> Result<(), String> {
    let row = fx.record();
    let (result, _) = fx.turn(&row, &fx.ports(launcher), || {
        if wait_for(&fx.finished, "the prompt", || fx.rig.sends().len() == 4) {
            let session = &started.session;
            let user = json!({"type": "user", "sessionId": session, "timestamp": chrono::Utc::now().to_rfc3339(),
                "message": {"role": "user", "content": "질문"}});
            let answer = json!({"type": "assistant", "sessionId": session, "message": {
                "role": "assistant", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "답"}]}});
            let done = json!({"type": "system", "subtype": "turn_duration", "sessionId": session});
            append(&started.path, &[user, answer, done]);
        }
    });
    result
}

// T-R1: the restart forgets the attached source; the pass reads the pane as the Bound execution,
// restores the logged source, and the next turn takes exactly one paste and Enter.
#[test]
fn t_r1_a_restart_reconnects_a_matched_bound_pane_and_its_next_turn_prompts_once_pg() {
    let fx = Fixture::new("reconnect", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = launch(&fx, &launcher);
    let counts = restart_and_reconnect(&fx);
    let reconnected = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(counts, reconnected);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
    assert_eq!(
        binding.and_then(|binding| binding.session_id),
        Some(started.session.clone())
    );
    assert_eq!(second_turn(&fx, &launcher, &started), Ok(()));
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), 4, "{sends:?}");
    assert_eq!(sends[2..], prompt_sends()[..]);
    assert_eq!(
        launcher.creates.load(Ordering::SeqCst),
        1,
        "nothing relaunched"
    );
}

#[test]
fn t_s2_6_t_s2_9_child_boot_holds_replay_until_its_own_pane_and_source_bind_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::queue_io::input_owner::restart_gate;
    use crate::services::discord::recovery_engine::herdr_reader::reconnect_at_boot;
    use crate::services::discord::router::intake_dispatch::WRITER_HELD;
    use crate::services::discord::session_transition::UnplacedLease;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use crate::services::session_host::{
        surface_policy::{Relation, relation},
        thread_host,
    };
    use crate::services::tui_o::cutover::test_override;
    use poise::serenity_prelude::ChannelId;

    static WAKES: AtomicUsize = AtomicUsize::new(0);
    let fx = Fixture::new("thread-boot", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = launch(&fx, &launcher);
    let HostedRecord::Known(bound) = fx.record() else {
        panic!("launch missing")
    };
    let mut pending = bound.clone();
    pending.state = HostedState::Pending;
    let unplaced = HostedExecution {
        location: None,
        expected: None,
        ..pending.clone()
    };
    fx.store(&unplaced);
    let reset = || {
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(CHANNEL);
        thread_host::record_judged(CHANNEL, None);
    };
    let parent = CHANNEL + 1;
    let config = serde_json::from_value(json!({
        "server": {}, "cluster": {"instance_id": NODE},
        "agents": [{"id":"strategy", "name":"Strategy", "channels": {
            "claude": {"id": parent.to_string(), "runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(KEY): {"execution_node": NODE, "socket_path": fx.rig.socket(),
                "herdr_home":"/adk/herdr", "herdr_session": SESSION}},
            "channels": {(parent.to_string()): KEY}}}
    }))
    .unwrap();
    let _runtime = fx.rt.enter();
    let _registry = fx.rig.registry_on_this_thread();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let writer_boot = test_override::force_candidates(&[(parent, RuntimeHandoffKind::ClaudeTui)]);
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(CHANNEL);
    mock.allow_channel(parent);
    mock.name_channel(parent, "parent");
    mock.add_thread(CHANNEL, parent);
    mock.fail_channel(CHANNEL);
    let (ctx, server) = fx.rt.block_on(async {
        let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
        (discord_mock::serenity_context(proxy, gateway).await, server)
    });
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.token_hash = TOKEN.into();
    data.http.cached_serenity_ctx.set(ctx).unwrap();
    data.router_ports.owner_wake = |_, id| {
        assert_eq!(id.get(), CHANNEL);
        WAKES.fetch_add(1, Ordering::SeqCst);
    };
    WAKES.store(0, Ordering::SeqCst);
    reset();
    let held = || restart_gate::inflight("claude", TOKEN, CHANNEL);
    fx.rig.show_panes(&[]);
    let channel = ChannelId::new(CHANNEL);
    let busy = UnplacedLease::try_acquire(shared.as_ref(), channel).unwrap();
    assert_eq!(relation(CHANNEL), Relation::NotChild);
    assert!(reconnect_at_boot(&shared));
    assert!(mock.failed_channel_reads() > 0);
    assert_eq!(relation(CHANNEL), Relation::Unresolved);
    assert!(held());
    reconnect_restarted_herdr_with_shared(&shared, &shared.provider);
    assert!(held());
    assert_eq!(fx.record(), HostedRecord::Known(unplaced.clone()));
    assert_eq!(
        thread_host::current_execution_cached(CHANNEL),
        thread_host::Execution::Unknown
    );
    fx.rt.block_on(async {
        use crate::services::discord::queue_dispatch::persistence_context;
        let mailbox = shared.mailbox(channel);
        let context = persistence_context(&shared, &shared.provider, channel);
        mailbox.v2_ensure_channel(&context, channel).await.unwrap();
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let message = CHANNEL + 2;
                let item = serde_json::from_value(json!({
                    "author_id":7, "message_id":message, "channel_id":CHANNEL,
                    "source_message_ids":[message], "queued_generation":5,
                    "text":"held", "reply_context":null
                }))
                .unwrap();
                assert!(owner.enqueue_fixture(&item).unwrap());
                let front = owner.front().unwrap();
                assert!(owner.grant_front(&front)?);
                Ok(front)
            })
            .await
            .unwrap();
        let drive = super::super::owner_input::owner_drive(
            (mailbox.clone(), Some(fx.pool.clone())),
            (shared.provider.clone(), CHANNEL),
            Arc::new(|_| panic!("replayed while Pending")),
            Some(shared.clone()),
        );
        assert_eq!(
            (drive.handoff)(front.clone()).await,
            Err(WRITER_HELD.into())
        );
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                assert!(owner.take_held(front.1.message_id));
                assert!(!owner.front_outstanding());
                assert!(!owner.readiness_refused(front.1.message_id, None));
                let kept = owner.front().unwrap();
                assert_eq!(kept.0, front.0);
                assert_eq!(kept.1.message_id, front.1.message_id);
                assert_eq!(kept.1.source_message_ids, front.1.source_message_ids);
                assert_eq!(kept.1.queued_generation, front.1.queued_generation);
                Ok(())
            })
            .await
            .unwrap();
    });
    mock.heal_channel(CHANNEL);
    assert!(reconnect_at_boot(&shared));
    assert_eq!(relation(CHANNEL), Relation::Child { parent });
    drop(busy);
    {
        use crate::services::herdr_launch::unplaced::{
            ChannelPane, Resolution, Unplaced, resolve_unplaced,
        };
        let lease = UnplacedLease::try_acquire(shared.as_ref(), ChannelId::new(CHANNEL)).unwrap();
        let nonce = &pending.execution_nonce;
        launcher.panes.lock().unwrap().push(ChannelPane {
            pane_id: PANE.into(),
            label: format!("{}#{nonce}", fx.logical()),
            token: None,
            pristine: true,
            occupant: session_host::PaneOccupant::Provider {
                root: expected(nonce).root,
                root_started: std::time::UNIX_EPOCH,
                context: context_of(nonce),
            },
        });
        let endpoint = crate::services::turn_host::launch_endpoint(
            thread_host::recovery_policy(CHANNEL).0.unwrap(),
        );
        let resolve = |server| {
            let target = Unplaced {
                pool: &fx.pool,
                owner: &fx.owner,
                nonce,
                endpoint: server,
                host: launcher.clone(),
                quiet: Duration::ZERO,
                close_unrecorded: crate::services::discord::HERDR_OWNER_PORT.close_unrecorded,
            };
            fx.rt.block_on(resolve_unplaced(&lease, &target))
        };
        let mut foreign = endpoint.clone();
        foreign.socket_addr.push_str("-wrong");
        assert!(matches!(resolve(&foreign), Resolution::Held(_)));
        assert_eq!(fx.record(), HostedRecord::Known(unplaced));
        assert_eq!(resolve(&endpoint), Resolution::Adopted);
        assert_eq!(fx.record(), HostedRecord::Known(pending.clone()));
        assert!(held());
    }
    let pass = || reconnect_restarted_herdr_with_shared(&shared, &shared.provider);
    fx.rig.answer("session.snapshot", json!({"type":"ok"}));
    pass();
    assert_eq!(fx.record(), HostedRecord::Known(pending.clone()));
    assert!(!thread_host::runs_herdr(CHANNEL));
    assert!(held());
    fx.rig.show_panes(&[PANE]);
    pass();
    assert_eq!(fx.record(), HostedRecord::Known(bound));
    assert!(thread_host::runs_herdr(CHANNEL));
    assert_eq!(reconnect_counts().published, 1);
    assert!(!held());
    pass();
    assert_eq!(WAKES.load(Ordering::SeqCst), 1);
    reset();
    assert!(reconnect_at_boot(&shared));
    assert_eq!(
        thread_host::current_execution_cached(CHANNEL),
        thread_host::current_execution_cached(parent)
    );
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()).unwrap();
    assert_eq!(binding.session_id, Some(started.session));
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    assert_eq!(fx.rig.sends(), prompt_sends());
    assert_eq!(WAKES.load(Ordering::SeqCst), 1);
    reset();
    let mut foreign = pending.clone();
    foreign.owner.logical_key.push_str("-other");
    foreign.source_ref.logical_key = foreign.owner.logical_key.clone();
    let mut wrong_node = pending.clone();
    wrong_node.owner.owner_node.push_str("-other");
    let mut other_socket = pending.clone();
    other_socket
        .location
        .as_mut()
        .unwrap()
        .socket_addr
        .push_str("-other");
    let mut wrong_nonce = pending.clone();
    wrong_nonce.execution_nonce = NONCE.into();
    wrong_nonce.source_ref.execution_nonce = NONCE.into();
    wrong_nonce.expected.as_mut().unwrap().binding_nonce = NONCE.into();
    for wrong in [foreign, wrong_node, other_socket, wrong_nonce] {
        fx.store(&wrong);
        assert!(reconnect_at_boot(&shared));
        assert_eq!(fx.record(), HostedRecord::Known(wrong));
        assert!(!thread_host::runs_herdr(CHANNEL));
        assert!(!held());
    }
    fx.store(&pending);
    fx.rig.answer("session.snapshot", json!({"type":"ok"}));
    assert!(reconnect_at_boot(&shared));
    assert!(held());
    let restart = restart_gate::Gate::begin(&shared, channel).unwrap();
    drop(restart);
    assert!(held());
    assert_eq!(WAKES.load(Ordering::SeqCst), 1);
    fx.rig.show_panes(&[]);
    pass();
    assert_eq!(fx.row(), Some(HostedState::Retired));
    assert!(!held());
    pass();
    assert_eq!(WAKES.load(Ordering::SeqCst), 2);
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    assert_eq!(fx.rig.sends(), prompt_sends());
    reset();
    fx.rt.block_on(async {
        sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE channel_id = $1")
            .bind(CHANNEL.to_string())
            .execute(&fx.pool)
            .await
            .unwrap();
    });
    thread_host::record_judged(CHANNEL, Some(false));
    assert!(reconnect_at_boot(&shared));
    assert!(!held());
    assert_eq!(relation(CHANNEL), Relation::Child { parent });
    assert_eq!(
        thread_host::current_execution_cached(CHANNEL),
        thread_host::Execution::Tmux
    );
    thread_host::record_judged(CHANNEL, None);
    server.abort();
    drop(writer_boot);
}

/// The launched execution's own SessionStart(clear) Pending of `cleared`, as its hook logs it
/// before the cleared session's transcript exists; returns where that transcript goes.
pub(super) fn clear_pending(fx: &Fixture, cleared: &str) -> std::path::PathBuf {
    use crate::services::tui_prompt_dedupe::binding_events::{
        self, BindingCause, CauseSource, HookSignal, Proposal,
    };
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        fx.cwd.path(),
        cleared,
        None,
    )
    .unwrap();
    let text = path.display().to_string();
    let payload = json!({"source": "clear", "session_id": cleared, "transcript_path": text});
    let hook = HookSignal::from_payload_for_test("session_start", &payload);
    let proposal = Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: fx.logical(),
        session_id: Some(cleared),
        path: &text,
        replaced: None,
        cause: CauseSource::Hook(BindingCause::Clear),
        hook: Some(&hook),
    };
    session_host::with_tmux_source_authority(fx.logical(), |_| {
        binding_events::record_pending(&proposal).unwrap();
    });
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(fx.logical()) else {
        panic!("the launched execution has a nonce");
    };
    let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
        (name == "AGENTDESK_BINDING_CONTEXT").then(|| context_of(&nonce).into_os_string())
    })
    .encode()
    .unwrap();
    let cleared_start = Started {
        session: cleared.into(),
        path: path.clone(),
        envelope,
    };
    let _registry = fx.rig.registry_on_this_thread();
    assert_eq!(cleared_start.hook(fx, "SessionStart", &payload), 202);
    path
}
