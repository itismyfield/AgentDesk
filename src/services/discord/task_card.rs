use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::http::message_text;
use adk_runtime::services::discord_http::admitted;
use chrono::{DateTime, Utc};
use poise::serenity_prelude as serenity;

use super::content_hash;

use super::{
    CardBot, CardDeliveryClients, CardPostReconcile, TaskCardTransport, TaskCardTransportError,
};

#[derive(Clone)]
pub struct DiscordTaskCardTransport {
    shared: Arc<super::super::SharedData>,
    bots: Vec<(CardBot, Arc<serenity::Http>)>,
}

impl DiscordTaskCardTransport {
    pub fn new(
        shared: Arc<super::super::SharedData>,
        bots: impl IntoIterator<Item = (CardBot, Arc<serenity::Http>)>,
    ) -> (CardDeliveryClients, Self) {
        let bots: Vec<_> = bots.into_iter().collect();
        let clients = CardDeliveryClients::new(bots.iter().map(|(bot, _)| bot.clone()));
        (clients, Self { shared, bots })
    }

    fn http(&self, bot: &CardBot) -> Result<&Arc<serenity::Http>, TaskCardTransportError> {
        self.bots
            .iter()
            .find(|(candidate, _)| candidate.key == bot.key)
            .map(|(_, http)| http)
            .ok_or_else(|| TaskCardTransportError::Permanent("task-card bot unavailable".into()))
    }
}

fn map_card_post_error(
    error: super::super::gateway::ClassifiedOutboundPostError,
) -> TaskCardTransportError {
    match error {
        super::super::gateway::ClassifiedOutboundPostError::Transient(error) => {
            TaskCardTransportError::Transient(error)
        }
        super::super::gateway::ClassifiedOutboundPostError::Permanent(error) => {
            TaskCardTransportError::Permanent(error)
        }
    }
}

impl TaskCardTransport for DiscordTaskCardTransport {
    async fn post_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        content: &str,
        nonce: &str,
        status: Option<&'static str>,
    ) -> Result<u64, TaskCardTransportError> {
        super::super::gateway::send_outbound_message_with_nonce_classified(
            self.http(bot)?.clone(),
            self.shared.clone(),
            ChannelId::new(channel_id),
            content,
            nonce,
            status,
        )
        .await
        .map(|message_id| message_id.get())
        .map_err(map_card_post_error)
    }

    async fn edit_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        message_id: u64,
        content: &str,
        status: Option<&'static str>,
    ) -> Result<(), TaskCardTransportError> {
        super::super::gateway::edit_outbound_message_classified(
            self.http(bot)?.clone(),
            self.shared.clone(),
            ChannelId::new(channel_id),
            MessageId::new(message_id),
            content,
            status,
        )
        .await
        .map_err(|error| match error {
            super::super::gateway::ClassifiedOutboundEditError::ConfirmedMissing(error) => {
                TaskCardTransportError::ConfirmedMissing(error)
            }
            super::super::gateway::ClassifiedOutboundEditError::Other(error) => {
                TaskCardTransportError::Transient(error)
            }
        })
    }

    async fn delete_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        message_id: u64,
    ) -> Result<(), TaskCardTransportError> {
        let http = self.http(bot)?.clone();
        let channel = ChannelId::new(channel_id);
        crate::services::chat::discord_io::rate_limit_wait(&self.shared.api_timestamps, channel)
            .await;
        if crate::services::chat::outbound::ports::discard_post(
            http,
            channel,
            MessageId::new(message_id),
        )
        .await
        {
            Ok(())
        } else {
            Err(TaskCardTransportError::Transient(
                "could not remove obsolete task card part".into(),
            ))
        }
    }

    async fn reconcile_card_post(
        &self,
        bot: &CardBot,
        channel_id: u64,
        nonce: &str,
        expected_content_hash: &str,
        post_started_at: chrono::DateTime<chrono::Utc>,
    ) -> CardPostReconcile {
        let http = match self.http(bot) {
            Ok(http) => http,
            Err(error) => return CardPostReconcile::Permanent(error.to_string()),
        };
        reconcile_post(
            http,
            channel_id,
            nonce,
            None,
            &[expected_content_hash],
            post_started_at,
        )
        .await
    }
}

