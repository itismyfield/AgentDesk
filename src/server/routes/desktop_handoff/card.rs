use super::driver::Desktop;
use super::error::HandoffError::{self, Unavailable};
use crate::db::postgres::shared_config;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::message_split::byte_index_at_discord_message_units;
use crate::services::chat::ids::{message_id, sdk_channel, sdk_message};
use crate::services::chat::outbound::bot_http::clients;
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::{http, outbound::ports::discard_post};
use adk_runtime::services::discord_http::rest_admission::admitted;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use poise::serenity_prelude::{
    Builder, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton, CreateEmbed,
    CreateEmbedFooter, EditMessage, Http,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

type AppState = crate::app_state::AppState<HealthRegistry>;

pub(super) struct Request {
    pub channel: u64,
    pub provider: String,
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

async fn bot(state: &AppState, role: &str) -> Option<Arc<Http>> {
    clients(state.health_registry.as_deref()?)
        .resolve_bot_http(role)
        .await
        .ok()
}

fn directory(root: &Path) -> PathBuf {
    root.join("runtime/handoff-cards")
}

impl Request {
    pub async fn reserve(
        &self,
        state: &AppState,
        desktop: &Desktop,
        hash: Option<&str>,
    ) -> Result<Card, HandoffError> {
        let role = hash.map_or(UtilityBotRole::Notify.alias(), |_| self.provider.as_str());
        let http = bot(state, role).await.ok_or(Unavailable)?;
        let channel = ChannelId::new(self.channel);
        let dir = directory(desktop.creation_root.as_deref().ok_or(Unavailable)?);
        fs::create_dir_all(&dir).map_err(|_| Unavailable)?;
        let mut marker = tempfile::NamedTempFile::new_in(&dir).map_err(|_| Unavailable)?;
        marker.as_file().try_lock().map_err(|_| Unavailable)?;
        let text = "화면을 준비하고 있어요. 따로 하실 일은 없어요.";
        let posted = http::send_notice(&http, channel, text, "화면 준비", None)
            .await
            .map_err(|_| Unavailable)?;
        let message = message_id(posted.id);
        let address = format!("{channel}-{message}");
        let path = dir.join(hash.unwrap_or(&address));
        let persisted = || {
            if hash.is_some() {
                write!(marker, "{role} {address}").ok()?;
            }
            marker.persist_noclobber(&path).ok()
        };
        let Some(lock) = persisted() else {
            discard_post(http, channel, message).await;
            return Err(Unavailable);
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
    pub fn key(&self, hash: &str) -> String {
        format!("{hash}:{}-{}", self.channel, self.message)
    }

    pub async fn publish(
        &self,
        request: &Request,
        url: &str,
        remote: Option<&str>,
        footer: &str,
        preview: Option<Vec<u8>>,
    ) -> Result<(), HandoffError> {
        let (title, rest) = first_sentence(&request.task);
        let body = format!("{rest}\n이유 · {}", request.reason);
        let mut embed = screen_embed(title)
            .description(body.trim_start())
            .footer(CreateEmbedFooter::new(footer));
        let mut edit = EditMessage::new();
        if let Some(bytes) = preview {
            embed = embed.thumbnail("attachment://window.jpg");
            edit = edit.new_attachment(CreateAttachment::bytes(bytes, "window.jpg"));
        }
        let mut buttons = vec![CreateButton::new_link(remote.unwrap_or(url)).label("화면 열기")];
        if remote.is_some() {
            buttons.push(CreateButton::new(format!("a2c:handoff:{url}")).label("다 했어요"));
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
            .map_err(|_| HandoffError::Unavailable)
    }

    pub async fn close(self, reason: &str) {
        let ended =
            screen_embed("요청 종료").description(format!("{reason} 따로 하실 일은 없어요."));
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

    async fn recover(state: &AppState, path: PathBuf, restart: Option<&Desktop>) -> Option<Self> {
        let remote = fs::read_to_string(&path).ok()?;
        let native = (UtilityBotRole::Notify.alias(), path.file_name()?.to_str()?);
        let (role, address) = remote.split_once(' ').unwrap_or(native);
        let (channel, message) = address.split_once('-')?;
        let channel = channel.parse().ok()?;
        let message = message.parse().ok()?;
        let lock = File::options().read(true).write(true).open(&path).ok()?;
        lock.try_lock().ok()?;
        let author = bot(state, role).await;
        if let Some(s) = restart
            && let Some(hash) = path.file_name()?.to_str().filter(|h| h.len() == 64)
        {
            let pool = state.pg_pool_ref()?;
            let key = format!("{hash}:{address}");
            if shared_config::Setting("handoff_device", &key)
                .read(pool)
                .await
                .ok()?
                .is_some()
            {
                let reader = match &author {
                    Some(bot) => bot.clone(),
                    None => bot(state, native.0).await?,
                };
                match http::channel_message_value(&reader, channel, message).await {
                    Ok(_) if author.is_none() => return None,
                    Ok(body) => {
                        let button = &body["components"][0]["components"][1]["custom_id"];
                        let token = button
                            .as_str()
                            .and_then(|id| id.strip_prefix("a2c:handoff:"));
                        if token.and_then(secret_hash).as_deref() == Some(hash) {
                            return None;
                        }
                    }
                    Err(e) if !http::is_unknown_message(&e) => return None,
                    _ => {}
                }
                let _ = shared_config::delete_settings(pool, &["handoff_device"], &key).await;
            }
            s.restore(hash).await;
        }
        Some(Self {
            http: author?,
            channel,
            message,
            path,
            _lock: lock,
        })
    }
}

pub(super) async fn retire(state: &AppState, s: &Desktop, hash: &str, reason: &str) {
    s.restore(hash).await;
    if let Some(root) = &s.creation_root
        && let Some(card) = Card::recover(state, directory(root).join(hash), None).await
    {
        card.close(reason).await;
    }
}

pub(super) fn recover(state: &AppState, s: &Arc<Desktop>) {
    let Some(root) = &s.creation_root else { return };
    let dir = directory(root);
    let owner = s.owner();
    if owner.is_none() && !dir.exists() {
        return;
    }
    let (state, s) = (state.clone(), s.clone());
    let Ok(guard) = s.cards.clone().try_lock_owned() else {
        return;
    };
    tokio::spawn(async move {
        let _guard = guard;
        if let Some(hash) = owner
            && !dir.join(&hash).exists()
        {
            s.restore(&hash).await;
        }
        let Ok(files) = fs::read_dir(dir) else { return };
        for entry in files.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file())
                && let Some(card) = Card::recover(&state, entry.path(), Some(&s)).await
            {
                tokio::spawn(card.close("서버가 다시 시작되어 요청을 닫았어요."));
            }
        }
    });
}

pub(super) fn new_secret() -> (String, String) {
    let bytes: [u8; 16] = rand::random();
    (
        URL_SAFE_NO_PAD.encode(bytes),
        format!("{:x}", Sha256::digest(bytes)),
    )
}

pub(super) fn secret_hash(secret: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(secret)
        .ok()
        .filter(|bytes| bytes.len() == 16)?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}
