use anyhow::{Result, anyhow};
use sqlx::{PgConnection, PgPool, Postgres, postgres::PgArguments, query::Query};

use super::helpers::saturating_i64;
use super::{QueuedEvent, QueuedQualityEvent, SnapshotRow};

fn event_insert(event: &QueuedEvent) -> Query<'_, Postgres, PgArguments> {
    sqlx::query(
        "INSERT INTO observability_events (
            event_type, provider, channel_id,
            session_key, turn_id, status, payload_json
         ) VALUES ($1, $2, $3, $4, $5, $6, CAST($7 AS jsonb))",
    )
    .bind(&event.event_type)
    .bind(&event.provider)
    .bind(&event.channel_id)
    .bind(&event.session_key)
    .bind(&event.turn_id)
    .bind(&event.status)
    .bind(&event.payload_json)
}

async fn insert_batch<T>(
    pool: &PgPool,
    rows: &[T],
    label: &str,
    insert: fn(&T) -> Query<'_, Postgres, PgArguments>,
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| anyhow!("begin postgres {label} tx: {error}"))?;
    for row in rows {
        insert(row)
            .execute(&mut *tx)
            .await
            .map_err(|error| anyhow!("insert postgres {label}: {error}"))?;
    }
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres {label} tx: {error}"))?;
    Ok(())
}

pub(super) async fn insert_events_pg(pool: &PgPool, events: &[QueuedEvent]) -> Result<()> {
    insert_batch(pool, events, "observability event", event_insert).await
}

pub(super) async fn insert_events_pg_row_isolated(
    pool: &PgPool,
    events: &[QueuedEvent],
) -> Vec<QueuedEvent> {
    let mut failed = Vec::new();
    for event in events {
        let result = event_insert(event).execute(pool).await;
        if let Err(error) = result {
            tracing::warn!(
                "[observability] per-row insert failed (event_type={}): {error}",
                event.event_type
            );
            failed.push(event.clone());
        }
    }
    failed
}

fn quality_event_insert(event: &QueuedQualityEvent) -> Query<'_, Postgres, PgArguments> {
    sqlx::query(
        "INSERT INTO agent_quality_event (
            source_event_id, correlation_id, agent_id, provider, channel_id,
            card_id, event_type, payload
         ) VALUES ($1, $2, $3, $4, $5, $6, $7::agent_quality_event_type, CAST($8 AS jsonb))",
    )
    .bind(&event.source_event_id)
    .bind(&event.correlation_id)
    .bind(&event.agent_id)
    .bind(&event.provider)
    .bind(&event.channel_id)
    .bind(&event.card_id)
    .bind(&event.event_type)
    .bind(&event.payload_json)
}

pub(super) async fn insert_turn_completion(
    conn: &mut PgConnection,
    quality: Option<&QueuedQualityEvent>,
    finished: Option<&QueuedEvent>,
) -> Result<()> {
    if let Some(quality) = quality {
        quality_event_insert(quality).execute(&mut *conn).await?;
    }
    if let Some(finished) = finished {
        event_insert(finished).execute(conn).await?;
    }
    Ok(())
}

pub(super) async fn insert_quality_events_pg(
    pool: &PgPool,
    events: &[QueuedQualityEvent],
) -> Result<()> {
    insert_batch(pool, events, "agent quality event", quality_event_insert).await
}

pub(super) async fn insert_quality_events_pg_row_isolated(
    pool: &PgPool,
    events: &[QueuedQualityEvent],
) -> Vec<QueuedQualityEvent> {
    let mut failed = Vec::new();
    for event in events {
        let result = quality_event_insert(event).execute(pool).await;
        if let Err(error) = result {
            tracing::warn!(
                "[quality] per-row insert failed (event_type={}, agent_id={:?}): {error}",
                event.event_type,
                event.agent_id
            );
            failed.push(event.clone());
        }
    }
    failed
}

fn snapshot_insert(snapshot: &SnapshotRow) -> Query<'_, Postgres, PgArguments> {
    sqlx::query(
        "INSERT INTO observability_counter_snapshots (
                provider,
                channel_id,
                guard_fires,
                watcher_replacements,
                recovery_fires,
                turn_successes,
                turn_failures
             ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&snapshot.provider)
    .bind(&snapshot.channel_id)
    .bind(saturating_i64(snapshot.guard_fires))
    .bind(0_i64)
    .bind(0_i64)
    .bind(saturating_i64(snapshot.turn_successes))
    .bind(saturating_i64(snapshot.turn_failures))
}

pub(super) async fn insert_snapshots_pg(pool: &PgPool, snapshots: &[SnapshotRow]) -> Result<()> {
    insert_batch(pool, snapshots, "observability snapshot", snapshot_insert).await
}
