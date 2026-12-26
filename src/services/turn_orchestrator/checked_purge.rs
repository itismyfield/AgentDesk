use super::*;

impl ChannelMailboxHandle {
    pub async fn try_snapshot(&self) -> Result<ChannelMailboxSnapshot, MailboxUnreachable> {
        self.request(|reply| ChannelMailboxMsg::Snapshot { reply })
            .await
    }

    pub async fn try_purge_queue(
        &self,
        persistence: QueuePersistenceContext,
        clear_cancelled_active_anchor: bool,
    ) -> Result<PurgeQueueResult, MailboxUnreachable> {
        self.request(|reply| ChannelMailboxMsg::PurgeQueue {
            persistence,
            clear_cancelled_active_anchor,
            reply,
        })
        .await
    }
}

#[cfg(unix)]
pub use herdr::ExpectedQueue;

#[cfg(unix)]
pub(crate) enum V2PurgeStop {
    Refused(String),
    NotSaved(String),
    SaveUnknown(String),
}
#[cfg(unix)]
pub(super) use herdr::{CheckedPurgeRequest, OwnCaptureRequest};

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn fail_next_publication_for_test(channel: ChannelId) {
    super::pending_queue_persistence::post_save_fault::fail_next(channel);
}

#[cfg(unix)]
mod herdr {
    use std::time::{Instant, SystemTime};

    use super::super::pending_queue_persistence::{
        PendingQueueItem, load_channel_pending_dispatch_marker_checked, pending_queue_file_path,
        pending_queue_item_from_intervention, remove_channel_pending_dispatch_marker,
    };
    use super::super::queued_head::{SnapshotMeta, meta_value};
    use super::*;

    #[derive(Clone)]
    pub struct ExpectedQueue {
        queue: Vec<Intervention>,
        reserved: Option<MessageId>,
        reserved_sources: Vec<MessageId>,
        v2: Option<String>,
    }

    impl ExpectedQueue {
        pub fn of(snapshot: &ChannelMailboxSnapshot) -> Self {
            Self {
                queue: snapshot.intervention_queue.clone(),
                reserved: snapshot.pending_user_dispatch,
                reserved_sources: snapshot.pending_user_dispatch_source_ids.clone(),
                v2: None,
            }
        }

        pub fn with_v2(mut self, fingerprint: String) -> Self {
            self.v2 = Some(fingerprint);
            self
        }

        fn differs(&self, state: &ChannelMailboxState) -> Option<String> {
            if (
                state.pending_user_dispatch,
                &state.pending_user_dispatch_source_ids,
            ) != (self.reserved, &self.reserved_sources)
            {
                return Some("the dispatch reservation changed since the capture".into());
            }
            let now = &state.intervention_queue;
            let same = self.queue.len() == now.len()
                && self
                    .queue
                    .iter()
                    .zip(now)
                    .all(|(held, now)| same_item(held, now));
            (!same).then(|| "the queue changed since the capture".into())
        }
    }

    fn same_item(a: &Intervention, b: &Intervention) -> bool {
        let sources = |item: &Intervention| -> Vec<_> {
            let generations = item.source_message_queued_generations.iter();
            let generation = |s: &SourceMessageQueuedGeneration| {
                let clock = s.enqueued_at_epoch_us;
                (
                    s.message_id,
                    s.queued_generation,
                    clock,
                    s.preserve_on_cancel,
                    s.route,
                )
            };
            generations.map(generation).collect()
        };
        let segments = |item: &Intervention| -> Vec<_> {
            let segments = item.source_text_segments.iter();
            segments.map(|s| (s.message_id, s.text.clone())).collect()
        };
        let head = |i: &Intervention| (i.author_id, i.message_id, i.queued_generation);
        let body = |i: &Intervention| {
            (
                i.text.clone(),
                i.mode,
                i.created_at,
                i.reply_context.clone(),
            )
        };
        let flags = |i: &Intervention| (i.has_reply_boundary, i.merge_consecutive);
        (head(a), &a.source_message_ids, body(a), flags(a))
            == (head(b), &b.source_message_ids, body(b), flags(b))
            && sources(a) == sources(b)
            && segments(a) == segments(b)
            && a.pending_uploads == b.pending_uploads
    }

