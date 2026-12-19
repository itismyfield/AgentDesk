use super::*;

const UNTIMED: u64 = 1_479_671_399_000_125;
const NEUTRAL_NOTICE: &str = "ℹ️ 이전 실행은 종료됐거나 입력 가능한 상태지만, 이전 요청의 완료 여부는 확인하지 못했습니다. 요청을 자동으로 다시 실행하지는 않았습니다.";

/// A row whose input time does not parse settles with just the neutral notice.
#[test]
fn a_row_without_its_input_time_ends_with_the_neutral_notice_pg() {
    let path = concat!(
        module_path!(),
        "::a_row_without_its_input_time_ends_with_the_neutral_notice_pg"
    );
    in_child(
        path,
        UNTIMED,
        ProviderKind::Claude,
        Owner::Legacy,
        |rig| async move {
            let run = Run::start(&rig, ProviderKind::Claude, UNTIMED).await;
            append(&run.source, &terminal(&ProviderKind::Claude, &run.row));
            let path = inflight::inflight_state_path(
                &inflight::inflight_runtime_root().unwrap(),
                &run.provider,
                run.channel.get(),
            );
            let mut json: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(json["full_response"], PARTIAL, "the row saved a partial");
            json["started_at"] = "not a time".into();
            std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
            run.relay.set(|pane| pane.screen = Some(READY.into()));
            let (taken, _reset) = run.sentinel().await;
            run.pass().await;
            assert_ended(&run, NEUTRAL_NOTICE, &taken).await;
            assert_eq!(run.mock.delivered_texts(), [NEUTRAL_NOTICE]);
            assert_eq!(run.mock.post_count(UNTIMED, NEUTRAL_NOTICE), 1);
            run.close().await;
        },
    );
}

#[test]
fn live_row_end_retries_settlement_without_reposting_after_a_save_pg() {
    use crate::services::discord::turn_finalizer::{
        FinalizeContext, FinalizeOutcome, SyntheticClaimSnapshot, TerminalEvent, TurnKey,
    };
    use crate::services::provider::CancelToken;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
    use std::sync::atomic::AtomicUsize;

    const CHANNEL: u64 = 1_479_671_399_000_134;
    const NOTICE: &str = "⚠️ 공급자 프로세스가 종료되어 진행 중이던 응답을 이어붙이지 못했습니다.";
    in_child(
        concat!(
            module_path!(),
            "::live_row_end_retries_settlement_without_reposting_after_a_save_pg"
        ),
        CHANNEL,
        ProviderKind::Claude,
        Owner::Legacy,
        |rig| async move {
            let run = Run::start(&rig, ProviderKind::Claude, CHANNEL).await;
            let mut row = run.durable().unwrap();
            row.born_generation = CURRENT;
            row.restart_mode = None;
            row.current_msg_id = 0;
            row.hosted_execution_nonce = Some(herdr::EXECUTION.into());
            let dispatch = "k06-herdr-captured-dispatch";
            row.dispatch_id = Some(dispatch.into());
            inflight::save_inflight_state(&row).unwrap();
            let token = Arc::new(CancelToken::from_persisted_turn_nonce(
                row.turn_nonce.clone(),
            ));
            let owner = rig.record(&run.shared.token_hash, &run.key).owner;
            let state = token.prepare_herdr_interrupt(run.provider.clone(), &owner);
            state.submission.lock().unwrap().execution = row.hosted_execution_nonce.clone();
            let meta = std::fs::metadata(&run.source).unwrap();
            inflight::install_turn_start_sink();
            assert!(
                state.record_turn_start(HerdrTurnStart {
                    execution_nonce: herdr::EXECUTION.into(),
                    source: run.source.clone(),
                    file: Some((meta.dev(), meta.ino())),
                    offset: 0,
                    submitted_at: Some(
                        chrono::DateTime::parse_from_rfc3339(&stamp(&row))
                            .unwrap()
                            .to_utc()
                    ),
                })
            );
            let row = run.durable().unwrap();
            assert!(row.herdr_turn_start.is_some());
            let message = row.effective_finalizer_turn_id();
            let key = TurnKey::new(run.channel, message, CURRENT)
                .with_episode_nonce(row.turn_nonce.as_deref());
            let mut snapshot = SyntheticClaimSnapshot::from_row(&row);
            snapshot.recovery_actor = Some(Arc::downgrade(&token));
            let unconfirmed = run
                .shared
                .turn_finalizer
                .submit_terminal_with_claim_snapshot(
                    key,
                    run.provider.clone(),
                    TerminalEvent::HostTerminated,
                    FinalizeContext::host_terminated(),
                    Some(snapshot),
                    run.shared.clone(),
                )
                .await;
            assert!(matches!(unconfirmed, FinalizeOutcome::AlreadyFinalized));
            let mailbox = run.shared.mailbox(run.channel);
            mailbox
                .restore_active_turn(
                    token.clone(),
                    serenity::UserId::new(7),
                    serenity::MessageId::new(message),
                )
                .await;

            let attempts = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&attempts);
            let settle_hook = row_end_hook_tests::on_while("live_before_settle", move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            });
            sqlx::query("INSERT INTO task_dispatches (id, status) VALUES ($1, 'dispatched')")
                .bind(dispatch)
                .execute(&run.pool)
                .await
                .unwrap();
            sqlx::query("UPDATE sessions SET status = 'turn_active', active_turn_nonce = 'prior-turn', active_dispatch_id = $2 WHERE session_key = $1")
                .bind(&run.key)
                .bind(dispatch)
                .execute(&run.pool)
                .await
                .unwrap();
            sqlx::query(
                "ALTER TABLE sessions ADD CONSTRAINT fixture_atomic_retirement CHECK (
                    hosted_execution->>'state' IS DISTINCT FROM 'retired'
                    OR (status = 'disconnected' AND active_dispatch_id IS NULL)
                 )",
            )
            .execute(&run.pool)
            .await
            .unwrap();
            rig.restore_shell();
            for (pass, save_again) in [(1, false), (2, true)] {
                if save_again {
                    let retained = run.durable().unwrap();
                    inflight::save_inflight_state(&retained).unwrap();
                    assert_eq!(
                        run.durable().unwrap().save_generation,
                        retained.save_generation + 1
                    );
                }
                run.pass().await;
                assert_eq!(attempts.load(Ordering::SeqCst), pass);
                let kept = run.durable().expect("settlement preserves the live row");
                assert_eq!(kept.turn_nonce, row.turn_nonce);
                assert_eq!(kept.hosted_execution_nonce, row.hosted_execution_nonce);
                assert!(
                    mailbox
                        .cancel_token()
                        .await
                        .unwrap()
                        .is_some_and(|active| Arc::ptr_eq(&active, &token))
                );
                assert!(!token.is_completion_cleanup() && !token.cancelled.load(Ordering::SeqCst));
                assert_eq!(run.mock.post_count(CHANNEL, NOTICE), 1);
            }
            assert_eq!(
                run.hosted().await,
                Some((herdr::HostedState::Retired, herdr::EXECUTION.to_owned()))
            );
            let dispatch_status: String =
                sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
                    .bind(dispatch)
                    .fetch_one(&run.pool)
                    .await
                    .unwrap();
            assert_eq!(dispatch_status, "dispatched");
            drop(settle_hook);
            run.close().await;
        },
    );
}

