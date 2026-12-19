//! Read-only rows that keep a channel out of its first O activation: open intake routes and
//! sessions owned by another node.

pub mod owner;

use super::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Transaction};

/// Keeps intake writers behind the facts until the channel's init has been published.
pub struct IntakeFence {
    _transaction: Option<Transaction<'static, Postgres>>,
}

impl IntakeFence {
    #[cfg(any(test, feature = "test-support"))]
    pub fn empty_for_test() -> Self {
        Self { _transaction: None }
    }

    pub async fn has_saved_provider_session(
        &mut self,
        provider: &str,
        channel_id: &str,
    ) -> Result<bool, sqlx::Error> {
        let transaction = self._transaction.as_mut().ok_or(sqlx::Error::RowNotFound)?;
        saved_provider_session(&mut **transaction, provider, channel_id).await
    }

    pub async fn release(mut self) -> Result<(), sqlx::Error> {
        if let Some(transaction) = self._transaction.take() {
            transaction.rollback().await?;
        }
        Ok(())
    }
}

pub async fn saved_claude_session<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    channel_id: &str,
) -> Result<bool, sqlx::Error> {
    saved_provider_session(executor, "claude", channel_id).await
}

pub async fn saved_provider_session<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    provider: &str,
    channel_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (
                SELECT 1 FROM sessions
                WHERE provider = $2
                  AND (channel_id = $1 OR (channel_id IS NULL AND thread_channel_id = $1))
                  AND identity_kind IS DISTINCT FROM 'scheduled_snapshot'
                  AND (identity_kind IS NOT NULL
                       OR COALESCE(session_key, '') NOT LIKE ('%:AgentDesk-' || $2 || '-scheduled-%'))
                  AND (NULLIF(BTRIM(claude_session_id), '') IS NOT NULL
                       OR NULLIF(BTRIM(raw_provider_session_id), '') IS NOT NULL)
            )",
    )
    .bind(channel_id)
    .bind(provider)
    .fetch_one(executor)
    .await
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ActivationRows {
    pub open_intake: i64,
    pub foreign_sessions: i64,
}

async fn count_foreign_sessions<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    channel_id: &str,
    local_instance: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions
          WHERE channel_id = $1
            AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected', 'aborted')
            AND NULLIF(BTRIM(instance_id), '') IS NOT NULL
            AND BTRIM(instance_id) <> $2",
    )
    .bind(channel_id)
    .bind(local_instance)
    .fetch_one(executor)
    .await
}

/// Counts the channel's open intake rows and its live sessions owned by any instance other than
/// `local_instance`, using the owner predicate the intake router resolves owners with.
pub async fn activation_rows(
    pool: &PgPool,
    channel_id: &str,
    local_instance: &str,
) -> Result<ActivationRows, sqlx::Error> {
    let open_intake: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM intake_outbox
          WHERE channel_id = $1 AND status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})"
    )))
    .bind(channel_id)
    .fetch_one(pool)
    .await?;
    Ok(ActivationRows {
        open_intake,
        foreign_sessions: count_foreign_sessions(pool, channel_id, local_instance).await?,
    })
}

/// A prelaunch read skips an unclaimed Claude input row for this instance no other owner stamped:
/// its worker holds it for the launch. Another provider's row blocks until its worker settles it.
async fn read_activation_rows(
    connection: &mut PgConnection,
    channel_id: &str,
    local_instance: &str,
    prelaunch: Option<&str>,
) -> Result<ActivationRows, sqlx::Error> {
    let open_intake: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM intake_outbox
          WHERE channel_id = $1 AND status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})
            AND NOT ($2::text IS NOT NULL AND status = 'pending' AND claim_owner IS NULL
                     AND COALESCE(owner_instance_id, $3) = $3 AND target_instance_id = $3
                     AND LOWER(BTRIM(provider)) = $2)"
    )))
    .bind(channel_id)
    .bind(prelaunch)
    .bind(local_instance)
    .fetch_one(&mut *connection)
    .await?;
    Ok(ActivationRows {
        open_intake,
        foreign_sessions: count_foreign_sessions(connection, channel_id, local_instance).await?,
    })
}

/// SHARE conflicts with every intake DML path, including writes made by another node. For a
/// `prelaunch` init this instance's unclaimed pending input rows do not block.
pub async fn fenced_activation_rows(
    pool: &PgPool,
    channel_id: &str,
    local_instance: &str,
    prelaunch: Option<&str>,
) -> Result<(IntakeFence, ActivationRows, i64), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *transaction)
        .await?;
    sqlx::query("LOCK TABLE intake_outbox IN SHARE MODE")
        .execute(&mut *transaction)
        .await?;
    let rows =
        read_activation_rows(&mut transaction, channel_id, local_instance, prelaunch).await?;
    let queued_bodies = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox
         WHERE target = $1 AND source = 'headless_turn' AND status IN ('pending', 'processing')",
    )
    .bind(format!("channel:{channel_id}"))
    .fetch_one(&mut *transaction)
    .await?;
    Ok((
        IntakeFence {
            _transaction: Some(transaction),
        },
        rows,
        queued_bodies,
    ))
}

