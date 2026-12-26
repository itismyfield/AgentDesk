use super::pending_queue_persistence::PendingQueueItem;
#[cfg(any(test, feature = "test-support"))]
use super::pending_queue_persistence::pending_queue_file_path;
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceIdentity {
    pub message_id: u64,
    pub queued_generation: u64,
}

/// The primary, its generation and every source in order; terminal checks use the sources alone.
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

/// Reserved: no paste has started. MayHaveSent: a paste may have reached the pane. Unknown: it may
/// have, and nothing resolves that on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadPhase {
    Reserved,
    MayHaveSent,
    Unknown,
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
#[derive(Default)]
pub(super) struct HeadLedger {
    pub(super) v2: Option<v2::Owner>,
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

pub(super) fn route_v2(
    state: &mut ChannelMailboxState,
    msg: super::ChannelMailboxMsg,
) -> Option<super::ChannelMailboxMsg> {
    v2::control::route(state, msg)
}

/// A turn claim never starts ahead of a reserved or unresolved head, nor over an unreadable record.
pub(super) fn blocks_claims(
    state: &mut ChannelMailboxState,
    (channel_id, persistence): (ChannelId, Option<&QueuePersistenceContext>),
    (message, order, front): (u64, super::TurnAdmissionOrder, Option<&v2::Front>),
) -> bool {
    if let Some(owner) = &state.queued_head.v2 {
        if let Some(persistence) = persistence {
            let Ok((path, namespace)) = v2::actor::v2_queue(persistence, channel_id) else {
                return true;
            };
            if owner.path != path || owner.snapshot.namespace.as_deref() != Some(namespace.as_str())
            {
                return true;
            }
        }
        return match front {
            Some(front) => !owner.claimed(message, front),
            None => owner.blocks_claim(message, order),
        };
    }
    if front.is_some() {
        return true;
    }
    let Some(persistence) = persistence else {
        return false;
    };
    v2::actor::v2_queue(persistence, channel_id)
        .and_then(|(path, _)| compat::read(&path))
        .map_or(true, |kept| kept.is_some())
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
        pub(in crate::services::turn_orchestrator) fn refuse(self, error: String) -> &'static str {
            match self {
                Self::V2(msg) => msg.refuse(),
                Self::AgyQueue(check) => check.refuse(error),
            }
            "QueuedHead"
        }
    }

    pub(in crate::services::turn_orchestrator) fn step(
        state: &mut ChannelMailboxState,
        channel_id: ChannelId,
        msg: HeadMsg,
    ) {
        match msg {
            HeadMsg::AgyQueue(check) => check.run(state, channel_id),
            HeadMsg::V2(msg) => msg.run(state),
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
