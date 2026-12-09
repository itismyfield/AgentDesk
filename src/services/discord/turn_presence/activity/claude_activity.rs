//! Presence retains the collector token until its final publication check.
use super::*;
use crate::services::claude_tui::activity::{self, Foreground, Snapshot};

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(super) static BUSY_SOURCE_ACQUIRED: std::cell::RefCell<Option<Box<dyn FnOnce() -> bool>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(any(test, feature = "test-support"))]
pub(super) fn busy_source_permitted() -> bool {
    BUSY_SOURCE_ACQUIRED
        .with_borrow_mut(Option::take)
        .is_none_or(|hook| hook())
}

pub struct Busy {
    active: bool,
    token: Option<Snapshot>,
}
impl Busy {
    pub(super) fn is_busy(&self) -> bool {
        self.active && current(&self.token)
    }
}
#[cfg(any(test, feature = "test-support"))]
impl From<bool> for Busy {
    fn from(active: bool) -> Self {
        Self {
            active,
            token: None,
        }
    }
}
pub(super) fn busy(session: &str) -> Busy {
    let snapshot = activity::observe(session);
    let active = matches!(
        snapshot.foreground,
        Foreground::Submitted | Foreground::Generating | Foreground::Tool
    );
    Busy {
        active,
        token: Some(snapshot),
    }
}
pub(super) fn current(token: &Option<Snapshot>) -> bool {
    token.as_ref().is_none_or(Snapshot::current)
}
pub(super) fn publication_current(token: &Option<Snapshot>) -> bool {
    token.as_ref().is_none_or(Snapshot::try_current)
}
pub(super) fn supplement(
    watch: &Mutex<Watch>,
    guard: MutexGuard<'_, Watch>,
    key: &Key,
    strict: bool,
    fact: &crate::services::tui_o::writer::input_facts::ChannelFact,
    ask: impl FnOnce() -> Busy,
) -> Answer {
    let open_after = match &guard.outcome {
        Outcome::Source { facts, .. } => facts.open_window(),
        Outcome::Tail(reader) => reader.facts.open_window(),
        _ => None,
    }
    .map(|(after, _)| after);
    let mut token = None;
    let mut answer = ask_pane(watch, guard, key, strict, || {
        let busy = ask();
        if busy.is_busy() {
            token = busy.token;
            observed(Activity::Busy, "open_activity_busy")
        } else if let Some(snapshot) = busy.token
            && open_after.is_some_and(|open| {
                ended(
                    &snapshot,
                    &fact.binding.source,
                    key.channel,
                    open..fact.through,
                )
            })
        {
            token = Some(snapshot);
            observed(Activity::Idle, "open_activity_ended")
        } else {
            observed(Activity::Unknown, "open_without_progress")
        }
    });
    if answer.0.activity != Activity::Unknown {
        if !current(&token) {
            return at(
                &lock(watch),
                observed(Activity::Unknown, "activity_superseded"),
            );
        }
        if let Some(stamp) = &mut answer.1 {
            stamp.activity = token;
        }
    }
    answer
}
fn ended(
    snapshot: &Snapshot,
    source: &crate::services::tui_o::shadow::SourceId,
    channel: u64,
    range: std::ops::Range<u64>,
) -> bool {
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    #[cfg(unix)]
    let file = SourceFileIdentity::Unix {
        dev: source.dev,
        ino: source.ino,
    };
    #[cfg(not(unix))]
    let file = SourceFileIdentity::Unavailable;
    snapshot.watcher_turn_evidence(channel, &source.path, file, &range) == Foreground::Idle
}

pub(super) fn ready(session: &str) -> bool {
    crate::services::claude_tui::readiness::observe(session, None).is_some()
}
