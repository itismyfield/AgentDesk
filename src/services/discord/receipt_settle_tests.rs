//! Receipts of the owners that end an execution outside the bridge, and the rows kept marked
//! when that commit fails: who writes which terminal, before the row goes, and who settles it.
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::ChannelId;

use super::*;
use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
use crate::services::discord::turn_finalizer::{
    FinalizeContext, SyntheticClaimSnapshot, TerminalEvent, TurnKey,
};

const ORIGIN: &str = "G-settle-origin";

fn blocked_pool() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://agentdesk@127.0.0.1:1/blocked")
        .unwrap()
}

fn row(provider: &ProviderKind, channel: u64, origin: Option<&str>) -> InflightTurnState {
    let mut row = InflightTurnState::new(
        provider.clone(),
        channel,
        None,
        7,
        channel + 100,
        8,
        "settle prompt".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = Some(format!("nonce-{channel}"));
    row.input_origin_ids = origin.map(str::to_string).into_iter().collect();
    row
}

async fn receipt(pool: &PgPool, row: &InflightTurnState) -> Option<(Vec<String>, String)> {
    sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns
         WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
    )
    .bind(format!("discord:{}:{}", row.channel_id, row.user_msg_id))
    .fetch_optional(pool)
    .await
    .unwrap()
}

fn on_disk(provider: &ProviderKind, row: &InflightTurnState) -> Option<InflightTurnState> {
    inflight::load_inflight_state_read_only(provider, row.channel_id)
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn joined_origins_and_routines_follow_only_the_confirmed_episode_pg() {
    use adk_engine::services::routines::agent_executor::reliability::find_headless_turn_completion;

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Codex;
    let since = Utc::now() - chrono::Duration::minutes(1);
    for (channel, outcome) in [
        (8_818_912, TerminalOutcome::Completed),
        (8_818_913, TerminalOutcome::Cancelled),
        (8_818_914, TerminalOutcome::Empty),
        (8_818_915, TerminalOutcome::Completed),
    ] {
        let owner = row(&provider, channel, Some(ORIGIN));
        inflight::save_inflight_state(&owner).unwrap();
        let stale = on_disk(&provider, &owner).unwrap();
        let joined = crate::db::turns::discord_turn_id(channel, owner.user_msg_id + 1);
        let origins = [format!("http-{channel}"), format!("handoff-{channel}")];
        let channels = [OriginChannel {
            provider: "codex".into(),
            channel_id: channel,
        }];
        let mut successor = stale.clone();
        successor.turn_nonce = Some("other-episode".into());
        assert!(inflight::record_joined_receipts(&successor, &["wrong".into()], &[]).is_err());
        for _ in 0..2 {
            inflight::record_joined_receipts(&stale, &origins, std::slice::from_ref(&joined))
                .unwrap();
        }
        let mut unrelated = stale.clone();
        unrelated.full_response = "changed outside of receipt append".into();
        assert_eq!(
            inflight::joined_native_projection(&unrelated).save_generation,
            stale.save_generation
        );
        assert!(inflight::joined_native_projection(&stale).save_generation > stale.save_generation);
        inflight::save_inflight_state(&stale).unwrap();
        let saved = on_disk(&provider, &owner).unwrap();
        assert_eq!(
            saved.joined_routine_turn_ids.as_slice(),
            std::slice::from_ref(&joined)
        );
        assert_eq!(saved.input_origin_ids.len(), 3);
        assert!(
            inflight::joined_receipt_state(&successor)
                .joined_routine_turn_ids
                .is_empty()
        );
        for origin in &origins {
            assert_eq!(
                lookup(&pool, "agent", origin, &channels).await.unwrap(),
                Some(InputResult::Running {
                    channel_id: channel,
                    execution_id: execution_key(&stale).0
                })
            );
        }
        let settled = if channel == 8_818_915 {
            let stamp = TerminalReceiptStamp {
                outcome,
                confirmed_at: Utc::now(),
            };
            assert!(keep_marked(&saved, stamp, Some(("joined answer", &[]))));
            let marked = on_disk(&provider, &owner).unwrap();
            assert_eq!(marked.full_response, owner.full_response);
            assert_eq!(marked.terminal_receipt, Some(stamp));
            settle_terminal(Some(&pool), &stale, TerminalOutcome::Failed).await
        } else {
            settle_with_answer(Some(&pool), &stale, outcome, Some(("joined answer", &[]))).await
        };
        assert_eq!(settled, Some(true));
        assert_eq!(
            settle_with_answer(
                Some(&pool),
                &stale,
                TerminalOutcome::Completed,
                Some(("late replay", &[]))
            )
            .await,
            Some(true)
        );
        for origin in &origins {
            let Some(InputResult::Terminal(found)) =
                lookup(&pool, "agent", origin, &channels).await.unwrap()
            else {
                panic!("missing joined origin {origin}");
            };
            assert_eq!(found.turn_id, execution_key(&stale).0);
            assert_eq!(found.terminal_outcome, outcome.as_str());
        }
        let completion = find_headless_turn_completion(&pool, &joined, since)
            .await
            .unwrap();
        if outcome == TerminalOutcome::Completed {
            assert_eq!(
                completion.unwrap().assistant_message.as_deref(),
                Some("joined answer")
            );
            let contexts: Vec<bool> = sqlx::query_scalar(
                "SELECT channel_context FROM session_transcripts WHERE turn_id = $1",
            )
            .bind(&joined)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(contexts, [false]);
        } else if outcome == TerminalOutcome::Empty {
            assert!(completion.unwrap().assistant_message.is_none());
            assert!(record_or_stamp(Some(&pool), &stale, outcome).await);
            let rows: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM agent_quality_event WHERE correlation_id = $1 AND source_event_id = $1",
            ).bind(&joined).fetch_one(&pool).await.unwrap();
            assert_eq!(rows, 1);
        } else {
            assert!(completion.is_none());
        }
    }
    pool.close().await;
    db.drop().await;
    drop(root);
}

