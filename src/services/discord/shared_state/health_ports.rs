use crate::services::discord::SharedData;
use std::sync::Arc;

#[derive(Clone)]
pub struct UnboundRuntimeSnapshot {
    pub generation: u64,
    pub entries: Vec<(String, Arc<SharedData>)>,
}

use super::super::health::{HealthRegistry, UtilityBotUserIdResolution};
use super::{PortFuture, RuntimePorts, TurnIo};
use crate::domain::{
    bot_role::UtilityBotRole,
    ids::{ChannelId, MessageId},
    outbound::key::ManualOutboundDeliveryId,
};
use crate::services::discord::{agent_handoff::ManualSend, command_audit::CommandActor};
use crate::services::routines::discord_port::RoutineBotHttpResult;

pub(in crate::services::discord) struct RegistryPorts {
    pub clients: Box<dyn std::any::Any + Send + Sync>,
    pub runtime: RuntimePorts,
    pub init: fn(&HealthRegistry),
    pub reply: fn(&HealthRegistry, &crate::config::Config),
    pub identity: fn(&HealthRegistry, UtilityBotRole) -> PortFuture<'_, UtilityBotUserIdResolution>,
    pub routine: for<'a> fn(&'a HealthRegistry, &'a str) -> PortFuture<'a, RoutineBotHttpResult>,
    pub channel: for<'a> fn(&'a HealthRegistry, &'a str) -> PortFuture<'a, Result<TurnIo, String>>,
    pub delete: for<'a> fn(
        &'a HealthRegistry,
        &'a str,
        ChannelId,
        MessageId,
    ) -> PortFuture<'a, Result<(), String>>,
    pub handoff: for<'a> fn(
        &'a HealthRegistry,
        &'a sqlx::PgPool,
        (&'a str, &'a str, &'a str, &'a str),
        Option<ManualOutboundDeliveryId<'a>>,
        CommandActor,
    ) -> PortFuture<'a, ManualSend>,
}
