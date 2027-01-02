use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::ids::{message_id, sdk_channel, sdk_message};
use crate::services::chat::outbound::bot_http;
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::{http, outbound::ports::discard_post};
use adk_runtime::services::discord_http::rest_admission::admitted;
use poise::serenity_prelude::{
    Builder, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton, CreateEmbed,
    CreateEmbedFooter, EditMessage, Http,
};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug)]
pub struct HandoffUnavailable;

pub struct HandoffBot {
    http: Arc<Http>,
    channel: ChannelId,
}

fn screen_embed(title: &str) -> CreateEmbed {
    CreateEmbed::new().title(title).colour(0x3498DB)
}

async fn bot(registry: &HealthRegistry, role: &str, channel: ChannelId) -> Option<Arc<Http>> {
    if let Some(role) = UtilityBotRole::from_alias(role) {
        return bot_http::clients(registry)
            .resolve_utility_bot_http(role)
            .ok();
    }
    let (provider, parent) = match role.split_once(':') {
        Some((name, parent)) => (name, parent.parse().ok()?),
        None => (role, channel),
    };
    let provider = ProviderKind::from_str(provider)?;
    let shared = registry
        .shared_for_provider_on_channel(&provider, parent)
        .await?;
    bot_http::bot(&shared.http)
}

impl HandoffBot {
    pub async fn select(
        registry: Option<&HealthRegistry>,
        role: &str,
        channel: ChannelId,
    ) -> Option<Self> {
        Some(Self {
            http: bot(registry?, role, channel).await?,
            channel,
        })
    }

    pub async fn reserve(&self) -> Result<MessageId, HandoffUnavailable> {
        http::send_notice(
            &self.http,
            self.channel,
            "화면을 준비하고 있어요. 따로 하실 일은 없어요.",
            "화면 준비",
            None,
        )
        .await
        .map(|posted| message_id(posted.id))
        .map_err(|_| HandoffUnavailable)
    }

    pub async fn discard(&self, message: MessageId) -> bool {
        discard_post(self.http.clone(), self.channel, message).await
    }

    pub async fn publish(
        &self,
        message: MessageId,
        title: &str,
        body: String,
        url: &str,
        close_id: Option<&str>,
        footer: &str,
        preview: Option<Vec<u8>>,
    ) -> Result<(), HandoffUnavailable> {
        let mut embed = screen_embed(title)
            .description(body)
            .footer(CreateEmbedFooter::new(footer));
        let mut edit = EditMessage::new();
        if let Some(bytes) = preview {
            embed = embed.thumbnail("attachment://window.jpg");
            edit = edit.new_attachment(CreateAttachment::bytes(bytes, "window.jpg"));
        }
        let mut buttons = vec![CreateButton::new_link(url).label("화면 열기")];
        if let Some(id) = close_id {
            buttons.push(CreateButton::new(format!("a2c:handoff:{id}")).label("다 했어요"));
        }
        let edit = edit
            .content("")
            .embed(embed)
            .components(vec![CreateActionRow::Buttons(buttons)])
            .allowed_mentions(CreateAllowedMentions::new());
        let target = (sdk_channel(self.channel), sdk_message(message), None);
        admitted("post", edit.execute(self.http.as_ref(), target))
            .await
            .map(|_| ())
            .map_err(|_| HandoffUnavailable)
    }

    pub async fn close(&self, message: MessageId, reason: &str) -> bool {
        let ended =
            screen_embed("요청 종료").description(format!("{reason} 따로 하실 일은 없어요."));
        let edit = json!({"content":"","attachments":[],"components":[],"embeds":[ended]});
        for _ in 0..2 {
            match http::dispatch_channel_edit(&self.http, self.channel, message, &edit).await {
                Ok(message) if message.attachments.is_empty() => return true,
                Err(error) if http::is_unknown_message(&error) => return true,
                _ => {}
            }
        }
        self.discard(message).await
    }

    pub async fn read(&self, message: MessageId) -> Result<Option<Value>, HandoffUnavailable> {
        match http::channel_message_value(&self.http, self.channel, message).await {
            Ok(body) => Ok(Some(body)),
            Err(e) if http::is_unknown_message(&e) => Ok(None),
            Err(_) => Err(HandoffUnavailable),
        }
    }
}
