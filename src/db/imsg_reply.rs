use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgExecutor, PgPool, Row};
use uuid::Uuid;

#[derive(Debug, FromRow)]
pub struct Obligation {
    pub origin_id: String,
    pub source: String,
    pub agent_id: String,
    pub channel_id: String,
    pub person_id: i64,
    pub request_hash: String,
    pub opened_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub admission: String,
    pub admission_kind: Option<String>,
    pub admission_result: Option<Value>,
    pub delivery_confirmed: Option<bool>,
    pub resolution: String,
    pub admitted_turn_id: Option<String>,
    pub queued_message_id: Option<String>,
    pub episode_key: Option<String>,
    pub inject_nonce: Option<String>,
    pub last_reply_episode: Option<String>,
    pub last_reply_at: Option<DateTime<Utc>>,
    pub terminal_seen_at: Option<DateTime<Utc>>,
    pub terminal_first_line: Option<String>,
    pub active_send_action: Option<Uuid>,
    pub discord_mirror_id: Option<String>,
    pub closed_at: Option<DateTime<Utc>>,
    pub closed_reason: Option<String>,
}

pub struct AdmissionIdentity<'a> {
    pub origin_id: &'a str,
    pub agent_id: &'a str,
    pub channel_id: &'a str,
    pub person_id: i64,
    pub request_hash: &'a str,
}

pub struct AdmissionSettlement<'a> {
    pub admission: &'a str,
    pub kind: Option<&'a str>,
    pub result: &'a Value,
    pub delivery_confirmed: Option<bool>,
    pub turn_id: Option<&'a str>,
}

pub async fn read_obligation(
    pool: &PgPool,
    origin_id: &str,
) -> Result<Option<Obligation>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM imsg_reply_obligations WHERE origin_id = $1")
        .bind(origin_id)
        .fetch_optional(pool)
        .await
}

pub async fn read_agy_binding(
    pool: &PgPool,
    channel: u64,
    message: u64,
    episode: Option<&str>,
) -> Result<Option<Obligation>, sqlx::Error> {
    let mut rows = sqlx::query_as(
        "SELECT * FROM imsg_reply_obligations
         WHERE channel_id = $1 AND (queued_message_id = $2 OR episode_key = $3)
           AND starts_with(request_hash, 'v3:agy:')
         LIMIT 2",
    )
    .bind(channel.to_string())
    .bind(message.to_string())
    .bind(episode)
    .fetch_all(pool)
    .await?;
    if rows.len() > 1 {
        return Err(sqlx::Error::Protocol("ambiguous agy input binding".into()));
    }
    Ok(rows.pop())
}

/// Only the inserted GUID owner may perform delivery; duplicates require a fresh read.
pub async fn reserve_admission(
    pool: &PgPool,
    identity: &AdmissionIdentity<'_>,
) -> Result<bool, sqlx::Error> {
    reserve_admission_for_source(pool, identity, "imessage").await
}

/// Storage source determines reply authority from the same commit as origin reservation.
pub async fn reserve_admission_for_source(
    pool: &PgPool,
    identity: &AdmissionIdentity<'_>,
    source: &str,
) -> Result<bool, sqlx::Error> {
    let inserted: Option<String> = sqlx::query_scalar(
        "INSERT INTO imsg_reply_obligations (
             origin_id, source, agent_id, channel_id,
             person_id, request_hash, opened_at, expires_at
         ) VALUES ($1, $2, $3, $4, $5, $6, NOW(), NOW() + INTERVAL '24 hours')
         ON CONFLICT (origin_id) DO NOTHING RETURNING origin_id",
    )
    .bind(identity.origin_id)
    .bind(source)
    .bind(identity.agent_id)
    .bind(identity.channel_id)
    .bind(identity.person_id)
    .bind(identity.request_hash)
    .fetch_optional(pool)
    .await?;
    Ok(inserted.is_some())
}

/// Settlement changes admission metadata without reopening a resolution recorded by an early ACK.
pub async fn settle_admission(
    pool: &PgPool,
    origin_id: &str,
    settlement: &AdmissionSettlement<'_>,
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE imsg_reply_obligations SET
             admission = $2, admission_kind = $3, admission_result = $4,
             delivery_confirmed = $5,
             admitted_turn_id = COALESCE($6, admitted_turn_id),
             resolution = CASE
                 WHEN $2 = 'refused' AND resolution = 'open' THEN 'closed'
                 ELSE resolution END,
             closed_at = CASE
                 WHEN $2 = 'refused' AND resolution = 'open' THEN NOW()
                 ELSE closed_at END
         WHERE origin_id = $1 AND admission = 'admitting' AND admission_result IS NULL",
    )
    .bind(origin_id)
    .bind(settlement.admission)
    .bind(settlement.kind)
    .bind(settlement.result)
    .bind(settlement.delivery_confirmed)
    .bind(settlement.turn_id)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct DeliveryAuditEntry {
    pub entity_type: String,
    pub entity_id: String,
    pub actor: String,
    pub detail: Value,
}

