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
pub use hosted::{CheckedPurge, ExpectedQueue};

#[cfg(unix)]
pub(crate) enum V2PurgeStop {
    Refused(String),
    NotSaved(String),
    SaveUnknown(String),
}
#[cfg(unix)]
pub(super) use hosted::CheckedPurgeRequest;

#[cfg(unix)]
mod hosted {
    use std::time::{Instant, SystemTime};

    use super::super::pending_queue_persistence::pending_queue_file_path;
    use super::*;

    #[derive(Clone)]
    pub struct ExpectedQueue(String);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PurgeStage {
        Closed,
        Refused,
        NotSaved,
        SaveUnknown,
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
                Ok((path, expected.0))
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

    impl ChannelMailboxHandle {
        pub async fn try_capture_v2(&self) -> Result<Option<ExpectedQueue>, String> {
            self.v2_request(|slot| slot.as_ref().map(|owner| owner.fingerprint()).transpose())
                .await
                .map(|capture| capture.map(ExpectedQueue))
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
}

#[cfg(all(test, unix))]
mod stage_tests;
