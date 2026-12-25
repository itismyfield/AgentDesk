use super::*;

const MAX_PENDING: usize = 8;
const MAX_SETTLED: usize = 32;
pub(super) const INJECTED_STEER_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug)]
pub(super) struct InjectedSteer {
    nonce: String,
    target_turn: String,
    message_id: Option<u64>,
    settled: Option<Settled>,
    retained: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settled {
    Joined,
    Handed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Claim {
    Deferred,
    Joined { first: bool },
    Handed,
    HandedBefore,
}

fn marker(nonce: &str) -> String {
    format!(" · {nonce}]")
}

pub fn retain_injected_steer(provider: &str, session: &str, nonce: &str) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ledger) = state
        .injected_steer_by_tmux
        .get_mut(&PromptKey::new(provider, session))
        && let Some(entry) = ledger.iter_mut().find(|entry| entry.value.nonce == nonce)
    {
        entry.value.retained = true;
    }
}

pub fn register_injected_steer(
    provider: &str,
    tmux_session_name: &str,
    nonce: &str,
    target_turn: &str,
    message_id: Option<u64>,
) -> bool {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.purge_expired();
    let ledger = state
        .injected_steer_by_tmux
        .entry(PromptKey::new(provider, tmux_session_name))
        .or_default();
    let pending = ledger
        .iter()
        .filter(|entry| entry.value.settled.is_none() && !entry.value.retained);
    if nonce.is_empty()
        || pending.count() >= MAX_PENDING
        || ledger.iter().any(|entry| entry.value.nonce == nonce)
    {
        return false;
    }
    ledger.push_back(TimedValue {
        value: InjectedSteer {
            nonce: nonce.to_string(),
            target_turn: target_turn.to_string(),
            message_id,
            settled: None,
            retained: false,
        },
        recorded_at: Instant::now(),
    });
    true
}

pub fn withdraw_injected_steer(provider: &str, tmux_session_name: &str, nonce: &str) {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let key = PromptKey::new(provider, tmux_session_name);
    let Some(ledger) = state.injected_steer_by_tmux.get_mut(&key) else {
        return;
    };
    ledger.retain(|entry| entry.value.nonce != nonce || entry.value.settled.is_some());
    if ledger.is_empty() {
        state.injected_steer_by_tmux.remove(&key);
    }
}

pub(super) fn claim_injected_steer(
    provider: &str,
    tmux_session_name: &str,
    prompts: &[String],
    native_turn: Option<&str>,
) -> Option<Claim> {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.purge_expired();
    let key = PromptKey::new(provider, tmux_session_name);
    let owned = state
        .native_turn_by_tmux
        .get(&key)
        .map(|slot| slot.value.turn.clone());
    let ledger = state.injected_steer_by_tmux.get_mut(&key)?;
    let entry = ledger.iter_mut().find(|entry| {
        let marker = marker(&entry.value.nonce);
        prompts.iter().any(|prompt| prompt.contains(&marker))
    })?;
    match entry.value.settled {
        Some(Settled::Joined) => return Some(Claim::Joined { first: false }),
        Some(Settled::Handed) => return Some(Claim::HandedBefore),
        None => {}
    }
    let Some(turn) = native_turn else {
        return Some(Claim::Deferred);
    };
    let joined = turn == entry.value.target_turn || owned.as_deref() == Some(turn);
    entry.value.settled = Some(if joined {
        Settled::Joined
    } else {
        Settled::Handed
    });
    entry.value.retained = false;
    let claim = if joined {
        Claim::Joined { first: true }
    } else {
        Claim::Handed
    };
    tracing::info!(
        tmux_session_name,
        nonce = %entry.value.nonce,
        target_turn = %entry.value.target_turn,
        observed_turn = turn,
        message_id = entry.value.message_id.unwrap_or(0),
        claim = ?claim,
        "injected input observed"
    );
    let settled = ledger.iter().filter(|entry| entry.value.settled.is_some());
    let mut excess = settled.count().saturating_sub(MAX_SETTLED);
    ledger.retain(|entry| {
        let drop = excess > 0 && entry.value.settled.is_some();
        excess -= usize::from(drop);
        !drop
    });
    Some(claim)
}

impl TuiPromptDedupeState {
    pub(super) fn purge_expired_injected_steers(&mut self, now: Instant) {
        self.injected_steer_by_tmux.retain(|_, ledger| {
            ledger.retain(|entry| {
                entry.value.retained || now.duration_since(entry.recorded_at) <= INJECTED_STEER_TTL
            });
            !ledger.is_empty()
        });
    }
}
