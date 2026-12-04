//! The policy close's mailbox step clears its exact receipt before anything is released, so a
//! successor never starts over a receipt row; a clear refused there releases nothing.
use super::*;
use crate::services::turn_orchestrator::policy_close::test_hooks::{self as step, Stage};

/// What the close's mailbox step held when it reached its clear: the active count and whether
/// the durable receipt's notice was still pending.
type AtClear = Arc<std::sync::Mutex<Vec<(usize, Option<bool>)>>>;

/// Observes the next request's clear boundary; `bump` first saves the same episode's row there.
fn at_clear(close: &Close, bump: bool) -> AtClear {
    let seen = AtClear::default();
    let (slot, shared, row) = (seen.clone(), close.shared.clone(), close.row.clone());
    step::arm(Box::new(move |stage| {
        if stage != Stage::BeforeClear {
            return;
        }
        let durable =
            discord::inflight::load_inflight_state_read_only(&ProviderKind::Claude, row.channel_id);
        if bump {
            let mut again = durable.clone().unwrap();
            again.save_generation += 1;
            discord::inflight::save_inflight_state(&again).unwrap();
        }
        let pending = durable
            .and_then(|row| row.herdr_before_start_stop)
            .map(|receipt| receipt.notice_pending());
        let active = shared.restart.global_active.load(Ordering::Relaxed);
        slot.lock().unwrap().push((active, pending));
    }));
    seen
}

/// The acked receipt clears while the turn is still counted and held; only then is it released,
/// and the next turn on the channel starts and saves its own row.
#[tokio::test(flavor = "current_thread")]
async fn coldstop_policy_clear_precedes_release_and_frees_the_successor() {
    let close = Close::open(928, |_| {}).await;
    let seen = at_clear(&close, false);
    let submitted = test_hooks::submitted();
    let settled = close.consume(shown()).await;
    assert!(settled);
    assert_eq!(
        *seen.lock().unwrap(),
        [(1, Some(false))],
        "cleared before release"
    );
    assert_eq!(test_hooks::submitted(), submitted + 1);
    assert!(close.durable().is_none());
    assert_eq!(
        close.shared.restart.global_active.load(Ordering::Relaxed),
        0
    );
    let next = Arc::new(CancelToken::new());
    let mut row = close.row.clone();
    row.turn_nonce = next.turn_nonce().map(str::to_owned);
    row.user_msg_id += 10;
    assert!(
        discord::mailbox_try_start_turn_kinded(
            &close.shared,
            ChannelId::new(928),
            next.clone(),
            UserId::new(2),
            MessageId::new(row.user_msg_id),
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
        )
        .await
    );
    discord::inflight::save_inflight_state(&row).expect("the successor saves its own row");
    assert_eq!(close.durable().unwrap().turn_nonce, row.turn_nonce);
}

/// A same-episode save before the step's clear makes the exact clear refuse; the one submitted
/// close releases and announces nothing, leaving the acked receipt held for restart.
#[tokio::test(flavor = "current_thread")]
async fn coldstop_policy_clear_refused_releases_nothing() {
    let close = Close::open(929, |_| {}).await;
    let seen = at_clear(&close, true);
    let submitted = test_hooks::submitted();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
            &close.shared,
        );
    let settled = close.consume(shown()).await;
    assert!(!settled);
    assert_eq!(*seen.lock().unwrap(), [(1, Some(false))]);
    assert_eq!(
        test_hooks::submitted(),
        submitted + 1,
        "the policy close is submitted"
    );
    assert!(events.try_recv().is_err(), "no release event");
    assert!(close.held().await, "nothing released");
    assert_eq!(
        close.receipt_pending(),
        Some(false),
        "the acked receipt stays"
    );
}

// #8280: one recorded process resume per execution, however many turns deliver its proof.
#[tokio::test]
async fn a_process_resume_delivered_again_records_one_lifecycle_row_per_execution_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = poise::serenity_prelude::ChannelId::new(4_794_021);
    let keys = (Some("key"), None);
    // The attempt whose row stayed Pending recorded its resume; its re-entry delivers it again.
    let first = ("provider-session-1", "nonce-a");
    assert!(
        discord::turn_bridge::record_process_resume_once(
            Some(&pool),
            channel,
            "turn-1",
            keys,
            first
        )
        .await
    );
    assert!(
        !discord::turn_bridge::record_process_resume_once(
            Some(&pool),
            channel,
            "turn-2",
            keys,
            first
        )
        .await
    );
    // A later real resume is another execution and is recorded.
    let later = ("provider-session-1", "nonce-b");
    assert!(
        discord::turn_bridge::record_process_resume_once(
            Some(&pool),
            channel,
            "turn-3",
            keys,
            later
        )
        .await
    );
    let nonces: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT details_json->>'executionNonce' FROM turn_lifecycle_events
         WHERE channel_id = $1 AND kind = 'session_resumed' ORDER BY id",
    )
    .bind(channel.get().to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(nonces, [Some("nonce-a".into()), Some("nonce-b".into())]);
    pool.close().await;
    db.drop().await;
}

// A delivery whose duplicate check cannot read the existing rows, while its insert still could,
// records nothing: it is retried by a later delivery instead of becoming a second restore.
#[tokio::test]
async fn a_process_resume_whose_check_fails_records_no_second_row_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let channel = poise::serenity_prelude::ChannelId::new(4_794_022);
    let (keys, resume) = ((Some("key"), None), ("provider-session-1", "nonce-a"));
    assert!(
        discord::turn_bridge::record_process_resume_once(
            Some(&pool),
            channel,
            "turn-1",
            keys,
            resume
        )
        .await
    );
    let role = format!("lifecycle_blind_{}", uuid::Uuid::new_v4().simple());
    for sql in [
        format!("CREATE ROLE {role}"),
        format!("GRANT INSERT, SELECT (id, kind, severity) ON turn_lifecycle_events TO {role}"),
        format!("GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {role}"),
        format!("SET ROLE {role}"),
    ] {
        let sql = sqlx::AssertSqlSafe(sql); // a generated role name, no input
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let again = discord::turn_bridge::record_process_resume_once(
        Some(&pool),
        channel,
        "turn-2",
        keys,
        resume,
    )
    .await;
    sqlx::query("RESET ROLE").execute(&pool).await.unwrap();
    assert!(!again, "an unreadable check records nothing");
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turn_lifecycle_events
         WHERE channel_id = $1 AND kind = 'session_resumed'",
    )
    .bind(channel.get().to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1);
    for sql in [
        format!("REVOKE ALL ON turn_lifecycle_events FROM {role}"),
        format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM {role}"),
        format!("DROP ROLE {role}"),
    ] {
        let sql = sqlx::AssertSqlSafe(sql); // a generated role name, no input
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
    db.drop().await;
}
