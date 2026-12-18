use super::*;

#[test]
fn terminal_commit_between_reservation_and_adoption_invalidates_episode_pin() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );
    let provider = ProviderKind::Claude;
    let mut reserved = super::inflight::InflightTurnState::new(
        provider.clone(),
        4_465_878,
        Some("terminal-race".to_string()),
        11,
        12,
        13,
        "terminal commit race".to_string(),
        Some("session-terminal-race".to_string()),
        Some("tmux-terminal-race".to_string()),
        Some("/tmp/terminal-race.jsonl".to_string()),
        None,
        0,
    );
    reserved.turn_nonce = Some("terminal-race-nonce".to_string());
    super::inflight::save_inflight_state(&reserved).expect("seed reserved episode");
    let reserved = super::inflight::load_inflight_state(&provider, reserved.channel_id)
        .expect("load reserved episode");
    let pin = super::inflight::InflightEpisodePin::from_state(&reserved);
    let identity = super::inflight::InflightTurnIdentity::from_state(&reserved);

    assert_eq!(
        super::inflight::commit_watcher_terminal_delivery_locked(
            &provider,
            reserved.channel_id,
            &identity,
            reserved.tmux_session_name.as_deref().expect("tmux session"),
            super::inflight::WatcherTerminalCommitPatch {
                full_response: "terminal".to_string(),
                last_offset: 8,
                last_watcher_relayed_offset: Some(8),
                last_watcher_relayed_generation_mtime_ns: None,
                ends_turn: true,
            },
        ),
        super::inflight::WatcherTerminalCommitOutcome::Committed,
    );

    let adoption = super::inflight::adopt_and_lock_inflight_episode(
        &reserved,
        &identity,
        &pin,
        reserved.turn_start_offset,
        None,
    );
    assert!(matches!(adoption, Err(outcome) if outcome.is_identity_mismatch_legacy()));
}