pub(crate) async fn reconcile_post(
    http: &serenity::Http,
    channel_id: u64,
    nonce: &str,
    mailbox_bot: Option<u64>,
    expected_content_hashes: &[&str],
    post_started_at: chrono::DateTime<chrono::Utc>,
) -> CardPostReconcile {
    const PAGE_SIZE: usize = 100;
    const MAX_PAGES: usize = 10;
    let bot_user_id = match admitted(http.get_current_user()).await {
        Ok(user) => user.id.get(),
        Err(error) => {
            return CardPostReconcile::Transient(format!("resolve response bot identity: {error}"));
        }
    };
    let mut before = None;
    for _ in 0..MAX_PAGES {
        let page = match history_page(http, channel_id, before, PAGE_SIZE).await {
            Ok(page) => page,
            Err(error) => return error,
        };
        if page.is_empty() {
            return CardPostReconcile::Missing(
                "empty Discord history cannot disprove task-card POST-then-delete".into(),
            );
        }
        for pair in page.windows(2) {
            if pair[0].created_at < pair[1].created_at || pair[0].message_id <= pair[1].message_id {
                return CardPostReconcile::Ambiguous(
                    "task-card history was not contiguous newest-first".into(),
                );
            }
        }
        if let Some(previous_id) = before
            && page[0].message_id >= previous_id
        {
            return CardPostReconcile::Ambiguous(
                "task-card history pagination overlapped or went forward".into(),
            );
        }
        for message in &page {
            if message.channel_id != channel_id {
                return CardPostReconcile::Ambiguous(
                    "task-card history crossed the persisted channel".into(),
                );
            }
            if message.author_id != bot_user_id || mailbox_bot.is_some_and(|id| id != bot_user_id) {
                continue;
            }
            let matches = expected_content_hashes.contains(&message.content_hash.as_str());
            if message.nonce.as_deref() == Some(nonce)
                || (mailbox_bot == Some(bot_user_id) && message.nonce.is_none() && matches)
            {
                return if matches && !message.has_reference {
                    CardPostReconcile::Found(message.message_id)
                } else {
                    CardPostReconcile::Ambiguous(
                        "task-card nonce was observed with different content/reference".into(),
                    )
                };
            }
        }
        let oldest = page.last().expect("nonempty page checked");
        if oldest.created_at <= post_started_at || page.len() < PAGE_SIZE {
            return CardPostReconcile::Missing(
                "task-card history reached the attempt boundary without deletion proof".into(),
            );
        }
        before = Some(oldest.message_id);
    }
    CardPostReconcile::Ambiguous("task-card history reconciliation hit its page cap".into())
}

struct ResponseChunkHistoryMessage {
    channel_id: u64,
    message_id: u64,
    author_id: u64,
    nonce: Option<String>,
    content_hash: String,
    has_reference: bool,
    created_at: DateTime<Utc>,
}

async fn history_page(
    http: &serenity::Http,
    channel_id: u64,
    before_message_id: Option<u64>,
    limit: usize,
) -> Result<Vec<ResponseChunkHistoryMessage>, CardPostReconcile> {
    use serenity::http::{LightMethod, Request, Route};
    let mut params = vec![("limit", limit.min(100).to_string())];
    if let Some(id) = before_message_id {
        params.push(("before", id.to_string()))
    }
    let req = Request::new(
        Route::ChannelMessages {
            channel_id: serenity::ChannelId::new(channel_id),
        },
        LightMethod::Get,
    )
    .params(Some(params));
    let messages: Vec<serde_json::Value> =
        super::super::outbound::rest::discord_json(http, req, "history")
            .await
            .map_err(classify_serenity_history_error)?;
    messages
        .into_iter()
        .map(|mut raw| {
            let text = raw["components"][0]["components"][0]["content"]
                .as_str()
                .map(str::to_owned);
            if raw.get("components").is_some() {
                raw["components"] = serde_json::json!([]);
            }
            let message: serenity::Message = serde_json::from_value(raw)
                .map_err(|e| CardPostReconcile::Permanent(e.to_string()))?;
            let created_at = DateTime::from_timestamp_millis(message.timestamp.timestamp_millis())
                .ok_or_else(|| {
                    CardPostReconcile::Permanent(
                        "Discord history contained an invalid timestamp".to_string(),
                    )
                })?;
            Ok(ResponseChunkHistoryMessage {
                channel_id: message.channel_id.get(),
                message_id: message.id.get(),
                author_id: message.author.id.get(),
                content_hash: content_hash(match message_text(&message) {
                    "" => text.as_deref().unwrap_or_default(),
                    body => body,
                }),
                nonce: message.nonce.map(|nonce| match nonce {
                    serenity::model::channel::Nonce::String(value) => value,
                    serenity::model::channel::Nonce::Number(value) => value.to_string(),
                }),
                has_reference: message.message_reference.is_some(),
                created_at,
            })
        })
        .collect()
}

fn classify_serenity_history_error(error: serenity::Error) -> CardPostReconcile {
    let transient = match &error {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
            matches!(response.status_code.as_u16(), 408 | 429 | 500..)
        }
        _ => true,
    };
    let detail = format!("read Discord response history: {error}");
    if transient {
        CardPostReconcile::Transient(detail)
    } else {
        CardPostReconcile::Permanent(detail)
    }
}
