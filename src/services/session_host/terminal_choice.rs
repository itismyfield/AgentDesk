use crate::domain::host_observation::{EffortResume, HostKind};
use crate::domain::provider::ProviderKind;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Tui,
    Stream,
}

impl Mode {
    pub(super) fn running(provider: &str, recorded: bool) -> Self {
        match recorded && provider != ProviderKind::Antigravity.as_str() {
            true => Self::Stream,
            false => Self::Tui,
        }
    }
}

pub type SavedMode = Result<Option<Mode>, String>;

#[derive(Default)]
pub(super) struct Choices {
    #[cfg(unix)]
    pub(super) orders: HashMap<u64, std::sync::Weak<tokio::sync::Mutex<()>>>,
    pub(super) homes: HashMap<u64, (i64, Option<String>)>,
    pub(super) saved: HashMap<u64, HostKind>,
    pub(super) switching: HashMap<u64, (HostKind, Option<EffortResume>)>,
    pub(super) live: HashMap<u64, (HostKind, Mode)>,
    pub(super) modes: HashMap<u64, SavedMode>,
    pub(super) unread: Option<String>,
}

static CHOICES: LazyLock<Mutex<Choices>> = LazyLock::new(Default::default);

pub(super) fn choices() -> std::sync::MutexGuard<'static, Choices> {
    CHOICES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn switch_resume(channel: u64) -> Option<EffortResume> {
    choices().switching.get(&channel)?.1.clone()
}

pub fn registration(channel: u64) -> Option<EffortResume> {
    switch_resume(channel).filter(|intent| intent.original.is_some())
}

pub fn note_live(channel: u64, live: Option<(HostKind, Mode)>) {
    let mut choices = choices();
    match live {
        Some(live) => choices.live.insert(channel, live),
        None => choices.live.remove(&channel),
    };
}

pub fn install_modes(read: HashMap<u64, SavedMode>) {
    let modes = &mut choices().modes;
    modes.retain(|_, saved| saved.is_ok());
    for (channel, saved) in read {
        modes.entry(channel).or_insert(saved);
    }
}

#[cfg(unix)]
pub(super) fn withhold_modes(unread: Option<String>) {
    choices().unread = unread;
}

#[cfg(unix)]
pub(super) fn withheld() -> bool {
    choices().unread.is_some()
}
