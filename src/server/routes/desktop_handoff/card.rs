use super::driver::{CARDS, Desktop, Target, close_finished_terminal};
use super::error::HandoffError::{self, Unavailable};
use crate::db::postgres::shared_config;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::message_split::byte_index_at_discord_message_units;
use crate::domain::provider::ProviderKind;
use crate::services::chat::ids::{message_id, sdk_channel, sdk_message};
use crate::services::chat::outbound::bot_http;
use crate::services::chat::pg_wakeup::Subscription;
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::{http, outbound::ports::discard_post};
use adk_runtime::services::discord_http::rest_admission::admitted;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use poise::serenity_prelude::{
    Builder, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton, CreateEmbed,
    CreateEmbedFooter, EditMessage, Http,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

type AppState = crate::app_state::AppState<HealthRegistry>;

pub(super) struct Request {
    pub channel: u64,
    pub author: String,
    pub task: String,
    pub reason: String,
    pub no_thumbnail: bool,
    pub terminal: Option<PathBuf>,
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

pub(super) fn first_sentence(task: &str) -> (&str, &str) {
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

async fn bot(state: &AppState, role: &str, channel: ChannelId) -> Option<Arc<Http>> {
    let registry = state.health_registry.as_deref()?;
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

impl Request {
    pub async fn reserve(
        &self,
        state: &AppState,
        desktop: &Desktop,
        remote: Option<(&str, &Target)>,
    ) -> Result<Card, HandoffError> {
        let role = remote.map_or(UtilityBotRole::Notify.alias(), |_| self.author.as_str());
        let channel = ChannelId::new(self.channel);
        let http = bot(state, role, channel).await.ok_or(HandoffError::Remote(
            "이 채널에 화면 요청을 보낼 봇이 아직 준비되지 않았어요.",
        ))?;
        let dir = desktop.path(CARDS)?;
        fs::create_dir_all(&dir).map_err(|_| Unavailable)?;
        let mut marker = tempfile::NamedTempFile::new_in(&dir).map_err(|_| Unavailable)?;
        marker.as_file().try_lock().map_err(|_| Unavailable)?;
        let text = "화면을 준비하고 있어요. 따로 하실 일은 없어요.";
        let posted = http::send_notice(&http, channel, text, "화면 준비", None)
            .await
            .map_err(|_| Unavailable)?;
        let message = message_id(posted.id);
        let address = format!("{channel}-{message}");
        let path = dir.join(remote.map_or(address.as_str(), |(hash, _)| hash));
        let persisted = || {
            let saved = match (remote, &self.terminal) {
                (Some((_, target)), _) => Some(json!(target)),
                (None, Some(terminal)) => Some(json!({"terminal":terminal})),
                (None, None) => None,
            };
            if let Some(saved) = saved {
                writeln!(marker, "{role} {address}").ok()?;
                serde_json::to_writer(&mut marker, &saved).ok()?;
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
        close_id: Option<&str>,
        footer: &str,
        preview: Option<Vec<u8>>,
    ) -> Result<(), HandoffError> {
        let (title, rest) = first_sentence(&request.task);
        let hint = if close_id.is_some() {
            "처음 여는 화면이면 위쪽 마우스 모양을 한 번 눌러 꺼 주세요. 그러면 누른 자리가 눌려요.\n"
        } else {
            ""
        };
        let after_task = if rest.is_empty() { "" } else { "\n" };
        let body = format!("{hint}{rest}{after_task}이유 · {}", request.reason);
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

    async fn recover(state: &AppState, path: PathBuf, s: &Desktop) -> Option<Self> {
        let receipt = fs::read_to_string(&path).ok()?;
        let name = path.file_name()?.to_str()?;
        let native = (UtilityBotRole::Notify.alias(), name);
        let (role, address) = receipt
            .lines()
            .next()
            .and_then(|line| line.split_once(' '))
            .unwrap_or(native);
        let (channel, message) = address.split_once('-')?;
        let channel = channel.parse().ok()?;
        let message = message.parse().ok()?;
        let lock = File::options().read(true).write(true).open(&path).ok()?;
        lock.try_lock().ok()?;
        let author = bot(state, role, channel).await;
        if name.len() == 64 {
            let pool = state.pg_pool_ref()?;
            let key = format!("{name}:{address}");
            let device = shared_config::Setting("handoff_device", &key);
            if device.read(pool).await.ok()?.is_some() {
                match http::channel_message_value(author.as_deref()?, channel, message).await {
                    Ok(body) => {
                        let button = &body["components"][0]["components"][1]["custom_id"];
                        let id = button
                            .as_str()
                            .unwrap_or_default()
                            .strip_prefix("a2c:handoff:");
                        if id.and_then(secret_hash).as_deref() == Some(name) {
                            return None;
                        }
                    }
                    Err(e) if !http::is_unknown_message(&e) => return None,
                    _ => {}
                }
                let _ = shared_config::delete_settings(pool, &["handoff_device"], &key).await;
            }
            let _ = s.restore(Some(name)).await;
        }
        let saved = receipt.split_once('\n').map(|(_, saved)| saved);
        let saved: Option<Value> = saved.and_then(|saved| serde_json::from_str(saved).ok());
        if let Some(terminal) = saved.as_ref().and_then(|saved| saved["terminal"].as_str()) {
            close_finished_terminal(Path::new(terminal));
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

pub(super) async fn recover(state: AppState, s: Arc<Desktop>, mut wake: Option<Subscription>) {
    let Ok(dir) = s.path(CARDS) else { return };

    loop {
        let guard = s.cards.lock().await;
        let _ = s.restore(None).await;
        if let Ok(files) = fs::read_dir(&dir) {
            for entry in files.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file())
                    && let Some(card) = Card::recover(&state, entry.path(), &s).await
                {
                    let reason = if entry.file_name().len() == 64 {
                        "화면 요청이 끝났어요."
                    } else {
                        "서버가 다시 시작되어 요청을 닫았어요."
                    };
                    tokio::spawn(card.close(reason));
                }
            }
        }
        drop(guard);
        let Some(wake) = &mut wake else { break };
        wake.changed().await;
    }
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
