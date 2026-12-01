//! Boot settles the rows an earlier boot left marked or removed without an ending.
use crate::db::turns::TerminalOutcome;
use crate::services::discord::inflight::{self, InflightTurnState, TerminalReceiptStamp};
use crate::services::discord::receipt_settle::record;
use crate::services::provider::ProviderKind;
use sqlx::PgPool;

const ORIGIN: &str = "G-settle-origin";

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

/// Boot records a marked row with its own mark, an evicted origin row as failed, and a row restore
/// removed without an ending as failed after the restore, unless an earlier receipt exists.
#[tokio::test(flavor = "current_thread")]
async fn a_boot_records_marked_and_silently_removed_rows_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool).await;
    let provider = ProviderKind::Claude;

    let mut marked = row(&provider, 7_340_941, Some(ORIGIN));
    let marked_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    marked.terminal_receipt = Some(TerminalReceiptStamp {
        outcome: TerminalOutcome::Cancelled,
        confirmed_at: marked_at,
    });
    let mut stale = row(&provider, 7_340_942, Some(ORIGIN));
    stale.restart_generation = Some(shared.restart.current_generation.saturating_sub(1).max(1));
    let mut unknown = row(&provider, 7_340_943, Some(ORIGIN));
    unknown.version = inflight::inflight_state_version() + 1;
    unknown.runtime_kind = None;
    let mut answered = row(&provider, 7_340_944, Some(ORIGIN));
    answered.version = unknown.version;
    answered.runtime_kind = None;
    for state in [&marked, &stale, &unknown, &answered] {
        inflight::save_inflight_state(state).unwrap();
    }
    record(
        Some(&pool),
        &answered,
        TerminalOutcome::Completed,
        chrono::Utc::now(),
    )
    .await;
    let current = shared
        .restart
        .current_generation
        .max(stale.restart_generation.unwrap() + 1);
    inflight::invalidate_stale_generation(&provider, current);
    assert!(
        on_disk(&provider, &stale)
            .unwrap()
            .terminal_receipt
            .is_some()
    );

    let discord =
        crate::services::discord::recovery_engine::o_cut_recorder::start(marked.channel_id).await;
    crate::services::discord::recovery_engine::restore_inflight_turns(
        &discord.http,
        &shared,
        &provider,
    )
    .await;

    let at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT terminal_confirmed_at FROM turns WHERE turn_id = $1")
            .bind(format!(
                "discord:{}:{}",
                marked.channel_id, marked.user_msg_id
            ))
            .fetch_optional(&pool)
            .await
            .unwrap()
            .flatten();
    assert_eq!(
        at.map(|at| at.timestamp_micros()),
        Some(marked_at.timestamp_micros())
    );
    for (state, outcome) in [
        (&marked, "cancelled"),
        (&stale, "failed"),
        (&unknown, "failed"),
        (&answered, "completed"),
    ] {
        assert_eq!(
            receipt(&pool, state).await,
            Some((vec![ORIGIN.to_string()], outcome.to_string())),
            "channel {}",
            state.channel_id
        );
        assert!(
            on_disk(&provider, state).is_none(),
            "channel {}",
            state.channel_id
        );
    }
    assert!(
        discord.contents().is_empty(),
        "no settled row was revived or relayed"
    );
    pool.close().await;
    db.drop().await;
}
