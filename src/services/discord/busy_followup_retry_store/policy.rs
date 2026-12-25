use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serenity::model::id::MessageId;

use crate::services::discord::runtime_store;
use crate::services::provider::ProviderKind;

use super::{MAX_BUSY_RETRY_COUNT, MAX_BUSY_RETRY_ELAPSED, STORE_WRITE_LOCK};

const LATCH_FIELDS: [&str; 3] = ["active_retry_ms", "capped", "notice_bound"];

fn notice_bound_by_default() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryBudget {
    pub notice_message_id: u64,
    pub busy_retry_count: u32,
    pub first_busy_retry_at_ms: u64,
    #[serde(default)]
    pub active_retry_ms: u64,
    #[serde(default)]
    pub capped: bool,
    #[serde(default = "notice_bound_by_default")]
    pub notice_bound: bool,
}

impl RetryBudget {
    pub fn exhausted(&self) -> bool {
        self.capped
            || self.busy_retry_count >= MAX_BUSY_RETRY_COUNT
            || self.active_retry_ms >= MAX_BUSY_RETRY_ELAPSED.as_millis() as u64
    }

    pub fn has_budget(&self) -> bool {
        self.busy_retry_count > 0 || self.active_retry_ms > 0 || self.capped
    }

    pub fn absorb(&mut self, other: &Self) {
        self.busy_retry_count = self.busy_retry_count.max(other.busy_retry_count);
        self.active_retry_ms = self.active_retry_ms.max(other.active_retry_ms);
        self.capped |= other.capped;
    }

