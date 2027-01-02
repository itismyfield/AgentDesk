use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::{
    self,
    outbound::ports,
    shared_state::{BotPort, Messenger, OriginalInput, RuntimePorts},
};
use std::sync::Arc;

#[cfg(any(test, feature = "test-support"))]
#[path = "inbound.rs"]
mod inbound;
#[cfg(any(test, feature = "test-support"))]
pub use inbound::READER;
#[cfg(any(test, feature = "test-support"))]
pub const DISCORD_MESSENGER: Messenger = discord(inbound::thread_starter, inbound::original);

pub fn post_url(guild: Option<u64>, channel: ChannelId, message: Option<MessageId>) -> String {
    let guild = guild.map_or_else(|| "@me".to_owned(), |guild| guild.to_string());
    let mut url = format!("https://discord.com/channels/{guild}/{channel}");
    if let Some(message) = message {
        url.push_str(&format!("/{message}"));
    }
    url
}

pub const fn discord(
    thread_starter: BotPort<(ChannelId, ChannelId, MessageId), Option<String>>,
    original: BotPort<(ChannelId, MessageId), Result<OriginalInput, &'static str>>,
) -> Messenger {
    Messenger {
        post_url,
        fallback_notice: chat::terminal::notice_gateway::fallback_notice_sender,
        deliver_card: |s, p, c, e| {
            Box::pin(chat::terminal::notice_gateway::deliver_card(s, p, c, e))
        },
        draw_card: chat::button_cards::draw_card,
        provider_sender: |s, p, c| {
            Box::pin(chat::terminal::notice_gateway::channel_provider_sender(
                s, p, c,
            ))
        },
        outbound: ports::outbound,
        channel: ports::channel,
        message: ports::message,
        marked_message: ports::marked_message,
        thread_starter,
        original,
        user_name: ports::user_name,
        safety_refused: ports::safety_refused,
        archive_threads: ports::archive_threads,
        safety_reset: ports::safety_reset,
        typing: ports::typing,
        open_thread: ports::open_thread,
        close_thread: ports::close_thread,
    }
}

pub fn registry(runtime: RuntimePorts) -> chat::status::HealthRegistry {
    use chat::outbound::bot_http::{BotHandles, clients};
    use chat::outbound::channel::turn_io;
    use chat::shared_state::{RegistryMessenger, RegistryPorts};
    use chat::status::{HealthRegistry, reply_bots};
    let handles = Arc::new(BotHandles::default());
    HealthRegistry::with_ports(RegistryPorts {
        api_timestamps: handles.api_slots(),
        clients: Box::new(handles),
        runtime,
        init: |r| reply_bots::init_utility_bots(clients(r)),
        reply: |r, c| reply_bots::init_reply_bots(clients(r), c),
        identity: |r, role| Box::pin(clients(r).utility_bot_user_id_resolution(role)),
        messenger: |_| RegistryMessenger {
            routine: |r, bot| Box::pin(chat::routine_delivery::routine_bot(clients(r), bot)),
            edit_delegation: |r, origin, worker, details| {
                Box::pin(chat::delegation_card::edit(r, origin, worker, details))
            },
            channel: |r, bot| {
                Box::pin(async move {
                    let http = clients(r)
                        .resolve_bot_http(bot)
                        .await
                        .map_err(|(_, body)| body)?;
                    Ok(turn_io(&http))
                })
            },
            delete: chat::outbound::registry::delete,
            handoff: chat::outbound::registry::handoff,
        },
    })
}
