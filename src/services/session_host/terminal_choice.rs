use crate::domain::host_observation::{EffortResume, HostKind};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};

#[derive(Default)]
pub(super) struct Choices {
    #[cfg(unix)]
    pub(super) orders: HashMap<u64, std::sync::Weak<tokio::sync::Mutex<()>>>,
    pub(super) homes: HashMap<u64, (i64, Option<String>)>,
    pub(super) saved: HashMap<u64, HostKind>,
    pub(super) switching: HashMap<u64, (HostKind, Option<EffortResume>)>,
    pub(super) live: HashMap<u64, HostKind>,
    pub(super) released: HashSet<u64>,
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
