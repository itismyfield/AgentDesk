//! A hold (same original, typed reason, mailbox actor, writer claim) logs, notices and arms once;
//! A→B→A or a new original is a new hold, and this in-memory record resets on restart.
#![cfg(unix)]
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use super::drive::Front;
use super::refusal::{Cause, Failure, Refusal};
use crate::logging::observation::{self, Change};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, RecoveryDoneSignal};

/// Why a front is held, without the paths, nonces, times or wording an error string carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Reason(Refusal);

impl Reason {
    pub(super) fn of(failure: &Failure) -> Self {
        Self(failure.proof())
    }

    pub(super) fn waits_for_custody_retry(&self) -> bool {
        self.0 == Refusal::BeforeKey(Cause::CustodyRetry)
    }
}

/// One hold: the original's routing identity, its typed reason and the generations judging it.
pub struct Episode {
    ticket: Option<String>,
    message: u64,
    queued_generation: u64,
    reason: Reason,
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
            reason: Reason::of(error),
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
    pub message_id: u64,
    pub queued_generation: u64,
    pub state: Option<String>,
}

pub async fn front_wait(mailbox: &ChannelMailboxHandle, channel: u64) -> Option<FrontWait> {
    let read = mailbox.v2_request(|slot| Ok(slot.as_ref().and_then(|o| o.drive_state(false))));
    let state = read.await.ok().flatten()?;
    let source = state.source?;
    let held = || {
        let recent = recent();
        let hold = recent.get(&channel)?;
        ((hold.message, hold.queued_generation) == source).then(|| match hold.reason.0 {
            Refusal::BeforeKey(cause) => format!("{cause:?}"),
            Refusal::Unknown => "Unknown".to_owned(),
        })
    };
    Some(FrontWait {
        message_id: source.0,
        queued_generation: source.1,
        state: (state.blocked.map(|block| format!("{block:?}"))).or_else(held),
    })
}

tokio::task_local! {
    static JUDGED: RefCell<Option<Episode>>;
}

/// Returns the hold identity evaluated by this handoff, including its writer generation.
pub(super) async fn judge<T>(handoff: impl Future<Output = T>) -> (T, Option<Episode>) {
    JUDGED
        .scope(RefCell::new(None), async {
            let result = handoff.await;
            (result, JUDGED.with(RefCell::take))
        })
        .await
}

/// Checks the effect decision and carries its original identity back to the drive.
pub fn effects_repeated(channel: u64, episode: Episode) -> bool {
    let repeated = recent().get(&channel) == Some(&episode);
    let _ = JUDGED.try_with(|judged| judged.replace(Some(episode)));
    repeated
}

/// Records how the channel's pass ended: a hold, or `None` for anything else, which ends it.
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
