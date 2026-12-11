use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::{AgentTurnTarget, HealthRegistry, HumanInputDelivery, HumanInputError};
use crate::api_caller_observability::AuthStrength;
use crate::db::imsg_reply::DeliveryAuditEntry;
use crate::services::discord::session_locator;
use crate::services::imsg_reply::admission::AuditedDelivery;

pub(super) struct DeliveryAudit<'a> {
    pub(super) pool: &'a PgPool,
    pub(super) registry: &'a HealthRegistry,
    pub(super) target: &'a AgentTurnTarget,
    auth_strength: AuthStrength,
}

impl<'a> DeliveryAudit<'a> {
    pub(super) fn new(
        pool: &'a PgPool,
        registry: &'a HealthRegistry,
        target: &'a AgentTurnTarget,
        auth_strength: AuthStrength,
    ) -> Self {
        Self {
            pool,
            registry,
            target,
            auth_strength,
        }
    }

    /// Called only with the result of a fresh delivery, inside any origin claim.
    pub(super) async fn delivered(
        &self,
        identity: &str,
        line: Option<&str>,
        result: Result<HumanInputDelivery, HumanInputError>,
    ) -> AuditedDelivery {
        let audit = self.entry(&result).await;
        let result = super::super::imessage_input_notice::delivered(
            self.pool,
            self.target.channel_id,
            identity,
            line,
            result,
        )
        .await;
        (result, audit)
    }

    async fn entry(
        &self,
        result: &Result<HumanInputDelivery, HumanInputError>,
    ) -> Option<DeliveryAuditEntry> {
        let (outcome, session_key) = match result {
            Ok(HumanInputDelivery::Started { .. }) => ("started", self.session_key().await),
            Ok(HumanInputDelivery::Queued { .. }) => ("queued", None),
            Ok(HumanInputDelivery::Injected { .. }) => ("injected", self.session_key().await),
            Ok(HumanInputDelivery::Unconfirmed { .. }) | Err(_) => return None,
        };
        let channel_id = self.target.channel_id.to_string();
        let (entity_type, entity_id) = match session_key.as_deref() {
            Some(key) => ("session", key),
            None => ("channel", channel_id.as_str()),
        };
        let mut detail = serde_json::json!({ "channel_id": channel_id, "outcome": outcome });
        if let Some(key) = session_key.as_deref() {
            detail["session_key"] = serde_json::json!(key);
        }
        let actor = match self.auth_strength {
            AuthStrength::ServerAdmin => "api:server-admin",
            AuthStrength::None | AuthStrength::Loopback | AuthStrength::TailnetPeer => {
                detail["auth_strength"] = serde_json::json!("none");
                "api:unauthenticated"
            }
        };
        Some(DeliveryAuditEntry {
            entity_type: entity_type.to_owned(),
            entity_id: entity_id.to_owned(),
            actor: actor.to_owned(),
            detail,
        })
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
