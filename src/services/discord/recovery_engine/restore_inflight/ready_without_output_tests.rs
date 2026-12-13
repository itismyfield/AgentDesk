use super::ready_without_output_fixture_tests::Fixture;
use super::*;
use crate::services::discord::mailbox_snapshot;
use crate::services::session_host;

fn ready_fixture(channel: u64) -> Fixture {
    let root = tempfile::tempdir().expect("runtime root");
    let env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    Fixture::new(channel, root, env, make_shared_data_for_tests())
}

#[tokio::test(flavor = "current_thread")]
async fn partial_eof_delivers_only_unposted_response_and_releases_for_next_input() {
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for watcher_offset in [None, Some(19)] {
        let fixture = ready_fixture(5_071_801);
        let mut state = fixture.state.clone();
        state.last_watcher_relayed_offset = watcher_offset;
        fixture.claim().await;
        let expected = super::super::super::formatting::format_for_discord_with_provider(
            "unposted suffix",
            &ProviderKind::Claude,
        );
        let mut delivered = Vec::new();
        assert!(
            fixture
                .settle(&state, |text| {
                    assert!(
                        fixture.load().is_some(),
                        "obligation survives until transport completes"
                    );
                    delivered.push(text);
                    std::future::ready(RecoveryRelayOutcome::Delivered)
                },)
                .await
        );
        assert_eq!(
            delivered,
            vec![expected],
            "a positive prefix offset is not a terminal receipt"
        );
        assert!(fixture.load().is_none());
        let channel = ChannelId::new(state.channel_id);
        assert!(
            mailbox_snapshot(&fixture.shared, channel)
                .await
                .cancel_token
                .is_none()
        );
        let mut next = state;
        next.user_msg_id += 10;
        next.turn_nonce = Some("next-input".to_string());
        assert!(fixture.next_input_claims(&next).await);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn watcher_offset_at_eof_preserves_unsent_body_on_failed_delivery_then_retries() {
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut fixture = ready_fixture(5_071_802);
    fixture.state.response_sent_offset = 0;
    fixture.state.last_watcher_relayed_offset = Some(fixture.state.last_offset);
    fixture.claim().await;
    let expected = super::super::super::formatting::format_for_discord_with_provider(
        &fixture.state.full_response,
        &ProviderKind::Claude,
    );
    let mut attempts = Vec::new();
    for outcome in [
        RecoveryRelayOutcome::TransientFailure,
        RecoveryRelayOutcome::Delivered,
    ] {
        let state = fixture.load().expect("retryable obligation");
        assert!(
            fixture
                .settle(&state, |text| {
                    attempts.push(text);
                    std::future::ready(outcome)
                },)
                .await
        );
        if matches!(outcome, RecoveryRelayOutcome::TransientFailure) {
            let retained = fixture.load().expect("transient transport preserves row");
            assert_eq!(retained.full_response, fixture.state.full_response);
            assert!(!retained.terminal_delivery_completed());
            assert!(
                mailbox_snapshot(&fixture.shared, ChannelId::new(state.channel_id))
                    .await
                    .cancel_token
                    .is_some()
            );
        }
    }
    assert_eq!(attempts, vec![expected.clone(), expected]);
    assert!(fixture.load().is_none());
}

async fn claim_actor(fixture: &Fixture) -> (ChannelId, Arc<CancelToken>) {
    fixture.claim().await;
    let channel = ChannelId::new(fixture.state.channel_id);
    let snapshot = mailbox_snapshot(&fixture.shared, channel).await;
    (channel, snapshot.cancel_token.expect("captured actor"))
}

#[test]
fn terminal_error_round_trip_and_notice_ack_fences() {
    use crate::test_support::wait::{WAIT_CAP, join_within};

    let task = std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(verify_captured_quota_recovery());
        })
        .unwrap();
    join_within(task, WAIT_CAP);
}