const SWEPT: u64 = 1_479_671_399_000_127;

/// An end pass that held and stopped, with no source tick left to wake it: the leaked-row sweep
/// leaves the row alone but asks its end once more, and that pass ends it.
#[test]
fn the_sweep_wakes_a_stalled_end_pass_pg() {
    let path = concat!(module_path!(), "::the_sweep_wakes_a_stalled_end_pass_pg");
    in_child(
        path,
        SWEPT,
        ProviderKind::Claude,
        Owner::Legacy,
        |rig| async move {
            let run = Run::start(&rig, ProviderKind::Claude, SWEPT).await;
            run.relay.set(|pane| pane.screen = Some(BUSY.into()));
            let http = run.shared.serenity_http_or_token_fallback().unwrap();
            restore_inflight_turns(&http, &run.shared, &run.provider).await;
            run.pass().await;
            assert_kept(&run, &run.row, "busy").await;
            // The turn ends with no relay running, so nothing but the sweep asks for another pass.
            append(&run.source, &terminal(&ProviderKind::Claude, &run.row));
            run.relay.set(|pane| pane.screen = Some(READY.into()));
            let record =
                crate::services::discord::tui_direct_pending_start::TuiDirectPendingStart {
                    provider: run.provider.as_str().to_string(),
                    channel_id: SWEPT,
                    tmux_session_name: run.logical.clone(),
                    anchor_message_id: u64::MAX,
                    generation: run.shared.restart.current_generation,
                    ..Default::default()
                };
            let sweep = crate::services::discord::tui_direct_pending_start::demote_leaked_foreign_inflight_if_current;
            assert!(
                !sweep(&run.shared, &record).await.cleared,
                "the sweep never ends the row itself"
            );
            let ended = wait(Duration::from_secs(30), || run.durable().is_none()).await;
            assert!(ended, "the woken pass ends the row: {:?}", run.texts());
            let texts = run.texts();
            assert!(!texts.iter().any(|t| t.contains(ANSWER)), "{texts:?}");
            assert!(!herdr::held(), "the execution's input hold is released");
            run.close().await;
        },
    );
}
