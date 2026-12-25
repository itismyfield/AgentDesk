use super::super::{ChannelMailboxHandle, ChannelMailboxMsg, HeadMsg};
use super::*;

#[derive(Clone, Copy)]
pub(crate) struct V1Load {
    pub(crate) waiting: bool,
    pub(crate) running: bool,
}

type Action = Box<dyn FnOnce(&mut Option<Owner>, V1Load) + Send>;
pub struct Message(Action);
impl Message {
    pub(crate) fn run(self, owner: &mut Option<Owner>, v1: V1Load) {
        (self.0)(owner, v1);
    }
    pub(crate) fn refuse(self) {
        drop(self);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputLocation {
    Unobserved,
    Queued,
    Held,
    Left,
}

impl ChannelMailboxHandle {
    pub async fn v2_input_location(&self, message: u64) -> Result<InputLocation, String> {
        self.v2_request(move |slot| {
            let Some(owner) = slot.as_ref() else {
                return Ok(InputLocation::Unobserved);
            };
            let queue = &owner.snapshot;
            let names = |item: &PendingQueueItem| {
                item.message_id == message || item.source_message_ids.contains(&message)
            };
            if queue
                .retained_inputs
                .iter()
                .any(|r| r.native_held() && !r.notice.enqueued && r.holds_custody(message))
                || queue.head_injection.as_ref().is_some_and(|head| {
                    head.phase != HeadPhase::Reserved
                        && head.has_native_intent()
                        && head.members().any(names)
                })
                || owner
                    .pending
                    .as_ref()
                    .is_some_and(|(_, next)| next.holds_source(message))
            {
                return Ok(InputLocation::Held);
            }
            Ok(
                if queue
                    .items
                    .iter()
                    .chain(queue.head_injection.iter().flat_map(|head| head.members()))
                    .any(names)
                {
                    InputLocation::Queued
                } else {
                    InputLocation::Left
                },
            )
        })
        .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_adopt(&self, path: PathBuf, namespace: String) -> Result<(), String> {
        self.v2_request(move |slot| {
            *slot = Some(Owner::adopt(path, namespace)?);
            Ok(())
        })
        .await
    }

    /// Adopts the channel's queue file in one actor turn unless its owner already holds it; an
    /// owner of another file or namespace refuses, and a legacy backlog is left to drain first.
    pub async fn v2_ensure(&self, path: PathBuf, namespace: String) -> Result<(), String> {
        self.v2_turn(move |slot, v1| ensure(slot, v1.waiting, path, namespace))
            .await
    }

    pub async fn v2_ensure_drained(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<(), String> {
        use super::super::compat::{SnapshotRead, read};
        use crate::services::turn_orchestrator::load_channel_pending_dispatch_marker_checked;
        let (path, namespace) = v2_queue(persistence, channel)?;
        let persistence = persistence.clone();
        self.v2_turn(move |slot, v1| {
            let mut holds = v1.waiting;
            if slot.is_none() && !holds {
                holds = match read(&path)? {
                    Some(SnapshotRead::ReadOnlyV2(_)) => false,
                    kept => {
                        v1.running
                            || kept.is_some_and(|kept| kept.holds_input())
                            || load_channel_pending_dispatch_marker_checked(
                                &persistence.provider,
                                &persistence.token_hash,
                                channel,
                            )?
                            .is_some()
                    }
                };
            }
            ensure(slot, holds, path, namespace)
        })
        .await
    }

    /// Adopts the channel's own queue file under its bot's namespace unless its owner holds it.
    pub async fn v2_ensure_channel(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<(), String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        self.v2_ensure(path, namespace).await
    }

    /// Adopts the channel's queue file when it parses as V2 and nothing holds the channel yet, so
    /// a queue kept only on disk answers through its owner; whether an owner then holds it.
    pub async fn v2_adopt_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<bool, String> {
        self.v2_check_kept_file(persistence, channel, |_| Ok(true))
            .await
    }

    pub async fn v2_check_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
        check: impl FnOnce(&mut Owner) -> Result<bool, String> + Send + 'static,
    ) -> Result<bool, String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        self.v2_turn(move |slot, v1| {
            if let Some(owner) = slot {
                return check(owner);
            }
            let raw = match std::fs::read_to_string(&path) {
                _ if v1.waiting => return Ok(false),
                Ok(raw) => raw,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error.to_string()),
            };
            if !matches!(
                super::super::compat::inspect(&raw),
                Ok(super::super::compat::SnapshotRead::ReadOnlyV2(_))
            ) {
                return Ok(false);
            }
            check(slot.insert(Owner::adopt(path, namespace)?))
        })
        .await
    }

    pub(crate) async fn v2_native_reservation(
        &self,
        key: &AttemptRef,
        original: &PendingQueueItem,
        namespace: &str,
    ) -> Result<NativeReservation, String> {
        let (key, original, namespace) = (key.clone(), original.clone(), namespace.to_owned());
        self.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.native_reservation(&key, &original, &namespace)
        })
        .await
    }

    pub async fn v2_request<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Option<Owner>) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.v2_turn(move |owner, _| f(owner)).await
    }

    pub(super) async fn v2_turn<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Option<Owner>, V1Load) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.request(move |reply| {
            let msg = Message(Box::new(move |owner, v1| {
                let _ = reply.send(f(owner, v1));
            }));
            ChannelMailboxMsg::Injection(super::super::super::injected_inputs::InjectionMsg::Head(
                HeadMsg::V2(msg),
            ))
        })
        .await
        .map_err(|_| "mailbox unreachable".to_string())?
    }
}

/// The channel's own queue file and its bot's namespace, as the owner adopts them.
fn ensure(
    slot: &mut Option<Owner>,
    v1_holds: bool,
    path: PathBuf,
    namespace: String,
) -> Result<(), String> {
    match slot {
        Some(owner)
            if owner.path == path
                && owner.snapshot.namespace.as_deref() == Some(namespace.as_str()) => {}
        Some(_) => return Err("another queue file's owner holds this channel".into()),
        None if v1_holds => {}
        None => *slot = Some(Owner::adopt(path, namespace)?),
    }
    Ok(())
}

pub fn v2_queue(
    persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
    channel: poise::serenity_prelude::ChannelId,
) -> Result<(std::path::PathBuf, String), String> {
    let (provider, token) = (&persistence.provider, persistence.token_hash.as_str());
    let path =
        crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path(
            provider, token, channel,
        );
    let namespace = format!("{}/{token}", provider.as_str());
    Ok((path.ok_or("pending queue root unavailable")?, namespace))
}
