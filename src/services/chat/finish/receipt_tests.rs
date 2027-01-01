use chrono::{DateTime, Utc};

use super::*;
use crate::db::turns::{TerminalOutcome, discord_turn_id};
use crate::domain::provider::ProviderKind;

#[tokio::test(flavor = "current_thread")]
async fn native_turn_receipt_keeps_the_first_terminal_and_rejects_a_foreign_turn_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_951;
    let origin = "G-settle-origin";
    let mut original = ExecutionContext::new(
        ProviderKind::Claude,
        channel,
        7,
        channel + 100,
        "settle prompt".into(),
    );
    original.person_wrote = true;
    original.session_key = Some("native-lease-original".into());
    original.started_at = "2026-12-15T08:41:55.123456789+00:00".into();
    let confirmed = DateTime::parse_from_rfc3339("2026-12-15T08:44:20Z")
        .unwrap()
        .to_utc();
    for at in [confirmed, confirmed + chrono::Duration::seconds(5)] {
        commit_native_receipt(
            &pool,
            &original,
            &[origin.into()],
            at,
            TerminalOutcome::Completed,
            None,
        )
        .await
        .unwrap();
    }
    let turn_id = discord_turn_id(original.channel_id, original.user_msg_id);
    let stored: (DateTime<Utc>, DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
        "SELECT started_at, finished_at, terminal_confirmed_at FROM turns WHERE turn_id = $1",
    )
    .bind(&turn_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let start = DateTime::parse_from_rfc3339(&original.started_at).unwrap();
    assert_eq!(stored.0.timestamp_micros(), start.timestamp_micros());
    assert_eq!((stored.1, stored.2), (confirmed, confirmed));

    for axis in ["session", "started", "terminal", "channel", "provider"] {
        let mut forged = original.clone();
        let mut outcome = TerminalOutcome::Completed;
        match axis {
            "session" => forged.session_key = Some("native-lease-other".into()),
            "started" => forged.started_at = "2026-12-15T08:41:55.123457Z".into(),
            "terminal" => outcome = TerminalOutcome::Cancelled,
            "channel" => forged.logical_channel_id = Some(channel + 1),
            "provider" => forged.provider = ProviderKind::Codex,
            _ => unreachable!(),
        }
        assert_eq!(
            commit_native_receipt(&pool, &forged, &[axis.into()], confirmed, outcome, None)
                .await
                .is_err(),
            matches!(axis, "channel" | "provider"),
            "{axis}"
        );
    }
    let mut receipt: (Vec<String>, String) = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
    )
    .bind(&turn_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    receipt.0.sort();
    assert_eq!(
        receipt,
        (
            vec![
                origin.into(),
                crate::db::turns::human_origin(&turn_id),
                "session".into(),
                "started".into()
            ],
            "completed".into()
        )
    );
    pool.close().await;
    db.drop().await;
}
