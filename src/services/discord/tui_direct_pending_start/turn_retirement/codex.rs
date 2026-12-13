//! Turn mode for a Codex channel O took over mid-turn: confirmed only once that turn ended in its
//! rollout and Legacy holds no unfinished turn for the channel, all under the channel's start lock.

use super::super::{TuiDirectPendingStart, pending_synthetic_start_present, root};
use super::{Retirement, read_optional, records, retire_channel};
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::discord::tui_direct_pending_start::channel_lock;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::{MAX_READ_BYTES, ShadowProvider, SourceBinding};
use crate::services::tui_o::store::{InitOrigin, OStore};
use crate::services::tui_o::turn_mode::{self, TurnConfig};
use crate::services::tui_o::writer::input_facts::{InputFacts, TurnState};

#[derive(Debug, PartialEq, Eq)]
pub enum Confirmation {
    Confirmed,
    /// The boot selection leaves the channel on Legacy turns.
    Unselected,
    /// Nothing changed; the caller asks again on its existing schedule.
    Retry(String),
}

/// Confirms each selected channel of `owned`; a refused one keeps Legacy turns for now.
pub fn confirm_codex_channels(
    config: Option<&TurnConfig>,
    owned: impl FnOnce() -> Vec<u64>,
) -> Vec<u64> {
    let Some(config) = config.filter(|c| c.selects_any()) else {
        return Vec::new();
    };
    let confirmed = |&channel: &u64| match confirm_current(channel, config) {
        Confirmation::Confirmed => true,
        Confirmation::Unselected => false,
        Confirmation::Retry(detail) => {
            tracing::info!(
                channel,
                detail,
                "[tui_o] Codex turn mode waits; Legacy keeps turns"
            );
            false
        }
    };
    owned().into_iter().filter(confirmed).collect()
}

/// A late takeover waits for its turn in the rollout its init committed, before or after a restart;
/// any other committed channel waits only for Legacy's unfinished turn.
pub fn confirm_current(channel: u64, config: &TurnConfig) -> Confirmation {
    if !config.selects(crate::services::tui_o::cutover::writer_policy_channel(
        channel,
    )) {
        return Confirmation::Unselected;
    }
    let late = crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .any(|(c, _, candidate)| c == channel && candidate.is_some_and(|c| c.late_adopt_origin()));
    match takeover_source(channel, late) {
        Ok(takeover) => confirm_codex_channel(channel, Some(config), takeover.as_ref()),
        Err(detail) => Confirmation::Retry(detail),
    }
}

/// The one source a late takeover's init committed, whatever the binding log binds now; None for
/// an init of another origin. After a restart only the init still records the takeover.
fn takeover_source(channel: u64, late: bool) -> Result<Option<SourceBinding>, String> {
    let store = crate::config::runtime_root().and_then(|root| OStore::existing(&root));
    let missing = |detail: &str| match late {
        true => Err(detail.to_owned()),
        false => Ok(None),
    };
    let Some(store) = store else {
        return missing("no O store");
    };
    let init = store
        .read_init(channel)
        .map_err(|error| format!("{error:?}"))?;
    let Some(init) = init else {
        return missing("no channel init");
    };
    let origin = store.read_init_origin(channel);
    if origin.map_err(|error| format!("{error:?}"))? != InitOrigin::LateCodexTakeover {
        return Ok(None);
    }
    let sources = init.sources;
    let [source] = sources.as_slice() else {
        return Err(format!("the takeover init holds {} sources", sources.len()));
    };
    Ok(Some(SourceBinding {
        channel_id: channel,
        provider: ShadowProvider::Codex,
        source: source.source_id.clone(),
    }))
}

