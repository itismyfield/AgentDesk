use std::collections::BTreeSet;
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TurnConfig {
    pub channels: BTreeSet<u64>,
    /// Selects every channel O owns; unset means on unless `channels` lists the selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_owned: Option<bool>,
}

impl TurnConfig {
    /// Explicitly off: no channel is selected.
    pub fn off() -> Self {
        Self {
            channels: BTreeSet::new(),
            all_owned: Some(false),
        }
    }

    pub(crate) fn all_owned(&self) -> bool {
        self.all_owned.unwrap_or(self.channels.is_empty())
    }

    /// Whether any channel can be selected.
    pub fn selects_any(&self) -> bool {
        self.all_owned() || !self.channels.is_empty()
    }

    pub fn selects(&self, channel: u64) -> bool {
        channel != 0 && (self.all_owned() || self.channels.contains(&channel))
    }
}

static CONFIRMED: OnceLock<RwLock<BTreeSet<u64>>> = OnceLock::new();

// Configuration and current output ownership do not confirm a turn transition.
pub fn transcript_turns(channel: u64) -> bool {
    CONFIRMED.get().is_some_and(|channels| {
        channels
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&channel)
    })
}

/// The channels confirmed for turn mode in this process.
pub fn confirmed_channels() -> Vec<u64> {
    CONFIRMED.get().map_or_else(Vec::new, |channels| {
        let channels = channels.read().unwrap_or_else(|e| e.into_inner());
        channels.iter().copied().collect()
    })
}

// Dormant effect gate: execute only the synchronous first HTTP poll under the confirmation lock.
// Await the remaining HTTP work after this function returns.
#[cfg(test)]
pub(crate) fn admit_effect<T>(
    channel: u64,
    transcript: bool,
    hand_off: impl FnOnce() -> T,
) -> Option<T> {
    if channel == 0 {
        return None;
    }
    let channels = CONFIRMED
        .get_or_init(|| RwLock::new(BTreeSet::new()))
        .read()
        .unwrap_or_else(|e| e.into_inner());
    (channels.contains(&channel) == transcript).then(hand_off)
}

// The caller must read the retirement population before confirming a selected channel.
// Returns whether this call added the channel to the confirmed set.
pub fn confirm(channel: u64) -> bool {
    channel != 0
        && CONFIRMED
            .get_or_init(|| RwLock::new(BTreeSet::new()))
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel)
}

/// Confirms each channel of `owned` whose `policy` channel is selected, only after `retire` reports
/// it fully retired. No config or an explicitly empty selection returns before `owned` or `retire` runs.
pub fn confirm_selected(
    config: Option<&TurnConfig>,
    owned: impl FnOnce() -> Vec<u64>,
    policy: impl Fn(u64) -> u64,
    mut retire: impl FnMut(u64) -> bool,
) -> Vec<u64> {
    let Some(config) = config.filter(|c| c.selects_any()) else {
        return Vec::new();
    };
    let mut confirmed = Vec::new();
    let selected = |&c: &u64| config.selects(policy(c));
    for channel in owned().into_iter().filter(selected) {
        if retire(channel) {
            confirm(channel);
            confirmed.push(channel);
        }
    }
    confirmed
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestConfirmation(u64);

#[cfg(any(test, feature = "test-support"))]
impl TestConfirmation {
    pub fn new(channel: u64) -> Self {
        assert!(!transcript_turns(channel));
        confirm(channel);
        Self(channel)
    }

    /// Takes over removal of a channel production code already confirmed.
    pub fn confirmed(channel: u64) -> Self {
        assert!(transcript_turns(channel));
        Self(channel)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestConfirmation {
    fn drop(&mut self) {
        CONFIRMED
            .get()
            .unwrap()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

}

#[cfg(any(test, feature = "test-support"))]
pub mod test_tick {
    static TICK: std::sync::Mutex<Option<(u64, tokio::sync::oneshot::Sender<()>)>> =
        std::sync::Mutex::new(None);

    pub fn signal(channel: u64) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        *TICK.lock().unwrap_or_else(|e| e.into_inner()) = Some((channel, tx));
        rx
    }

    pub fn completed(channel: u64) {
        let mut tick = TICK.lock().unwrap_or_else(|e| e.into_inner());
        if tick.as_ref().is_some_and(|(id, _)| *id == channel) {
            let (_, tx) = tick.take().unwrap();
            let _ = tx.send(());
        }
    }
}
