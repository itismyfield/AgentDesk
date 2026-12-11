use futures::future::BoxFuture;
use poise::serenity_prelude::ChannelId;

use crate::services::provider::ProviderKind;

pub trait RoutineProcessPort: Send + Sync {
    fn cancel_routine_process_turn<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel: ChannelId,
        turn_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, bool>;
}
