//! A wait's first look at its source, and what the end of its budget makes of it.
use super::evidence::{self, Stamp};
use super::source::Source;
use super::{clear, dialog_open, ledger, observe};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unproven {
    Retained,
    Refused,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCause {
    NoSource,
    Observed,
    SourceMoved,
    StampRace,
    Running,
    Fenced,
    Pending,
    Compact,
    OwnTurn,
    Dialog,
}

/// One re-evaluation window, and how many a single wait may open.
pub const WINDOW: Duration = Duration::from_secs(2);
const WINDOWS: u8 = 3;

pub struct Watched {
    session: String,
    path: Option<PathBuf>,
    seen: Option<(Source, Option<Stamp>)>,
    started: Option<DateTime<Utc>>,
    /// Windows this wait opened after its transcript moved.
    windows: u8,
    settle_lost: bool,
}
pub fn watched(session: &str, path: Option<&Path>) -> Watched {
    let seen = Source::current(session, path).map(|source| {
        let stamp = Stamp::read(&source.path);
        (source, stamp)
    });
    Watched {
        session: session.into(),
        path: path.map(Path::to_path_buf),
        started: seen.as_ref().and_then(|(source, _)| start(source)),
        seen,
        windows: 0,
        settle_lost: false,
    }
}

fn start(source: &Source) -> Option<DateTime<Utc>> {
    let key = (source.session.clone(), source.nonce.clone()?);
    ledger().starts.get(&key).map(|(at, _)| *at)
}

#[cfg(unix)]
fn running_source(session: &str) -> Option<Source> {
    let source = Source::current(session, None)?;
    source.nonce.as_ref()?;
    let tail = evidence::read(&source.path)?;
    let busy =
        crate::services::claude_tui::transcript_tail::observe_transcript_turn_state(&source.path)
            .is_busy();
    (busy && tail.native.as_deref() == Some(source.native.as_str())).then_some(source)
}

#[cfg(unix)]
pub fn running_turn(session: &str) -> Option<(PathBuf, String)> {
    running_source(session).map(|source| (source.path, source.native))
}

/// What a budget that ended without a proof says of its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expiry {
    /// Idle with no turn, control or fence open: only new activity can make it ready.
    Unproven(Unproven),
    /// The same, but its transcript moved: the same wait runs one more short window.
    Requiet,
    /// A turn, a fence, a clear or another source may still supply the evidence; the cause says
    /// which, so a hold that never clears names its branch.
    Waits(WaitCause),
}

impl Watched {
    pub(crate) fn settling_lost_source(mut self) -> Self {
        self.settle_lost = true;
        self
    }

    pub(crate) fn expired(&mut self) -> Expiry {
        if dialog_open(&self.session) {
            return Expiry::Waits(WaitCause::Dialog);
        }
        let Some((source, stamp)) = &self.seen else {
            // For an opted-in caller, an execution older than this run has nothing in flight to
            // publish a source: retained with its resend ask instead of held for good.
            return match super::source::nonce(&self.session) {
                Some(Some(nonce)) if self.settle_lost && super::launched_before_run(&nonce) => {
                    Expiry::Unproven(Unproven::Lost)
                }
                _ => Expiry::Waits(WaitCause::NoSource),
            };
        };
        let path = self.path.as_deref();
        if observe(&self.session, path).is_some() {
            return Expiry::Waits(WaitCause::Observed);
        }
        if clear::current(source).is_none() {
            return Expiry::Waits(WaitCause::SourceMoved);
        };
        if Source::current(&self.session, path).as_ref() != Some(source)
            || start(source) != self.started
        {
            return Expiry::Waits(WaitCause::SourceMoved);
        }
        let tail = evidence::read(&source.path);
        let now = tail.as_ref().map(|tail| tail.stamp.clone());
        if Stamp::read(&source.path) != now {
            return Expiry::Waits(WaitCause::StampRace);
        }
        let moved = now != *stamp;
        // A replaced or shortened file is another history, not metadata after this one.
        if moved
            && stamp.as_ref().is_some_and(|seen| {
                now.as_ref()
                    .is_none_or(|now| now.file != seen.file || now.len < seen.len)
            })
        {
            return Expiry::Waits(WaitCause::SourceMoved);
        }
        if let Some(tail) = &tail {
            use crate::services::tui_turn_state::TuiTurnState;
            let turn = crate::services::claude_tui::transcript_tail::observe_transcript_turn_state(
                &source.path,
            );
            if Stamp::read(&source.path) != now {
                return Expiry::Waits(WaitCause::StampRace);
            }
            if turn != TuiTurnState::Idle
                || tail
                    .native
                    .as_deref()
                    .is_some_and(|native| native != source.native)
            {
                return Expiry::Waits(WaitCause::Running);
            }
        }
        let state = ledger();
        let fenced = [source.nonce.clone(), None].into_iter().any(|nonce| {
            state
                .unread_continuations
                .contains(&(source.path.clone(), nonce.clone()))
                || now.as_ref().is_some_and(|stamp| {
                    state.continuations.contains_key(&(
                        source.path.clone(),
                        stamp.file,
                        nonce.clone(),
                    ))
                })
        });
        let fenced =
            fenced || self.settle_lost && tail.as_ref().is_some_and(evidence::Tail::continuing);
        let open = open_cause(state.entries.get(source));
        drop(state);
        if let Some(cause) = fenced.then_some(WaitCause::Fenced).or(open) {
            return Expiry::Waits(cause);
        }
        if !moved && self.windows == 0 {
            let cleared_by = tail.as_ref().and_then(|tail| tail.cleared_by.as_deref());
            tracing::info!(
                session = %self.session,
                ?cleared_by,
                "readiness retained an unproven idle source"
            );
            return Expiry::Unproven(Unproven::Retained);
        }
        if moved && self.windows < WINDOWS {
            self.windows += 1;
            if let Some((_, stamp)) = &mut self.seen {
                *stamp = now;
            }
            return Expiry::Requiet;
        }
        Expiry::Unproven(Unproven::Refused)
    }
}

/// What of ours is still open on a source. No entry after a look's own observation is nothing.
pub(super) fn open_cause(entry: Option<&super::Entry>) -> Option<WaitCause> {
    let entry = entry?;
    if entry.pending.is_some() {
        Some(WaitCause::Pending)
    } else if entry.compact_ticket.is_some() || entry.compact_done.is_some() {
        Some(WaitCause::Compact)
    } else {
        None
    }
}
