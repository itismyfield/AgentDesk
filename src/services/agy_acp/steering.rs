use sqlx::PgConnection;
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::turns::{TurnReceipt, discord_delivery_origin, discord_turn_id};
use crate::services::tui_o::store::agy_delivery::TurnKey;

pub const LANE_INPUT: &str = "project-lane";

pub async fn input_fence(tx: &mut PgConnection, channel_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('agy-steering:' || $1, 0))")
        .bind(channel_id)
        .execute(tx)
        .await?;
    Ok(())
}

pub async fn steered_channel(tx: &mut PgConnection, channel_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM agy_acp_steering WHERE channel_id=$1)")
        .bind(channel_id)
        .fetch_one(tx)
        .await
}

mod recorded {
    use super::*;
    use crate::services::agy_acp::relay::Header;

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Joined {
        New,
        AlreadyOwned,
        Closed,
    }

    pub(crate) async fn join(
        pool: &PgPool,
        key: TurnKey,
        header: &Header,
        (provider, token): (&str, &str),
        message: u64,
        original: &str,
        admitted: impl FnOnce() -> bool + Send,
    ) -> Result<Joined, sqlx::Error> {
        if message == key.id.get() {
            return Ok(Joined::AlreadyOwned);
        }
        let channel = key.destination.to_string();
        let episode = key.id.to_string();
        let message_id = message.to_string();
        let mut tx = pool.begin().await?;
        input_fence(&mut tx, &channel).await?;
        let owner = message_owner(&mut *tx, key.destination.get(), message).await?;
        if owner.is_some() {
            return Ok(Joined::AlreadyOwned);
        }
        sqlx::query("LOCK TABLE global_stop IN SHARE MODE")
            .execute(&mut *tx)
            .await?;
        if !admitted() {
            return Ok(Joined::Closed);
        }
        let inserted = sqlx::query(
            "INSERT INTO agy_acp_steering
                (channel_id, message_id, turn_id, turn_nonce, execution_nonce, relay_log, original)
             SELECT channel_id, $2, $3, $4, $5, $6, $7 FROM sessions
              WHERE provider=$12 AND identity_kind='discord_channel'
                AND channel_id=$1 AND discord_token_hash=$8 AND active_turn_nonce=$9
                AND hosted_execution->>'execution_nonce'=$10 AND instance_id=$11
                AND status='turn_active' AND NOT EXISTS (SELECT 1 FROM global_stop)
             ON CONFLICT (channel_id, message_id) DO NOTHING",
        )
        .bind(&channel)
        .bind(&message_id)
        .bind(episode)
        .bind(key.nonce)
        .bind(header.execution_nonce)
        .bind(header.log_id)
        .bind(original)
        .bind(token)
        .bind(key.nonce.to_string())
        .bind(header.execution_nonce.simple().to_string())
        .bind(header.owner_node.as_deref())
        .bind(provider)
        .execute(&mut *tx)
        .await?;
        let joined = if inserted.rows_affected() == 1 {
            Joined::New
        } else {
            Joined::Closed
        };
        tx.commit().await?;
        Ok(joined)
    }

    pub async fn retract(
        pool: &PgPool,
        key: TurnKey,
        execution: Uuid,
        message: u64,
    ) -> Result<bool, sqlx::Error> {
        let channel = key.destination.to_string();
        let mut tx = pool.begin().await?;
        input_fence(&mut tx, &channel).await?;
        let removed = sqlx::query(
            "DELETE FROM agy_acp_steering WHERE channel_id=$1 AND message_id=$2
              AND turn_id=$3 AND turn_nonce=$4 AND execution_nonce=$5",
        )
        .bind(channel)
        .bind(message.to_string())
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(execution)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(removed.rows_affected() == 1)
    }

    pub async fn owns_message(
        pool: &PgPool,
        channel: u64,
        message: u64,
    ) -> Result<bool, sqlx::Error> {
        Ok(message_owner(pool, channel, message).await?.is_some())
    }

    pub(crate) async fn message_owner<'a>(
        executor: impl sqlx::PgExecutor<'a>,
        channel: u64,
        message: u64,
    ) -> Result<Option<(bool, bool)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT true AS confirmed, turn_id = $3 AS original FROM turns WHERE turn_id=$3 AND terminal_outcome IS NOT NULL
                        OR consumed_origin_ids @> ARRAY[$4]::TEXT[]
             UNION ALL SELECT true, turn_id = $3 FROM turns_archive WHERE turn_id=$3 AND terminal_outcome IS NOT NULL
                        OR consumed_origin_ids @> ARRAY[$4]::TEXT[]
             UNION ALL SELECT false, false FROM agy_acp_steering WHERE channel_id=$1 AND message_id=$2
             ORDER BY confirmed DESC, original DESC LIMIT 1",
        ).bind(channel.to_string()).bind(message.to_string())
         .bind(discord_turn_id(channel, message)).bind(discord_delivery_origin(channel, message))
         .fetch_optional(executor).await
    }

    pub async fn screen_inputs<'a>(
        executor: impl sqlx::PgExecutor<'a>,
        key: TurnKey,
        execution: Uuid,
    ) -> Result<Vec<(u64, String)>, sqlx::Error> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT message_id, original FROM agy_acp_steering
             WHERE channel_id=$1 AND turn_id=$2 AND turn_nonce=$3 AND execution_nonce=$4
             ORDER BY length(message_id), message_id",
        )
        .bind(key.destination.to_string())
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(execution)
        .fetch_all(executor)
        .await?;
        rows.into_iter()
            .map(|(id, text)| {
                id.parse()
                    .map(|id| (id, text))
                    .map_err(|e| sqlx::Error::Decode(Box::new(e)))
            })
            .collect()
    }

    pub async fn members<'a>(
        executor: impl sqlx::PgExecutor<'a>,
        key: TurnKey,
        execution: Uuid,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT message_id FROM agy_acp_steering
               WHERE channel_id=$1 AND turn_id=$2 AND turn_nonce=$3 AND execution_nonce=$4
               ORDER BY message_id",
        )
        .bind(key.destination.to_string())
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(execution)
        .fetch_all(executor)
        .await
    }

    pub async fn delivered(
        conn: &mut PgConnection,
        key: TurnKey,
        execution: Uuid,
        original: &TurnReceipt<'_>,
        usage: Option<crate::db::turns::TurnTokenUsage>,
    ) -> anyhow::Result<()> {
        let channel = key.destination.to_string();
        input_fence(&mut *conn, &channel).await?;
        let mut origins = original.consumed_origin_ids.to_vec();
        if crate::services::tui_input::input_key::is_discord_key(key.id.get()) {
            origins.push(discord_delivery_origin(key.destination.get(), key.id.get()));
        }
        for member in members(&mut *conn, key, execution).await? {
            let message = member.parse()?;
            origins.push(discord_turn_id(key.destination.get(), message));
            origins.push(discord_delivery_origin(key.destination.get(), message));
        }
        crate::db::turns::record_turn_receipt_checked(
            &mut *conn,
            &TurnReceipt {
                consumed_origin_ids: &origins,
                ..*original
            },
            true,
            usage,
            (channel != original.channel_id.trim()).then_some(key.destination.get()),
        )
        .await?;
        sqlx::query(
            "DELETE FROM agy_acp_steering
              WHERE channel_id=$1 AND turn_id=$2 AND turn_nonce=$3 AND execution_nonce=$4",
        )
        .bind(channel)
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(execution)
        .execute(conn)
        .await?;
        Ok(())
    }
}

pub(crate) use recorded::{Joined, join, message_owner};
pub use recorded::{delivered, members, owns_message, retract, screen_inputs};
