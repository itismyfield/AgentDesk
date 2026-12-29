use super::*;
use crate::services::chat::shared_state::{ChannelCache, TurnIo};

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct IntakeDeps<'a> {
    pub io: TurnIo,
    pub cache: Option<ChannelCache>,
    pub ctx_for_chained_dispatch: Option<TurnIo>,
    pub shared: &'a Arc<SharedData>,
    pub token: &'a str,
}

pub struct QueueTransport<'a> {
    pub(in crate::services::chat) io: TurnIo,
    pub(in crate::services::chat) cache: Option<ChannelCache>,
    pub(in crate::services::chat) gateway: Option<TurnIo>,
    pub(in crate::services::chat) token: &'a str,
}

impl<'a> QueueTransport<'a> {
    pub fn from_runtime(shared: &'a SharedData) -> Option<Self> {
        Some(Self {
            io: shared.turn_io()?,
            cache: shared.http.channel_cache(),
            gateway: shared.gateway_io(),
            token: shared.http.cached_bot_token.get()?,
        })
    }

    pub fn intake_deps<'b>(&'b self, shared: &'b Arc<SharedData>) -> IntakeDeps<'b> {
        IntakeDeps {
            io: self.io.clone(),
            cache: self.cache.clone(),
            ctx_for_chained_dispatch: self.gateway.clone(),
            shared,
            token: self.token,
        }
    }
}
