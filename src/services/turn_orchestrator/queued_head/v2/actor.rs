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
    #[cfg(unix)]
    pub async fn close_native_input_before_key(
        &self,
        message: crate::domain::ids::MessageId,
        actor: std::sync::Arc<crate::services::provider::CancelToken>,
        before: std::time::Instant,
    ) -> Result<bool, String> {
        use crate::services::turn_orchestrator::episode_identity::{
            TurnNonceGuard, finish_turn_identity_matches,
        };
        self.own_turn(move |state| {
            let nonce = TurnNonceGuard::exact(actor.turn_nonce().map(str::to_owned));
            if !finish_turn_identity_matches(
                state,
                message,
                &Some(actor.clone()),
                Some(before),
                &nonce,
            ) {
                return Ok(false);
            }
            actor.mark_completion_cleanup();
            actor
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
            Ok(actor.user_stopped())
        })
        .await
    }

    pub async fn origin_waits_behind(&self, origin: String) -> Result<bool, String> {
        self.own_turn(move |state| {
            let Some(owner) = &state.queued_head.v2 else {
                return Ok(false);
            };
            let Some((index, message)) = owner.snapshot.queued_origin(&origin) else {
                return Ok(false);
            };
            if let Some(head) = &owner.snapshot.head_injection {
                return Ok(!head.members().any(|member| member.message_id == message));
            }
            Ok(index > 0
                || state.cancel_token.is_some()
                    && state.active_user_message_id.map(|id| id.get()) != Some(message))
        })
        .await
    }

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
        channel: crate::domain::ids::ChannelId,
    ) -> Result<(), String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        let persistence = persistence.clone();
        self.own_turn(move |state| {
            ensure(&mut state.queued_head.v2, path, namespace)?;
            state.last_persistence = Some(persistence);
            Ok(())
        })
        .await
    }

    pub async fn v2_adopt_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: crate::domain::ids::ChannelId,
    ) -> Result<bool, String> {
        self.v2_check_kept_file(persistence, channel, |_| Ok(true))
            .await
    }

    pub async fn v2_check_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: crate::domain::ids::ChannelId,
        check: impl FnOnce(&mut Owner) -> Result<bool, String> + Send + 'static,
    ) -> Result<bool, String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        self.v2_request(move |slot| {
            if let Some(owner) = slot {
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
        self.own_turn(move |state| f(&mut state.queued_head.v2))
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
    channel: crate::domain::ids::ChannelId,
) -> Result<(std::path::PathBuf, String), String> {
    let (provider, token) = (&persistence.provider, persistence.token_hash.as_str());
    let path =
        crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path(
            provider, token, channel,
        );
    let namespace = format!("{}/{token}", provider.as_str());
    Ok((path.ok_or("pending queue root unavailable")?, namespace))
}
