use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::{
    AgentTurnTarget, HealthRegistry, HumanInputCaller, HumanInputDelivery, HumanInputError,
};
use crate::services::discord::session_locator;

pub(super) struct DeliveryAudit<'a> {
    pub(super) pool: &'a PgPool,
    pub(super) registry: &'a HealthRegistry,
    pub(super) target: &'a AgentTurnTarget,
    actor: &'static str,
}

impl<'a> DeliveryAudit<'a> {
    pub(super) fn new(
        pool: &'a PgPool,
        registry: &'a HealthRegistry,
        target: &'a AgentTurnTarget,
        caller: HumanInputCaller,
    ) -> Self {
        let actor = match caller {
            HumanInputCaller::ServerToken => "api:server-admin",
            HumanInputCaller::LocalProcess => "api:loopback",
        };
        Self {
            pool,
            registry,
            target,
            actor,
        }
    }

    /// Called only with the result of a fresh delivery, inside any origin claim.
    pub(super) async fn delivered(
        &self,
        identity: &str,
        line: Option<&str>,
        result: Result<HumanInputDelivery, HumanInputError>,
    ) -> Result<HumanInputDelivery, HumanInputError> {
        self.record(&result).await;
        super::super::imessage_input_notice::delivered(
            self.pool,
            self.target.channel_id,
            identity,
            line,
            result,
        )
        .await
    }

    async fn record(&self, result: &Result<HumanInputDelivery, HumanInputError>) {
        let (outcome, session_key) = match result {
            Ok(HumanInputDelivery::Started { .. }) => ("started", self.session_key().await),
            Ok(HumanInputDelivery::Queued { .. }) => ("queued", None),
            Ok(HumanInputDelivery::Injected { .. }) => ("injected", self.session_key().await),
            Ok(HumanInputDelivery::Unconfirmed { .. }) | Err(_) => return,
        };
        let channel_id = self.target.channel_id.to_string();
        let (entity_type, entity_id) = match session_key.as_deref() {
            Some(key) => ("session", key),
            None => ("channel", channel_id.as_str()),
        };
        let detail = serde_json::json!({ "channel_id": channel_id, "outcome": outcome });
        if let Err(error) = sqlx::query(
            "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
             VALUES ($1, $2, 'inject', $3, $4)",
        )
        .bind(entity_type)
        .bind(entity_id)
        .bind(self.actor)
        .bind(detail)
        .execute(self.pool)
        .await
        {
            tracing::warn!(channel_id, outcome, %error, "turn delivery audit insert failed");
        }
    }

    async fn session_key(&self) -> Option<String> {
        let target = self.target;
        let shared = self
            .registry
            .shared_for_provider_on_channel(
                &target.provider,
                ChannelId::new(target.logical_channel()),
            )
            .await?;
        session_locator::current_row(
            self.pool,
            &shared.token_hash,
            &target.provider,
            target.channel_id,
        )
        .await
        .ok()
        .flatten()
        .map(|(_, key)| key)
    }
}