    fn filed(mut item: PendingQueueItem) -> Option<serde_json::Value> {
        item.created_at_wall_time_ms = None;
        item.channel_name = None;
        item.override_channel_id = None;
        for source in &mut item.source_message_queued_generations {
            source.enqueued_at_epoch_us = None;
        }
        serde_json::to_value(item).ok()
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PurgeStage {
        Closed,
        Refused,
        NotSaved,
        SaveUnknown,
        SavedWithError,
        Marker,
    }

    pub struct CheckedPurge {
        pub receipt: Vec<Intervention>,
        pub failed: Option<(PurgeStage, String)>,
        pub queue_len_after: Option<usize>,
    }

    impl CheckedPurge {
        fn stopped(stage: PurgeStage, reason: String, queue_len_after: Option<usize>) -> Self {
            Self {
                receipt: Vec::new(),
                failed: Some((stage, reason)),
                queue_len_after,
            }
        }

        pub fn queue_preserved(&self) -> Option<bool> {
            match self.failed {
                None => Some(false),
                Some((PurgeStage::Closed | PurgeStage::Refused | PurgeStage::NotSaved, _)) => {
                    Some(true)
                }
                Some((PurgeStage::SaveUnknown, _)) => None,
                Some((PurgeStage::SavedWithError | PurgeStage::Marker, _)) => Some(false),
            }
        }
    }

    pub(in crate::services::turn_orchestrator) struct CheckedPurgeRequest {
        persistence: QueuePersistenceContext,
        expected: ExpectedQueue,
        reply: oneshot::Sender<CheckedPurge>,
    }

    impl CheckedPurgeRequest {
        pub(in crate::services::turn_orchestrator) fn refuse_closed(self) -> &'static str {
            let reason = "the mailbox actor is purge-closed".to_string();
            let _ = (self.reply).send(CheckedPurge::stopped(PurgeStage::Closed, reason, None));
            "PurgeQueueIfUnchanged"
        }

        pub(in crate::services::turn_orchestrator) fn run(
            self,
            state: &mut ChannelMailboxState,
            channel_id: ChannelId,
        ) {
            let purge = purge_if_unchanged(state, channel_id, &self.persistence, &self.expected);
            let _ = self.reply.send(purge);
        }

        pub(in crate::services::turn_orchestrator) fn run_v2(
            self,
            state: &mut ChannelMailboxState,
            channel_id: ChannelId,
        ) {
            use super::super::pending_queue_persistence::pending_queue_item_to_intervention;
            use super::V2PurgeStop as PurgeStop;
            let Self {
                persistence,
                expected,
                reply,
            } = self;
            let (provider, token) = (&persistence.provider, &persistence.token_hash);
            let checked = (state.v2_settled_len().map_err(PurgeStop::SaveUnknown)).and_then(|_| {
                let path = pending_queue_file_path(provider, token, channel_id)
                    .ok_or_else(|| PurgeStop::Refused("the request names no queue file".into()))?;
                if let Some(changed) = expected.differs(state) {
                    return Err(PurgeStop::Refused(changed));
                }
                let capture = expected
                    .v2
                    .ok_or(PurgeStop::Refused("no V2 capture".into()))?;
                Ok((path, capture))
            });
            let purged =
                checked.and_then(|(path, capture)| state.v2_purge_if_unchanged(&path, &capture));
            let settled = state.v2_settled_len().ok().flatten();
            let purge = match purged {
                Ok(drained) => CheckedPurge {
                    receipt: (drained.into_iter())
                        .map(|item| {
                            let now = (SystemTime::now(), Instant::now());
                            pending_queue_item_to_intervention(item, now.0, now.1)
                        })
                        .collect(),
                    failed: None,
                    queue_len_after: settled,
                },
                Err(PurgeStop::Refused(reason)) => {
                    tracing::warn!(%channel_id, %reason, "V2 checked purge refused; queue preserved");
                    CheckedPurge::stopped(PurgeStage::Refused, reason, settled)
                }
                Err(PurgeStop::NotSaved(reason)) => {
                    CheckedPurge::stopped(PurgeStage::NotSaved, reason, settled)
                }
                Err(PurgeStop::SaveUnknown(reason)) => {
                    tracing::warn!(%channel_id, %reason, "V2 checked purge save unknown; depth unmeasured");
                    CheckedPurge::stopped(PurgeStage::SaveUnknown, reason, None)
                }
            };
            let _ = reply.send(purge);
        }
    }

