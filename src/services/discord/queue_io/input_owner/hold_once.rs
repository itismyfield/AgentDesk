//! A hold (same original, typed reason, mailbox actor, writer claim) logs, notices and arms once;
//! A→B→A or a new original is a new hold, and this in-memory record resets on restart.
#![cfg(unix)]
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use super::drive::Front;
use super::ingress::Hold;
use crate::logging::observation::{self, Change};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, RecoveryDoneSignal};

/// Why a front is held, without the paths, nonces, times or wording an error string carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    hold: Option<Hold>,
    tag: String,
}

impl Reason {
    pub fn of(error: &str) -> Self {
        let inner = error.strip_prefix("NotSent(\"").unwrap_or(error);
        let tag = inner
            .chars()
            .take_while(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '(' | ')'))
            .collect();
        Self {
            hold: Hold::from_refusal(error),
            tag,
        }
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
    effects_judged: bool,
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
    pub fn of(mailbox: &ChannelMailboxHandle, channel: u64, front: &Front, error: &str) -> Self {
        Self {
            ticket: front.0.clone(),
            message: front.1.message_id,
            queued_generation: front.1.queued_generation,
            reason: Reason::of(error),
            actor: Arc::downgrade(mailbox.recovery_done()),
            host: crate::services::tui_o::writer::host::process_readiness().hosted_by(channel),
            effects_judged: false,
        }
    }
}

fn recent() -> std::sync::MutexGuard<'static, HashMap<u64, Episode>> {
    static RECENT: LazyLock<Mutex<HashMap<u64, Episode>>> = LazyLock::new(Mutex::default);
    RECENT.lock().unwrap_or_else(PoisonError::into_inner)
}

tokio::task_local! {
    static EFFECTS_EPISODE: Cell<Option<Episode>>;
}

/// Runs one handoff and returns the identity it used to judge effects, if it reached them.
pub(super) async fn capture_effects<T>(handoff: impl Future<Output = T>) -> (T, Option<Episode>) {
    EFFECTS_EPISODE
        .scope(Cell::new(None), async {
            let result = handoff.await;
            (result, EFFECTS_EPISODE.with(Cell::take))
        })
        .await
}

/// Saves the identity for the drive and reports whether this hold's effects were already judged.
pub fn judge_effects(channel: u64, mut episode: Episode) -> bool {
    let repeated = recent()
        .get(&channel)
        .is_some_and(|last| last.effects_judged && *last == episode);
    episode.effects_judged = true;
    let _ = EFFECTS_EPISODE.try_with(|captured| captured.set(Some(episode)));
    repeated
}

/// Records how the channel's pass ended: a hold, or `None` for anything else, which ends it.
pub fn record(channel: u64, episode: Option<Episode>) -> Change {
    let mut recent = recent();
    let Some(episode) = episode else {
        recent.remove(&channel);
        return Change::First;
    };
    let mut last = recent.remove(&channel);
    let effects_judged = episode.effects_judged;
    let change = observation::record(&mut last, episode);
    if effects_judged && let Some(last) = &mut last {
        last.effects_judged = true;
    }
    if let Some(last) = last {
        recent.insert(channel, last);
    }
    change
}