#[cfg(unix)]
#[test]
fn replacement_after_adoption_before_claim_is_untouched() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );
    if !crate::services::platform::tmux::is_available() {
        eprintln!("skipping post-adoption exact-episode test: tmux unavailable");
        return;
    }

    let provider = ProviderKind::Claude;
    let channel_id = 4_465_880_000_001_u64;
    let channel = ChannelId::new(channel_id);
    let tmux_session = format!("AgentDesk-claude-e2e4465-{}-cc", std::process::id());
    let created = crate::services::platform::tmux::create_session(&tmux_session, None, "sleep 60")
        .expect("create tmux session");
    assert!(created.status.success());
    crate::services::tmux_common::write_tmux_runtime_kind_marker(
        &tmux_session,
        RuntimeHandoffKind::ClaudeTui,
    )
    .expect("runtime marker");

    let output_path = tmp
        .path()
        .join("48fdb7f3-0000-4000-8000-000000004465.jsonl");
    std::fs::write(&output_path, vec![b'x'; 128]).expect("seed transcript");
    let mut episode_a = super::inflight::InflightTurnState::new(
        provider.clone(),
        channel_id,
        None,
        343_742_347,
        4_465_881,
        4_465_882,
        "post adoption guard".to_string(),
        Some("episode-a-session".to_string()),
        Some(tmux_session.clone()),
        Some(output_path.display().to_string()),
        None,
        0,
    );
    episode_a.turn_nonce = Some("episode-a-nonce".to_string());
    episode_a.set_relay_owner_kind(super::inflight::RelayOwnerKind::None);
    super::inflight::save_inflight_state(&episode_a).expect("seed episode A");
    let authoritative_a = super::inflight::load_inflight_state(&provider, channel_id)
        .expect("authoritative episode A");
    let reserved_pin = super::inflight::InflightEpisodePin::from_state(&authoritative_a);

    let reached = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let resume = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let _barrier = install_post_adoption_claim_barrier(PostAdoptionClaimBarrier {
        reached: reached.clone(),
        resume: resume.clone(),
    });
    let http = std::sync::Arc::new(serenity::Http::new("Bot test-token"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let shared = runtime.block_on(async { crate::services::discord::make_shared_data_for_tests() });
    let (result, replacement_before, replacement_token, replacement_watcher_cancel) = runtime
        .block_on(async {
            let replacement_token =
                std::sync::Arc::new(crate::services::provider::CancelToken::new());
            assert!(
                super::mailbox_try_start_turn(
                    &shared,
                    channel,
                    replacement_token.clone(),
                    UserId::new(episode_a.request_owner_user_id),
                    MessageId::new(episode_a.effective_finalizer_turn_id()),
                )
                .await
            );
            shared
                .restart
                .global_active
                .store(1, std::sync::atomic::Ordering::Relaxed);
            shared.turn_finalizer.register_start(
                super::turn_finalizer::TurnKey::new(
                    channel,
                    episode_a.effective_finalizer_turn_id(),
                    shared.restart.current_generation,
                ),
                provider.clone(),
                super::inflight::RelayOwnerKind::None,
                &shared,
            );
            assert!(
                !shared
                    .turn_finalizer
                    .has_live_watcher_pending(channel, shared.restart.current_generation,)
                    .await
            );
            {
                let mut core = shared.core.lock().await;
                core.sessions.insert(
                    channel,
                    DiscordSession {
                        session_id: Some("episode-b-session".to_string()),
                        memento_context_loaded: false,
                        selector_generation: 0,
                        memento_reflected: false,
                        current_path: Some("/episode-b/worktree".to_string()),
                        history: Vec::new(),
                        pending_uploads: Vec::new(),
                        cleared: false,
                        channel_id: Some(channel_id),
                        channel_name: Some("episode-b".to_string()),
                        category_name: None,
                        last_active: tokio::time::Instant::now(),
                        worktree: None,
                        born_generation: shared.restart.current_generation,
                    },
                );
            }
            let replacement_output = tmp
                .path()
                .join("58fdb7f3-0000-4000-8000-000000004465.jsonl");
            std::fs::write(&replacement_output, b"episode-b").expect("B output fixture");
            let replacement_binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: replacement_output.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("episode-b-session".to_string()),
                last_offset: 7,
                relay_last_offset: Some(5),
            };
            crate::services::tui_prompt_dedupe::register_rehydrated_tmux_runtime_binding(
                provider.as_str(),
                &tmux_session,
                channel_id,
                replacement_binding.clone(),
            );
            super::footer_view_reconciler::register_completion_footer_target_for_test(
                channel,
                MessageId::new(episode_a.current_msg_id),
                &provider,
            );
            let replacement_watcher_cancel =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            shared.tmux_watchers.insert(
                channel,
                TmuxWatcherHandle {
                    tmux_session_name: tmux_session.clone(),
                    output_path: replacement_output.display().to_string(),
                    paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    resume_offset: std::sync::Arc::new(std::sync::Mutex::new(None)),
                    cancel: replacement_watcher_cancel.clone(),
                    pause_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    turn_delivered: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    last_heartbeat_ts_ms: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(1)),
                },
            );
            let task = {
                let shared = shared.clone();
                let http = http.clone();
                let provider = provider.clone();
                let tmux_session = tmux_session.clone();
                tokio::spawn(async move {
                    rebind_inflight_for_channel(
                        &http,
                        &shared,
                        &provider,
                        channel_id,
                        Some(tmux_session),
                        ManualRebindOverrides::default(),
                        Some(&reserved_pin),
                    )
                    .await
                })
            };
            reached.wait().await;
            let mut episode_b = episode_a.clone();
            episode_b.session_id = Some("episode-b-session".to_string());
            episode_b.output_path = Some(replacement_output.display().to_string());
            episode_b.turn_nonce = Some("episode-b-nonce".to_string());
            super::inflight::save_inflight_state(&episode_b).expect("install episode B");
            let replacement_before = serde_json::to_value(
                super::inflight::load_inflight_state(&provider, channel_id)
                    .expect("episode B before claim"),
            )
            .expect("serialize B before");
            resume.wait().await;
            (
                task.await.expect("rebind task"),
                replacement_before,
                replacement_token,
                replacement_watcher_cancel,
            )
        });

    let _ = crate::services::platform::tmux::kill_session(&tmux_session, "#4465 test cleanup");
    assert!(matches!(result, Err(RebindError::InflightEpisodeChanged)));
    assert_eq!(shared.tmux_watchers.len(), 1, "B keeps its sole watcher");
    let watcher = shared
        .tmux_watchers
        .get(&channel)
        .expect("B watcher survives");
    assert!(std::sync::Arc::ptr_eq(
        &watcher.cancel,
        &replacement_watcher_cancel
    ));
    assert!(!replacement_watcher_cancel.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(
        serde_json::to_value(
            super::inflight::load_inflight_state(&provider, channel_id)
                .expect("episode B survives"),
        )
        .expect("serialize B after"),
        replacement_before,
        "episode B must be byte-semantic untouched"
    );
    let mailbox = runtime.block_on(super::mailbox_snapshot(&shared, channel));
    assert!(std::sync::Arc::ptr_eq(
        mailbox.cancel_token.as_ref().expect("B mailbox token"),
        &replacement_token,
    ));
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert!(
        shared
            .readopted_mailbox_turn_pin_for_test(&provider, channel_id)
            .is_none(),
        "rejected A must not leave a readoption ledger entry for B"
    );
    assert!(
        !runtime.block_on(
            shared
                .turn_finalizer
                .has_live_watcher_pending(channel, shared.restart.current_generation,)
        )
    );
    let core = runtime.block_on(shared.core.lock());
    let session = core.sessions.get(&channel).expect("B session survives");
    assert_eq!(session.session_id.as_deref(), Some("episode-b-session"));
    assert_eq!(session.current_path.as_deref(), Some("/episode-b/worktree"));
    drop(core);
    assert_eq!(
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&tmux_session),
        Some(crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: tmp
                .path()
                .join("58fdb7f3-0000-4000-8000-000000004465.jsonl")
                .display()
                .to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("episode-b-session".to_string()),
            last_offset: 7,
            relay_last_offset: Some(5),
        })
    );
    assert!(super::footer_view_reconciler::completion_footer_has_registered_target(channel));
    let _ = crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&tmux_session);
    let _ = super::footer_view_reconciler::note_footer_suppressed_for_message_takeover(
        channel,
        MessageId::new(episode_a.current_msg_id),
    );
}

// Watcher claims, and so Herdr admission, exist only on Unix.
#[cfg(all(test, unix))]
#[path = "herdr_withheld_tests.rs"]
mod herdr_withheld;