async fn verify_captured_quota_recovery() {
    use super::super::completion_delivery::commit_captured_ready_delivery as commit;
    use RecoveryRelayOutcome::{Delivered, NoticeOnly, PermanentFailure, TransientFailure};
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut f = ready_fixture(5_071_907);
    let key = "tui_terminal_error";
    let error = serde_json::json!({"message":"Usage limit reached. Try again at Dec 13th, 2026 10:29 AM.","code":"usage_limit_exceeded"});
    f.state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    f.state.tui_terminal_kind =
        Some(crate::services::agent_protocol::NativeTerminalKind::Completed);
    f.state.turn_nonce = Some("quota-captured".into());
    f.state.current_msg_id = 0;
    f.state.full_response.clear();
    f.state.response_sent_offset = 0;
    let mut row = serde_json::to_value(&f.state).unwrap();
    row["provider"] = "codex".into();
    row[key] = error.clone();
    f.state = serde_json::from_value(row).unwrap();
    let (channel, old) = claim_actor(&f).await;
    let load = || f.load().unwrap();
    let first = load();
    assert_eq!(serde_json::to_value(&first).unwrap()[key], error);
    let mailbox = f.shared.mailbox(channel);
    let nonce = first.turn_nonce.clone();
    let next = Arc::new(CancelToken::from_persisted_turn_nonce(nonce));
    let owner = UserId::new(first.request_owner_user_id);
    let user = MessageId::new(first.user_msg_id);
    mailbox.restore_active_turn(next.clone(), owner, user).await;
    let notice = |state, actor, outcome| CapturedReadyDeliveryCommit {
        shared: f.shared.clone(),
        state,
        actor: Some(actor),
        quiet_restart_generation: None,
        delivery: CapturedRecoveryDelivery::without_anchor(outcome, true),
    };
    let ack = |payload| commit(&mailbox, payload);
    assert!(ack(notice(first.clone(), old, Delivered)).await.is_none());
    let discord =
        super::super::o_cut_recorder::start_thread(channel.get(), channel.get() + 100).await;
    let provider = ProviderKind::Codex;
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let blocked = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        let pending =
            relay_captured_recovery_terminal_notice(&blocked, &f.shared, &provider, &first, "");
        tokio::pin!(pending);
        let _connection = tokio::select! {
            result = listener.accept() => result.unwrap(),
            _ = &mut pending => panic!("first POST must still be pending"),
        };
        let skipped = relay_captured_recovery_terminal_notice(
            &discord.http,
            &f.shared,
            &provider,
            &first,
            "",
        )
        .await;
        assert_eq!(skipped.outcome, NoticeOnly);
        assert!(
            ack(CapturedReadyDeliveryCommit {
                delivery: skipped,
                ..notice(load(), next.clone(), Delivered)
            })
            .await
            .is_none()
        );
        assert!(discord.contents().is_empty());
        assert!(load().terminal_receipt.is_none());
    }
    for outcome in [PermanentFailure, TransientFailure] {
        assert!(ack(notice(load(), next.clone(), outcome)).await.is_none());
    }
    let successor = load();
    assert!(
        ack(CapturedReadyDeliveryCommit {
            delivery: Delivered.into(),
            ..notice(successor.clone(), next.clone(), Delivered)
        })
        .await
        .is_none()
    );
    assert!(
        ack(notice(first.clone(), next.clone(), Delivered))
            .await
            .is_none()
    );
    assert_eq!(load().save_generation, successor.save_generation);
    assert_eq!(load().tui_terminal_error, successor.tui_terminal_error);
    assert!(load().terminal_receipt.is_none());
    assert!(recovery_has_post_work_ready_evidence(&successor));
    let relay = |text: String| {
        let (http, shared, state, provider) = (&discord.http, &f.shared, &successor, &provider);
        async move {
            let delivery =
                relay_captured_recovery_terminal_notice(http, shared, provider, state, &text).await;
            shared
                .mailbox(channel)
                .restore_active_turn(
                    Arc::new(CancelToken::from_persisted_turn_nonce(
                        state.turn_nonce.clone(),
                    )),
                    owner,
                    user,
                )
                .await;
            delivery
        }
    };
    assert!(f.settle(&successor, relay).await);
    assert!(load().terminal_receipt.is_none());
    assert_eq!(load().save_generation, successor.save_generation);
    assert_eq!(discord.contents().len(), 1);
    let current = mailbox_snapshot(&f.shared, channel)
        .await
        .cancel_token
        .unwrap();
    let delivery = relay_captured_recovery_terminal_notice(
        &discord.http,
        &f.shared,
        &provider,
        &successor,
        "",
    )
    .await;
    let stale =
        relay_captured_recovery_terminal_notice(&discord.http, &f.shared, &provider, &first, "")
            .await;
    assert!(
        ack(CapturedReadyDeliveryCommit {
            delivery: stale,
            ..notice(first, current.clone(), Delivered)
        })
        .await
        .is_none()
    );
    assert_eq!(load().save_generation, successor.save_generation);
    ack(CapturedReadyDeliveryCommit {
        delivery,
        ..notice(load(), current, Delivered)
    })
    .await
    .unwrap();
    assert_eq!(discord.contents().len(), 1);
    assert!(discord.contents()[0].contains("2026-12-13 10:29:00 KST"));
    let kept = load();
    let stamp = kept.terminal_receipt.unwrap();
    assert_eq!(stamp.outcome, crate::db::turns::TerminalOutcome::Failed);
    assert_eq!(kept.response_sent_offset, f.state.response_sent_offset);
    assert!(!kept.terminal_delivery_committed);
    assert_eq!(serde_json::to_value(&kept).unwrap()[key], error);
    assert!(
        f.settle(&kept, |_| -> std::future::Ready<RecoveryRelayOutcome> {
            panic!("acknowledged notice sent twice")
        })
        .await
    );
    assert!(f.load().is_none());
    restore_quota_after_body_ack(&f, &discord, &kept).await;
}

