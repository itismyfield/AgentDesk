use super::super::{ChannelMailboxHandle, ChannelMailboxMsg, ChannelMailboxState, HeadMsg};
use super::*;
use poise::serenity_prelude::ChannelId;

type Write = Box<dyn FnOnce(&mut ChannelMailboxState, ChannelId) + Send>;
type Read = Box<dyn FnOnce(Option<&Owner>) + Send>;

pub struct Message(Operation);

enum Operation {
    Read(Read),
    Write(Write),
}

impl Message {
    pub(in crate::services::turn_orchestrator) fn run(
        self,
        state: &mut ChannelMailboxState,
        channel: ChannelId,
    ) {
        match self.0 {
            Operation::Read(read) => super::clear_recovery::read_owner(state, read),
            Operation::Write(write) => write(state, channel),
        }
    }

    pub(crate) fn refuse(self) {
        drop(self);
    }
}

impl ChannelMailboxHandle {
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
        self.v2_ensure_with(path, namespace, Owner::adopt).await
    }

    /// Boot can retry a named unreadable file without migrating it if it turns out to be legacy.
    #[cfg(unix)]
    pub async fn v2_ensure_boot(&self, path: PathBuf, namespace: String) -> Result<(), String> {
        self.v2_ensure_with(path, namespace, Owner::adopt_existing_v2)
            .await
    }

    async fn v2_ensure_with(
        &self,
        path: PathBuf,
        namespace: String,
        adopt: fn(PathBuf, String) -> Result<Owner, String>,
    ) -> Result<(), String> {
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
                *slot = Some(adopt(path, namespace)?);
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

    /// Adopts a confirmed V2 queue without creating a queue or migrating a legacy snapshot.
    pub async fn v2_adopt_kept_file(
        &self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        channel: ChannelId,
    ) -> Result<bool, String> {
        let (path, namespace) = v2_queue(persistence, channel)?;
        self.v2_turn(move |slot, v1_holds| {
            if let Some(owner) = slot.as_ref() {
                return if owner.path == path
                    && owner.snapshot.namespace.as_deref() == Some(namespace.as_str())
                {
                    Ok(true)
                } else {
                    Err("another queue file's owner holds this channel".into())
                };
            }
            if v1_holds {
                return Ok(false);
            }
            let file = file::lock(&path, true)?;
            let observed = file.read()?;
            let Some(raw) = observed.bytes() else {
                if crate::domain::file_sync::PARENT_DIR_FSYNC_FLUSHES {
                    file.confirm(&observed)?;
                } else {
                    file.current(&observed)?;
                }
                return Ok(false);
            };
            if matches!(
                super::super::compat::inspect(raw)?,
                super::super::compat::SnapshotRead::Legacy(..)
            ) {
                return Ok(false);
            }
            *slot = Some(Owner::adopt_observed(&file, observed, namespace)?);
            Ok(true)
        })
        .await
    }

    /// The caller can inspect the owner without resolving or publishing any pending change.
    pub async fn v2_read<T: Send + 'static>(
        &self,
        f: impl FnOnce(Option<&Owner>) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.request(move |reply| {
            v2_message(Message(Operation::Read(Box::new(move |owner| {
                let _ = reply.send(f(owner));
            }))))
        })
        .await
        .map_err(|_| "mailbox unreachable".to_string())?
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
        self.request(move |reply| {
            v2_message(Message(Operation::Write(Box::new(
                move |state, channel| {
                    let result = (|| {
                        finish_clear(state, channel)?;
                        let v1_holds = !state.intervention_queue.is_empty()
                            || state.pending_user_dispatch.is_some();
                        let value = f(&mut state.queued_head.v2, v1_holds)?;
                        finish_clear(state, channel)?;
                        Ok(value)
                    })();
                    let _ = reply.send(result);
                },
            ))))
        })
        .await
        .map_err(|_| "mailbox unreachable".to_string())?
    }
}

fn v2_message(message: Message) -> ChannelMailboxMsg {
    ChannelMailboxMsg::Injection(super::super::super::injected_inputs::InjectionMsg::Head(
        HeadMsg::V2(message),
    ))
}

fn finish_clear(state: &mut ChannelMailboxState, channel: ChannelId) -> Result<(), String> {
    super::clear_recovery::finish_before(state, channel).map_err(|(_, error)| error)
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

/// Whether the queue file at `path` still holds the owner's proof that the exact attempt `key` sent
/// no key, retained to resend or refused for good; an unreadable file proves nothing.
#[cfg(unix)]
pub fn proves_not_sent(
    path: &std::path::Path,
    namespace: &str,
    key: &serde_json::Value,
    include_rolled_back: bool,
) -> bool {
    let Ok(Some(super::super::compat::SnapshotRead::ReadOnlyV2(snapshot))) =
        super::file::confirmed_snapshot(path, namespace)
    else {
        return false;
    };
    super::sources::restore_snapshot(*snapshot, namespace)
        .is_ok_and(|snapshot| snapshot.proves_not_sent(key, include_rolled_back))
}

#[cfg(unix)]
impl Owner {
    pub fn proves_not_sent(&self, key: &serde_json::Value, include_rolled_back: bool) -> bool {
        self.confirmed_view()
            .is_ok_and(|view| view.proves_not_sent(key, include_rolled_back))
    }
}

#[cfg(unix)]
impl SnapshotV2 {
    fn proves_not_sent(&self, key: &serde_json::Value, include_rolled_back: bool) -> bool {
        let Ok(key) = serde_json::from_value::<AttemptRef>(key.clone()) else {
            return false;
        };
        self.retained_inputs.iter().any(|entry| {
            matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
                && entry.input.phase == HeadPhase::Reserved
                && key.matches(&entry.input)
        }) || self.refused_inputs.iter().any(|entry| entry.input == key)
            || (include_rolled_back && self.unkeyed_attempts.iter().any(|entry| entry.key == key))
    }
}
