use futures::future::BoxFuture;
use poise::serenity_prelude::ChannelId;

use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{HeadlessTurnStartError, HeadlessTurnStartOutcome};

pub struct HeadlessTurnStart {
    pub owner_channel_id: ChannelId,
    pub turn_channel_id: ChannelId,
    pub owner_provider: ProviderKind,
    pub prompt: String,
    pub source: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub channel_name_hint: Option<String>,
    pub tmux_session_label: Option<String>,
}

pub struct HeadlessDmTurnStart {
    pub owner_channel_id: ChannelId,
    pub dm_channel_id: ChannelId,
    pub dm_user_id: u64,
    pub owner_provider: ProviderKind,
    pub prompt: String,
    pub source: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub tmux_session_label: Option<String>,
}

pub trait HeadlessTurnReservationView {
    fn turn_id(&self) -> &str;
}

pub trait HeadlessTurnPort: Send + Sync {
    type Reservation: HeadlessTurnReservationView + Send;

    fn reserve_headless_agent_turn(&self, channel_id: ChannelId) -> Self::Reservation;

    fn start_reserved_headless_agent_turn_with_owner_channel<'a>(
        &'a self,
        start: HeadlessTurnStart,
        reservation: Self::Reservation,
    ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>>;

    fn reserve_headless_agent_turn_in_dm<'a>(
        &'a self,
        owner_channel_id: ChannelId,
        dm_user_id: u64,
        owner_provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<(ChannelId, Self::Reservation), HeadlessTurnStartError>>;

    fn start_reserved_headless_agent_turn_in_dm<'a>(
        &'a self,
        start: HeadlessDmTurnStart,
        reservation: Self::Reservation,
    ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>>;
}
