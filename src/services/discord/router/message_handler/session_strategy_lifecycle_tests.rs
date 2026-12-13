use super::*;
use crate::services::session_host;

#[test]
fn herdr_restart_classifies_reconnect_without_restore_banner() {
    use crate::services::discord::placeholder_live_events::PlaceholderLiveEvents;
    use crate::services::discord::router::turn_start::planned_session_strategy_event;
    use crate::services::discord::turn_bridge::process_resumed_event;
    use crate::services::observability::turn_lifecycle::TurnEvent;

    let selected = "provider-session-123";
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        for activity in ["idle", "busy"] {
            let events = PlaceholderLiveEvents::default();
            let channel = serenity::ChannelId::new(3_654);
            let render = |event: Option<&TurnEvent>| {
                if let Some(event) = event {
                    events.set_session_panel_lifecycle_event(
                        channel,
                        None,
                        event.meta().kind,
                        &event.details_json_for_test(),
                    );
                }
                events.claim_session_banner_line(channel, &provider)
            };
            let selected_event =
                planned_session_strategy_event(true, Some(selected), "selector_loaded", None);
            assert!(
                render(selected_event.as_ref()).is_none(),
                "{provider:?} {activity}: selector on the reconnected execution must not produce a banner"
            );
            assert!(selected_event.is_none());
            let banner = render(Some(&process_resumed_event(selected)))
                .expect("confirmed successor resume produces the existing banner");
            assert!(banner.contains("기존 세션 복원"));
            assert!(
                events
                    .claim_session_banner_line(channel, &provider)
                    .is_none()
            );
        }
    }
}

// #3208 (A): when the prior turn is genuinely in-flight (authoritative JSONL
// Streaming/UserSubmitted), the follow-up classifier flags a busy diagnostic
// with `previous_tui_turn_still_running=true`. The intake layer routes this to
// the queue-defer path WITHOUT entering the 45s readiness poll (gated on
// `transcript_turn_state.is_busy()`), so no readiness-timeout error surfaces.
#[cfg(unix)]
#[test]
fn claude_busy_followup_defers_to_queue_without_readiness_poll() {
    for busy in [
        crate::services::tui_turn_state::TuiTurnState::Streaming,
        crate::services::tui_turn_state::TuiTurnState::UserSubmitted,
    ] {
        assert!(
            busy.is_busy(),
            "{busy:?} must be the gate that skips the 45s readiness poll"
        );
        let snapshot = HostedTuiPromptReadinessSnapshot::jsonl_authoritative(true);
        let diagnostic = classify_claude_tui_followup_submission(
            &snapshot,
            "attached",
            None,
            "missing",
            busy,
            "AgentDesk-claude-adk-cc",
        )
        .expect("busy turn must yield a defer diagnostic");
        assert!(
            diagnostic.previous_tui_turn_still_running,
            "genuine busy turn must mark previous_tui_turn_still_running"
        );
        assert_eq!(diagnostic.transcript_turn_state, busy);
    }
}

#[cfg(unix)]
#[test]
fn verified_codex_queued_followup_waits_before_dequeue_with_unknown_permission() {
    use crate::services::tui_prompt_dedupe::{
        self as dedupe, binding_context::PreparedIncarnation,
    };
    crate::services::discord::install_codex_absence_reader();
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _state_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (root, _env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    dedupe::reset_state_for_tests();
    // Host and composer admission are ready; only the source permission may hold the queue.
    let _ready = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_TEST_CODEX_PROMOTE_READY",
        std::ffi::OsStr::new("1"),
    );
    let channel = serenity::ChannelId::new(584_531);
    let provider = ProviderKind::Codex;
    let name = "verified-followup-queue";
    let tmux = provider.build_tmux_session_name(name);
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        &tmux,
        Some(channel.get()),
        None,
        false,
        Some(root.path().join("sessions")),
        (None, Some("verified".to_owned())),
    )
    .unwrap();
    let nonce_path = session_host::session_temp_path(&tmux, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&nonce_path).parent().unwrap()).unwrap();
    std::fs::write(&nonce_path, &prepared.context.execution_nonce).unwrap();
    dedupe::register_tmux_channel(&tmux, channel.get());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared.core.lock().await.sessions.insert(
            channel,
            DiscordSession {
                session_id: None,
                memento_context_loaded: false,
                memento_reflected: false,
                current_path: None,
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel.get()),
                channel_name: Some(name.to_owned()),
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: 0,
            },
        );
        let queued = build_race_requeued_intervention(
            serenity::UserId::new(584_531_001),
            serenity::MessageId::new(584_531_002),
            "keep queued until source permission is known",
            false,
            None,
            false,
            false,
            Vec::new(),
        );
        let persistence =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel);
        shared
            .mailbox(channel)
            .replace_queue(vec![queued], persistence)
            .await;
        let before = crate::services::discord::mailbox_snapshot(&shared, channel).await;
        assert!(hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
        assert!(hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
        let after = crate::services::discord::mailbox_snapshot(&shared, channel).await;
        assert_eq!(after.intervention_queue.len(), 1);
        assert_eq!(
            after.intervention_queue[0].message_id,
            before.intervention_queue[0].message_id
        );
        assert_eq!(
            after.intervention_queue[0].text,
            before.intervention_queue[0].text
        );
        dedupe::reset_state_for_tests();
        std::fs::remove_file(&nonce_path).unwrap();
        assert!(!hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
        std::fs::write(&nonce_path, &prepared.context.execution_nonce).unwrap();
        dedupe::register_tmux_channel(&tmux, channel.get());
        assert!(hosted_tui_promote_readiness_blocked(&shared, &provider, channel).await);
    });
    dedupe::reset_state_for_tests();
}

#[cfg(unix)]
#[path = "s1_entry_tests.rs"]
mod s1_entry_tests;
