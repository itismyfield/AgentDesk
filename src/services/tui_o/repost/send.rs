use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use poise::serenity_prelude as serenity;
use serenity::{ButtonStyle, CreateActionRow, CreateButton, CreateMessage};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

const NONCE_LEN: usize = 25;
const MAX_NOTE_CHARS: usize = 2048;
pub const REPOST_NOTE: &str = "재확인 후 추가 전달";
const BUTTON_PREFIX: &str = "adk:repost:v1:";

fn is_repost_nonce(text: &str) -> bool {
    text.len() == NONCE_LEN
        && text.strip_prefix('r').is_some_and(|hash| {
            hash.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

pub(crate) fn names_a_piece(footer: &str) -> bool {
    footer
        .strip_prefix(REPOST_NOTE)
        .and_then(|rest| rest.strip_prefix(' '))
        .is_some_and(is_repost_nonce)
}

pub fn component_footer(
    components: &serde_json::Value,
    received_nonce: Option<&str>,
) -> Option<String> {
    let button = components
        .as_array()?
        .iter()
        .flat_map(|row| row["components"].as_array().into_iter().flatten())
        .find(|item| {
            item["label"] == REPOST_NOTE
                || item["custom_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(BUTTON_PREFIX))
        })?;
    let nonce = button["custom_id"]
        .as_str()
        .and_then(|id| id.strip_prefix(BUTTON_PREFIX))
        .filter(|nonce| is_repost_nonce(nonce))
        .filter(|nonce| received_nonce.is_none_or(|received| received == *nonce));
    Some(match nonce {
        Some(nonce) => format!("{REPOST_NOTE} {nonce}"),
        None => REPOST_NOTE.to_owned(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepostIds {
    nonce: String,
    marker: String,
}

impl RepostIds {
    pub fn for_piece(marker: &str) -> Option<Self> {
        let footer_chars = REPOST_NOTE.chars().count() + 1 + marker.chars().count();
        if marker.trim().is_empty() || footer_chars > MAX_NOTE_CHARS {
            return None;
        }
        let mut nonce = String::from("r");
        nonce.push_str(&hex::encode(Sha256::digest(marker.as_bytes()))[..NONCE_LEN - 1]);
        Some(Self {
            nonce,
            marker: marker.to_owned(),
        })
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub(crate) fn names(&self, footer: &str) -> bool {
        [&self.marker, &self.nonce].into_iter().any(|id| {
            footer
                .strip_suffix(id.as_str())
                .is_some_and(|rest| rest.ends_with(' '))
        })
    }

    fn button(&self) -> CreateActionRow {
        CreateActionRow::Buttons(vec![
            CreateButton::new(format!("{BUTTON_PREFIX}{}", self.nonce))
                .label(REPOST_NOTE)
                .style(ButtonStyle::Secondary)
                .disabled(true),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct RepostEnvelope {
    pub(crate) channel: u64,
    content: String,
    ids: RepostIds,
    additional: bool,
    pub(crate) body: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    pub(crate) reply_to: Option<u64>,
}

impl RepostEnvelope {
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_reply_to_for_test(&mut self, reply_to: Option<u64>) {
        self.reply_to = reply_to;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_body_for_test(&mut self, body: bool) {
        self.body = body;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn original_for_test(channel: u64, content: String, ids: RepostIds) -> Self {
        Self::original(channel, content, ids)
    }

    pub(crate) fn original(channel: u64, content: String, ids: RepostIds) -> Self {
        Self {
            channel,
            content,
            ids,
            additional: false,
            body: false,
            output_origin: None,
            reply_to: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn additional_for_test(channel: u64, content: String, ids: RepostIds) -> Self {
        Self::additional(channel, content, ids)
    }

    pub(crate) fn additional(channel: u64, content: String, ids: RepostIds) -> Self {
        Self {
            additional: true,
            ..Self::original(channel, content, ids)
        }
    }

    pub(crate) fn payload(&self) -> &str {
        &self.content
    }

    pub fn message(&self, flags: serenity::MessageFlags) -> CreateMessage {
        let nonce = serenity::model::channel::Nonce::String(self.ids.nonce.clone());
        let message = CreateMessage::new()
            .flags(flags)
            .content(self.content.clone())
            .allowed_mentions(crate::services::message_outbox::mentions::relay_allowed_mentions())
            .nonce(nonce)
            .enforce_nonce(true);
        let message = match self.reply_to {
            Some(id) => message.reference_message(
                serenity::MessageReference::from((
                    serenity::ChannelId::new(self.channel),
                    serenity::MessageId::new(id),
                ))
                .fail_if_not_exists(false),
            ),
            None => message,
        };
        if self.additional {
            message.components(vec![self.ids.button()])
        } else {
            message
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn carries_marker_for_test(&self, created: &CreatedMessage) -> bool {
        self.carries_marker(created)
    }

    pub(crate) fn carries_marker(&self, created: &CreatedMessage) -> bool {
        !self.additional || created.footers.iter().any(|footer| self.ids.names(footer))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedMessage {
    #[cfg(any(test, feature = "test-support"))]
    pub id: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) id: u64,
    #[cfg(any(test, feature = "test-support"))]
    pub author_id: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) author_id: u64,
    #[cfg(any(test, feature = "test-support"))]
    pub content: String,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) content: String,
    #[cfg(any(test, feature = "test-support"))]
    pub footers: Vec<String>,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) footers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireOutcome {
    Created(CreatedMessage),
    Withheld(String),
    Refused(u16),
    Throttled(Option<chrono::DateTime<chrono::Utc>>),
    Uncertain(String),
    Unsent(String),
    TimedOut,
}

#[derive(Default)]
struct WireCount {
    wire: AtomicU32,
    counted: AtomicU32,
    throttled: AtomicU32,
}

pub struct AttemptGuard {
    count: Arc<WireCount>,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl AttemptGuard {
    pub fn until(deadline: Option<Instant>) -> Self {
        Self {
            count: Arc::default(),
            live: Arc::new(move || deadline.is_none_or(|at| Instant::now() < at)),
        }
    }

    pub fn in_flight(&self) -> bool {
        self.count.counted.load(Ordering::SeqCst) > 0
    }

    pub fn begin(&self) -> Result<(), String> {
        if self.count.counted.load(Ordering::SeqCst) > 0 {
            return Err("this dispatch already sent its counted POST".into());
        }
        if !(self.live)() {
            return Err("withdrawn before the request left".into());
        }
        self.count.wire.fetch_add(1, Ordering::SeqCst);
        self.count.counted.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    pub fn throttled(&self) {
        self.count.counted.fetch_sub(1, Ordering::SeqCst);
        self.count.throttled.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchReport {
    #[cfg(any(test, feature = "test-support"))]
    pub outcome: WireOutcome,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) outcome: WireOutcome,
    #[cfg(any(test, feature = "test-support"))]
    pub wire: u32,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) wire: u32,
    #[cfg(any(test, feature = "test-support"))]
    pub counted: u32,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) counted: u32,
    #[cfg(any(test, feature = "test-support"))]
    pub throttled: u32,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) throttled: u32,
}

pub trait BoundedTransport {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static;
}

pub struct DispatchCounts(Arc<WireCount>);

impl DispatchCounts {
    #[cfg(any(test, feature = "test-support"))]
    pub fn report_for_test(&self, outcome: WireOutcome) -> DispatchReport {
        self.report(outcome)
    }

    pub(crate) fn report(&self, outcome: WireOutcome) -> DispatchReport {
        DispatchReport {
            outcome,
            wire: self.0.wire.load(Ordering::SeqCst),
            counted: self.0.counted.load(Ordering::SeqCst),
            throttled: self.0.throttled.load(Ordering::SeqCst),
        }
    }
}

pub fn hand_over(
    transport: &impl BoundedTransport,
    envelope: &RepostEnvelope,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
) -> (
    impl Future<Output = WireOutcome> + Send + 'static,
    DispatchCounts,
) {
    let count = Arc::new(WireCount::default());
    let guard = AttemptGuard {
        count: Arc::clone(&count),
        live,
    };
    (transport.create(envelope, guard), DispatchCounts(count))
}

pub async fn send_within(
    transport: &impl BoundedTransport,
    envelope: &RepostEnvelope,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
    timeout: Duration,
) -> DispatchReport {
    let count = Arc::new(WireCount::default());
    let guard = AttemptGuard {
        count: Arc::clone(&count),
        live,
    };
    let mut task = tokio::spawn(transport.create(envelope, guard));
    let outcome = match tokio::time::timeout(timeout, &mut task).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(join)) => WireOutcome::Uncertain(format!("post task ended: {join}")),
        Err(_) => {
            task.abort();
            let _ = (&mut task).await;
            WireOutcome::TimedOut
        }
    };
    DispatchReport {
        outcome,
        wire: count.wire.load(Ordering::SeqCst),
        counted: count.counted.load(Ordering::SeqCst),
        throttled: count.throttled.load(Ordering::SeqCst),
    }
}