impl DeliveryAuditEntry {
    pub async fn insert<'e>(&self, executor: impl PgExecutor<'e>) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
             VALUES ($1, $2, 'inject', $3, $4) RETURNING id",
        )
        .bind(&self.entity_type)
        .bind(&self.entity_id)
        .bind(&self.actor)
        .bind(&self.detail)
        .fetch_one(executor)
        .await?;
        Ok(())
    }

    /// A deferred originless audit can be flushed by several requests or after a lost commit reply.
    pub async fn insert_once(&self, pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
        let mut tx = lock_audit_id(pool, id).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM audit_logs
             WHERE entity_type = $1 AND entity_id = $2 AND action = 'inject'
               AND detail->>'audit_id' = $3::uuid::text)",
        )
        .bind(&self.entity_type)
        .bind(&self.entity_id)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            self.insert(&mut *tx).await?;
        }
        tx.commit().await
    }
}

/// Serialize immediate attempts and receipt replays for the same audit.
pub async fn lock_audit_id(
    pool: &PgPool,
    id: Uuid,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text, 8646))")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Persist the completed backend result before attempting its audit. The origin remains reserved.
pub async fn stage_audited_admission(
    pool: &PgPool,
    origin_id: &str,
    pending: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE imsg_reply_obligations SET admission_result = $2
         WHERE origin_id = $1 AND admission = 'admitting'
           AND (admission_result IS NULL OR admission_result = $2)
         RETURNING origin_id",
    )
    .bind(origin_id)
    .bind(pending)
    .fetch_one(pool)
    .await?;
    Ok(())
}

