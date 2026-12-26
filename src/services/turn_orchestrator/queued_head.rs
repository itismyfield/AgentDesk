use super::active_source_dedup::strip_source_message_id_from_intervention;
use super::dispatch_reservation::queue_unread;
use std::path::Path;

use super::pending_queue_persistence::{
    PendingQueueItem, PendingQueueSourceTextSegment, pending_queue_file_path,
    pending_queue_item_from_intervention,
};
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceIdentity {
    pub message_id: u64,
    pub queued_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QueueIdentity {
    pub primary: u64,
    pub queued_generation: u64,
    pub sources: Vec<SourceIdentity>,
}

impl QueueIdentity {
    pub fn of(item: &Intervention) -> Self {
        let ids = match item.source_message_ids.as_slice() {
            [] => vec![item.message_id],
            ids => ids.to_vec(),
        };
        let generation = |id: MessageId| {
            let owners = item.source_message_queued_generations.iter();
            owners
                .filter(|owner| owner.message_id == id)
                .map(|owner| owner.queued_generation)
                .next()
                .unwrap_or(item.queued_generation)
        };
        let sources = ids.into_iter().map(|id| SourceIdentity {
            message_id: id.get(),
            queued_generation: generation(id),
        });
        Self {
            primary: item.message_id.get(),
            queued_generation: item.queued_generation,
            sources: sources.collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ClearMarker {
    identity: QueueIdentity,
    digest: String,
}

pub type OriginalGroup = (v2_types::AttemptRef, Vec<QueueIdentity>);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NativeQueueClear {
    originals: Vec<QueueIdentity>,
    reservation: Option<v2_types::AttemptRef>,
    retained: Vec<OriginalGroup>,
    marker: Option<ClearMarker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unattempted: Vec<(QueueIdentity, Vec<QueueIdentity>)>,
}

impl NativeQueueClear {
    pub fn waiting(&self) -> std::collections::BTreeSet<u64> {
        self.sources(false)
            .map(|source| source.message_id)
            .collect()
    }

    pub fn originals(&self) -> std::collections::BTreeSet<u64> {
        self.sources(true).map(|source| source.message_id).collect()
    }

    pub fn sources(&self, include_retained: bool) -> impl Iterator<Item = &SourceIdentity> {
        let retained = self
            .retained
            .iter()
            .flat_map(|(_, items)| items)
            .chain(self.unattempted.iter().flat_map(|(_, items)| items));
        self.originals
            .iter()
            .chain(self.marker.iter().map(|marker| &marker.identity))
            .chain(retained.filter(move |_| include_retained))
            .flat_map(|item| &item.sources)
    }

    pub fn reservation(&self) -> Option<&v2_types::AttemptRef> {
        self.reservation.as_ref()
    }

    pub fn markers(&self) -> std::collections::BTreeSet<u64> {
        self.marker
            .iter()
            .map(|marker| marker.identity.primary)
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadPhase {
    Reserved,
    MayHaveSent,
    Unknown,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct PersistedHeadInjection {
    pub identity: QueueIdentity,
    pub original: PendingQueueItem,
    pub phase: HeadPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<v2_types::HeadAttempt>,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SnapshotMeta {
    #[serde(default)]
    pub head_injection: Option<PersistedHeadInjection>,
    #[serde(default)]
    pub terminal_identities: Vec<QueueIdentity>,
}

impl SnapshotMeta {
    pub(crate) fn is_set(&self) -> bool {
        self.head_injection.is_some() || !self.terminal_identities.is_empty()
    }
}

#[derive(Clone, Default)]
pub(crate) struct QueueEntry {
    pub(crate) binds: Vec<v2_types::AdmissionBind>,
    pub(crate) start_failures: u8,
    pub(crate) retry: Option<Box<v2_types::FrontRetry>>,
    pub(crate) readiness: Option<Box<v2_types::ReadinessHold>>,
}

pub mod compat;
pub mod v2;
pub use v2::actor::v2_queue;
pub(super) use v2::clear::clear_channel as clear_v2_channel;
pub use v2::decision::Held as DecisionHeld;
pub use v2::origin::{Waiting, live_origins, waiting_origin};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use v2::retry_wait_test_support::assert_original_and_ticket_kept;
pub use v2::source_admission::TurnBind;
pub use v2::source_admission::restart_seed::{
    SOURCE as RESTART_SEED_SOURCE, SeedStatus, SeedStopAuthority,
};
pub use v2_types::OwedDrop;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use v2_types::cold_source::BindingIntent;
#[cfg(unix)]
pub use v2_types::cold_source::PreKeyPin;
#[cfg(unix)]
pub use v2_types::retry_wait::RetryCause as RetryWaitCause;
pub mod v2_types;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use super::pending_queue_persistence::queued_recovery::read_catalog;
pub(super) fn legacy(path: &Path) -> Result<(Vec<PendingQueueItem>, Option<SnapshotMeta>), String> {
    Ok(
        super::pending_queue_persistence::queue_store::read(path, parse_snapshot)?
            .unwrap_or_default(),
    )
}

pub(super) fn parse_snapshot(
    content: &str,
) -> Result<(Vec<PendingQueueItem>, Option<SnapshotMeta>), String> {
    match compat::inspect(content)? {
        compat::SnapshotRead::Legacy(items, meta) => Ok((items, meta.map(|m| *m))),
        compat::SnapshotRead::ReadOnlyV2(_) => Err("read-only V2 queue".into()),
    }
}

pub use compat::snapshot_json;

fn read_snapshot_meta(path: &Path) -> Result<Option<SnapshotMeta>, String> {
    match compat::read(path).map_err(queue_unread)? {
        None => Ok(None),
        Some(compat::SnapshotRead::Legacy(_, meta)) => {
            Ok(meta.map(|m| *m).filter(SnapshotMeta::is_set))
        }
        Some(_) => Err(queue_unread(format!(
            "{} is a read-only V2 queue",
            path.display()
        ))),
    }
}

pub(super) fn purge_keeps(queue_file: &Path) -> bool {
    let reason = match read_snapshot_meta(queue_file) {
        Ok(None) => return false,
        Ok(Some(_)) => "the snapshot holds a head or submitted sources".to_string(),
        Err(error) => error,
    };
    let path = queue_file.display();
    tracing::warn!(%path, %reason, "force purge kept this namespace's pending queue files");
    true
}

pub fn canonical_item(item: &Intervention, channel_id: ChannelId) -> PendingQueueItem {
    let epoch = std::time::SystemTime::UNIX_EPOCH;
    let mut canonical =
        pending_queue_item_from_intervention(item, channel_id, None, epoch, item.created_at);
    let segments = item.source_text_segments().into_iter();
    canonical.source_text_segments = (segments)
        .map(|segment| PendingQueueSourceTextSegment {
            message_id: segment.message_id.get(),
            text: segment.text,
        })
        .collect();
    canonical
}

#[derive(Default)]
pub(super) struct HeadLedger {
    v2: Option<v2::Owner>,
    adopted: Option<(ProviderKind, String)>,
    pub(super) meta: SnapshotMeta,
    pub(super) persisted_meta: Option<serde_json::Value>,
}

#[cfg(unix)]
impl HeadLedger {
    pub(super) fn holds_native_primary(
        &self,
        message: MessageId,
        nonce: &str,
        identity: Option<(&str, &str)>,
    ) -> bool {
        let Some(owner) = self.v2.as_ref() else {
            return false;
        };
        let owns = |input: &v2_types::InputAttempt| {
            input.identity.primary == message.get()
                && identity.is_none_or(|(namespace, key)| {
                    owner.snapshot.namespace.as_deref() == Some(namespace)
                        && input
                            .attempt
                            .as_ref()
                            .is_some_and(|attempt| attempt.nonce == key)
                })
                && input.payload.as_ref().is_some_and(|payload| {
                    let primary = &payload.attribution["native_intent"]["Primary"];
                    primary["user_message_id"].as_u64() == Some(message.get())
                        && primary["turn_nonce"].as_str() == Some(nonce)
                })
        };
        owner.snapshot.head_injection.iter().any(owns)
            || owner
                .snapshot
                .retained_inputs
                .iter()
                .any(|entry| entry.native_held() && owns(&entry.input))
    }
    pub(super) fn settle_native_release(
        &mut self,
        message: MessageId,
        nonce: &str,
        (namespace, attempt): (&str, &str),
        key: &v2_types::AttemptRef,
        originals: &[QueueIdentity],
    ) -> Result<(), String> {
        if key.attempt.nonce != attempt || key.identity.primary != message.get() {
            return Err("native lease release claim changed".into());
        }
        let held = self.holds_native_primary(message, nonce, Some((namespace, attempt)));
        let owner = self.v2.as_mut().ok_or("native queue not adopted")?;
        if held {
            owner.settle_native(
                key,
                originals,
                chrono::Utc::now().timestamp_millis().max(0) as u64,
            )
        } else if owner.confirms_native_release(namespace, key, originals)? {
            Ok(())
        } else {
            Err("native lease release claim changed".into())
        }
    }
}

pub(super) fn adopt(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<(), String> {
    let ledger = &mut state.queued_head;
    let key = (persistence.provider.clone(), persistence.token_hash.clone());
    if ledger.adopted.as_ref() == Some(&key) {
        return Ok(());
    }
    if ledger.meta.is_set() {
        return Err(format!(
            "queued head record of channel {channel_id} belongs to another token namespace"
        ));
    }
    let (provider, token_hash) = (&persistence.provider, &persistence.token_hash);
    let path = pending_queue_file_path(provider, token_hash, channel_id)
        .ok_or_else(|| format!("pending queue root unavailable for channel {channel_id}"))?;
    ledger.meta = match state.remint_fence.trusts_queue(&key) {
        true => read_snapshot_meta(&path)?.unwrap_or_default(),
        false => SnapshotMeta::default(),
    };
    ledger.persisted_meta = meta_value(&ledger.meta);
    ledger.adopted = Some(key);
    reap(ledger);
    Ok(())
}

pub(super) fn meta_value(meta: &SnapshotMeta) -> Option<serde_json::Value> {
    meta.is_set()
        .then(|| serde_json::to_value(meta).expect("snapshot metadata serializes"))
}

impl ChannelMailboxState {
    pub(super) fn record_queue_write(&mut self) {
        self.queued_head.persisted_meta = meta_value(&self.queued_head.meta);
        if let Some(namespace) = &self.queued_head.adopted {
            self.remint_fence.trust_queue(namespace);
        }
    }
}

fn validate_disk(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<(), String> {
    adopt(state, channel, persistence)?;
    let namespace = super::remint_fence::namespace(persistence);
    if !state.remint_fence.trusts_queue(&namespace) {
        return Ok(());
    }
    let path = pending_queue_file_path(&persistence.provider, &persistence.token_hash, channel)
        .ok_or("pending queue root unavailable")?;
    let meta = read_snapshot_meta(&path)?.unwrap_or_default();
    if meta_value(&meta) != state.queued_head.persisted_meta {
        return Err(format!(
            "channel {channel} snapshot metadata changed outside its owner"
        ));
    }
    Ok(())
}

pub(super) fn refuse_destructive(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<(), String> {
    validate_disk(state, channel, persistence)?;
    if let Some(head) = &state.queued_head.meta.head_injection {
        return Err(format!(
            "channel {channel} queued head is {:?}; purge refused",
            head.phase
        ));
    }
    Ok(())
}

pub(super) fn release_for_clear(
    state: &mut ChannelMailboxState,
    persistence: &QueuePersistenceContext,
) {
    let key = super::remint_fence::namespace(persistence);
    let previous = std::mem::take(&mut state.queued_head);
    let owned = previous.adopted.as_ref() == Some(&key);
    let terminal_identities = match owned {
        true => previous.meta.terminal_identities,
        false => Vec::new(),
    };
    state.queued_head = HeadLedger {
        v2: previous.v2,
        adopted: Some(key),
        meta: SnapshotMeta {
            head_injection: None,
            terminal_identities,
        },
        persisted_meta: None,
    };
}

pub(super) fn keep_disk_terminal(state: &mut ChannelMailboxState, path: &Path) {
    let disk = match read_snapshot_meta(path) {
        Ok(disk) => disk.unwrap_or_default(),
        Err(error) => {
            tracing::warn!(%error, "clear kept no submitted sources from an unreadable queue file");
            return;
        }
    };
    let terminal = &mut state.queued_head.meta.terminal_identities;
    for identity in disk.terminal_identities {
        if !terminal.contains(&identity) {
            terminal.push(identity);
        }
    }
}

fn reap(ledger: &mut HeadLedger) {
    match ledger.meta.head_injection.as_mut() {
        Some(head) if head.phase == HeadPhase::Reserved => ledger.meta.head_injection = None,
        Some(head) => head.phase = HeadPhase::Unknown,
        None => {}
    }
}

fn same_queue_payload(a: PendingQueueItem, b: PendingQueueItem) -> bool {
    let payload = |mut item: PendingQueueItem| {
        item.queue_notice_claimed = None;
        for source in &mut item.source_message_queued_generations {
            source.enqueued_at_epoch_us = None;
        }
        serde_json::to_value(item).ok()
    };
    payload(a).is_some_and(|value| Some(value) == payload(b))
}

impl PersistedHeadInjection {
    fn validate_original(&self, first: &PendingQueueItem) -> Result<(), String> {
        for item in [first, &self.original] {
            if item.message_id == 0
                || item.author_id == 0
                || item.channel_id.is_none_or(|channel| channel == 0)
                || item.source_message_ids.contains(&0)
                || item
                    .source_text_segments
                    .iter()
                    .any(|segment| segment.message_id == 0)
            {
                return Err("reserved snapshot has an invalid zero identity".into());
            }
        }
        let identity = |item: &PendingQueueItem| QueueIdentity {
            primary: item.message_id,
            queued_generation: item.queued_generation,
            sources: (if item.source_message_ids.is_empty() {
                vec![item.message_id]
            } else {
                item.source_message_ids.clone()
            })
            .into_iter()
            .map(|message_id| SourceIdentity {
                message_id,
                queued_generation: item
                    .source_message_queued_generations
                    .iter()
                    .find(|owner| owner.message_id == message_id)
                    .map_or(item.queued_generation, |owner| owner.queued_generation),
            })
            .collect(),
        };
        if identity(first) != self.identity || identity(&self.original) != self.identity {
            return Err("reserved snapshot source identity differs from its original".into());
        }
        let channel = first.channel_id.ok_or("reserved snapshot has no channel")?;
        let item = super::pending_queue_persistence::pending_queue_item_to_intervention(
            first.clone(),
            std::time::SystemTime::now(),
            Instant::now(),
        );
        if !is_head(self, &item, ChannelId::new(channel)) {
            return Err("reserved snapshot payload differs from its original".into());
        }
        Ok(())
    }
}

pub(super) fn is_head(
    head: &PersistedHeadInjection,
    item: &Intervention,
    channel_id: ChannelId,
) -> bool {
    QueueIdentity::of(item) == head.identity
        && same_queue_payload(canonical_item(item, channel_id), head.original.clone())
}

pub(super) fn prepare_write(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<(), String> {
    validate_disk(state, channel_id, persistence)?;
    strip_submitted_sources(state, channel_id);
    let Some(head) = state.queued_head.meta.head_injection.as_ref() else {
        return Ok(());
    };
    match state.intervention_queue.first() {
        Some(first) if is_head(head, first, channel_id) => Ok(()),
        _ => Err(format!(
            "queued head {} of channel {channel_id} is {:?}; a write that moves or changes it is refused",
            head.identity.primary, head.phase
        )),
    }
}

fn strip_submitted_sources(state: &mut ChannelMailboxState, channel_id: ChannelId) {
    let terminal = &state.queued_head.meta.terminal_identities;
    let submitted: Vec<&SourceIdentity> = terminal.iter().flat_map(|t| &t.sources).collect();
    if submitted.is_empty() {
        return;
    }
    let mut stripped = 0usize;
    state.intervention_queue.retain_mut(|item| {
        let sources = QueueIdentity::of(item).sources;
        let done = sources.iter().filter(|source| submitted.contains(source));
        let done: Vec<MessageId> = done.map(|s| MessageId::new(s.message_id)).collect();
        for id in &done {
            strip_source_message_id_from_intervention(item, *id);
        }
        stripped += done.len();
        let empty = item.text.trim().is_empty() && item.pending_uploads.is_empty();
        done.is_empty() || !(item.source_message_ids.is_empty() || empty)
    });
    if stripped > 0 {
        let channel_id = channel_id.get();
        tracing::warn!(
            channel_id,
            stripped,
            "queued sources already submitted were removed"
        );
    }
}

pub(super) fn all_sources_submitted(state: &ChannelMailboxState, item: &Intervention) -> bool {
    let terminal = &state.queued_head.meta.terminal_identities;
    let submitted = |s: &SourceIdentity| terminal.iter().any(|t| t.sources.contains(s));
    !terminal.is_empty() && QueueIdentity::of(item).sources.iter().all(submitted)
}

pub(super) fn protected_len(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> usize {
    if adopt(state, channel_id, persistence).is_err() {
        return 0;
    }
    let head = state.queued_head.meta.head_injection.as_ref();
    let first = state.intervention_queue.first();
    usize::from(
        head.zip(first)
            .is_some_and(|(h, f)| is_head(h, f, channel_id)),
    )
}

pub(super) fn holds_front(state: &ChannelMailboxState) -> bool {
    state.queued_head.meta.head_injection.is_some()
}

pub(super) fn withhold_take(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Option<TakeNextSoftResult> {
    let error = validate_disk(state, channel_id, persistence).err();
    if error.is_none() && state.queued_head.meta.head_injection.is_none() {
        return None;
    }
    let mut withheld = super::injected_inputs::head_withheld(state);
    withheld.persistence_error = error;
    Some(withheld)
}

pub(super) fn route_v2(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    msg: super::ChannelMailboxMsg,
) -> Option<super::ChannelMailboxMsg> {
    v2::control::route(state, channel_id, msg)
}

pub(super) fn blocks_claims(
    state: &mut ChannelMailboxState,
    (channel_id, persistence): (ChannelId, Option<&QueuePersistenceContext>),
    (message, order, front): (u64, super::TurnAdmissionOrder, Option<&v2::Front>),
) -> bool {
    if let Some(owner) = &state.queued_head.v2 {
        return match front {
            Some(front) => !owner.claimed(message, front),
            None => owner.blocks_claim(message, order),
        };
    }
    if persistence.is_some_and(|p| validate_disk(state, channel_id, p).is_err()) {
        return true;
    }
    state.queued_head.meta.head_injection.is_some()
}

mod agy_queue;

pub use claim::HeadMsg;
pub(super) use claim::step;

mod claim {
    use super::*;

    pub enum HeadMsg {
        V2(v2::actor::Message),
        AgyQueue(agy_queue::Check),
    }

    impl HeadMsg {
        pub(in crate::services::turn_orchestrator) fn refuse(self, error: String) {
            match self {
                Self::V2(msg) => msg.refuse(),
                Self::AgyQueue(check) => check.refuse(error),
            }
        }
    }

    pub(in crate::services::turn_orchestrator) fn step(
        state: &mut ChannelMailboxState,
        channel_id: ChannelId,
        msg: HeadMsg,
    ) {
        match msg {
            HeadMsg::AgyQueue(check) => check.run(state, channel_id),
            HeadMsg::V2(msg) => {
                let v1 = v2::actor::V1Load {
                    waiting: !state.intervention_queue.is_empty()
                        || state.pending_user_dispatch.is_some(),
                    running: state.cancel_token.is_some(),
                };
                msg.run(&mut state.queued_head.v2, v1)
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod root_test_support;

#[cfg(test)]
#[path = "queued_head_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "queued_head_s2a_tests.rs"]
mod s2a_tests;

#[cfg(test)]
#[path = "queued_head/compat_tests.rs"]
mod compat_tests;
