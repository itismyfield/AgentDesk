use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use sha2::{Digest, Sha256};
use tokio::time::Instant;

const NONCE_LEN: usize = 25;
const MAX_NOTE_CHARS: usize = 2048;
pub const REPOST_NOTE: &str = "재확인 후 추가 전달";
pub const BUTTON_PREFIX: &str = "adk:repost:v1:";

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
}

#[derive(Clone, Debug)]
pub struct RepostEnvelope {
    pub channel: u64,
    content: String,
    pub ids: RepostIds,
    pub additional: bool,
    pub body: bool,
    pub title: Option<&'static str>,
    pub output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    pub reply_to: Option<u64>,
    pub resend_to: Option<u64>,
}

impl RepostEnvelope {
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_output_origin_for_test(
        &mut self,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
    ) {
        self.output_origin = origin;
    }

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
            title: None,
            output_origin: None,
            reply_to: None,
            resend_to: None,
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

    pub fn payload(&self) -> &str {
        &self.content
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
    pub id: u64,
    pub author_id: u64,
    pub content: String,
    pub footers: Vec<String>,
}

#[cfg(any(test, feature = "test-support"))]
impl CreatedMessage {
    pub fn for_test(id: u64, author_id: u64, content: String, footers: Vec<String>) -> Self {
        Self {
            id,
            author_id,
            content,
            footers,
        }
    }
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
    pub(crate) outcome: WireOutcome,
    pub(crate) wire: u32,
    pub(crate) counted: u32,
    pub(crate) throttled: u32,
}

#[cfg(any(test, feature = "test-support"))]
impl DispatchReport {
    pub fn outcome_for_test(&self) -> WireOutcome {
        self.outcome.clone()
    }
    pub fn wire_for_test(&self) -> u32 {
        self.wire
    }
    pub fn counted_for_test(&self) -> u32 {
        self.counted
    }
    pub fn throttled_for_test(&self) -> u32 {
        self.throttled
    }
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

#[cfg(any(test, feature = "test-support"))]
pub async fn send_within(
    transport: &impl BoundedTransport,
    envelope: &RepostEnvelope,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
    timeout: std::time::Duration,
) -> DispatchReport {
    let (request, counts) = hand_over(transport, envelope, live);
    let mut task = tokio::spawn(request);
    let outcome = match tokio::time::timeout(timeout, &mut task).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(join)) => WireOutcome::Uncertain(format!("post task ended: {join}")),
        Err(_) => {
            task.abort();
            let _ = (&mut task).await;
            WireOutcome::TimedOut
        }
    };
    counts.report(outcome)
}
