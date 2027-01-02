use crate::domain::ids::MessageId;
use crate::services::chat::{
    marks::{TurnViewState, reaction_set::apply_remote_mailbox_mark},
    outbound::{bot_http, ports, send_gate},
    status::HealthRegistry,
};
use chrono::{DateTime, Utc};
use poise::serenity_prelude::Http;
use std::sync::Arc;

pub struct MailboxDisplay {
    http: Arc<Http>,
    channel: u64,
    bot: u64,
}

impl MailboxDisplay {
    pub async fn resolve(
        registry: &HealthRegistry,
        target: (u64, u64, u64),
        reply_bot: Option<&str>,
    ) -> Result<Self, (&'static str, String)> {
        if reply_bot_identity(registry, reply_bot).await? != Some(target.2)
        {
            return Err((
                "422 Unprocessable Entity",
                "mailbox display bot mismatch".into(),
            ));
        }
        Self::open(registry, target, true).await
    }

    pub async fn open(
        registry: &HealthRegistry,
        target: (u64, u64, u64),
        dedicated: bool,
    ) -> Result<Self, (&'static str, String)> {
        Ok(Self {
            http: send_gate::resolve_original_bot_http(registry, target, dedicated).await?,
            channel: target.0,
            bot: target.2,
        })
    }

    pub async fn mark(&self, origin: u64, state: TurnViewState) -> bool {
        apply_remote_mailbox_mark(&self.http, self.channel.into(), origin.into(), state).await
    }

    pub async fn receipt(
        &self,
        content: &str,
        nonce: &str,
        started: Option<DateTime<Utc>>,
        title: Option<&str>,
        origin: Option<u64>,
    ) -> Result<String, (&'static str, String)> {
        send_gate::mailbox_receipt(
            self.http.clone(),
            (self.channel, self.bot),
            content,
            nonce,
            started,
            title,
            origin,
        )
        .await
    }

    pub async fn seen(
        &self,
        content: &str,
        nonce: &str,
        started: DateTime<Utc>,
    ) -> Result<String, (&'static str, String)> {
        send_gate::mailbox_seen_receipt(
            &self.http,
            (self.channel, self.bot),
            content,
            nonce,
            started,
        )
        .await
    }

    pub async fn revise(&self, message: MessageId, content: &str) -> bool {
        ports::revise_post(self.http.clone(), self.channel.into(), message, content).await
    }

    pub async fn discard(&self, message: MessageId) -> bool {
        ports::discard_post(self.http.clone(), self.channel.into(), message).await
    }
}

pub async fn reply_bot_identity(
    registry: &HealthRegistry,
    name: Option<&str>,
) -> Result<Option<u64>, (&'static str, String)> {
    bot_http::clients(registry)
        .reply_bot_identity(name)
        .await
        .map_err(|error| ("503 Service Unavailable", error.to_string()))
}
