use super::*;

const MAX_PENDING: usize = 8;
const MAX_SETTLED: usize = 32;
pub(super) const INJECTED_STEER_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug)]
pub(super) struct InjectedSteer {
    nonce: String,
    target: Target,
    message_id: Option<u64>,
    settled: Option<Settled>,
    retained: bool,
}

#[derive(Clone, Debug)]
enum Target {
    Turn(String),
    Frame(u64, String, String),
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
    let key = PromptKey::new(provider, tmux_session_name);
    register(key, nonce, Target::Turn(target_turn.into()), message_id)
}

pub fn register_discord_frame(
    (provider, session): (&str, &str),
    (channel, execution): (u64, &str),
    nonce: &str,
    text: &str,
) -> bool {
    let hash = crate::services::tui_input::human_frame::history::frame_digests(text).1;
    let target = Target::Frame(channel, execution.into(), hash);
    register(PromptKey::new(provider, session), nonce, target, None)
}

pub fn take_discord_frame(
    prompt: &ObservedTuiPrompt,
    channel: u64,
    hashes: &[String],
) -> Option<()> {
    let key = PromptKey::new(&prompt.provider, &prompt.tmux_session_name);
    let mut state = live_state();
    let entries = state.injected_steer_by_tmux.get_mut(&key)?;
    let index = entries.iter().position(|entry| {
        matches!(&entry.value.target, Target::Frame(id, nonce, hash)
            if *id == channel && hashes.contains(hash)
            && prompt.hosted_source.as_ref().is_none_or(|p| p.execution_nonce == *nonce))
    })?;
    entries.remove(index);
    if let Some(recent) = state.recent_observed_by_tmux.get_mut(&key) {
        recent.retain(|entry| entry.value != prompt.prompt);
    }
    Some(())
}

fn register(key: PromptKey, nonce: &str, target: Target, message_id: Option<u64>) -> bool {
    let mut state = live_state();
    let ledger = state.injected_steer_by_tmux.entry(key).or_default();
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
            target,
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
    key: &PromptKey,
    prompt: &str,
    native_turn: Option<&str>,
) -> Option<Claim> {
    let mut state = live_state();
    let owned = state
        .native_turn_by_tmux
        .get(key)
        .map(|slot| slot.value.turn.clone());
    let ledger = state.injected_steer_by_tmux.get_mut(key)?;
    let entry = ledger.iter_mut().find(|entry| {
        matches!(entry.value.target, Target::Turn(_))
            && prompt.contains(&marker(&entry.value.nonce))
    })?;
    let Target::Turn(target_turn) = &entry.value.target else {
        return None;
    };
    match entry.value.settled {
        Some(Settled::Joined) => return Some(Claim::Joined { first: false }),
        Some(Settled::Handed) => return Some(Claim::HandedBefore),
        None => {}
    }
    let Some(turn) = native_turn else {
        return Some(Claim::Deferred);
    };
    let joined = turn == target_turn || owned.as_deref() == Some(turn);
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
        tmux_session_name = key.key.as_str(),
        nonce = %entry.value.nonce,
        target_turn = %target_turn,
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
                let ttl = match entry.value.target {
                    Target::Turn(_) => INJECTED_STEER_TTL,
                    Target::Frame(..) => RECENT_OBSERVED_TTL,
                };
                entry.value.retained || now.duration_since(entry.recorded_at) <= ttl
            });
            !ledger.is_empty()
        });
    }
}