#[cfg(test)]
#[path = "o_channel_activation_fence_tests.rs"]
mod fence_tests;

#[cfg(test)]
mod postgres_tests {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;

    async fn intake(pool: &PgPool, channel: &str, key: &str, status: &str) {
        sqlx::query(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id, channel_id,
                user_msg_id, request_owner_id, user_text, turn_kind, agent_id,
                provider, status, claim_owner
             ) VALUES ('worker', 'leader', $1, $2, 'user', 'hi', 'standard', 'agent',
                'claude', $3, 'worker')",
        )
        .bind(channel)
        .bind(key)
        .bind(status)
        .execute(pool)
        .await
        .expect("seed intake row"); // agentdesk-audit: allow-unwrap — PostgreSQL test assertion
    }

    async fn session<'e>(
        executor: impl sqlx::Executor<'e, Database = Postgres>,
        key: &str,
        channel: &str,
        instance: &str,
        status: &str,
    ) {
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, channel_id, instance_id)
             VALUES ($1, 'claude', $2, $3, $4)",
        )
        .bind(key)
        .bind(status)
        .bind(channel)
        .bind(instance)
        .execute(executor)
        .await
        .expect("seed session row"); // agentdesk-audit: allow-unwrap — PostgreSQL test assertion
    }

    async fn rows(pool: &PgPool, channel: &str) -> ActivationRows {
        activation_rows(pool, channel, "gateway")
            .await
            .expect("activation rows") // agentdesk-audit: allow-unwrap — PostgreSQL test assertion
    }

    #[tokio::test]
    async fn activation_fence_distinguishes_saved_claude_thread_sessions_pg()
    -> Result<(), sqlx::Error> {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO sessions (
                session_key, provider, status, identity_kind, channel_id,
                thread_channel_id, claude_session_id, raw_provider_session_id
             ) VALUES
                ('host:current', 'claude', 'disconnected', NULL, '17', NULL, 'saved', NULL),
                ('host:old-thread', 'claude', 'disconnected', NULL, NULL, '18', ' ', 'raw-saved'),
                ('host:canonical', 'claude', 'disconnected', NULL, '16', '19', 'saved', NULL),
                ('host:other-provider', 'codex', 'disconnected', NULL, '19', NULL, 'saved', NULL),
                ('host:detached-snapshot', 'claude', 'disconnected', 'scheduled_snapshot', '19', NULL, 'saved', NULL),
                ('host:AgentDesk-claude-scheduled-old', 'claude', 'disconnected', NULL, '19', NULL, 'saved', NULL),
                ('host:AgentDesk-claude-scheduled-agent', 'claude', 'disconnected', 'discord_channel', '20', NULL, 'saved', NULL)",
         )
        .execute(&pool)
        .await?;

        assert!(
            IntakeFence::empty_for_test()
                .has_saved_provider_session("claude", "19")
                .await
                .is_err()
        );
        let (mut fence, _, _) =
            fenced_activation_rows(&pool, "19", "gateway", Some("claude")).await?;
        assert!(fence.has_saved_provider_session("claude", "17").await?);
        assert!(fence.has_saved_provider_session("claude", "18").await?);
        assert!(!fence.has_saved_provider_session("claude", "19").await?);
        assert!(fence.has_saved_provider_session("claude", "20").await?);
        fence.release().await?;
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn activation_rows_count_only_open_intake_and_foreign_live_sessions_of_the_channel_pg()
    -> Result<(), sqlx::Error> {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        intake(&pool, "7", "done", "done").await;
        intake(&pool, "8", "other", "pending").await;
        session(&pool, "local", "7", "gateway", "idle").await;
        session(&pool, "gone", "7", "runner", "disconnected").await;
        session(&pool, "blank", "7", " ", "idle").await;
        session(&pool, "elsewhere", "8", "runner", "turn_active").await;
        assert_eq!(rows(&pool, "7").await, ActivationRows::default());

        intake(&pool, "7", "open", "spawned").await;
        session(&pool, "runner", "7", "runner", "idle").await;
        let expected = ActivationRows {
            open_intake: 1,
            foreign_sessions: 1,
        };
        assert_eq!(rows(&pool, "7").await, expected);

        let mut transaction = pool.begin().await?;
        session(&mut *transaction, "extra", "7", "worker", "idle").await;
        assert_eq!(
            count_foreign_sessions(&mut *transaction, "7", "gateway").await?,
            2
        );
        transaction.rollback().await?;
        assert_eq!(rows(&pool, "7").await, expected);
        pool.close().await;
        pg_db.drop().await;
        Ok(())
    }
}
