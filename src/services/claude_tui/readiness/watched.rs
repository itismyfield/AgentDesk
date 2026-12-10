//! A wait's first look at its source, and what the end of its budget makes of it.
use super::evidence::{self, Stamp};
use super::source::Source;
use super::{clear, ledger, observe};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    /// Only the Herdr first input opts in: an older execution's missing source settles, and spent
    /// windows settle from hooks, transcript and reservation without reading the screen (#8081).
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedTurn {
    source: Source,
    stamp: Stamp,
    clear: Option<clear::Evidence>,
    started: Option<DateTime<Utc>>,
}

impl ConfirmedTurn {
    #[cfg(unix)]
    pub(crate) fn matches_epoch(
        &self,
        epoch: &crate::services::tui_input::target_epoch::PaneEpoch,
    ) -> bool {
        epoch.owner == self.source.session
            && self.source.nonce.as_deref() == Some(epoch.execution_nonce.as_str())
    }

    #[cfg(unix)]
    pub(super) fn current(&self, session: &str, path: Option<&Path>) -> bool {
        self.current_stamp(session, path).is_some()
    }

    #[cfg(unix)]
    fn current_stamp(&self, session: &str, path: Option<&Path>) -> Option<Stamp> {
        if Source::current(session, path).as_ref() != Some(&self.source)
            || clear::current(&self.source).as_ref() != Some(&self.clear)
            || start(&self.source) != self.started
        {
            return None;
        }
        Stamp::read(&self.source.path)
            .filter(|stamp| stamp.file == self.stamp.file && stamp.len >= self.stamp.len)
    }

    #[cfg(unix)]
    pub(super) fn active_current(&self, session: &str, path: Option<&Path>) -> bool {
        let Some(tail) = evidence::read(&self.source.path) else {
            return false;
        };
        tail.native.as_deref() == Some(self.source.native.as_str())
            && super::super::transcript_tail::observe_transcript_turn_state(&self.source.path)
                .is_busy()
            && self.current_stamp(session, path).as_ref() == Some(&tail.stamp)
    }

    #[cfg(unix)]
    pub(super) fn idle_current(&self, proof: &super::Proof) -> bool {
        proof.source == self.source
            && proof.clear == self.clear
            && Stamp::read(&self.source.path) == proof.stamp
            && ledger()
                .entries
                .get(&self.source)
                .is_some_and(|entry| entry.revision == proof.revision)
    }
}

/// How a wait that no later look can clear ends its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unproven {
    /// The source sat idle and unmoved all along: the input is retained with its resend ask.
    Retained,
    /// Its transcript moved and the windows ended without evidence: the input is refused for good.
    Refused,
    /// An execution older than this run lost its source: retained with its resend ask.
    Lost,
}

/// What a budget that ended without a proof says of its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expiry {
    /// Idle with no turn, control or fence open: only new activity can make it ready.
    Unproven(Unproven),
    /// The same, but its transcript moved: the same wait runs one more short window.
    Requiet,
    ConfirmedTurn(ConfirmedTurn),
    /// A turn, a fence, a clear or another source may still supply the evidence; the cause says
    /// which, so a hold that never clears names its branch.
    Waits(WaitCause),
}

/// The open cause of a `Waits`, in `expired`'s branch order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCause {
    /// The wait's first look found no source and nothing settles it: a launch may still
    /// publish one.
    NoSource,
    /// The source proves readiness; the caller's screen or reservation refused it.
    Observed,
    /// Another source, clear evidence or file replaced the one this wait watched.
    SourceMoved,
    /// The transcript changed under this look.
    StampRace,
    /// Non-idle transcript evidence with no confirmed turn on this execution.
    Running,
    /// A Stop continuation, unread or not, still fences the file.
    Fenced,
    /// Our reservation or a submitted prompt awaits its turn.
    Pending,
    /// Our compact control is open or awaits its completion.
    Compact,
    /// The moved transcript's windows ended on a screen that may show a turn.
    Screen,
    /// A dialog, such as a permission prompt, covers the composer until it is dismissed.
    Modal,
    /// The Herdr first input's unproven wait saw the session's own turn; its end proves the source.
    OwnTurn,
}

impl Watched {
    /// An older execution's missing source ends retained instead of held, and spent windows end
    /// unproven whatever the screen shows.
    pub(crate) fn settling_lost_source(mut self) -> Self {
        self.settle_lost = true;
        self
    }

    /// `pane` is read only to settle a wait whose transcript moved: its screen must show no turn.
    /// The Herdr first input never reads it.
    pub(crate) fn expired(&mut self, pane: impl FnOnce() -> Option<String>) -> Expiry {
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
        let Some(clear) = clear::current(source) else {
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
            if turn.is_busy()
                && source.nonce.is_some()
                && tail.native.as_deref() == Some(source.native.as_str())
            {
                return Expiry::ConfirmedTurn(ConfirmedTurn {
                    source: source.clone(),
                    stamp: tail.stamp.clone(),
                    clear,
                    started: self.started,
                });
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
        // Herdr reads a continuing Stop summary as the fence its lost hook latch was (#8081).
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
        // A quiet window, or every window spent: the transcript shows no turn, so the screen decides.
        match self.settle_lost || pane().is_none_or(|capture| super::idle::shows_no_turn(&capture))
        {
            true => Expiry::Unproven(Unproven::Refused),
            false => Expiry::Waits(WaitCause::Screen),
        }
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