/// Only the transaction that changes the reserved row can insert its audit entry.
pub async fn settle_audited_admission(
    pool: &PgPool,
    origin_id: &str,
    pending: &Value,
) -> Result<bool, sqlx::Error> {
    let audit: DeliveryAuditEntry = serde_json::from_value(pending["pending_audit"].clone())
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
    let mut tx = pool.begin().await?;
    let changed = sqlx::query(
        "UPDATE imsg_reply_obligations SET admission = 'admitted',
             admission_result = $2::jsonb->'response', admission_kind = $2::jsonb->>'kind',
             delivery_confirmed = TRUE,
             admitted_turn_id = COALESCE($2::jsonb->>'turn_id', admitted_turn_id)
         WHERE origin_id = $1 AND admission = 'admitting'
           AND (admission_result IS NULL OR admission_result = $2)",
    )
    .bind(origin_id)
    .bind(pending)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() == 0 {
        return Ok(false);
    }
    audit.insert(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

/// Before a start or busy paste: the delivering admission names its episode candidate, once.
/// Each guarded UPDATE autocommits, so `true` means exactly one committed row.
pub async fn bind_episode(
    pool: &PgPool,
    origin_id: &str,
    episode: &str,
    nonce: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE imsg_reply_obligations SET episode_key = $2,
             inject_nonce = COALESCE($3, inject_nonce)
         WHERE origin_id = $1 AND admission = 'admitting'
           AND episode_key IS NULL AND queued_message_id IS NULL",
    )
    .bind(origin_id)
    .bind(episode)
    .bind(nonce)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// Before a queue write: the delivering admission names the queue entry it becomes.
pub async fn bind_queued(
    pool: &PgPool,
    origin_id: &str,
    queued_message_id: &str,
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE imsg_reply_obligations SET queued_message_id = $2
         WHERE origin_id = $1 AND admission = 'admitting'
           AND episode_key IS NULL AND queued_message_id IS NULL",
    )
    .bind(origin_id)
    .bind(queued_message_id)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// A start refused before any effect gives its candidate up, so no turn ever claims it.
pub async fn release_episode(
    pool: &PgPool,
    origin_id: &str,
    episode: &str,
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE imsg_reply_obligations SET episode_key = NULL
         WHERE origin_id = $1 AND admission = 'admitting' AND episode_key = $2
           AND inject_nonce IS NULL AND terminal_seen_at IS NULL",
    )
    .bind(origin_id)
    .bind(episode)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// A paste the pane refused leaves its busy episode: the GUID waits as queue entry `queued`, and
/// no end of that episode can count for it. The nonce stays for diagnosis.
pub async fn hand_back_busy(
    pool: &PgPool,
    origin_id: &str,
    (episode, nonce): (&str, &str),
    queued_message_id: &str,
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE imsg_reply_obligations SET episode_key = NULL,
             queued_message_id = $4, terminal_seen_at = NULL
         WHERE origin_id = $1 AND admission = 'admitting'
           AND episode_key = $2 AND inject_nonce = $3 AND queued_message_id IS NULL",
    )
    .bind(origin_id)
    .bind(episode)
    .bind(nonce)
    .bind(queued_message_id)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

#[cfg(test)]
#[path = "imsg_reply_tests.rs"]
mod tests;

#[cfg(test)]
mod external_admission_tests {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use serde_json::json;

    const SOURCE_MIGRATION: &str =
        include_str!("../../migrations/postgres/0152_imsg_external_admission.sql");

    async fn old_schema() -> (TestPostgresDb, PgPool) {
        let db = TestPostgresDb::create().await;
        let pool = crate::db::postgres::connect_test_pool_with_max_connections(
            &db.database_url,
            "origin source migration",
            2,
        )
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../migrations/postgres/0139_imsg_reply_obligations.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        (db, pool)
    }

    async fn reserve(pool: &PgPool, origin: &str, source: &str) -> Result<bool, sqlx::Error> {
        let identity = AdmissionIdentity {
            origin_id: origin,
            agent_id: "source-agent",
            channel_id: "7",
            person_id: 200,
            request_hash: "v2:source-test",
        };
        if source == "imessage" {
            reserve_admission(pool, &identity).await
        } else {
            reserve_admission_for_source(pool, &identity, source).await
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s4h_source_migration_preserves_old_rows_pg() {
        let (db, pool) = old_schema().await;
        assert!(reserve(&pool, "old-origin", "imessage").await.unwrap());
        sqlx::query(
            "UPDATE imsg_reply_obligations SET admission='admitted',
                 admission_kind='unconfirmed', delivery_confirmed=FALSE,
                 admission_result=$1, episode_key='old-episode', inject_nonce='old-nonce'
             WHERE origin_id='old-origin'",
        )
        .bind(json!({"status": 200, "body": {"delivery": "unconfirmed"}}))
        .execute(&pool)
        .await
        .unwrap();
        let snapshot = || {
            sqlx::query_scalar::<_, Value>(
                "SELECT to_jsonb(o) FROM imsg_reply_obligations o WHERE origin_id='old-origin'",
            )
            .fetch_one(&pool)
        };
        let before = snapshot().await.unwrap();
        sqlx::raw_sql(SOURCE_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(snapshot().await.unwrap(), before);
        let restored = read_obligation(&pool, "old-origin").await.unwrap().unwrap();
        assert_eq!(restored.source, "imessage");
        assert_eq!(restored.admission_kind.as_deref(), Some("unconfirmed"));
        let default_source: String = sqlx::query_scalar(
            "INSERT INTO imsg_reply_obligations
                 (origin_id,agent_id,channel_id,person_id,request_hash,opened_at,expires_at)
             VALUES ('default-origin','agent','7',200,'hash',NOW(),NOW()+INTERVAL '24 hours')
             RETURNING source",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(default_source, "imessage");
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s4h_source_migration_accepts_only_imessage_and_external_pg() {
        let (db, pool) = old_schema().await;
        let old_refusal = reserve(&pool, "before-external", "external")
            .await
            .unwrap_err();
        assert_eq!(
            old_refusal.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
        sqlx::raw_sql(SOURCE_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        for source in ["imessage", "external"] {
            assert!(reserve(&pool, source, source).await.unwrap());
            assert_eq!(
                read_obligation(&pool, source)
                    .await
                    .unwrap()
                    .unwrap()
                    .source,
                source
            );
        }
        let error = reserve(&pool, "unsupported", "discord").await.unwrap_err();
        let error = error.as_database_error().unwrap();
        assert_eq!(error.code().as_deref(), Some("23514"));
        assert_eq!(
            error.constraint(),
            Some("imsg_reply_obligations_source_check")
        );
        assert!(
            read_obligation(&pool, "unsupported")
                .await
                .unwrap()
                .is_none()
        );
        pool.close().await;
        db.drop().await;
    }
}
