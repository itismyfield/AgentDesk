use sqlx::PgConnection;
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::turns::{TurnReceipt, discord_delivery_origin, discord_turn_id};
use crate::services::tui_o::store::agy_delivery::TurnKey;

pub async fn input_fence(tx: &mut PgConnection, channel_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('agy-steering:' || $1, 0))")
        .bind(channel_id)
        .execute(tx)
        .await?;
    Ok(())
}

mod recorded {
    use super::*;
    use crate::services::agy_acp::relay::Header;

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Joined {
        New,
        Known(Custody),
        Closed,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Custody {
        Reserved,
        Confirmed,
    }

    pub(crate) async fn join(
        pool: &PgPool,
        key: TurnKey,
        header: &Header,
        (provider, token): (&str, &str),
        message: u64,
        (original, origins): (&str, &[String]),
    ) -> Result<Joined, sqlx::Error> {
        if message == key.id.get() {
            return Ok(Joined::Known(Custody::Confirmed));
        }
        let channel = key.destination.to_string();
        let episode = key.id.to_string();
        let message_id = message.to_string();
        let mut tx = pool.begin().await?;
        input_fence(&mut tx, &channel).await?;
        if let Some(known) = custody(&mut *tx, key.destination.get(), message).await? {
            return Ok(Joined::Known(known));
        }
        let inserted = sqlx::query(
            "INSERT INTO agy_acp_steering
                (channel_id, message_id, turn_id, turn_nonce, execution_nonce, relay_log, original, origin_ids, confirmed)
             SELECT channel_id, $2, $3, $4, $5, $6, $7, $13, FALSE FROM sessions
              WHERE provider=$12 AND identity_kind='discord_channel'
                AND channel_id=$1 AND discord_token_hash=$8 AND active_turn_nonce=$9
                AND hosted_execution->>'execution_nonce'=$10 AND instance_id=$11
                AND status='turn_active'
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
        .bind(origins)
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

    pub(crate) async fn confirm(
        pool: &PgPool,
        key: TurnKey,
        header: &Header,
        message: u64,
    ) -> Result<bool, sqlx::Error> {
        let confirmed = sqlx::query(
            "UPDATE agy_acp_steering SET confirmed=TRUE WHERE channel_id=$1 AND message_id=$2
              AND turn_id=$3 AND turn_nonce=$4 AND execution_nonce=$5 AND relay_log=$6",
        )
        .bind(key.destination.to_string())
        .bind(message.to_string())
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(header.execution_nonce)
        .bind(header.log_id)
        .execute(pool)
        .await?;
        Ok(confirmed.rows_affected() == 1)
    }

    pub async fn release_reserved(
        pool: &PgPool,
        channel: u64,
        message: u64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "DELETE FROM agy_acp_steering
              WHERE channel_id=$1 AND message_id=$2 AND NOT confirmed",
        )
        .bind(channel.to_string())
        .bind(message.to_string())
        .execute(pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn retract(
        pool: &PgPool,
        key: TurnKey,
        header: &Header,
        message: u64,
    ) -> Result<bool, sqlx::Error> {
        let channel = key.destination.to_string();
        let mut tx = pool.begin().await?;
        input_fence(&mut tx, &channel).await?;
        let removed = sqlx::query(
            "DELETE FROM agy_acp_steering WHERE channel_id=$1 AND message_id=$2
              AND turn_id=$3 AND turn_nonce=$4 AND execution_nonce=$5 AND relay_log=$6",
        )
        .bind(channel)
        .bind(message.to_string())
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(header.execution_nonce)
        .bind(header.log_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(removed.rows_affected() == 1)
    }

    pub async fn custody<'a>(
        executor: impl sqlx::PgExecutor<'a>,
        channel: u64,
        message: u64,
    ) -> Result<Option<Custody>, sqlx::Error> {
        let confirmed: Option<bool> = sqlx::query_scalar(
            "SELECT CASE
                WHEN EXISTS(SELECT 1 FROM turns WHERE turn_id=$3 AND terminal_outcome IS NOT NULL
                        OR consumed_origin_ids @> ARRAY[$4]::TEXT[])
                  OR EXISTS(SELECT 1 FROM turns_archive WHERE turn_id=$3 AND terminal_outcome IS NOT NULL
                        OR consumed_origin_ids @> ARRAY[$4]::TEXT[]) THEN TRUE
                ELSE (SELECT confirmed FROM agy_acp_steering WHERE channel_id=$1 AND message_id=$2)
             END",
        )
        .bind(channel.to_string())
        .bind(message.to_string())
        .bind(discord_turn_id(channel, message))
        .bind(discord_delivery_origin(channel, message))
        .fetch_one(executor)
        .await?;
        Ok(confirmed.map(|confirmed| match confirmed {
            true => Custody::Confirmed,
            false => Custody::Reserved,
        }))
    }

    pub async fn turn_joined_by(
        pool: &PgPool,
        channel: u64,
        origin: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT turn_id FROM agy_acp_steering
              WHERE channel_id=$1 AND confirmed AND origin_ids @> ARRAY[$2]::TEXT[] LIMIT 1",
        )
        .bind(channel.to_string())
        .bind(origin)
        .fetch_optional(pool)
        .await
    }

    pub async fn members<'a>(
        executor: impl sqlx::PgExecutor<'a>,
        key: TurnKey,
        execution: Uuid,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT message_id FROM agy_acp_steering
               WHERE channel_id=$1 AND turn_id=$2 AND turn_nonce=$3 AND execution_nonce=$4
                 AND confirmed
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
        let callers: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT unnest(origin_ids) FROM agy_acp_steering
              WHERE channel_id=$1 AND turn_id=$2 AND turn_nonce=$3 AND execution_nonce=$4
                AND confirmed",
        )
        .bind(&channel)
        .bind(key.id.to_string())
        .bind(key.nonce)
        .bind(execution)
        .fetch_all(&mut *conn)
        .await?;
        origins.extend(callers);
        crate::db::turns::record_turn_receipt_checked(
            &mut *conn,
            &TurnReceipt {
                consumed_origin_ids: &origins,
                ..*original
            },
            true,
            usage,
            None,
        )
        .await?;
        sqlx::query(
            "DELETE FROM agy_acp_steering
              WHERE channel_id=$1 AND turn_id=$2 AND turn_nonce=$3 AND execution_nonce=$4
                AND confirmed",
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

pub use recorded::{Custody, custody, delivered, members, release_reserved, turn_joined_by};
pub(crate) use recorded::{Joined, confirm, join, retract};
