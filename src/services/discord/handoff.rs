use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::ids::{message_id, sdk_channel, sdk_message};
use crate::services::chat::outbound::bot_http;
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::{http, outbound::ports::discard_post};
use adk_runtime::services::discord_http::rest_admission::admitted;
use poise::serenity_prelude::{
    self as serenity, Builder, CreateActionRow, CreateAllowedMentions, CreateAttachment,
    CreateButton, CreateEmbed, CreateEmbedFooter, EditMessage, Http,
};
use serde_json::json;
use std::sync::Arc;

fn screen_embed(title: &str) -> CreateEmbed {
    CreateEmbed::new().title(title).colour(0x3498DB)
}

pub async fn bot(registry: &HealthRegistry, role: &str, channel: ChannelId) -> Option<Arc<Http>> {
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

pub struct Post {
    http: Arc<Http>,
    channel: ChannelId,
    message: MessageId,
}

impl Post {
    pub fn new(http: Arc<Http>, channel: ChannelId, message: MessageId) -> Self {
        Self {
            http,
            channel,
            message,
        }
    }

    pub fn address(&self) -> String {
        format!("{}-{}", self.channel, self.message)
    }

    pub async fn reserve(http: Arc<Http>, channel: ChannelId) -> serenity::Result<Self> {
        let text = "화면을 준비하고 있어요. 따로 하실 일은 없어요.";
        let posted = http::send_notice(&http, channel, text, "화면 준비", None).await?;
        let message = message_id(posted.id);
        Ok(Self::new(http, channel, message))
    }

    pub async fn discard(self) -> bool {
        discard_post(self.http, self.channel, self.message).await
    }

    pub async fn publish(
        &self,
        title: &str,
        body: &str,
        url: &str,
        close_id: Option<&str>,
        footer: &str,
        preview: Option<Vec<u8>>,
    ) -> serenity::Result<()> {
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
        let target = (sdk_channel(self.channel), sdk_message(self.message), None);
        admitted("post", edit.execute(self.http.as_ref(), target))
            .await
            .map(|_| ())
    }

    pub async fn close(&self, reason: &str) -> bool {
        let ended =
            screen_embed("요청 종료").description(format!("{reason} 따로 하실 일은 없어요."));
        let edit = json!({"content":"","attachments":[],"components":[],"embeds":[ended]});
        for _ in 0..2 {
            match http::dispatch_channel_edit(&self.http, self.channel, self.message, &edit).await {
                Ok(message) if message.attachments.is_empty() => return true,
                Err(error) if http::is_unknown_message(&error) => return true,
                _ => {}
            }
        }
        discard_post(self.http.clone(), self.channel, self.message).await
    }

    pub async fn close_id(&self) -> serenity::Result<Option<String>> {
        match http::channel_message_value(&self.http, self.channel, self.message).await {
            Ok(body) => Ok(body["components"][0]["components"][1]["custom_id"]
                .as_str()
                .and_then(|button| button.strip_prefix("a2c:handoff:"))
                .map(str::to_owned)),
            Err(e) if http::is_unknown_message(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
}
