use crate::domain::ids::ChannelId;
use sqlx::PgPool;

use super::{AgentTurnTarget, HealthRegistry, HumanInputDelivery, HumanInputError};
use crate::db::imsg_reply::DeliveryAuditEntry;
use crate::services::chat::session_locator;
use crate::services::imsg_reply::admission::AuditedDelivery;
use crate::services::session_forwarding::AuditCaller;

pub(super) struct DeliveryAudit<'a> {
    pub(super) pool: &'a PgPool,
    pub(super) registry: &'a HealthRegistry,
    pub(super) target: &'a AgentTurnTarget,
    caller: AuditCaller,
    phone: bool,
}

impl<'a> DeliveryAudit<'a> {
    pub(super) fn new(
        pool: &'a PgPool,
        registry: &'a HealthRegistry,
        target: &'a AgentTurnTarget,
        caller: AuditCaller,
        phone: bool,
    ) -> Self {
        Self {
            pool,
            registry,
            target,
            caller,
            phone,
        }
    }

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
        let actor = if self.phone {
            "api:phone".to_owned()
        } else {
            self.caller.actor(&mut detail)
        };
        Some(DeliveryAuditEntry {
            entity_type: entity_type.to_owned(),
            entity_id: entity_id.to_owned(),
            actor,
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
