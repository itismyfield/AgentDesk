use super::super::{ChannelMailboxHandle, ChannelMailboxMsg, HeadMsg};
use super::*;

type Action = Box<dyn FnOnce(&mut Option<Owner>, bool, bool) + Send>;
pub struct Message(Action);
impl Message {
    /// `v1_holds`: the legacy queue or its dispatch reservation still holds an input.
    pub(crate) fn run(self, owner: &mut Option<Owner>, v1_holds: bool, turn_active: bool) {
        (self.0)(owner, v1_holds, turn_active);
    }
    pub(crate) fn refuse(self) {
        drop(self);
    }
}

impl ChannelMailboxHandle {
    /// Tests the live V2 owner and any candidate save it has yet to settle, without recovery.
    pub async fn v2_holds_source(&self, message: u64) -> Result<bool, String> {
        self.v2_request(move |slot| {
            Ok(slot.as_ref().is_some_and(|owner| {
                owner.snapshot.holds_source(message)
                    || owner
                        .pending
                        .as_ref()
                        .is_some_and(|(_, next)| next.holds_source(message))
            }))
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
        self.v2_turn(move |slot, v1_holds| match slot {
            Some(owner)
                if owner.path == path
                    && owner.snapshot.namespace.as_deref() == Some(namespace.as_str()) =>
            {
                Ok(())
            }
            Some(_) => Err("another queue file's owner holds this channel".into()),
            None if v1_holds => Ok(()),
            None => {
                *slot = Some(Owner::adopt(path, namespace)?);
                Ok(())
            }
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

    #[cfg(unix)]
    pub async fn v2_ensure_revert_channel(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<(), String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        self.v2_turn(move |slot, v1_holds| match slot {
            Some(owner)
                if owner.reverting
                    && owner.path == path
                    && owner.snapshot.namespace.as_deref() == Some(namespace.as_str()) =>
            {
                Ok(())
            }
            None if !v1_holds => {
                *slot = Some(Owner::adopt_queue(path, namespace, true)?);
                Ok(())
            }
            _ => Err("activated native queue held by a different owner".into()),
        })
        .await
    }

    #[cfg(unix)]
    pub async fn v2_release_revert_channel(&self) -> Result<(), String> {
        self.v2_request(|slot| match slot {
            Some(owner) if owner.reverting && owner.pending.is_none() => {
                *slot = None;
                Ok(())
            }
            Some(owner) if owner.reverting => {
                Err("activated native queue commit unconfirmed".into())
            }
            _ => Ok(()),
        })
        .await
    }

    /// Adopts the channel's queue file when it parses as V2 and nothing holds the channel yet, so
    /// a queue kept only on disk answers through its owner; whether an owner then holds it.
    pub async fn v2_adopt_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<bool, String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        self.v2_turn(move |slot, v1_holds| {
            if slot.is_some() {
                return Ok(true);
            }
            let raw = match std::fs::read_to_string(&path) {
                _ if v1_holds => return Ok(false),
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
            *slot = Some(Owner::adopt(path, namespace)?);
            Ok(true)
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

    async fn v2_turn<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Option<Owner>, bool) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.v2_turn_with_activity(move |owner, legacy, _| f(owner, legacy))
            .await
    }

    pub(super) async fn v2_turn_with_activity<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Option<Owner>, bool, bool) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.request(move |reply| {
            let msg = Message(Box::new(move |owner, v1_holds, turn_active| {
                let _ = reply.send(f(owner, v1_holds, turn_active));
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

/// A retained original's acknowledged notice is already durable in the outbox. Its unacknowledged
/// notice belongs to the queue owner's recovery drain, which also handles a crash before the ack.
pub fn owns_retained_notice(path: &std::path::Path, namespace: &str, original: u64) -> bool {
    std::fs::read_to_string(path).is_ok_and(|raw| {
        super::sources::restore(&raw, namespace).is_ok_and(|snapshot| {
            snapshot.retained_inputs.iter().any(|entry| {
                entry
                    .input
                    .members()
                    .any(|item| item.message_id == original)
            })
        })
    })
}

/// Whether the queue file at `path` still holds the owner's proof that the exact attempt `key` sent
/// no key, retained to resend or refused for good; an unreadable file proves nothing.
#[cfg(unix)]
pub fn proves_not_sent(
    path: &std::path::Path,
    namespace: &str,
    key: &serde_json::Value,
    include_rolled_back: bool,
) -> bool {
    let (Ok(raw), Ok(key)) = (
        std::fs::read_to_string(path),
        serde_json::from_value::<AttemptRef>(key.clone()),
    ) else {
        return false;
    };
    super::sources::restore(&raw, namespace).is_ok_and(|snapshot| {
        snapshot.retained_inputs.iter().any(|entry| {
            matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
                && entry.input.phase == HeadPhase::Reserved
                && key.matches(&entry.input)
        }) || snapshot
            .refused_inputs
            .iter()
            .any(|entry| entry.input == key)
            || (include_rolled_back
                && snapshot
                    .unkeyed_attempts
                    .iter()
                    .any(|entry| entry.key == key))
    })
}
