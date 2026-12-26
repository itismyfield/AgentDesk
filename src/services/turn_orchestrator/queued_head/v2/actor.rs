use super::super::{ChannelMailboxHandle, ChannelMailboxMsg, ChannelMailboxState, HeadMsg};
use super::*;

type Action = Box<dyn FnOnce(&mut ChannelMailboxState) + Send>;
pub struct Message(Action);
impl Message {
    pub(in crate::services::turn_orchestrator) fn run(self, state: &mut ChannelMailboxState) {
        (self.0)(state);
    }
    pub(crate) fn refuse(self) {
        drop(self);
    }
}

impl ChannelMailboxHandle {
    pub async fn v2_input_location(&self, message: u64) -> Result<InputLocation, String> {
        self.v2_request(move |slot| {
            Ok(slot.as_ref().map_or(InputLocation::Unobserved, |owner| {
                owner.input_location(message)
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

    pub async fn v2_ensure(&self, path: PathBuf, namespace: String) -> Result<(), String> {
        self.v2_request(move |slot| ensure(slot, path, namespace))
            .await
    }

    pub async fn v2_ensure_channel(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: poise::serenity_prelude::ChannelId,
    ) -> Result<(), String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        let agy = persistence.provider == crate::services::provider::ProviderKind::Antigravity;
        let persistence = persistence.clone();
        self.own_turn(move |state| {
            let slot = &mut state.queued_head.v2;
            if agy
                && state.cancel_token.is_some()
                && slot.is_none()
                && super::super::compat::read(&path)?.is_none()
            {
                return Err("agy active turn holds the channel without queue ownership".into());
            }
            ensure(slot, path, namespace)?;
            state.last_persistence = Some(persistence);
            Ok(())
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
        self.v2_request(move |slot| {
            if let Some(owner) = slot {
                if owner.path != path
                    || owner.snapshot.namespace.as_deref() != Some(namespace.as_str())
                {
                    return Err("another queue file's owner holds this channel".into());
                }
                return check(owner);
            }
            if super::super::compat::read(&path)?.is_none() {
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
        f: impl FnOnce(&mut Option<Owner>, bool) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.own_turn(move |state| {
            let running = state.cancel_token.is_some();
            f(&mut state.queued_head.v2, running)
        })
        .await
    }

    pub(super) async fn own_turn<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut ChannelMailboxState) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.request(move |reply| {
            let msg = Message(Box::new(move |state| {
                let _ = reply.send(f(state));
            }));
            ChannelMailboxMsg::Injection(HeadMsg::V2(msg))
        })
        .await
        .map_err(|_| "mailbox unreachable".to_string())?
    }
}

/// The channel's own queue file and its bot's namespace, as the owner adopts them.
fn ensure(slot: &mut Option<Owner>, path: PathBuf, namespace: String) -> Result<(), String> {
    match slot {
        Some(owner)
            if owner.path == path
                && owner.snapshot.namespace.as_deref() == Some(namespace.as_str()) => {}
        Some(_) => return Err("another queue file's owner holds this channel".into()),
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
