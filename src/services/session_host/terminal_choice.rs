use crate::domain::host_observation::{EffortResume, HostKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Tui,
    Stream,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tui => "화면 모드",
            Self::Stream => "공식 통신 방식",
        }
    }

    pub fn running(recorded: bool) -> Self {
        match recorded {
            true => Self::Stream,
            false => Self::Tui,
        }
    }
}

pub type SavedMode = Result<Option<Mode>, String>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Range {
    #[serde(default)]
    pub provider: String,
    pub conversation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    pub from: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
}

impl Range {
    fn covers(&self, conversation: &str, path: &Path) -> bool {
        self.conversation == conversation
            && self.file.as_ref().is_none_or(|file| {
                file == path || path.canonicalize().is_ok_and(|path| *file == path)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Moving<H = HostKind> {
    #[serde(default)]
    pub provider: String,
    pub host: H,
    pub resume: Option<EffortResume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub was_screen: bool,
}

impl Moving<String> {
    pub(super) fn on(self, host: HostKind) -> Moving {
        Moving {
            host,
            provider: self.provider,
            resume: self.resume,
            mode: self.mode,
            was_screen: self.was_screen,
        }
    }
}

#[derive(Default)]
pub(super) struct Choices {
    #[cfg(unix)]
    pub(super) orders: HashMap<u64, std::sync::Weak<tokio::sync::Mutex<()>>>,
    pub(super) homes: HashMap<u64, (i64, Option<String>)>,
    pub(super) saved: HashMap<u64, HostKind>,
    pub(super) switching: HashMap<u64, Moving>,
    pub(super) live: HashMap<(u64, String), (HostKind, Mode)>,
    pub(super) selected: HashMap<u64, String>,
    pub(super) modes: HashMap<u64, SavedMode>,
    ranges: HashMap<u64, Vec<Range>>,
    pub(super) unread: Option<String>,
    changes: u64,
}

impl Choices {
    pub(super) fn live_for(&self, id: u64, provider: &str) -> Option<&(HostKind, Mode)> {
        if !provider.is_empty() {
            return self.live.get(&(id, provider.into()));
        }
        self.live
            .iter()
            .filter_map(|((channel, _), live)| (*channel == id).then_some(live))
            .max_by_key(|(_, mode)| *mode == Mode::Tui)
    }

    pub(super) fn moving_for(&self, id: u64, p: &str) -> Option<&Moving> {
        self.switching
            .get(&id)
            .filter(|m| p.is_empty() || m.provider.is_empty() || m.provider == p)
    }
}
#[derive(Default)]
pub(crate) struct Restored {
    pub(crate) modes: HashMap<u64, SavedMode>,
    pub(crate) ranges: HashMap<u64, Vec<Range>>,
    pub(super) moving: HashMap<u64, Moving>,
    pub(super) settled: Option<u64>,
    pub(super) live: Option<HashMap<(u64, String), (HostKind, Mode)>>,
    pub(crate) selected: HashMap<u64, String>,
}

impl Restored {
    pub(crate) fn install(self, seen: u64) -> bool {
        let mut choices = choices();
        if choices.changes != seen {
            return false;
        }
        choices.modes.retain(|_, saved| saved.is_ok());
        choices.modes.extend(self.modes);
        choices.ranges.extend(self.ranges);
        choices.switching.extend(self.moving);
        self.settled
            .map(|channel| choices.switching.remove(&channel));
        choices.selected = self.selected;
        if let Some(live) = self.live {
            choices.live = live;
        }
        true
    }
}

pub fn restored(result: Result<(), String>) -> Result<(), String> {
    choices().unread = result.as_ref().err().cloned();
    result
}

pub(crate) fn changes() -> u64 {
    choices().changes
}

pub(super) fn changing() -> std::sync::MutexGuard<'static, Choices> {
    let mut choices = choices();
    choices.changes += 1;
    choices
}

static CHOICES: LazyLock<Mutex<Choices>> = LazyLock::new(Default::default);

pub(super) fn choices() -> std::sync::MutexGuard<'static, Choices> {
    CHOICES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn switch_resume(channel: u64) -> Option<EffortResume> {
    choices().switching.get(&channel)?.resume.clone()
}

#[derive(Debug, thiserror::Error)]
#[error("세션 전환 중이에요. 전환이 끝난 뒤 다시 시도해 주세요.")]
pub struct SwitchInProgress;

impl SwitchInProgress {
    pub fn check(channel: u64) -> Result<(), Self> {
        if choices().switching.contains_key(&channel) {
            return Err(Self);
        }
        Ok(())
    }
}

pub fn switch_mode(channel: u64) -> Option<Mode> {
    choices().switching.get(&channel)?.mode
}

pub fn saved_mode(channel: u64) -> Option<Mode> {
    choices().modes.get(&channel)?.clone().ok()?
}

#[cfg(unix)]
pub fn terminal_open(channel: u64, provider: &str) -> bool {
    matches!(choices().live_for(channel, provider), Some((_, Mode::Tui)))
}

pub fn end_switch(channel: u64, committed: bool) {
    let mut choices = changing();
    let Some(moved) = choices.switching.remove(&channel).filter(|_| committed) else {
        return;
    };
    match moved.mode {
        Some(mode) => drop(choices.modes.insert(channel, Ok(Some(mode)))),
        None => drop(choices.saved.insert(channel, moved.host)),
    }
}

pub fn install_ranges(channel: u64, ranges: Vec<Range>) {
    changing().ranges.insert(channel, ranges);
}

pub fn open_ranges(channel: u64, provider: &str) -> Vec<Range> {
    let choices = choices();
    let ranges = choices.ranges.get(&channel).into_iter().flatten();
    let own = |r: &&Range| r.to.is_none() && (r.provider.is_empty() || r.provider == provider);
    ranges.filter(own).cloned().collect()
}

pub fn streamed(channel: u64, conversation: &str, path: &Path, at: u64) -> bool {
    let choices = choices();
    let mut ranges = choices.ranges.get(&channel).into_iter().flatten();
    ranges.any(|range| {
        range.from <= at && range.to.is_none_or(|to| at < to) && range.covers(conversation, path)
    })
}

pub fn stream_closed(channel: u64, conversation: &str, path: &Path, at: (u64, u64)) -> bool {
    let choices = choices();
    let mut ranges = choices.ranges.get(&channel).into_iter().flatten();
    ranges.any(|range| {
        range.from <= at.0
            && range.to.is_some_and(|to| at.1 <= to)
            && range.covers(conversation, path)
    })
}

pub fn handed_over_at(channel: u64, conversation: &str, path: &Path, read: u64) -> Option<u64> {
    let length = path.metadata().ok()?.len();
    let choices = choices();
    let ranges = choices.ranges.get(&channel)?.iter();
    let mut handed = None;
    for range in ranges.filter(|range| range.covers(conversation, path)) {
        let at = handed.unwrap_or(read);
        match range.to {
            Some(to) if to < at => {}
            Some(to) if range.from <= at => handed = Some(to),
            _ => break,
        }
    }
    handed.filter(|at| *at <= length)
}

pub fn started_streaming(conversation: &str, path: &Path) -> bool {
    let choices = choices();
    let mut ranges = choices.ranges.values().flatten();
    ranges.any(|range| range.from == 0 && range.file.is_some() && range.covers(conversation, path))
}

pub fn registration(channel: u64) -> Option<EffortResume> {
    switch_resume(channel).filter(|intent| intent.original.is_some())
}

pub fn note_live(channel: u64, live: Option<(HostKind, Mode)>) {
    note_provider_live(channel, "", live)
}

pub fn note_provider_live(channel: u64, provider: &str, live: Option<(HostKind, Mode)>) {
    let channel = (channel, provider.into());
    let mut choices = choices();
    let before = match live {
        Some(live) => choices.live.insert(channel, live),
        None => choices.live.remove(&channel),
    };
    choices.changes += u64::from(before != live);
}
