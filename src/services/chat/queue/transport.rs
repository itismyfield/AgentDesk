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
    pub io: TurnIo,
    pub cache: Option<ChannelCache>,
    pub token: &'a str,
}

impl<'a> QueueTransport<'a> {
    pub fn from_runtime(shared: &'a SharedData, channel: ChannelId) -> Option<Self> {
        Some(Self {
            io: shared.turn_io(channel)?,
            cache: shared.http.channel_cache(),
            token: shared.http.cached_bot_token.get()?,
        })
    }

    pub fn intake_deps<'b>(&'b self, shared: &'b Arc<SharedData>) -> IntakeDeps<'b> {
        IntakeDeps {
            io: self.io.clone(),
            cache: self.cache.clone(),
            ctx_for_chained_dispatch: None,
            shared,
            token: self.token,
        }
    }
}
