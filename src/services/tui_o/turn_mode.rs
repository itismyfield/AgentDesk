use std::collections::BTreeSet;
use std::sync::{OnceLock, RwLock};

pub use crate::config::runtime_settings::TurnConfig;

static CONFIRMED: OnceLock<RwLock<BTreeSet<u64>>> = OnceLock::new();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnTyping {
    latest: u64,
    closed: u64,
}

impl TurnTyping {
    pub fn begin(&mut self, position: u64) {
        self.latest = self.latest.max(position.saturating_add(1));
    }

    pub fn with_closures(mut self, prior: Self) -> Self {
        self.closed = self.closed.max(prior.closed.min(self.latest));
        self
    }

    pub fn resume(&mut self) {
        self.begin(self.latest);
    }

    pub fn close(&mut self) {
        self.closed = self.latest;
    }

    pub fn active(self) -> Option<u64> {
        (self.latest > self.closed).then_some(self.latest)
    }
}

pub fn transcript_turns(channel: u64) -> bool {
    confirmed(channel) && !crate::services::session_host::surface_policy::relayed(channel)
}

pub(crate) fn confirmed(channel: u64) -> bool {
    CONFIRMED.get().is_some_and(|channels| {
        channels
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&channel)
    })
}

pub fn confirm(channel: u64) -> bool {
    channel != 0
        && CONFIRMED
            .get_or_init(|| RwLock::new(BTreeSet::new()))
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel)
}

pub fn confirm_selected(
    config: Option<&TurnConfig>,
    owned: impl FnOnce() -> Vec<u64>,
    policy: impl Fn(u64) -> u64,
) -> Vec<u64> {
    let Some(config) = config.filter(|c| c.selects_any()) else {
        return Vec::new();
    };
    let mut confirmed = Vec::new();
    let selected = |&c: &u64| config.selects(policy(c));
    for channel in owned().into_iter().filter(selected) {
        confirm(channel);
        confirmed.push(channel);
    }
    confirmed
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestConfirmation {
    channel: u64,
    _screen: Option<crate::config::session_hosts::screen_test_support::Screen>,
}

#[cfg(any(test, feature = "test-support"))]
impl TestConfirmation {
    pub fn new(channel: u64) -> Self {
        use crate::config::session_hosts::screen_test_support::Screen;

        assert!(!confirmed(channel));
        confirm(channel);
        // Threads without their own host use the parent's runtime choice.
        let parent = crate::services::session_host::surface_policy::policy_channel(channel);
        let channels = std::iter::once(channel).chain((parent != channel).then_some(parent));
        Self {
            channel,
            _screen: Some(Screen::new(
                channels.flat_map(|id| [(id, "claude"), (id, "codex")]),
            )),
        }
    }

    pub fn confirmed(channel: u64) -> Self {
        assert!(transcript_turns(channel));
        Self {
            channel,
            _screen: None,
        }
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
            .remove(&self.channel);
    }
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
