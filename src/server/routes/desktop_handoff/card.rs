use super::error::HandoffError;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::message_split::byte_index_at_discord_message_units;
use crate::services::chat::ids::{message_id, sdk_channel, sdk_message};
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::{http, outbound::ports::discard_post};
use adk_runtime::services::discord_http::rest_admission::admitted;
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{
    Builder, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton, CreateEmbed,
    CreateEmbedFooter, EditMessage, Http,
};
use serde_json::json;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct Request {
    pub channel: u64,
    pub task: String,
    pub reason: String,
    pub no_thumbnail: bool,
}

pub(super) struct Card {
    http: Arc<Http>,
    channel: ChannelId,
    message: MessageId,
    path: PathBuf,
    _lock: File,
}

fn screen_embed(title: &str) -> CreateEmbed {
    CreateEmbed::new().title(title).colour(0x3498DB)
}

fn first_sentence(task: &str) -> (&str, &str) {
    let limit = byte_index_at_discord_message_units(task, 256);
    let end = task
        .char_indices()
        .zip(task.chars().skip(1))
        .find(|((_, mark), next)| {
            *next == '\n' || (matches!(mark, '.' | '?' | '!') && next.is_whitespace())
        })
        .map_or(task.len(), |((at, mark), _)| at + mark.len_utf8());
    let (title, rest) = task.split_at(end.min(limit));
    (title, rest.trim_start())
}

fn bot(registry: Option<&HealthRegistry>) -> Option<Arc<Http>> {
    crate::services::chat::outbound::bot_http::clients(registry?)
        .resolve_utility_bot_http(UtilityBotRole::Notify)
        .ok()
}

fn directory(root: &Path) -> PathBuf {
    root.join("runtime/handoff-cards")
}

impl Request {
    pub async fn reserve(
        &self,
        registry: Option<&HealthRegistry>,
        root: Option<&Path>,
    ) -> Result<Card, HandoffError> {
        let unavailable = HandoffError::Unavailable;
        let http = bot(registry).ok_or(unavailable)?;
        let channel = ChannelId::new(self.channel);
        let dir = directory(root.ok_or(unavailable)?);
        fs::create_dir_all(&dir).map_err(|_| unavailable)?;
        let marker = tempfile::NamedTempFile::new_in(&dir).map_err(|_| unavailable)?;
        marker.as_file().try_lock().map_err(|_| unavailable)?;
        let text = "화면을 준비하고 있어요. 따로 하실 일은 없어요.";
        let posted = http::send_notice(&http, channel, text, "화면 준비", None)
            .await
            .map_err(|_| unavailable)?;
        let message = message_id(posted.id);
        let path = dir.join(format!("{channel}-{message}"));
        let Ok(lock) = marker.persist_noclobber(&path) else {
            discard_post(http, channel, message).await;
            return Err(unavailable);
        };
        Ok(Card {
            http,
            channel,
            message,
            path,
            _lock: lock,
        })
    }
}

impl Card {
    pub async fn publish(
        &self,
        request: &Request,
        url: &str,
        expires: DateTime<Utc>,
        app: &str,
        preview: Option<Vec<u8>>,
    ) -> Result<(), HandoffError> {
        let until = expires
            .with_timezone(&chrono_tz::Asia::Seoul)
            .format("%H:%M까지");
        let (title, rest) = first_sentence(&request.task);
        let body = format!("{rest}\n이유 · {}", request.reason);
        let mut embed = screen_embed(title)
            .description(body.trim_start())
            .footer(CreateEmbedFooter::new(format!("{app} · {until}")));
        let mut edit = EditMessage::new();
        if let Some(bytes) = preview {
            embed = embed.thumbnail("attachment://window.jpg");
            edit = edit.new_attachment(CreateAttachment::bytes(bytes, "window.jpg"));
        }
        let open = CreateButton::new_link(url).label("화면 열기");
        let edit = edit
            .content("")
            .embed(embed)
            .components(vec![CreateActionRow::Buttons(vec![open])])
            .allowed_mentions(CreateAllowedMentions::new());
        let target = (sdk_channel(self.channel), sdk_message(self.message), None);
        admitted("post", edit.execute(self.http.as_ref(), target))
            .await
            .map(|_| ())
            .map_err(|_| HandoffError::Unavailable)
    }

    pub async fn close(self, reason: &str) {
        let ended =
            screen_embed("시청 종료").description(format!("{reason} 따로 하실 일은 없어요."));
        let edit = json!({"content":"","attachments":[],"components":[],"embeds":[ended]});
        for _ in 0..2 {
            match http::dispatch_channel_edit(&self.http, self.channel, self.message, &edit).await {
                Ok(message) if message.attachments.is_empty() => return self.forget(),
                Err(error) if http::is_unknown_message(&error) => return self.forget(),
                _ => {}
            }
        }
        if discard_post(self.http.clone(), self.channel, self.message).await {
            self.forget();
        } else {
            tracing::warn!("handoff card cleanup pending");
        }
    }

    fn forget(self) {
        if crate::runtime_layout::remove_file_if_present(&self.path).is_err() {
            tracing::warn!("could not retire handoff card receipt");
        }
    }

    fn recover(http: Arc<Http>, path: PathBuf) -> Option<Self> {
        let (channel, message) = path.file_name()?.to_str()?.split_once('-')?;
        let channel = channel.parse().ok()?;
        let message = message.parse().ok()?;
        let lock = File::options().read(true).write(true).open(&path).ok()?;
        lock.try_lock().ok()?;
        Some(Self {
            http,
            channel,
            message,
            path,
            _lock: lock,
        })
    }
}

pub(super) fn recover(registry: Option<&HealthRegistry>, root: Option<&Path>) {
    let (Some(http), Some(root)) = (bot(registry), root) else {
        return;
    };
    let Ok(files) = fs::read_dir(directory(root)) else {
        return;
    };
    for entry in files.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file())
            && let Some(card) = Card::recover(http.clone(), entry.path())
        {
            tokio::spawn(card.close("서버가 다시 시작되어 화면 공유가 끝났어요."));
        }
    }
}
