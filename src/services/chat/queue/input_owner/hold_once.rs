use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroU64;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use super::drive::Front;
use super::refusal::{Cause, Failure, Refusal};
use crate::domain::ids::MessageId;
use crate::logging::observation::{self, Change};
use crate::services::turn_orchestrator::queued_head::v2_types::DriveBlock;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxSnapshot, RecoveryDoneSignal,
};

pub struct Episode {
    ticket: Option<String>,
    message: u64,
    queued_generation: u64,
    reason: Refusal,
    actor: Weak<RecoveryDoneSignal>,
    host: Option<u64>,
}

impl PartialEq for Episode {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket
            && self.message == other.message
            && self.queued_generation == other.queued_generation
            && self.reason == other.reason
            && self.actor.ptr_eq(&other.actor)
            && self.host == other.host
    }
}

impl Episode {
    pub fn of(
        mailbox: &ChannelMailboxHandle,
        channel: u64,
        front: &Front,
        error: &Failure,
    ) -> Self {
        Self {
            ticket: front.0.clone(),
            message: front.1.message_id,
            queued_generation: front.1.queued_generation,
            reason: error.proof(),
            actor: Arc::downgrade(mailbox.recovery_done()),
            host: crate::services::tui_o::writer::host::process_readiness().hosted_by(channel),
        }
    }
}

fn recent() -> std::sync::MutexGuard<'static, HashMap<u64, Episode>> {
    static RECENT: LazyLock<Mutex<HashMap<u64, Episode>>> = LazyLock::new(Mutex::default);
    RECENT.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FrontWait {
    pub message_id: Option<MessageId>,
    pub queued_generation: u64,
    pub state: Option<String>,
    #[serde(skip)]
    pub waits_for_turn: bool,
}

pub(super) fn waits_for_turn(blocked: Option<DriveBlock>, refusal: Option<&Refusal>) -> bool {
    match blocked {
        Some(DriveBlock::HeadInjection) => false,
        Some(DriveBlock::TurnRunning) => true,
        _ => matches!(refusal, Some(Refusal::BeforeKey(Cause::TurnRunning))),
    }
}

pub fn front_wait(snapshot: &ChannelMailboxSnapshot, channel: u64) -> Option<FrontWait> {
    let front = snapshot.v2_front?;
    let held = recent()
        .get(&channel)
        .filter(|hold| {
            hold.actor.strong_count() != 0 && (hold.message, hold.queued_generation) == front.source
        })
        .map(|hold| hold.reason);
    Some(FrontWait {
        message_id: NonZeroU64::new(front.source.0).map(MessageId::from),
        queued_generation: front.source.1,
        waits_for_turn: waits_for_turn(front.blocked, held.as_ref()),
        state: front.blocked.map(|block| format!("{block:?}")).or_else(|| {
            held.map(|reason| match reason {
                Refusal::BeforeKey(cause) => format!("{cause:?}"),
                Refusal::Unknown => "Unknown".to_owned(),
            })
        }),
    })
}

tokio::task_local! {
    static JUDGED: RefCell<Option<Episode>>;
}

pub(super) async fn judge<T>(handoff: impl Future<Output = T>) -> (T, Option<Episode>) {
    JUDGED
        .scope(RefCell::new(None), async {
            let result = handoff.await;
            (result, JUDGED.with(RefCell::take))
        })
        .await
}

pub fn effects_repeated(channel: u64, episode: Episode) -> bool {
    let repeated = recent().get(&channel) == Some(&episode);
    let _ = JUDGED.try_with(|judged| judged.replace(Some(episode)));
    repeated
}

pub(super) fn record(channel: u64, episode: Option<Episode>) -> Change {
    let mut recent = recent();
    let Some(episode) = episode else {
        recent.remove(&channel);
        return Change::First;
    };
    let mut last = recent.remove(&channel);
    let change = observation::record(&mut last, episode);
    if let Some(last) = last {
        recent.insert(channel, last);
    }
    change
}
