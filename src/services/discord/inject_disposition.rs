use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "test-support"))]
use std::sync::Mutex;
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;
use std::time::Instant;

use poise::serenity_prelude::{ChannelId, MessageId};
use serde::{Deserialize, Serialize};

use super::recovery_known_ids::RecoveryKnownIdArm;
use super::runtime_store;
use crate::services::provider::ProviderKind;

#[cfg(test)]
pub(crate) use crate::services::tui_prompt_dedupe::terminal_sources::MEMORY_CAP;
use crate::services::tui_prompt_dedupe::terminal_sources::memory_terminals;
pub use crate::services::tui_prompt_dedupe::terminal_sources::{
    InjectionOutcome, MEMORY_TTL, note_terminal, terminal,
};

pub(crate) const DISK_CAP: usize = 2048;
pub const DISK_TTL_MS: i64 = 24 * 60 * 60 * 1000;
fn recovery_arm(outcome: InjectionOutcome) -> RecoveryKnownIdArm {
    match outcome {
        InjectionOutcome::Observed => RecoveryKnownIdArm::InjectedObserved,
        InjectionOutcome::Unconfirmed => RecoveryKnownIdArm::InjectedUnconfirmed,
    }
}

pub async fn record_observed(provider: &ProviderKind, channel: ChannelId, message: MessageId) {
    let outcome = InjectionOutcome::Observed;
    note_terminal(provider, channel, Some(message), outcome, Instant::now());
    let (provider, now_ms) = (provider.clone(), chrono::Utc::now().timestamp_millis());
    let record = move || record_terminal(&provider, channel, message, outcome, now_ms);
    match tokio::task::spawn_blocking(record).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "injected input not recorded"),
        Err(error) => tracing::warn!(%error, "injected input record panicked"),
    }
}

pub fn promote_thread(provider: &ProviderKind, message: MessageId, now: Instant) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    test_support::note_call("promote_thread", message.get());
    terminal(Some(provider), message, now).is_none()
}

pub fn taken(provider: &ProviderKind, message: MessageId, now_ms: i64, now: Instant) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    test_support::note_call("taken", message.get());
    if terminal(Some(provider), message, now).is_some() {
        return true;
    }
    let Some(path) = ring_path(provider) else {
        return false;
    };
    let live = |entry: &DiskEntry| now_ms - entry.at_epoch_ms < DISK_TTL_MS;
    let entries = load(&path).0;
    entries
        .iter()
        .any(|entry| entry.message_id == message.get() && live(entry))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DiskRing {
    entries: Vec<DiskEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DiskEntry {
    message_id: u64,
    channel_id: u64,
    outcome: InjectionOutcome,
    at_epoch_ms: i64,
}

fn ring_path(provider: &ProviderKind) -> Option<PathBuf> {
    let root = runtime_store::last_message_root()?;
    Some(root.join(provider.as_str()).join("injected_inputs.json"))
}

fn load(path: &Path) -> (Vec<DiskEntry>, bool) {
    #[cfg(any(test, feature = "test-support"))]
    test_support::note_read(path);
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), true),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "injected-input ring unreadable");
            return (Vec::new(), false);
        }
    };
    match serde_json::from_str::<DiskRing>(&raw) {
        Ok(ring) => (ring.entries, true),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "injected-input ring malformed");
            (Vec::new(), false)
        }
    }
}

pub fn record_terminal(
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
    outcome: InjectionOutcome,
    now_ms: i64,
) -> Result<(), String> {
    let path = ring_path(provider).ok_or("runtime root unavailable")?;
    #[cfg(any(test, feature = "test-support"))]
    test_support::before_lock(&path);
    let _lock = super::runtime_store::record_lock::lock_record_path(&path)?;
    let (mut entries, readable) = load(&path);
    if !readable {
        tracing::warn!(path = %path.display(), "injected_inputs_corrupt_overwritten");
    }
    #[cfg(any(test, feature = "test-support"))]
    test_support::pause_before_write(&path);
    entries.retain(|entry| {
        entry.message_id != message.get() && now_ms - entry.at_epoch_ms < DISK_TTL_MS
    });
    entries.push(DiskEntry {
        message_id: message.get(),
        channel_id: channel.get(),
        outcome,
        at_epoch_ms: now_ms,
    });
    let overflow = entries.len().saturating_sub(DISK_CAP);
    entries.drain(..overflow);
    let raw = serde_json::to_string(&DiskRing { entries }).map_err(|error| error.to_string())?;
    runtime_store::atomic_write(&path, &raw)?;
    runtime_store::fsync_parent_dir(&path).map_err(|error| error.to_string())?;
    Ok(())
}

pub struct InjectedView {
    terminal: HashMap<u64, InjectionOutcome>,
}

pub fn scan_view(provider: &ProviderKind) -> InjectedView {
    let now_ms = chrono::Utc::now().timestamp_millis();
    scan_view_at(provider, now_ms, Instant::now())
}

pub(in crate::services::discord) fn scan_view_at(
    provider: &ProviderKind,
    now_ms: i64,
    now: Instant,
) -> InjectedView {
    let mut terminal: HashMap<u64, InjectionOutcome> = HashMap::new();
    if let Some(path) = ring_path(provider) {
        let live = load(&path).0.into_iter();
        let live = live.filter(|entry| now_ms - entry.at_epoch_ms < DISK_TTL_MS);
        terminal.extend(live.map(|entry| (entry.message_id, entry.outcome)));
    }
    terminal.extend(memory_terminals(provider, now));
    InjectedView { terminal }
}

impl InjectedView {
    pub fn merge(&self, arms: &mut HashMap<u64, RecoveryKnownIdArm>, known: &mut HashSet<u64>) {
        for (id, outcome) in &self.terminal {
            arms.entry(*id).or_insert(recovery_arm(*outcome));
            known.insert(*id);
        }
    }

    pub fn log_hits(
        &self,
        phase: &'static str,
        channel: ChannelId,
        fetched: impl IntoIterator<Item = u64>,
    ) {
        let (mut observed, mut unconfirmed) = (0usize, 0usize);
        for id in fetched {
            match self.terminal.get(&id) {
                Some(InjectionOutcome::Observed) => observed += 1,
                Some(InjectionOutcome::Unconfirmed) => unconfirmed += 1,
                None => {}
            }
        }
        if observed + unconfirmed == 0 {
            return;
        }
        tracing::info!(
            phase,
            channel_id = channel.get(),
            observed,
            unconfirmed,
            "catch-up terminal_view_hits"
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "inject_disposition_test_support.rs"]
pub mod test_support;

#[cfg(test)]
#[path = "inject_disposition_tests.rs"]
mod tests;

pub mod dispatched;
