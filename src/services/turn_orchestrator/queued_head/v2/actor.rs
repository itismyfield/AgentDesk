use super::super::{ChannelMailboxHandle, ChannelMailboxMsg, HeadMsg};
use super::*;

type Action = Box<dyn FnOnce(&mut Option<Owner>, bool) + Send>;
pub struct Message(Action);
impl Message {
    /// `v1_holds`: the legacy queue or its dispatch reservation still holds an input.
    pub(crate) fn run(self, owner: &mut Option<Owner>, v1_holds: bool) {
        (self.0)(owner, v1_holds);
    }
    pub(crate) fn refuse(self) {
        drop(self);
    }
}

impl ChannelMailboxHandle {
    pub async fn settle_agy_delivery(
        &self,
        channel: poise::serenity_prelude::ChannelId,
        token: &str,
        delivered: std::collections::BTreeSet<u64>,
    ) -> Result<(), String> {
        use crate::services::provider::ProviderKind;
        use crate::services::turn_orchestrator::QueuePersistenceContext;
        let persistence = QueuePersistenceContext::new(&ProviderKind::Antigravity, token, None);
        let (path, namespace) = v2_queue(&persistence, channel)?;
        self.v2_request(move |slot| {
            if slot.is_some() {
                return Err("agy delivery cannot replace a live queue owner".into());
            }
            let raw = match std::fs::read_to_string(&path) {
                Ok(raw) => raw,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.to_string()),
            };
            let Some(snapshot) = super::super::compat::ownerless_v2(&persistence.provider, &raw)
            else {
                return Ok(());
            };
            let matches = |entry: &RetainedInput| {
                let input = &entry.input;
                input.attempt.is_none()
                    && input.legacy_attempt.is_none()
                    && !entry.native_held()
                    && input.members().all(|item| {
                        item.channel_id.is_none_or(|id| id == channel.get())
                            && delivered.contains(&item.message_id)
                            && item
                                .source_message_ids
                                .iter()
                                .all(|id| delivered.contains(id))
                    })
            };
            if !snapshot.retained_inputs.iter().any(matches) {
                return Ok(());
            }
            let mut owner = Owner::from_bytes(path, namespace, Some(raw))?;
            let mut next = owner.snapshot.clone();
            let now = origin::now_ms();
            for entry in next.retained_inputs.extract_if(.., |entry| matches(entry)) {
                for item in entry.input.members() {
                    next.terminal_identities.push(TerminalIdentity {
                        identity: sources::identity(item),
                        settled_at_ms: now,
                        native_attempt: None,
                    });
                }
            }
            owner.commit(next)
        })
        .await
    }

    pub async fn v2_has_queued_input(&self, message: u64) -> Result<bool, String> {
        self.v2_request(move |slot| {
            Ok(slot.as_ref().is_some_and(|owner| {
                let queue = &owner.snapshot;
                let injecting = queue.head_injection.iter().flat_map(|head| head.members());
                queue.items.iter().chain(injecting).any(|item| {
                    item.message_id == message || item.source_message_ids.contains(&message)
                })
            }))
        })
        .await
    }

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

    /// Adopts the channel's queue file when it parses as V2 and nothing holds the channel yet, so
    /// a queue kept only on disk answers through its owner; whether an owner then holds it.
    pub async fn v2_adopt_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<bool, String> {
        if !adk_runtime::services::provider_hosting::provider_tui_hosting_driver_available(
            &persistence.provider,
        ) {
            return Ok(false);
        }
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

    pub(super) async fn v2_turn<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Option<Owner>, bool) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.request(move |reply| {
            let msg = Message(Box::new(move |owner, v1_holds| {
                let _ = reply.send(f(owner, v1_holds));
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
