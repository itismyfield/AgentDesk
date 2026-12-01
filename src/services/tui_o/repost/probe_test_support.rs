//! In-memory re-post probe channel and the two-pass absence it proves.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_test_support::test_support::wait::{WAIT_CAP, join_within};
use tokio::time::{Duration, Instant};

use crate::services::tui_o::repost::io::probe::evidence::{
    EvidenceScope, NotFoundEvidence, RunScope,
};
use crate::services::tui_o::repost::io::probe::matcher::{AttributionSnapshot, ObservedMessage};
use crate::services::tui_o::repost::io::probe::*;

pub const CHANNEL: u64 = 63250401;

pub fn message(id: u64, author: u64, content: &str) -> ObservedMessage {
    ObservedMessage {
        id,
        channel_id: CHANNEL,
        author_id: author,
        content: content.into(),
        rich_embeds: 0,
        footers: Vec::new(),
        nonce: None,
    }
}

pub fn known() -> AttributionSnapshot {
    AttributionSnapshot::Known {
        receipts: BTreeMap::new(),
        same_payload: Vec::new(),
    }
}

/// An in-memory channel. Reads take `delay` each on the tokio clock.
#[derive(Default)]
pub struct Fake {
    pub channel: StdMutex<BTreeMap<u64, ObservedMessage>>,
    /// Single reads answered differently from the channel, `None` for a 404.
    pub(super) singles: BTreeMap<u64, Option<ObservedMessage>>,
    pub(super) delay: Duration,
    /// Answers every page as if `before` were absent.
    pub(super) stuck: bool,
    pub(super) failing: std::sync::atomic::AtomicBool,
    pub(super) reads: AtomicUsize,
    pub(super) befores: StdMutex<Vec<Option<u64>>>,
}

impl Fake {
    pub fn with(messages: impl IntoIterator<Item = ObservedMessage>) -> Self {
        let channel = messages.into_iter().map(|m| (m.id, m)).collect();
        Self {
            channel: StdMutex::new(channel),
            ..Self::default()
        }
    }

    pub fn add(&self, message: ObservedMessage) {
        self.channel.lock().unwrap().insert(message.id, message);
    }

    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl ProbeRead for Fake {
    fn credentials(&self) -> String {
        "creds".into()
    }

    fn message(
        &self,
        _channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<ObservedMessage>, String>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let found = self.singles.get(&id).cloned();
        let found = found.unwrap_or_else(|| self.channel.lock().unwrap().get(&id).cloned());
        let delay = self.delay;
        async move {
            tokio::time::sleep(delay).await;
            Ok(found)
        }
    }

    fn history(
        &self,
        _channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> impl Future<Output = Result<Vec<ObservedMessage>, String>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.befores.lock().unwrap().push(before);
        let before = if self.stuck { None } else { before };
        let page: Vec<_> = self
            .channel
            .lock()
            .unwrap()
            .values()
            .rev()
            .filter(|m| before.is_none_or(|before| m.id < before))
            .take(usize::from(limit))
            .cloned()
            .collect();
        let (delay, failing) = (self.delay, self.failing.load(Ordering::SeqCst));
        async move {
            tokio::time::sleep(delay).await;
            if failing {
                return Err("HTTP 500".into());
            }
            Ok(page)
        }
    }
}

/// Runs both passes of `scope` over a channel holding only the proof message, on a paused clock.
pub fn absent_evidence(scope: EvidenceScope, run: RunScope) -> NotFoundEvidence {
    let probe = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async move {
            let proof = ObservedMessage {
                channel_id: scope.key.unit_for_test().channel_id,
                ..message(900, scope.sender_id, "earlier")
            };
            let reader = Fake::with([proof]);
            let mut session = ProbeSession::new(scope, vec![900], Instant::now());
            loop {
                match session.advance(&reader, &run, &known()).await {
                    Progress::Waiting { until } => tokio::time::sleep_until(until).await,
                    Progress::FirstPassDone { .. } => {}
                    Progress::Absent(evidence) => return *evidence,
                    other => panic!("an empty channel: {other:?}"),
                }
            }
        })
    });
    join_within(probe, WAIT_CAP)
}