#[test]
fn each_finalize_event_names_the_terminal_of_the_row_it_removes() {
    let fixed = |event: &TerminalEvent, ctx: FinalizeContext| {
        let clear = FinalizerClear::new(event, ctx);
        (
            clear.clear,
            clear.outcome.map(|outcome| match outcome {
                FinalizerOutcome::Body => None,
                FinalizerOutcome::Fixed(outcome) => Some(outcome),
            }),
        )
    };
    let stale = FinalizeContext::stale_busy_mailbox();
    let watcher = FinalizeContext::watcher();
    assert_eq!(fixed(&TerminalEvent::Complete, stale), (true, Some(None)));
    assert_eq!(
        fixed(&TerminalEvent::Cancel, stale),
        (true, Some(Some(TerminalOutcome::Failed))),
        "a backstop cancel settles a host proven gone"
    );
    assert_eq!(
        fixed(&TerminalEvent::Cancel, watcher),
        (false, Some(Some(TerminalOutcome::Cancelled)))
    );
    let gate = TerminalEvent::GateTimeout {
        pane_quiescent: None,
    };
    assert_eq!(fixed(&gate, stale).1, Some(Some(TerminalOutcome::Failed)));
    assert_eq!(
        fixed(&TerminalEvent::RelayMiss, stale).1,
        Some(Some(TerminalOutcome::Empty))
    );
    #[cfg(unix)]
    assert_eq!(
        fixed(
            &TerminalEvent::HostTerminated,
            FinalizeContext::host_terminated()
        ),
        (true, Some(Some(TerminalOutcome::Cancelled)))
    );
    let (clear, plain) = true.split();
    assert!(
        clear && plain.outcome.is_none(),
        "a plain claim records nothing"
    );
    assert_eq!(watcher_outcome(true, true), TerminalOutcome::Cancelled);
    assert_eq!(watcher_outcome(false, true), TerminalOutcome::Completed);
    assert_eq!(watcher_outcome(false, false), TerminalOutcome::Empty);
}

/// A blocked commit marks only a row that owes an origin its receipt; a row without one is left
/// to its removal as before, and an already marked row keeps its first mark.
#[tokio::test(flavor = "current_thread")]
async fn a_blocked_commit_marks_only_a_row_that_owes_an_origin() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let pool = blocked_pool();
    let owed = row(&provider, 7_340_901, Some(ORIGIN));
    let plain = row(&provider, 7_340_902, None);
    for state in [&owed, &plain] {
        inflight::save_inflight_state(state).unwrap();
    }

    let may_clear = record_or_stamp(Some(&pool), &owed, TerminalOutcome::Cancelled).await;
    assert!(!may_clear, "the owed row stays");
    let mark = on_disk(&provider, &owed).unwrap().terminal_receipt.unwrap();
    assert_eq!(mark.outcome, TerminalOutcome::Cancelled);

    assert!(record_or_stamp(Some(&pool), &plain, TerminalOutcome::Failed).await);
    assert!(
        on_disk(&provider, &plain)
            .unwrap()
            .terminal_receipt
            .is_none()
    );

    let marked = on_disk(&provider, &owed).unwrap();
    assert!(!record_or_stamp(Some(&pool), &marked, TerminalOutcome::Failed).await);
    assert_eq!(
        on_disk(&provider, &owed).unwrap().terminal_receipt,
        Some(mark)
    );

    // With no database there is nothing to keep for.
    assert!(record_or_stamp(None, &plain, TerminalOutcome::Failed).await);
}

