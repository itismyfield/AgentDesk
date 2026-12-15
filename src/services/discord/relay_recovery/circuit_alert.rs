pub(in crate::services::discord::relay_recovery) struct CircuitAlertRequest {
    pub(in crate::services::discord::relay_recovery) content: String,
    pub(in crate::services::discord::relay_recovery) reason_code: String,
    pub(in crate::services::discord::relay_recovery) channel_id: u64,
}

impl CircuitAlertRequest {
    pub(in crate::services::discord::relay_recovery) fn target(&self) -> String {
        format!("channel:{}", self.channel_id)
    }
}

#[async_trait::async_trait]
pub(in crate::services::discord::relay_recovery) trait CircuitAlertEnqueue:
    Sync
{
    async fn enqueue(
        &self,
        pool: Option<&sqlx::PgPool>,
        request: &CircuitAlertRequest,
    ) -> Result<i64, String>;

    async fn activate(&self, pool: Option<&sqlx::PgPool>, id: i64) -> Result<bool, String>;

    async fn cancel(&self, pool: Option<&sqlx::PgPool>, id: i64) -> Result<(), String>;
}

const CIRCUIT_ALERT_DEDUPE_TTL_SECS: i64 = 30 * 24 * 60 * 60;

fn alert_message<'a>(
    target: &'a str,
    request: &'a CircuitAlertRequest,
) -> crate::services::message_outbox::OutboxMessage<'a> {
    crate::services::message_outbox::OutboxMessage {
        target,
        content: &request.content,
        bot: crate::domain::bot_role::UtilityBotRole::Announce.alias(),
        source: "stall_watchdog",
        reason_code: Some(&request.reason_code),
        session_key: None,
    }
}

pub(in crate::services::discord::relay_recovery) struct PgCircuitAlertEnqueue;

#[async_trait::async_trait]
impl CircuitAlertEnqueue for PgCircuitAlertEnqueue {
    async fn enqueue(
        &self,
        pool: Option<&sqlx::PgPool>,
        request: &CircuitAlertRequest,
    ) -> Result<i64, String> {
        let pool = pool.ok_or_else(|| "pg_pool unavailable".to_string())?;
        let target = request.target();
        crate::services::message_outbox::stage_outbox_pg_with_ttl(
            pool,
            alert_message(&target, request),
            CIRCUIT_ALERT_DEDUPE_TTL_SECS,
        )
        .await
        .map_err(|error| error.to_string())
    }

    async fn activate(&self, pool: Option<&sqlx::PgPool>, id: i64) -> Result<bool, String> {
        use crate::services::message_outbox::activate_or_confirm_staged_outbox_pg;
        use crate::services::message_outbox_circuit_authority::{
            ResumeActivation, activate_fenced_by_id,
        };
        let pool = pool.ok_or_else(|| "pg_pool unavailable".to_string())?;
        match activate_fenced_by_id(pool, id)
            .await
            .map_err(|error| error.to_string())?
        {
            ResumeActivation::Activated
            | ResumeActivation::AlreadyDeliverable
            | ResumeActivation::Terminal
            | ResumeActivation::RevokedOrFenced => Ok(true),
            ResumeActivation::Superseded
            | ResumeActivation::OwnerAdvanced
            | ResumeActivation::Missing => Ok(false),
            ResumeActivation::NotCircuit => activate_or_confirm_staged_outbox_pg(pool, id)
                .await
                .map_err(|error| error.to_string()),
            ResumeActivation::Unknown => {
                tracing::error!(
                    target: "agentdesk::discord::relay_recovery",
                    outbox_id = id,
                    "unknown circuit outbox status; refusing to reopen or deliver"
                );
                crate::services::observability::metrics::record_relay_circuit_activate_unknown();
                Ok(true)
            }
        }
    }

    async fn cancel(&self, pool: Option<&sqlx::PgPool>, id: i64) -> Result<(), String> {
        let pool = pool.ok_or_else(|| "pg_pool unavailable".to_string())?;
        crate::services::message_outbox::cancel_staged_outbox_pg(pool, id)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use crate::services::message_outbox_circuit_authority::{
        AuthorityReservation, StageHeldOutcome, reserve_next_authority, stage_held,
    };
    use sqlx::{PgPool, Row};

    use super::*;

    async fn setup(
        name: &str,
    ) -> Option<(crate::db::dispatch_test_db::DispatchPostgresTestDb, PgPool)> {
        let db =
            crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(name, name).await?;
        let pool = db.connect_and_migrate().await;
        Some((db, pool))
    }

    async fn active_owner(pool: &PgPool, channel_id: &str) {
        sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status) VALUES('discord',$1,'node-a',7,'active')")
            .bind(channel_id).execute(pool).await.unwrap();
    }

    fn request(channel_id: u64, reason: &str) -> CircuitAlertRequest {
        CircuitAlertRequest {
            content: "body".to_string(),
            reason_code: reason.to_string(),
            channel_id,
        }
    }

    #[tokio::test]
    async fn enqueue_default_off_leaves_all_circuit_columns_null_pg() {
        let Some((db, pool)) = setup("circuit_producer_default_off").await else {
            return;
        };
        active_owner(&pool, "46151").await;
        let result = PgCircuitAlertEnqueue
            .enqueue(Some(&pool), &request(46_151, "default-off"))
            .await;
        let id = result.unwrap();
        let row = sqlx::query("SELECT circuit_provider,circuit_channel_id,circuit_owner_instance_id,circuit_owner_generation,circuit_episode_key,circuit_baseline_relay_offset,circuit_open_generation,circuit_authority_epoch,circuit_dedupe_ttl_secs FROM message_outbox WHERE id=$1")
            .bind(id).fetch_one(&pool).await.unwrap();
        for column in [
            "circuit_provider",
            "circuit_channel_id",
            "circuit_owner_instance_id",
            "circuit_episode_key",
        ] {
            assert!(row.get::<Option<String>, _>(column).is_none(), "{column}");
        }
        for column in [
            "circuit_owner_generation",
            "circuit_baseline_relay_offset",
            "circuit_open_generation",
            "circuit_authority_epoch",
            "circuit_dedupe_ttl_secs",
        ] {
            assert!(row.get::<Option<i64>, _>(column).is_none(), "{column}");
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn activate_unknown_status_fails_safe_without_reopen_pg() {
        let Some((db, pool)) = setup("circuit_producer_unknown_status").await else {
            return;
        };
        active_owner(&pool, "46152").await;
        let coordinate = match reserve_next_authority(
            &pool,
            "discord",
            "46152",
            "node-a",
            7,
            "episode-unknown",
            10,
            1,
            None,
        )
        .await
        .unwrap()
        {
            AuthorityReservation::Reserved(coordinate) => coordinate,
            other => panic!("unexpected reservation: {other:?}"),
        };
        let alert = request(46_152, "unknown");
        let id = match stage_held(
            &pool,
            alert_message("channel:46152", &alert),
            &coordinate,
            300,
        )
        .await
        .unwrap()
        {
            StageHeldOutcome::Staged { id } => id,
            other => panic!("unexpected stage: {other:?}"),
        };
        crate::db::status_check_test_support::execute_with_status_check_lifted(
            &pool,
            "message_outbox",
            &format!("UPDATE message_outbox SET status='unexpected_status' WHERE id={id}"),
        )
        .await;
        assert!(
            PgCircuitAlertEnqueue
                .activate(Some(&pool), id)
                .await
                .unwrap()
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "unexpected_status");
        pool.close().await;
        db.drop().await;
    }
}
