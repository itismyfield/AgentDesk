//! A hold (same original, typed reason, mailbox actor, writer claim) logs, notices and arms once;
//! A→B→A or a new original is a new hold, and this in-memory record resets on restart.
#![cfg(unix)]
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
        }
    }
}

#[derive(Default)]
struct RecentHold {
    observed: Option<Episode>,
    settled: Option<Episode>,
}

fn recent() -> std::sync::MutexGuard<'static, HashMap<u64, RecentHold>> {
    static RECENT: LazyLock<Mutex<HashMap<u64, RecentHold>>> = LazyLock::new(Mutex::default);
    RECENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether this hold already reached notice and marker settlement.
pub fn effects_settled(channel: u64, episode: &Episode) -> bool {
    recent()
        .get(&channel)
        .and_then(|hold| hold.settled.as_ref())
        == Some(episode)
}

/// Record settlement after its notice/marker path returned.
pub fn record_effects(channel: u64, episode: Episode) {
    recent().entry(channel).or_default().settled = Some(episode);
}

/// Records how the channel's pass ended: a hold, or `None` for anything else, which ends it.
pub fn record(channel: u64, episode: Option<Episode>) -> Change {
    let mut recent = recent();
    let Some(episode) = episode else {
        recent.remove(&channel);
        return Change::First;
    };
    let hold = recent.entry(channel).or_default();
    if hold.settled.as_ref() != Some(&episode) {
        hold.settled = None;
    }
    observation::record(&mut hold.observed, episode)
}
