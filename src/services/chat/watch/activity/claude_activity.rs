use super::*;
use crate::services::claude_tui::activity::{self, Foreground, Snapshot};
use crate::services::tui_o::shadow::SourceId;
use std::ops::Range;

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
    let open_after = guard
        .facts()
        .and_then(InputFacts::open_window)
        .map(|(after, _)| after);
    observe(watch, guard, key, strict, || {
        let (activity, token) = turn_activity(
            ask(),
            key,
            &fact.binding.source,
            open_after.map(|open| open..fact.through),
            false,
        );
        let reason = match activity {
            Activity::Busy => "open_activity_busy",
            Activity::Idle => "open_activity_ended",
            Activity::Unknown => "open_without_progress",
        };
        (observed(activity, reason), token)
    })
}

pub(super) fn observe(
    watch: &Mutex<Watch>,
    guard: MutexGuard<'_, Watch>,
    key: &Key,
    strict: bool,
    ask: impl FnOnce() -> (Observed, Option<Snapshot>),
) -> Answer {
    let mut token = None;
    let mut answer = ask_pane(watch, guard, key, strict, || {
        let (answer, snapshot) = ask();
        token = snapshot;
        answer
    });
    if answer.0.activity != Activity::Unknown {
        if !current(&token) {
            return at(
                &lock(watch),
                observed(Activity::Unknown, "activity_superseded"),
            );
        }
        if let Some(stamp) = &mut answer.1 {
            if answer.0.reason == "open_activity_ended" {
                let mut guard = lock(watch);
                if guard.key.as_ref() == Some(key)
                    && guard.revision == stamp.revision
                    && guard.generation == stamp.generation
                {
                    guard.close_typing();
                    stamp.revision = guard.revision;
                    stamp.typing = None;
                }
            }
            stamp.activity = token;
        }
    }
    answer
}
pub(super) fn turn_activity(
    mut busy: Busy,
    key: &Key,
    source: &SourceId,
    range: Option<Range<u64>>,
    released: bool,
) -> (Activity, Option<Snapshot>) {
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    #[cfg(unix)]
    let file = SourceFileIdentity::Unix {
        dev: source.dev,
        ino: source.ino,
    };
    #[cfg(not(unix))]
    let file = SourceFileIdentity::Unavailable;
    if let (Some(snapshot), Some(range)) = (busy.token.as_mut(), range)
        && (!released || snapshot.bind_released_turn(key.channel, &source.path, file, &range))
    {
        match snapshot.watcher_turn_evidence(key.channel, &source.path, file, &range) {
            Foreground::Idle => return (Activity::Idle, busy.token),
            Foreground::Submitted if released => return (Activity::Unknown, None),
            _ => {}
        }
    }
    if busy.is_busy() {
        (Activity::Busy, busy.token)
    } else {
        (Activity::Unknown, None)
    }
}

pub(super) fn ready(session: &str) -> bool {
    crate::services::claude_tui::readiness::observe(session, None).is_some()
}
