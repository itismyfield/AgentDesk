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
fn reconnect_pass_is_shared_across_threads_and_isolated_between_fixtures_pg() {
    use crate::services::discord::recovery_engine::herdr_reader::{
        ReconnectFixture, local_reconnect_health,
    };
    use crate::services::tui_prompt_dedupe::release_herdr_execution;

    let fx = Fixture::new("reconnect-shared", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = launch(&fx, &launcher);
    let first = ReconnectFixture::default();
    let other = ReconnectFixture::default();
    let published = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(first.scope(|| restart_and_reconnect(&fx)), published);
    let install_registry = fx.rig.thread_installer(NODE, KEY, fx.rig.socket(), SESSION);
    let read = std::thread::spawn(move || {
        assert_eq!(first.scope(reconnect_counts), published);
        assert_eq!(other.scope(reconnect_counts), ReconnectCounts::default());
        assert_eq!(first.scope(local_reconnect_health), None);
        install_registry();
        let (counts, holds) = first.scope(local_reconnect_health).unwrap();
        assert_eq!(counts, published);
        assert!(holds.is_some());
        assert_eq!(
            other.scope(local_reconnect_health),
            Some((ReconnectCounts::default(), None))
        );
        (first, other)
    });
    let (first, other) = crate::test_support::wait::join_within(read, LIMIT);

    release_herdr_execution(fx.logical(), &nonce);
    fx.rig.restart_shell(&context_of(&nonce));
    let withheld = ReconnectCounts {
        channels: 1,
        withheld: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(other.scope(|| restart_and_reconnect(&fx)), withheld);
    assert_eq!(first.scope(reconnect_counts), published);
    assert!(
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
            .is_none()
    );
    assert!(second_turn(&fx, &launcher, &started).is_err());
    assert_eq!(fx.rig.sends().len(), 2);
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    release_herdr_execution(fx.logical(), &nonce);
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