async fn restore_quota_after_body_ack(
    f: &Fixture,
    discord: &super::super::o_cut_recorder::DiscordRecorder,
    kept: &inflight::InflightTurnState,
) {
    let provider = ProviderKind::Codex;
    let load = || f.load().unwrap();
    let mut later = f.state.clone();
    later.turn_nonce = Some("quota-after-body".into());
    later.user_msg_id += 1;
    later.channel_name = Some("quota-cdx".into());
    later.thread_id = Some(later.channel_id);
    later.logical_channel_id = Some(later.channel_id + 100);
    later.terminal_delivery_committed = true;
    later.terminal_receipt = Some(inflight::TerminalReceiptStamp {
        codex_quota_ack: None,
        outcome: crate::db::turns::TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    });
    inflight::save_inflight_state(&later).unwrap();
    let before = serde_json::to_value(load()).unwrap();
    assert!(
        !settle_ready_without_output_for_actor(
            &f.shared,
            &provider,
            kept,
            None,
            |_| -> std::future::Ready<RecoveryRelayOutcome> {
                panic!("stale episode tried to publish")
            }
        )
        .await
    );
    assert_eq!(serde_json::to_value(load()).unwrap(), before);
    let restore_bot = |allowed| async move {
        let mut shared = make_shared_data_for_tests();
        let runtime = Arc::get_mut(&mut shared).unwrap();
        Arc::get_mut(&mut runtime.engine).unwrap().provider = ProviderKind::Codex;
        runtime.runtime_ports.load_restart_report = |_, _| Default::default();
        runtime.restart.current_generation = super::super::runtime_store::process_generation();
        {
            let mut settings = shared.settings.write().await;
            settings.provider = ProviderKind::Codex;
            settings.allowed_channel_ids = vec![allowed];
        }
        restore_inflight_turns(&discord.http, &shared, &ProviderKind::Codex).await;
    };
    restore_bot(later.channel_id).await;
    assert_eq!(serde_json::to_value(load()).unwrap(), before);
    assert_eq!(discord.contents().len(), 1);
    restore_bot(later.logical_channel_id.unwrap()).await;
    assert!(f.load().is_none());
    assert_eq!(discord.contents().len(), 2);
    #[cfg(unix)]
    assert!(
        discord
            .calls()
            .last()
            .unwrap()
            .route
            .contains(&format!("/channels/{}/messages", later.channel_id))
    );
    assert_eq!(
        discord.calls().last().unwrap().reply_to,
        Some(later.user_msg_id.to_string())
    );

    #[cfg(unix)]
    {
        use super::super::runtime_store::{
            allocate_and_publish_process_generation_for_tests, load_generation,
        };
        use crate::domain::lifecycle::InflightRestartMode::{DrainRestart, HotSwapHandoff};
        let _old_boot = allocate_and_publish_process_generation_for_tests(true);
        later.born_generation = load_generation();
        assert_ne!(later.born_generation, 0);
        later.turn_nonce = Some("quota-across-drain".into());
        later.user_msg_id += 1;
        later.terminal_delivery_committed = false;
        later.terminal_receipt = None;
        inflight::save_inflight_state(&later).unwrap();

        assert!(load().owes_quota_notice());
        let before_mark = serde_json::to_value(load()).unwrap();
        let mark = inflight::mark_restart_mode_blocking(provider, DrainRestart).await;
        assert_eq!(mark.skipped_receipt, [later.channel_id]);
        assert_eq!(serde_json::to_value(load()).unwrap(), before_mark);

        later.set_restart_mode(HotSwapHandoff);
        inflight::save_inflight_state(&later).unwrap();
        let hot_swap = serde_json::to_value(load()).unwrap();
        let _new_boot = allocate_and_publish_process_generation_for_tests(true);
        assert!(load_generation() > later.born_generation);
        let allowed = later.logical_channel_id.unwrap();
        restore_bot(allowed).await;
        assert_eq!(serde_json::to_value(load()).unwrap(), hot_swap);
        assert_eq!(discord.contents().len(), 2);

        later.restart_mode = Some(DrainRestart);
        inflight::save_inflight_state(&later).unwrap();
        assert_eq!(load().restart_mode, Some(DrainRestart));
        restore_bot(allowed).await;
        assert!(
            f.load().is_none(),
            "the prior drain must not strand the quota notice"
        );
        assert_eq!(discord.contents().len(), 3);
        assert!(discord.contents()[2].contains("2026-12-13 10:29:00 KST"));
        assert_eq!(
            discord.calls().last().unwrap().reply_to,
            Some(later.user_msg_id.to_string())
        );
        restore_bot(allowed).await;
        assert_eq!(discord.contents().len(), 3);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn captured_live_partial_eof_preserves_failures_then_commits_and_clears_current_generation() {
    verify_live_captured_commit(false).await;
    #[cfg(unix)]
    verify_live_captured_commit(true).await;
}

async fn verify_live_captured_commit(adopt_v2: bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    crate::services::discord::runtime_store::set_process_generation_for_tests(Some(5_071_900));
    let mut fixture = Fixture::with_root(5_071_806, root.path(), make_shared_data_for_tests());
    fixture.state.born_generation = 5_071_900;
    let (channel, actor) = claim_actor(&fixture).await;
    if adopt_v2 {
        fixture
            .shared
            .mailbox(channel)
            .v2_adopt(
                root.path().join("runtime/v2-captured.json"),
                "claude/captured".into(),
            )
            .await
            .expect("the V2 owner must adopt before captured delivery");
    }
    for outcome in [
        RecoveryRelayOutcome::TransientFailure,
        RecoveryRelayOutcome::PermanentFailure,
        RecoveryRelayOutcome::Delivered,
    ] {
        let state = fixture.load().expect("live obligation");
        assert!(
            settle_ready_without_output_for_actor(
                &fixture.shared,
                &ProviderKind::Claude,
                &state,
                Some(&actor),
                |_| std::future::ready(outcome),
            )
            .await
        );
        if !matches!(outcome, RecoveryRelayOutcome::Delivered) {
            let retained = fixture
                .load()
                .expect("failed transport must preserve current row");
            assert!(!retained.terminal_delivery_completed());
            assert_eq!(retained.full_response, state.full_response);
            assert_eq!(
                retained.recovery_relay_attempts,
                state.recovery_relay_attempts + 1
            );
        }
    }
    assert!(
        fixture.load().is_none(),
        "captured live completion must not use reconcile's current-generation veto"
    );
    assert!(
        mailbox_snapshot(&fixture.shared, channel)
            .await
            .cancel_token
            .is_none()
    );
    crate::services::discord::runtime_store::set_process_generation_for_tests(None);
}

#[tokio::test(flavor = "current_thread")]
async fn committed_partial_cas_cannot_clear_successor_inserted_during_finalizer_await() {
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut fixture = ready_fixture(5_071_815);
    fixture.state.turn_nonce = None;
    let (channel, original) = claim_actor(&fixture).await;
    let mut committed = fixture.load().expect("A row");
    committed.terminal_delivery_committed = true;
    committed.response_sent_offset = committed.full_response.len();
    assert_eq!(
        inflight::save_inflight_state_if_identity_unchanged(
            &mut committed,
            "partial test confirmed transport"
        ),
        inflight::GuardedSaveOutcome::Saved
    );
    let mut snapshot =
        super::super::super::turn_finalizer::SyntheticClaimSnapshot::from_row(&committed);
    snapshot.recovery_actor = Some(Arc::downgrade(&original));
    let mut successor = committed.clone();
    successor.current_msg_id += 1;
    successor.full_response.push_str(" successor body");
    successor.terminal_delivery_committed = false;
    let mut expected = None;
    retire_captured_ready_response(
        &fixture.shared,
        &ProviderKind::Claude,
        &committed,
        snapshot,
        |snapshot| async {
            let outcome = finish_recovered_turn_mailbox_for_captured_state(
                &fixture.shared,
                &ProviderKind::Claude,
                &committed,
                snapshot,
            )
            .await;
            assert!(matches!(
                outcome,
                Some(
                    super::super::super::turn_finalizer::FinalizeOutcome::Finalized {
                        removed_token: Some(_),
                        ..
                    }
                )
            ));
            inflight::save_inflight_state(&successor).expect("B row after CAS and finalizer");
            assert!(
                super::super::reregister_active_turn_from_inflight(&fixture.shared, &successor)
                    .await
            );
            expected =
                Some(serde_json::to_value(fixture.load().expect("B row")).expect("B snapshot"));
            outcome
        },
    )
    .await;
    assert_eq!(
        Some(
            serde_json::to_value(fixture.load().expect("B survives stale row retirement"))
                .expect("remaining snapshot")
        ),
        expected
    );
    let actor = mailbox_snapshot(&fixture.shared, channel)
        .await
        .cancel_token
        .expect("B actor");
    assert!(!Arc::ptr_eq(&actor, &original));
}

#[tokio::test(flavor = "current_thread")]
async fn partial_eof_actual_fallback_uses_own_anchor_snapshot_and_refuses_foreign_writes() {
    use crate::services::discord::formatting::ReplaceLongMessageOutcome;
    use crate::services::discord::recovery_paths::controller_cutover::{
        deliver_recovery_replace_via_controller, tests::RecoveryFakeGateway,
    };
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for successor_stage in 0..6 {
        let mut fixture = ready_fixture(5_072_820 + successor_stage);
        fixture.state.turn_nonce = (successor_stage == 5).then(|| "same-nonce".to_string());
        let (channel, actor) = claim_actor(&fixture).await;
        let state = fixture.load().expect("captured A");
        let context = RecoveryDeliveryContext::from_state(
            &fixture.shared,
            &ProviderKind::Claude,
            &state,
            None,
            fixture.shared.restart.current_generation,
        )
        .expect("context")
        .capture_anchor_updates(&state);
        let gateway = RecoveryFakeGateway::new(
            ReplaceLongMessageOutcome::SentFallbackAfterEditFailure {
                edit_error: "404 stale anchor".to_string(),
                replacement_anchor: Some(MessageId::new(5_072_920 + successor_stage)),
            },
            true,
        );
        let replacement_actor = Arc::new(CancelToken::from_persisted_turn_nonce(
            state.turn_nonce.clone(),
        ));
        let gateway = if successor_stage == 3 {
            let shared = fixture.shared.clone();
            let replacement = replacement_actor.clone();
            let user = MessageId::new(state.effective_finalizer_turn_id());
            let owner = UserId::new(state.request_owner_user_id);
            gateway.before_replace_returns(move || {
                Box::pin(async move {
                    // Only the in-memory actor changes during the transport await.
                    // The durable row, including save generation, remains untouched.
                    shared
                        .mailbox(channel)
                        .restore_active_turn(replacement, owner, user)
                        .await;
                })
            })
        } else {
            gateway
        };
        let row_path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().expect("runtime root"),
            &ProviderKind::Claude,
            state.channel_id,
        );
        let original_bytes = std::fs::read(&row_path).expect("original durable bytes");
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let mut expected_successor =
            (successor_stage == 3).then(|| serde_json::to_value(&state).expect("unchanged row"));
        let transport_returned = std::cell::Cell::new(false);
        let mut settlement = Box::pin(settle_ready_without_output_for_actor(
            &fixture.shared,
            &ProviderKind::Claude,
            &state,
            Some(&actor),
            |text| {
                let fixture = &fixture;
                let gateway = &gateway;
                let http = &http;
                let state = &state;
                let context = &context;
                let expected_successor = &mut expected_successor;
                let transport_returned = &transport_returned;
                async move {
                    if successor_stage == 1 {
                        let mut successor = fixture.load().expect("before transport");
                        successor.full_response.push_str(" B before bind");
                        inflight::save_inflight_state(&successor)
                            .expect("foreign write before own anchor bind");
                        *expected_successor = Some(
                            serde_json::to_value(fixture.load().expect("B")).expect("B snapshot"),
                        );
                    }
                    let outcome = deliver_recovery_replace_via_controller(
                        gateway,
                        &fixture.shared,
                        &ProviderKind::Claude,
                        http,
                        channel,
                        MessageId::new(state.current_msg_id),
                        &text,
                        Some(context),
                        None,
                    )
                    .await;
                    assert!(matches!(outcome, RecoveryRelayOutcome::Delivered));
                    let pending_anchor = context.pending_anchor_after_delivery();
                    assert!(
                        pending_anchor.is_some(),
                        "confirmed fallback waits for actor-validated binding"
                    );
                    let current = fixture.load().expect("row untouched by transport callback");
                    assert_eq!(current.current_msg_id, state.current_msg_id);
                    if successor_stage != 1 {
                        assert_eq!(current.save_generation, state.save_generation);
                    }
                    if successor_stage == 2 {
                        let mut successor = fixture.load().expect("after confirmed fallback");
                        successor.full_response.push_str(" B after receipt");
                        inflight::save_inflight_state(&successor)
                            .expect("foreign write before actor-validated bind");
                        *expected_successor = Some(
                            serde_json::to_value(fixture.load().expect("B")).expect("B snapshot"),
                        );
                    }
                    transport_returned.set(true);
                    CapturedRecoveryDelivery {
                        outcome,
                        pending_anchor,
                        codex_quota_ack: None,
                        body_withheld: false,
                    }
                }
            },
        ));
        let mut adopted_bytes = None;
        if successor_stage >= 4 {
            // Poll A through the real fallback POST, then leave it suspended at
            // the mailbox response. Queue B behind A's request and let the actor
            // run both requests before polling A again. The former Snapshot
            // request left B able to adopt the untouched row before A's writes.
            for _ in 0..8 {
                let polled =
                    std::future::poll_fn(|cx| std::task::Poll::Ready(settlement.as_mut().poll(cx)))
                        .await;
                assert!(polled.is_pending(), "settlement must await its mailbox");
                if transport_returned.get() {
                    break;
                }
                mailbox_snapshot(&fixture.shared, channel).await;
            }
            assert!(transport_returned.get(), "actual fallback POST completed");
            fixture
                .shared
                .mailbox(channel)
                .restore_active_turn(
                    replacement_actor.clone(),
                    UserId::new(state.request_owner_user_id),
                    MessageId::new(state.effective_finalizer_turn_id()),
                )
                .await;
            adopted_bytes = Some(std::fs::read(&row_path).expect("row adopted by B"));
        }
        assert!(settlement.await);
        if let Some(adopted) = adopted_bytes {
            assert_eq!(
                std::fs::read(&row_path).expect("B row after A resumes"),
                adopted,
                "actor A must never bind or commit after B has adopted the row"
            );
            expected_successor = Some(serde_json::from_slice(&adopted).expect("B row"));
        }
        assert_eq!(
            gateway.replacements.lock().expect("transport calls").len(),
            1
        );
        if successor_stage == 0 {
            assert!(
                fixture.load().is_none(),
                "own fallback bind must not strand delivered A"
            );
            assert!(
                mailbox_snapshot(&fixture.shared, channel)
                    .await
                    .cancel_token
                    .is_none()
            );
        } else {
            assert_eq!(
                Some(serde_json::to_value(fixture.load().expect("B survives")).expect("remaining")),
                expected_successor
            );
            let surviving = mailbox_snapshot(&fixture.shared, channel)
                .await
                .cancel_token
                .expect("active actor remains");
            if successor_stage >= 3 {
                assert!(Arc::ptr_eq(&surviving, &replacement_actor));
                if successor_stage == 3 {
                    assert_eq!(
                        std::fs::read(&row_path).expect("surviving bytes"),
                        original_bytes,
                        "actor-only handoff must not bind the old fallback anchor into B's adopted row"
                    );
                }
            } else {
                assert!(Arc::ptr_eq(&surviving, &actor));
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn ready_eof_exact_fallback_receipt_skips_retransport_before_terminal_mirror() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::codex_tui::session as codex_session;
    use crate::services::discord::recovery_paths::controller_cutover::{
        deliver_recovery_replace_via_controller, tests::RecoveryFakeGateway,
    };
    use crate::services::discord::{
        formatting::ReplaceLongMessageOutcome, outbound::delivery_record as dr,
    };
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for provider in [ProviderKind::Codex, ProviderKind::Claude] {
        for case in [
            "exact",
            "historical",
            "frontier_only",
            "missing_fd",
            "replaced_fd",
            "cold_exact",
            "cold_historical",
            "cold_frontier_only",
            "cold_missing_fd",
            "cold_replaced_fd",
        ] {
            let cold_start = case.starts_with("cold_");
            let proof = case.strip_prefix("cold_").unwrap_or(case);
            if provider == ProviderKind::Codex && matches!(proof, "missing_fd" | "replaced_fd") {
                continue;
            }
            let runtime_kind = if provider == ProviderKind::Codex {
                RuntimeHandoffKind::CodexTui
            } else {
                RuntimeHandoffKind::ClaudeTui
            };
            let mut fixture = ready_fixture(5_073_120);
            fixture.state.provider = provider.as_str().into();
            fixture.state.runtime_kind = Some(runtime_kind);
            fixture.state.turn_nonce = Some("ready-receipt-episode".into());
            fixture.state.response_sent_offset = 0;
            fixture.state.full_response = "the terminal answer already POSTed by A".into();
            let tmux = fixture.state.tmux_session_name.clone().unwrap();
            if provider == ProviderKind::Claude {
                fixture.state.session_id = None;
                let native = concat!(
                    "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"the terminal answer already POSTed by A\"}]}}\n",
                    "{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"stopReason\":\"end_turn\"}\n",
                );
                std::fs::write(fixture.state.output_path.as_ref().unwrap(), native).unwrap();
                fixture.state.last_offset = native.len() as u64;
            }
            let session = fixture.state.session_id.clone();
            let path = std::fs::canonicalize(fixture.state.output_path.as_ref().unwrap()).unwrap();
            fixture.state.output_path = Some(path.display().to_string());
            std::fs::write(
                session_host::session_temp_path(&tmux, "generation"),
                b"ready-receipt",
            )
            .unwrap();
            fixture.state.tui_terminal_generation_mtime_ns =
                Some(dr::current_generation_mtime_ns(&tmux));
            if provider == ProviderKind::Codex {
                codex_session::write_codex_tui_rollout_marker_with_start_offset(
                    &tmux,
                    &path,
                    session.as_deref(),
                    Some(0),
                )
                .unwrap();
            } else {
                use std::os::unix::fs::MetadataExt;
                let metadata = std::fs::metadata(&path).unwrap();
                fixture.state.tui_terminal_source_file_identity =
                    Some((metadata.dev(), metadata.ino()));
                if proof == "missing_fd" {
                    fixture.state.tui_terminal_source_file_identity = None;
                } else if proof == "replaced_fd" {
                    let replacement = path.with_extension("replacement");
                    std::fs::copy(&path, &replacement).unwrap();
                    std::fs::rename(replacement, &path).unwrap();
                }
            }
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                &tmux,
                crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                    runtime_kind,
                    output_path: path.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: session,
                    last_offset: fixture.state.last_offset,
                    relay_last_offset: None,
                },
            );
            fixture.claim().await;
            let state = fixture.load().unwrap();
            let channel = ChannelId::new(state.channel_id);
            let fallback_anchor = 5_073_121;
            let source = dr::ExactJsonlSourceIdentity {
                provider: state.provider.clone(),
                tmux_session_name: tmux.clone(),
                turn_nonce: state.turn_nonce.clone().unwrap(),
                range: (0, state.last_offset),
                generation_mtime_ns: dr::current_generation_mtime_ns(&tmux),
                offset_authority_channel_id: state.delivery_record_owner_channel_id(),
                delivery_channel_id: state.channel_id,
            };
            match proof {
                "exact" | "missing_fd" | "replaced_fd" => {
                    dr::record_current_pinned_delivery(&source, fallback_anchor).unwrap()
                }
                "historical" => {
                    dr::record_historical_pinned_delivery(&source, fallback_anchor).unwrap()
                }
                _ => dr::write_delivered_frontier(
                    &provider,
                    source.offset_authority_channel_id,
                    &tmux,
                    dr::DeliveredCommit {
                        range: source.range,
                        generation_mtime_ns: source.generation_mtime_ns,
                        attempts: 0,
                        panel_msg_id: Some(fallback_anchor),
                        panel_channel_id: Some(state.channel_id),
                    },
                )
                .unwrap(),
            }
            assert_eq!(
                dr::confirmed_delivery_receipt_exists(&provider, channel, fallback_anchor, &source),
                proof != "frontier_only"
            );
            if cold_start {
                assert!(crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&tmux));
                assert!(
                    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&tmux)
                        .is_none()
                );
                let captured = inflight::CodexRange::new(
                    inflight::InflightTurnIdentity::from_state(&state),
                    state.full_response.clone(),
                    path.display().to_string(),
                    state.session_id.clone().unwrap_or_default(),
                    source.clone(),
                    state.tui_terminal_source_file_identity,
                );
                assert!(
                    !matches!(captured.revalidated_source(&state), Ok(Some(_))),
                    "a stored receipt must not authorize a new unbound publication"
                );
            }
            assert!(!state.terminal_delivery_committed);
            assert_ne!(
                state.current_msg_id, fallback_anchor,
                "crash retained the failed original anchor"
            );
            let gateway = RecoveryFakeGateway::new(
                ReplaceLongMessageOutcome::SentFallbackAfterEditFailure {
                    edit_error: "original edit fails again".into(),
                    replacement_anchor: Some(MessageId::new(fallback_anchor + 1)),
                },
                true,
            );
            let http = Arc::new(serenity::Http::new("Bot test-token"));
            let context = RecoveryDeliveryContext::from_state(
                &fixture.shared,
                &provider,
                &state,
                None,
                fixture.shared.restart.current_generation,
            )
            .map(|context| context.capture_anchor_updates(&state));
            assert!(
                fixture
                    .settle(&state, |text| {
                        let gateway = &gateway;
                        let shared = &fixture.shared;
                        let http = &http;
                        let context = context.as_ref();
                        let state = &state;
                        let provider = &provider;
                        async move {
                            let outcome = deliver_recovery_replace_via_controller(
                                gateway,
                                shared,
                                provider,
                                http,
                                channel,
                                MessageId::new(state.current_msg_id),
                                &text,
                                context,
                                None,
                            )
                            .await;
                            CapturedRecoveryDelivery {
                                outcome,
                                pending_anchor: context.and_then(
                                    RecoveryDeliveryContext::pending_anchor_after_delivery,
                                ),
                                codex_quota_ack: None,
                                body_withheld: false,
                            }
                        }
                    })
                    .await
            );
            assert_eq!(
                gateway.replacements.lock().unwrap().len(),
                usize::from(!matches!(proof, "exact" | "historical")),
                "{provider:?}/{case}: only an exact receipt with the original source proof suppresses transport"
            );
            if cold_start {
                assert!(
                    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&tmux)
                        .is_none(),
                    "consuming a receipt must not recreate publication authority"
                );
            }
            let remaining = fixture.load();
            assert!(
                remaining.is_none(),
                "{provider:?}/{case}: row remains after delivery: {:?}",
                remaining.as_ref().map(|row| (
                    row.current_msg_id,
                    row.save_generation,
                    row.terminal_delivery_committed,
                    row.response_sent_offset
                ))
            );
            assert!(
                mailbox_snapshot(&fixture.shared, channel)
                    .await
                    .cancel_token
                    .is_none(),
                "{provider:?}/{case}: original actor remains after delivery"
            );
            let mut next = state;
            next.user_msg_id += 10;
            next.turn_nonce = Some("next-input".into());
            assert!(fixture.next_input_claims(&next).await);
        }
    }
}