    pub(in crate::services::turn_orchestrator) struct OwnCaptureRequest {
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<Result<ChannelMailboxSnapshot, String>>,
    }

    impl OwnCaptureRequest {
        pub(in crate::services::turn_orchestrator) fn refuse_closed(self) -> &'static str {
            let _ = (self.reply).send(Err("the mailbox actor is purge-closed".into()));
            "CaptureOwnQueue"
        }

        pub(in crate::services::turn_orchestrator) fn run(
            self,
            state: &mut ChannelMailboxState,
            channel_id: ChannelId,
        ) {
            let absorb = super::super::dispatch_reservation::absorb_disk_queue_error;
            let captured = own_namespace(state, &self.persistence).and_then(|()| {
                match absorb(state, channel_id, &self.persistence) {
                    Some(error) => Err(error),
                    None => Ok(state.snapshot()),
                }
            });
            let _ = self.reply.send(captured);
        }

        pub(in crate::services::turn_orchestrator) fn refuse_v2(self) {
            let error = "the V2 owner holds this queue; a V1 capture is refused".to_string();
            let _ = self.reply.send(Err(error));
        }
    }

    impl ChannelMailboxHandle {
        pub(crate) async fn try_capture_own_queue(
            &self,
            persistence: QueuePersistenceContext,
        ) -> Result<Result<ChannelMailboxSnapshot, String>, MailboxUnreachable> {
            self.request(|reply| {
                let request = OwnCaptureRequest { persistence, reply };
                ChannelMailboxMsg::CaptureOwnQueue(request)
            })
            .await
        }

        pub async fn try_capture_v2(&self) -> Result<Option<ExpectedQueue>, String> {
            let fingerprint =
                self.v2_request(|slot| slot.as_ref().map(|owner| owner.fingerprint()).transpose());
            let Some(fingerprint) = fingerprint.await? else {
                return Ok(None);
            };
            let snapshot = self.try_snapshot().await;
            let snapshot = snapshot.map_err(|_| "the mailbox actor did not answer".to_string())?;
            Ok(Some(ExpectedQueue::of(&snapshot).with_v2(fingerprint)))
        }

        pub async fn try_purge_queue_if_unchanged(
            &self,
            persistence: QueuePersistenceContext,
            expected: ExpectedQueue,
        ) -> Result<CheckedPurge, MailboxUnreachable> {
            self.request(|reply| {
                let request = CheckedPurgeRequest {
                    persistence,
                    expected,
                    reply,
                };
                ChannelMailboxMsg::PurgeQueueIfUnchanged(request)
            })
            .await
        }
    }

    fn purge_if_unchanged(
        state: &mut ChannelMailboxState,
        channel_id: ChannelId,
        persistence: &QueuePersistenceContext,
        expected: &ExpectedQueue,
    ) -> CheckedPurge {
        let refused = |state: &ChannelMailboxState, reason: String| {
            tracing::warn!(%channel_id, %reason, "checked purge refused; mailbox preserved");
            let len = Some(state.intervention_queue.len());
            CheckedPurge::stopped(PurgeStage::Refused, reason, len)
        };
        if expected.v2.is_some() {
            let reason = "the V2 owner left since the capture".to_string();
            return CheckedPurge::stopped(PurgeStage::Refused, reason, None);
        }
        if let Err(error) = own_namespace(state, persistence) {
            return refused(state, error);
        }
        if let Err(error) = queued_head::refuse_destructive(state, channel_id, persistence) {
            return refused(state, error);
        }
        if let Some(change) = expected.differs(state) {
            return refused(state, change);
        }
        let marker = match own_files(state, channel_id, persistence) {
            Ok(marker) => marker,
            Err(error) => return refused(state, error),
        };
        let keep = queued_head::protected_len(state, channel_id, persistence);
        let previous = state.intervention_queue.clone();
        let mut receipt: Vec<Intervention> = state.intervention_queue.drain(keep..).collect();
        state.last_persistence = Some(persistence.clone());
        if let Err(error) = persist_queue(state, channel_id, persistence) {
            let saved = published(state, channel_id, persistence, &previous);
            if saved == Some(true) {
                state.record_queue_write();
                let len = state.intervention_queue.len();
                let failed = Some((PurgeStage::SavedWithError, error));
                return CheckedPurge {
                    receipt,
                    failed,
                    queue_len_after: Some(len),
                };
            }
            state.intervention_queue = previous;
            log_queue_persistence_rollback("checked_purge", channel_id, persistence, &error);
            let stage = saved.map_or(PurgeStage::SaveUnknown, |_| PurgeStage::NotSaved);
            return CheckedPurge::stopped(stage, error, Some(state.intervention_queue.len()));
        }
        let queue_len_after = Some(state.intervention_queue.len());
        if let Some(marker) = marker {
            let (provider, token) = (&persistence.provider, &persistence.token_hash);
            if let Err(error) = remove_channel_pending_dispatch_marker(provider, token, channel_id)
            {
                let failed = Some((PurgeStage::Marker, error));
                return CheckedPurge {
                    receipt,
                    failed,
                    queue_len_after,
                };
            }
            state.recently_valve_cleared_dispatch = None;
            if !receipt
                .iter()
                .any(|item| item.message_id == marker.message_id)
            {
                receipt.push(marker);
            }
        }
        CheckedPurge {
            receipt,
            failed: None,
            queue_len_after,
        }
    }

    fn own_namespace(
        state: &ChannelMailboxState,
        persistence: &QueuePersistenceContext,
    ) -> Result<(), String> {
        if persistence.token_hash.is_empty() {
            return Err("the captured session names no token namespace".into());
        }
        let namespace = super::super::remint_fence::namespace;
        match &state.last_persistence {
            Some(actor) if namespace(actor) != namespace(persistence) => {
                Err("the captured namespace is not the one this actor writes".into())
            }
            _ => Ok(()),
        }
    }

    fn own_files(
        state: &mut ChannelMailboxState,
        channel_id: ChannelId,
        persistence: &QueuePersistenceContext,
    ) -> Result<Option<Intervention>, String> {
        let namespace = super::super::remint_fence::namespace(persistence);
        if state.remint_fence.trusts_queue(&namespace) {
            let (items, _) = queue_file(channel_id, persistence)?;
            let filed_items: Vec<_> = items.into_iter().map(filed).collect();
            if filed_items != filed_queue(&state.intervention_queue, channel_id) {
                return Err("the queue file differs from the actor's queue".into());
            }
        }
        if state.pending_user_dispatch.is_some() {
            return Ok(None);
        }
        let (provider, token) = (&persistence.provider, &persistence.token_hash);
        let marker = load_channel_pending_dispatch_marker_checked(provider, token, channel_id)?;
        Ok(marker.map(|(item, _)| item))
    }

    fn filed_queue(
        queue: &[Intervention],
        channel_id: ChannelId,
    ) -> Vec<Option<serde_json::Value>> {
        let (wall, instant) = (SystemTime::now(), Instant::now());
        let item =
            |item| pending_queue_item_from_intervention(item, channel_id, None, wall, instant);
        queue.iter().map(item).map(filed).collect()
    }

    fn queue_file(
        channel_id: ChannelId,
        persistence: &QueuePersistenceContext,
    ) -> Result<(Vec<PendingQueueItem>, Option<SnapshotMeta>), String> {
        let (provider, token) = (&persistence.provider, &persistence.token_hash);
        let path = pending_queue_file_path(provider, token, channel_id)
            .ok_or_else(|| format!("pending queue root unavailable for channel {channel_id}"))?;
        super::super::queued_head::legacy(&path)
    }

    fn published(
        state: &ChannelMailboxState,
        channel_id: ChannelId,
        persistence: &QueuePersistenceContext,
        previous: &[Intervention],
    ) -> Option<bool> {
        let (items, meta) = queue_file(channel_id, persistence).ok()?;
        let filed_items: Vec<_> = items.into_iter().map(filed).collect();
        let queue = |queue: &[Intervention]| filed_queue(queue, channel_id);
        let meta = meta_value(&meta.unwrap_or_default());
        if filed_items == queue(&state.intervention_queue)
            && meta == meta_value(&state.queued_head.meta)
        {
            return Some(true);
        }
        (filed_items == queue(previous)).then_some(false)
    }
}

#[cfg(all(test, unix))]
mod stage_tests;