    pub fn charge(
        prior: Option<Self>,
        notice_message_id: u64,
        attempt_ms: u64,
        now_ms: u64,
    ) -> Self {
        let mut budget = prior.unwrap_or(Self {
            notice_message_id,
            busy_retry_count: 0,
            first_busy_retry_at_ms: now_ms,
            active_retry_ms: 0,
            capped: false,
            notice_bound: notice_message_id != 0,
        });
        if budget.first_busy_retry_at_ms == 0 {
            budget.first_busy_retry_at_ms = now_ms;
        }
        budget.busy_retry_count = budget.busy_retry_count.saturating_add(1);
        budget.active_retry_ms = budget.active_retry_ms.saturating_add(attempt_ms);
        budget.capped = budget.exhausted();
        budget
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    RootUnavailable,
    ReadFailed,
    MalformedRecord,
    IncompleteRecord,
    InvalidNotice,
    IncompleteView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadRefusal {
    pub reason: UnavailableReason,
    pub detail: String,
}

impl ReadRefusal {
    pub fn new(reason: UnavailableReason, detail: impl ToString) -> Self {
        Self {
            reason,
            detail: detail.to_string(),
        }
    }
}

pub fn decode_checked(bytes: &[u8]) -> Result<RetryBudget, ReadRefusal> {
    use UnavailableReason::{IncompleteRecord, InvalidNotice, MalformedRecord};
    let malformed = |error: serde_json::Error| ReadRefusal::new(MalformedRecord, error);
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(bytes).map_err(malformed)?;
    let named = LATCH_FIELDS
        .iter()
        .filter(|name| fields.contains_key(**name));
    let written = named
        .clone()
        .filter(|name| !fields[**name].is_null())
        .count();
    if named.count() != written || (written != 0 && written != LATCH_FIELDS.len()) {
        let detail = format!("{written} of {} latch fields written", LATCH_FIELDS.len());
        return Err(ReadRefusal::new(IncompleteRecord, detail));
    }
    let budget: RetryBudget = serde_json::from_slice(bytes).map_err(malformed)?;
    if budget.notice_bound && budget.notice_message_id == 0 {
        return Err(ReadRefusal::new(InvalidNotice, "notice_message_id is 0"));
    }
    Ok(budget)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRead {
    Absent,
    Budget(RetryBudget),
    Unreadable(ReadRefusal),
}

pub(super) fn read_source_in_root(
    root: &Path,
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
) -> SourceRead {
    let path = super::input_file_path_in_root(root, provider, channel_id, user_msg_id);
    match fs::read(path) {
        Ok(bytes) => decode_checked(&bytes).map_or_else(SourceRead::Unreadable, SourceRead::Budget),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SourceRead::Absent,
        Err(error) => {
            SourceRead::Unreadable(ReadRefusal::new(UnavailableReason::ReadFailed, error))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryClass {
    Ready,
    Parked,
    Unavailable(UnavailableReason),
}

pub fn classify_reads<'a>(reads: impl IntoIterator<Item = &'a SourceRead>) -> RetryClass {
    let mut class = RetryClass::Ready;
    for read in reads {
        match read {
            SourceRead::Unreadable(refusal) => return RetryClass::Unavailable(refusal.reason),
            SourceRead::Budget(budget) if budget.exhausted() => class = RetryClass::Parked,
            SourceRead::Budget(_) | SourceRead::Absent => {}
        }
    }
    class
}

fn identity_ids(primary: u64, sources: &[MessageId]) -> Vec<u64> {
    let mut ids = vec![primary];
    for id in sources.iter().map(|id| id.get()) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedInputView {
    provider: ProviderKind,
    channel_id: u64,
    primary: u64,
    sources: Vec<MessageId>,
    reads: Vec<(u64, SourceRead)>,
}

impl CheckedInputView {
    pub fn read(
        provider: &ProviderKind,
        channel_id: u64,
        primary: u64,
        sources: &[MessageId],
    ) -> Self {
        let root = runtime_store::discord_busy_followup_retries_root();
        Self::read_in(root.as_deref(), provider, channel_id, primary, sources)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn read_in_for_tests(
        root: Option<&Path>,
        provider: &ProviderKind,
        channel_id: u64,
        primary: u64,
        sources: &[MessageId],
    ) -> Self {
        Self::read_in(root, provider, channel_id, primary, sources)
    }

    fn read_in(
        root: Option<&Path>,
        provider: &ProviderKind,
        channel_id: u64,
        primary: u64,
        sources: &[MessageId],
    ) -> Self {
        let ids = identity_ids(primary, sources);
        let reads = match root {
            None => {
                let refusal = ReadRefusal::new(
                    UnavailableReason::RootUnavailable,
                    "runtime root unavailable",
                );
                ids.into_iter()
                    .map(|id| (id, SourceRead::Unreadable(refusal.clone())))
                    .collect()
            }
            Some(root) => {
                let _guard = STORE_WRITE_LOCK
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                ids.into_iter()
                    .map(|id| (id, read_source_in_root(root, provider, channel_id, id)))
                    .collect()
            }
        };
        Self::from_reads(provider, channel_id, primary, sources, reads)
    }

    pub fn from_reads(
        provider: &ProviderKind,
        channel_id: u64,
        primary: u64,
        sources: &[MessageId],
        reads: Vec<(u64, SourceRead)>,
    ) -> Self {
        Self {
            provider: provider.clone(),
            channel_id,
            primary,
            sources: sources.to_vec(),
            reads,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reread(&self) -> Self {
        Self::read(&self.provider, self.channel_id, self.primary, &self.sources)
    }

    pub fn reads(&self) -> &[(u64, SourceRead)] {
        &self.reads
    }

    fn covers_identity(&self) -> bool {
        let ids = identity_ids(self.primary, &self.sources);
        self.primary != 0
            && self.reads.len() == ids.len()
            && ids.iter().all(|id| {
                self.reads
                    .iter()
                    .filter(|(read_id, _)| read_id == id)
                    .count()
                    == 1
            })
    }

    pub fn classify(&self) -> RetryClass {
        if !self.covers_identity() {
            return RetryClass::Unavailable(UnavailableReason::IncompleteView);
        }
        classify_reads(self.reads.iter().map(|(_, read)| read))
    }
}

pub fn auto_pick(classes: &[RetryClass]) -> Option<usize> {
    for (index, class) in classes.iter().enumerate() {
        match class {
            RetryClass::Parked => continue,
            RetryClass::Ready => return Some(index),
            RetryClass::Unavailable(_) => return None,
        }
    }
    None
}