/// Confirms a selected Codex channel once the turn in `takeover`, when given, ended and Legacy
/// holds no unfinished turn, then retires the synthetic residue. A retry changes nothing.
pub(in crate::services::discord) fn confirm_codex_channel(
    channel: u64,
    config: Option<&TurnConfig>,
    takeover: Option<&SourceBinding>,
) -> Confirmation {
    let policy = crate::services::tui_o::cutover::writer_policy_channel(channel);
    if !config.is_some_and(|config| config.selects(policy)) {
        return Confirmation::Unselected;
    }
    let provider = ProviderKind::Codex;
    let lock = channel_lock(provider.as_str(), channel);
    // Synthetic start claims take this lock, so none lands between the population read and confirm.
    let Ok(_claims) = lock.try_lock() else {
        return Confirmation::Retry("a start claim holds the channel".into());
    };
    if turn_mode::transcript_turns(channel) {
        return Confirmation::Confirmed;
    }
    let held = takeover
        .and_then(|source| takeover_ended(source).err())
        .or_else(|| unfinished(&provider, channel));
    if let Some(detail) = held {
        return Confirmation::Retry(detail);
    }
    match retire_channel(&provider, channel) {
        Ok(Retirement {
            removed,
            retry_pending: false,
        }) => {
            turn_mode::confirm(channel);
            tracing::info!(
                channel,
                removed,
                "[tui_o] Codex turn mode confirmed after its takeover turn"
            );
            Confirmation::Confirmed
        }
        outcome => Confirmation::Retry(format!("retirement left {outcome:?}")),
    }
}

/// A compressed or hook-replaced Codex source cannot still hold the takeover turn.
fn takeover_ended(source: &SourceBinding) -> Result<(), String> {
    use crate::services::codex_tui::rollout_index::archived_rollout;
    use crate::services::tui_prompt_dedupe::binding_events::{self as p5, BindingTarget};

    let error = match ended(source) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    if source.provider != ShadowProvider::Codex {
        return Err(error);
    }
    let missing = matches!(std::fs::symlink_metadata(&source.source.path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound);
    if missing && archived_rollout(&source.source.path) {
        return Ok(());
    }
    let events = p5::binding_events_since(source.channel_id, 0).map_err(|e| e.to_string())?;
    let taken: Vec<_> = events.iter().filter(|event| {
        event.provider == "codex" && (event.old.as_ref() == Some(&source.source)
            || matches!(&event.new, BindingTarget::Source(named) | BindingTarget::Resolved { source: named, .. }
            if *named == source.source))
    }).collect();
    let Some(first) = taken.first() else {
        return Err(error);
    };
    let Some(nonce) = first.execution_nonce.as_deref() else {
        return Err(error);
    };
    if taken.iter().any(|event| {
        event.tmux_session != first.tmux_session || event.execution_nonce.as_deref() != Some(nonce)
    }) {
        return Err("the takeover source names more than one execution".into());
    }
    let ahead = p5::codex::source_ahead(
        source.channel_id,
        &first.tmux_session,
        nonce,
        Some(&source.source.session_id),
        &source.source.path,
    )
    .map_err(|e| e.to_string())?;
    if ahead.is_some() { Ok(()) } else { Err(error) }
}

/// The whole rollout ends Idle after a turn fact; metadata alone, an open or unknown turn, or a
/// missing file do not end the takeover turn.
pub(super) fn ended(source: &SourceBinding) -> Result<(), String> {
    let mut facts = InputFacts::open(source.clone())?;
    let mut read = None;
    loop {
        let fact = facts.poll(MAX_READ_BYTES)?;
        // A record longer than one poll moves only the read position, not `fact.through`.
        let now = facts.observation_progress().0;
        if facts.caught_up()? || read == Some(now) {
            return match fact.state {
                TurnState::Idle if facts.saw_turn_evidence() => Ok(()),
                state => Err(format!("the takeover rollout reads {state:?}")),
            };
        }
        read = Some(now);
    }
}

/// A pending start, durable or in memory, or an inflight row before its terminal delivery.
pub(super) fn unfinished(provider: &ProviderKind, channel: u64) -> Option<String> {
    if pending_synthetic_start_present(provider.as_str(), channel) {
        return Some("a pending start is held in memory".into());
    }
    match records::<TuiDirectPendingStart>(root(), provider, channel) {
        Ok(pending) if pending.is_empty() => {}
        Ok(_) => return Some("a durable pending start remains".into()),
        Err(error) => return Some(error),
    }
    let path = inflight::inflight_runtime_root()
        .map(|root| inflight::inflight_state_path(&root, provider, channel));
    let row = path.as_deref().map(read_optional).transpose();
    match row.map(Option::flatten) {
        Ok(None) => None,
        Ok(Some(bytes)) => match serde_json::from_slice::<InflightTurnState>(&bytes) {
            Ok(row) if row.terminal_delivery_committed => None,
            Ok(_) => Some("an inflight turn has no terminal delivery yet".into()),
            Err(error) => Some(error.to_string()),
        },
        Err(error) => Some(error),
    }
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
