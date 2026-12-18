use super::*;

/// Says neither that the turn finished nor that it was cut off.
const NEUTRAL: &str = "이전 요청의 완료 여부는 확인하지 못했습니다";
const SPINNER: &str = "⠋ Processing...";

/// The prompt's interrupt marker: the turn aborted.
fn aborted(row: &inflight::InflightTurnState) -> String {
    let interrupt = json!({"type": "user", "timestamp": stamp(row), "message": {"role": "user",
        "content": [{"type": "text", "text": "[Request interrupted by user]"}]}});
    format!("{interrupt}\n")
}

/// The row ended without a recovery notice, a neutral one or the turn's body on Discord.
async fn assert_silent(run: &Run) {
    let ended = wait(Duration::from_secs(30), || run.durable().is_none()).await;
    assert!(ended, "the row ends: {:?}", run.texts());
    let marker = interrupted_recovery_message("");
    let texts = run.texts();
    let written = |text: &str| texts.iter().any(|t| t.contains(text));
    assert!(
        !written(&marker) && !written(NEUTRAL),
        "no notice: {texts:?}"
    );
    assert!(
        !written(ANSWER) && !written(PARTIAL),
        "O owns the body: {texts:?}"
    );
    assert!(!herdr::held(), "the execution's input hold is released");
    let pending = crate::services::discord::runtime_store::runtime_root()
        .unwrap()
        .join("discord_pending_o_deliveries")
        .join(run.provider.as_str())
        .join(format!("{}.json", run.row.channel_id));
    let pending: serde_json::Value =
        serde_json::from_slice(&std::fs::read(pending).unwrap()).unwrap();
    assert!(
        pending
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == run.row.user_msg_id
                && p["nonce"] == run.row.turn_nonce.as_deref().unwrap())
    );
    assert!(
        !crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
            &run.provider,
            run.row.channel_id
        )
        .contains(&run.row.user_msg_id)
    );
}

/// The turn's own card was deleted once, off the clear's path.
async fn assert_card_deleted(run: &Run) {
    let card = run.row.current_msg_id;
    let deleted = wait(Duration::from_secs(10), || run.mock.deleted() == vec![card]).await;
    assert!(
        deleted,
        "the card is deleted once: {:?}",
        run.mock.deleted()
    );
}

const ABORTED: u64 = 1_479_671_399_000_122;

/// An O-owned turn that aborted ends silently too, and its own spinner goes.
#[test]
fn an_o_owned_aborted_turn_clears_its_spinner_silently_pg() {
    let path = concat!(
        module_path!(),
        "::an_o_owned_aborted_turn_clears_its_spinner_silently_pg"
    );
    in_child(
        path,
        ABORTED,
        ProviderKind::Claude,
        Owner::O,
        |rig| async move {
            let run = Run::start(&rig, ProviderKind::Claude, ABORTED).await;
            run.mock.seed_message(run.row.current_msg_id, SPINNER);
            append(&run.source, &aborted(&run.row));
            run.relay.set(|pane| pane.screen = Some(READY.into()));
            run.pass().await;
            assert_silent(&run).await;
            assert_card_deleted(&run).await;
            run.close().await;
        },
    );
}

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
fn neutral_notice_does_not_post_after_unconfirmed_edit_pg() {
    let path = concat!(
        module_path!(),
        "::neutral_notice_does_not_post_after_unconfirmed_edit_pg"
    );
    unconfirmed_neutral_notice(path, 1_479_671_399_000_129, false);
}

#[test]
fn neutral_notice_unconfirmed_post_settles_on_next_pass_without_repost_pg() {
    let path = concat!(
        module_path!(),
        "::neutral_notice_unconfirmed_post_settles_on_next_pass_without_repost_pg"
    );
    unconfirmed_neutral_notice(path, 1_479_671_399_000_130, true);
}

fn unconfirmed_neutral_notice(path: &str, channel: u64, card_gone: bool) {
    use crate::services::discord::outbound::{completed_turn_ledger, delivery_record};

    in_child(
        path,
        channel,
        ProviderKind::Claude,
        Owner::O,
        move |rig| async move {
            let run = Run::start(&rig, ProviderKind::Claude, channel).await;
            append(&run.source, &terminal(&run.provider, &run.row));
            replace_source(&run.source);
            rig.restore_shell();
            let card = run.row.current_msg_id;
            run.mock.seed_message(card, SPINNER);
            if card_gone {
                let http = run.shared.serenity_http_or_token_fallback().unwrap();
                run.channel
                    .delete_message(&http, serenity::MessageId::new(card))
                    .await
                    .unwrap();
            }
            let target = if card_gone { channel } else { card };
            *run.mock.unconfirmed_write.lock().unwrap() = Some((target, NEUTRAL_NOTICE.into()));
            let (taken, _reset) = run.sentinel().await;
            run.pass().await;

            assert!(run.mock.unconfirmed_write.lock().unwrap().is_none());
            assert_eq!(
                run.mock.post_count(channel, NEUTRAL_NOTICE),
                usize::from(card_gone)
            );
            assert_eq!(run.mock.delivered_texts(), [NEUTRAL_NOTICE]);
            assert!(delivery_record::read_record(&run.provider, channel).is_none());
            assert!(completed_turn_ledger::settled_user_msg_ids(&run.provider, channel).is_empty());
            let kept = run.durable().expect("the unconfirmed turn stays pending");
            assert_eq!(kept.turn_nonce, run.row.turn_nonce);
            assert!(!kept.terminal_delivery_committed && kept.terminal_receipt.is_none());
            assert!(taken.lock().unwrap().is_empty());
            if card_gone {
                run.pass().await;
                assert_eq!(run.mock.post_count(channel, NEUTRAL_NOTICE), 1);
                assert_ended(&run, NEUTRAL_NOTICE, &taken).await;
                assert!(delivery_record::read_record(&run.provider, channel).is_none());
            }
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

const CUT: u64 = 1_479_671_399_000_128;

/// An O-owned turn the restart cut before its terminal hands its one notice to the O
/// writer as a durable intent; the row ends without a transport notice and its spinner goes.
#[test]
fn an_o_owned_cut_turn_hands_its_restart_notice_to_the_writer_pg() {
    let path = concat!(
        module_path!(),
        "::an_o_owned_cut_turn_hands_its_restart_notice_to_the_writer_pg"
    );
    in_child(
        path,
        CUT,
        ProviderKind::Claude,
        Owner::O,
        |rig| async move {
            use crate::services::tui_o::shadow::ShadowProvider;
            use crate::services::tui_o::store::restart_notice::{self, Intent};
            let run = Run::start(&rig, ProviderKind::Claude, CUT).await;
            run.mock.seed_message(run.row.current_msg_id, SPINNER);
            // The execution ended while the process was down, before the turn's terminal.
            rig.restore_shell();
            let (taken, _reset) = run.sentinel().await;
            run.pass().await;
            assert_silent(&run).await;
            assert_card_deleted(&run).await;
            let nonce = run.row.turn_nonce.as_deref();
            let born = run.row.born_generation;
            let intent = Intent::exact(CUT, ShadowProvider::Claude, nonce, born).unwrap();
            let root = crate::config::runtime_root().unwrap();
            assert_eq!(restart_notice::pending(&root, CUT), [intent]);
            // The next input starts without waiting on the notice's post.
            let once = wait(Duration::from_secs(20), || {
                !taken.lock().unwrap().is_empty()
            })
            .await;
            assert!(
                once && *taken.lock().unwrap() == [false],
                "taken once, after the clear"
            );
            run.close().await;
        },
    );
}
