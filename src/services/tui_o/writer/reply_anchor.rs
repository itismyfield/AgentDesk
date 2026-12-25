//! The Discord inputs a piece may reply to: those of the native run holding the piece's record
//! that precede it, the durable or opener anchor first. Resolved right before `Prepared`.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use crate::domain::human_input::native_source::TranscriptRange;
use crate::services::tui_input::human_frame::history::v2::native::Ticket;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::anchor_bindings::AnchorBinding;

/// A source whose analysis has not advanced for this long stops holding pieces; they post without
/// a reference from their first delivery attempt.
const STALE: Duration = Duration::from_secs(10);

/// The stored source and record range a piece was derived from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coord {
    pub source: SourceId,
    pub range: Range<u64>,
}

/// Where a piece's reply comes from: resolved at its coordinate, or fixed by an earlier serial.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyRef {
    At(Coord),
    Progress(Option<Coord>),
    Thinking(Option<Coord>, bool),
    Fixed(u64),
}

/// One native run and the anchors its membership names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunAnchor {
    pub(crate) start: u64,
    /// The closing record's end; `None` while the run is open.
    pub(crate) end: Option<u64>,
    pub(crate) opener: Option<u64>,
    /// Each joined anchor with the start of the record that placed it, in record order.
    pub(crate) joined: Vec<(u64, u64)>,
    pub(crate) contested: bool,
    pub(crate) pieces: Vec<(u64, PieceOwner)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PieceOwner {
    Direct,
    Registered,
    Discord(u64, String, String, u64),
}

impl RunAnchor {
    pub(crate) fn answers(&self) -> impl Iterator<Item = TranscriptRange> + '_ {
        let ends = self
            .pieces
            .iter()
            .skip(1)
            .map(|next| next.0)
            .chain(self.end);
        self.pieces
            .iter()
            .zip(ends)
            .filter_map(move |((at, owner), end)| {
                if *at >= end || self.end.is_none() {
                    return None;
                }
                let (start, run, discord) = match owner {
                    PieceOwner::Registered => return None,
                    PieceOwner::Direct => (*at, *at, None),
                    PieceOwner::Discord(message, row, nonce, input) => (
                        *input,
                        self.start,
                        Some((*message, row.clone(), nonce.clone())),
                    ),
                };
                Some(TranscriptRange {
                    start,
                    end,
                    run,
                    discord,
                })
            })
    }

    pub(crate) fn opened(start: u64) -> Self {
        Self {
            start,
            pieces: vec![(start, PieceOwner::Direct)],
            ..Self::default()
        }
    }
}

/// The Discord message an admitted ticket names.
pub(crate) fn anchor_of(ticket: &Ticket) -> Option<u64> {
    ticket
        .key
        .primary()
        .filter(|id| crate::services::tui_input::input_key::is_discord_key(*id))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Native analysis has not covered the piece yet.
    Wait,
    Unbound {
        cause: &'static str,
        turn: usize,
    },
    /// `record` is set while `binding` is not yet durable; `marks` are joined inputs not yet marked;
    /// `inputs` are the run's anchors placed at or before the piece, earliest first.
    To {
        binding: AnchorBinding,
        record: bool,
        marks: Vec<u64>,
        inputs: Vec<u64>,
    },
}

struct View {
    settled: u64,
    /// When `settled` last moved forward; a settle that does not advance keeps it.
    advanced_at: Instant,
    runs: Vec<RunAnchor>,
    /// The analysed coverage and registrations the runs were computed from.
    key: Option<(u64, String)>,
}

impl View {
    fn turn(&self, at: u64) -> usize {
        let started = self.runs.partition_point(|run| run.start <= at);
        let inside = self.runs[..started]
            .last()
            .is_some_and(|run| run.end.is_none_or(|end| at < end));
        started - usize::from(inside)
    }
}

#[derive(Default)]
struct State {
    views: HashMap<SourceId, View>,
    pins: HashMap<(SourceId, u64), AnchorBinding>,
}

/// Shared by the native source reader, which settles views, and the writer, which resolves.
#[derive(Clone, Default)]
pub(crate) struct Anchors(Arc<Mutex<State>>);

impl Anchors {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Kept views, their runs and pins, with an estimate of their bytes.
    pub(crate) fn size(&self) -> (usize, usize) {
        let state = self.state();
        let runs: usize = state.views.values().map(|view| view.runs.len()).sum();
        let entries = state.views.len() + runs + state.pins.len();
        let bytes = state.views.len() * size_of::<(SourceId, View)>()
            + runs * size_of::<RunAnchor>()
            + state.pins.len() * size_of::<((SourceId, u64), AnchorBinding)>();
        (entries, bytes)
    }

