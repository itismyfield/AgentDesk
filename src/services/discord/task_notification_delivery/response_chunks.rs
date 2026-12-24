use adk_runtime::services::discord_http::admitted;
use chrono::{DateTime, Utc};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::content_hash;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseChunkHistoryMessage {
    pub(in crate::services::discord) channel_id: u64,
    pub(in crate::services::discord) message_id: u64,
    pub(in crate::services::discord) author_id: u64,
    pub(in crate::services::discord) nonce: Option<String>,
    pub(in crate::services::discord) content_hash: String,
    pub(in crate::services::discord) referenced_message_id: Option<u64>,
    pub(in crate::services::discord) created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResponseChunkHistoryError {
    #[error("transient Discord response-history failure: {0}")]
    Transient(String),
    #[error("permanent Discord response-history rejection: {0}")]
    Permanent(String),
}

pub struct DiscordResponseChunkTransport<'a> {
    http: &'a serenity::Http,
}

impl<'a> DiscordResponseChunkTransport<'a> {
    pub fn new(http: &'a serenity::Http) -> Self {
        Self { http }
    }

    pub(super) async fn bot_user_id(&self) -> Result<u64, String> {
        admitted(self.http.get_current_user())
            .await
            .map(|user| user.id.get())
            .map_err(|error| format!("resolve response bot identity: {error}"))
    }

    pub(super) async fn history_page(
        &self,
        channel_id: u64,
        before_message_id: Option<u64>,
        limit: usize,
    ) -> Result<Vec<ResponseChunkHistoryMessage>, ResponseChunkHistoryError> {
        let mut builder = serenity::GetMessages::new().limit(limit.min(100) as u8);
        if let Some(before) = before_message_id {
            builder = builder.before(MessageId::new(before));
        }
        admitted(ChannelId::new(channel_id).messages(self.http, builder))
            .await
            .map_err(classify_serenity_history_error)?
            .into_iter()
            .map(|message| {
                let created_at =
                    DateTime::from_timestamp_millis(message.timestamp.timestamp_millis())
                        .ok_or_else(|| {
                            ResponseChunkHistoryError::Permanent(
                                "Discord history contained an invalid timestamp".to_string(),
                            )
                        })?;
                Ok(ResponseChunkHistoryMessage {
                    channel_id: message.channel_id.get(),
                    message_id: message.id.get(),
                    author_id: message.author.id.get(),
                    nonce: message.nonce.map(|nonce| match nonce {
                        serenity::model::channel::Nonce::String(value) => value,
                        serenity::model::channel::Nonce::Number(value) => value.to_string(),
                    }),
                    content_hash: content_hash(&message.content),
                    referenced_message_id: message
                        .message_reference
                        .and_then(|reference| reference.message_id)
                        .map(MessageId::get),
                    created_at,
                })
            })
            .collect()
    }
}

fn classify_serenity_history_error(error: serenity::Error) -> ResponseChunkHistoryError {
    let transient = match &error {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
            discord_status_is_transient(response.status_code.as_u16())
        }
        serenity::Error::Http(_) => true,
        _ => true,
    };
    let detail = format!("read Discord response history: {error}");
    if transient {
        ResponseChunkHistoryError::Transient(detail)
    } else {
        ResponseChunkHistoryError::Permanent(detail)
    }
}

fn discord_status_is_transient(status: u16) -> bool {
    status >= 500 || status == 408 || status == 429
}
