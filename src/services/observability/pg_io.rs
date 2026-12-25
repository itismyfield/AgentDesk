use anyhow::{Result, anyhow};
use sqlx::{PgConnection, PgPool, Postgres, postgres::PgArguments, query::Query};

use super::helpers::{queued_quality_event, saturating_i64};
use super::{AgentQualityEvent, QueuedEvent, QueuedQualityEvent, SnapshotRow};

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

pub(super) async fn insert_events_pg(pool: &PgPool, events: &[QueuedEvent]) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| anyhow!("begin postgres observability event tx: {error}"))?;
    for event in events {
        event_insert(event)
            .execute(&mut *tx)
            .await
            .map_err(|error| anyhow!("insert postgres observability event: {error}"))?;
    }
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres observability event tx: {error}"))?;
    Ok(())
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
    quality_event_query(
        event,
        "INSERT INTO agent_quality_event (
            source_event_id, correlation_id, agent_id, provider, channel_id,
            card_id, event_type, payload
         ) VALUES ($1, $2, $3, $4, $5, $6, $7::agent_quality_event_type, CAST($8 AS jsonb))",
    )
}

pub(super) async fn insert_quality_event_once(
    conn: &mut PgConnection,
    event: &AgentQualityEvent,
) -> Result<bool> {
    let Some(event) = queued_quality_event(event) else {
        return Ok(false);
    };
    let inserted = quality_event_query(
        &event,
        "INSERT INTO agent_quality_event (
            source_event_id, correlation_id, agent_id, provider, channel_id,
            card_id, event_type, payload
         ) SELECT $1::text, $2::text, $3::text, $4::text, $5::text, $6::text,
                  $7::agent_quality_event_type, CAST($8 AS jsonb)
            WHERE NOT EXISTS (SELECT 1 FROM agent_quality_event
                WHERE correlation_id = $2 AND source_event_id = $1
                  AND event_type = $7::agent_quality_event_type)",
    )
    .execute(conn)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

fn quality_event_query<'q>(
    event: &'q QueuedQualityEvent,
    statement: &'static str,
) -> Query<'q, Postgres, PgArguments> {
    sqlx::query(statement)
        .bind(&event.source_event_id)
        .bind(&event.correlation_id)
        .bind(&event.agent_id)
        .bind(&event.provider)
        .bind(&event.channel_id)
        .bind(&event.card_id)
        .bind(&event.event_type)
        .bind(&event.payload_json)
}

pub(super) async fn insert_quality_events_pg(
    pool: &PgPool,
    events: &[QueuedQualityEvent],
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| anyhow!("begin postgres agent quality event tx: {error}"))?;
    for event in events {
        quality_event_insert(event)
            .execute(&mut *tx)
            .await
            .map_err(|error| anyhow!("insert postgres agent quality event: {error}"))?;
    }
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres agent quality event tx: {error}"))?;
    Ok(())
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

pub(super) async fn insert_snapshots_pg(pool: &PgPool, snapshots: &[SnapshotRow]) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| anyhow!("begin postgres observability snapshot tx: {error}"))?;
    for snapshot in snapshots {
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
        .bind(saturating_i64(snapshot.values.guard_fires))
        .bind(saturating_i64(snapshot.values.watcher_replacements))
        .bind(saturating_i64(snapshot.values.recovery_fires))
        .bind(saturating_i64(snapshot.values.turn_successes))
        .bind(saturating_i64(snapshot.values.turn_failures))
        .execute(&mut *tx)
        .await
        .map_err(|error| anyhow!("insert postgres observability snapshot: {error}"))?;
    }
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres observability snapshot tx: {error}"))?;
    Ok(())
}