    /// An opened native source holds its pieces until its first settled analysis.
    pub(crate) fn track(&self, source: &SourceId) {
        let view = View {
            settled: 0,
            advanced_at: Instant::now(),
            runs: Vec::new(),
            key: None,
        };
        self.state().views.entry(source.clone()).or_insert(view);
    }

    /// Analysis through `key.0` with no receipt left to record; runs are recomputed only when
    /// the coverage or the registrations changed.
    pub(crate) fn settle(
        &self,
        source: &SourceId,
        key: (u64, String),
        runs: impl FnOnce() -> Result<Vec<RunAnchor>, String>,
    ) -> bool {
        let prior = match self.state().views.get(source) {
            Some(view) if view.key.as_ref() == Some(&key) => return true,
            Some(view) if view.settled >= key.0 => Some(view.advanced_at),
            _ => None,
        };
        let Ok(runs) = runs() else { return false };
        let view = View {
            settled: key.0,
            advanced_at: prior.unwrap_or_else(Instant::now),
            runs,
            key: Some(key),
        };
        self.state().views.insert(source.clone(), view);
        true
    }

    pub(crate) fn ticketless(&self, source: &SourceId) -> Vec<TranscriptRange> {
        let state = self.state();
        let runs = state.views.get(source).into_iter().flat_map(|v| &v.runs);
        let mut saves: Vec<_> = runs.flat_map(RunAnchor::answers).collect();
        saves.sort_by_key(|s| s.end);
        saves
    }

    /// Durable bindings, read back at start; a later line for the same run wins.
    pub(crate) fn pinned(&self, bindings: impl IntoIterator<Item = AnchorBinding>) {
        let mut state = self.state();
        for binding in bindings {
            state
                .pins
                .insert((binding.source.clone(), binding.run_start), binding);
        }
    }

    pub(crate) fn rekey(&self, old: &SourceId, new: &SourceId, bindings: Vec<AnchorBinding>) {
        let mut state = self.state();
        state.views.remove(old);
        state
            .pins
            .retain(|(source, _), _| source != old && source != new);
        for binding in bindings
            .into_iter()
            .filter(|binding| &binding.source == new)
        {
            state.pins.insert((new.clone(), binding.run_start), binding);
        }
    }

    pub(crate) fn resolve(&self, coord: &Coord) -> Reply {
        let state = self.state();
        let Some(view) = state.views.get(&coord.source) else {
            return Reply::Unbound {
                cause: "source_unseen",
                turn: 0,
            };
        };
        let at = coord.range.start;
        let unbound = |cause| Reply::Unbound {
            cause,
            turn: view.turn(at),
        };
        if view.settled < coord.range.end {
            return if view.advanced_at.elapsed() < STALE {
                Reply::Wait
            } else {
                unbound("analysis_behind")
            };
        }
        let Some(run) = view
            .runs
            .iter()
            .rev()
            .find(|run| run.start <= at && run.end.is_none_or(|end| at < end))
        else {
            return unbound("run_unmatched");
        };
        let pin = state.pins.get(&(coord.source.clone(), run.start));
        let marked = pin.map_or(&[][..], |pin| pin.joined.as_slice());
        let marks: Vec<u64> = run
            .joined
            .iter()
            .map(|(j, _)| *j)
            .filter(|j| !marked.contains(j))
            .collect();
        // A durable anchor outlives a later analysis that no longer names it.
        let anchor = pin
            .map(|pin| pin.anchor)
            .or(run.opener)
            .or(run.joined.first().map(|(j, _)| *j));
        let Some(anchor) = anchor else {
            return unbound("run_without_input");
        };
        // An anchor the analysis does not place as joined stands at the run start.
        let placed = |a: u64| run.joined.iter().find(|(j, _)| *j == a).map(|(_, p)| *p);
        let mut inputs = vec![(placed(anchor).unwrap_or(run.start), anchor)];
        inputs.extend(
            run.joined
                .iter()
                .filter(|(j, _)| *j != anchor)
                .map(|(j, p)| (*p, *j)),
        );
        inputs.retain(|(p, _)| *p <= at);
        inputs.sort_by_key(|(p, _)| *p);
        let mut joined = marked.to_vec();
        joined.extend(&marks);
        Reply::To {
            binding: AnchorBinding {
                source: coord.source.clone(),
                run_start: run.start,
                anchor,
                joined,
            },
            record: pin.is_none() || !marks.is_empty(),
            marks,
            inputs: inputs.into_iter().map(|(_, a)| a).collect(),
        }
    }
}

#[cfg(all(test, unix))]
#[path = "reply_anchor_tests.rs"]
mod tests;