/// While the database is unreachable the origin of a marked row still reads terminal from its
/// row, and a running row is still an error rather than a guess.
#[tokio::test(flavor = "current_thread")]
async fn a_marked_row_reads_terminal_without_the_database() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let pool = blocked_pool();
    let mut marked = row(&provider, 7_340_911, Some(ORIGIN));
    let confirmed_at = chrono::Utc::now();
    marked.terminal_receipt = Some(TerminalReceiptStamp {
        outcome: TerminalOutcome::Empty,
        confirmed_at,
    });
    inflight::save_inflight_state(&marked).unwrap();
    let channels = [OriginChannel {
        provider: "codex".into(),
        channel_id: marked.channel_id,
    }];
    let Ok(Some(InputResult::Terminal(found))) = lookup(&pool, "agent", ORIGIN, &channels).await
    else {
        panic!("the mark answers");
    };
    assert_eq!(found.terminal_outcome, "empty");
    assert_eq!(found.terminal_confirmed_at, confirmed_at);

    marked.terminal_receipt = None;
    inflight::save_inflight_state(&marked).unwrap();
    assert!(lookup(&pool, "agent", ORIGIN, &channels).await.is_err());
}

async fn finalize(
    shared: &Arc<SharedData>,
    state: &InflightTurnState,
    event: TerminalEvent,
    ctx: FinalizeContext,
) {
    let key = TurnKey::new(
        ChannelId::new(state.channel_id),
        state.user_msg_id,
        shared.restart.current_generation,
    )
    .with_episode_nonce(state.turn_nonce.as_deref());
    shared
        .turn_finalizer
        .submit_terminal_with_claim_snapshot(
            key,
            state.provider_kind().unwrap(),
            event,
            ctx,
            Some(SyntheticClaimSnapshot::from_row(state)),
            shared.clone(),
        )
        .await;
}

/// A finalize that removes the row commits the terminal its own event names before the row
/// goes; one that leaves the row to its reader records nothing; a blocked commit keeps it marked.
#[tokio::test(flavor = "current_thread")]
async fn a_finalizer_clear_commits_its_event_terminal_before_the_row_goes_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = shared.provider.clone();

    let backstop = row(&provider, 7_340_921, Some(ORIGIN));
    inflight::save_inflight_state(&backstop).unwrap();
    finalize(
        &shared,
        &backstop,
        TerminalEvent::Cancel,
        FinalizeContext::stale_busy_mailbox(),
    )
    .await;
    assert_eq!(
        receipt(&pool, &backstop).await,
        Some((vec![ORIGIN.to_string()], "failed".to_string()))
    );
    assert!(on_disk(&provider, &backstop).is_none());

    #[cfg(unix)]
    {
        let terminated = row(&provider, 7_340_922, Some(ORIGIN));
        inflight::save_inflight_state(&terminated).unwrap();
        let ctx = FinalizeContext::host_terminated();
        finalize(&shared, &terminated, TerminalEvent::HostTerminated, ctx).await;
        assert_eq!(
            receipt(&pool, &terminated).await.map(|found| found.1),
            Some("cancelled".to_string())
        );
        assert!(on_disk(&provider, &terminated).is_none());
    }

    let kept = row(&provider, 7_340_923, Some(ORIGIN));
    inflight::save_inflight_state(&kept).unwrap();
    finalize(
        &shared,
        &kept,
        TerminalEvent::Complete,
        FinalizeContext::watcher(),
    )
    .await;
    assert_eq!(
        receipt(&pool, &kept).await,
        None,
        "the reader owns this ending"
    );
    assert!(on_disk(&provider, &kept).is_some());

    let blocked =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(blocked_pool()));
    let owed = row(&provider, 7_340_924, Some(ORIGIN));
    inflight::save_inflight_state(&owed).unwrap();
    finalize(
        &blocked,
        &owed,
        TerminalEvent::Cancel,
        FinalizeContext::stale_busy_mailbox(),
    )
    .await;
    let mark = on_disk(&provider, &owed).and_then(|row| row.terminal_receipt);
    assert_eq!(mark.map(|mark| mark.outcome), Some(TerminalOutcome::Failed));
    pool.close().await;
    db.drop().await;
}

/// A forced stop that removes the row records the cancel first; a stop that keeps the row for
/// a hand-over records nothing.
#[tokio::test(flavor = "current_thread")]
async fn a_forced_stop_that_removes_the_row_records_the_cancel_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = shared.provider.clone();
    let cleared = row(&provider, 7_340_931, Some(ORIGIN));
    let handed = row(&provider, 7_340_932, Some(ORIGIN));
    for state in [&cleared, &handed] {
        inflight::save_inflight_state(state).unwrap();
    }
    let clear = crate::domain::tmux_cleanup::TmuxCleanupPolicy::CleanupSession {
        termination_reason_code: Some("test"),
    };
    stopped(
        &shared,
        &provider,
        ChannelId::new(cleared.channel_id),
        clear,
        None,
    )
    .await;
    let preserve = crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSessionAndInflight {
        restart_mode: crate::domain::lifecycle::InflightRestartMode::HotSwapHandoff,
    };
    stopped(
        &shared,
        &provider,
        ChannelId::new(handed.channel_id),
        preserve,
        None,
    )
    .await;
    assert_eq!(
        receipt(&pool, &cleared).await.map(|found| found.1),
        Some("cancelled".into())
    );
    assert_eq!(receipt(&pool, &handed).await, None);
    pool.close().await;
    db.drop().await;
}
