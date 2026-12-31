use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use crate::domain::human_input::native_source::TranscriptRange;
use crate::services::tui_input::human_frame::history::v2::native::Ticket;
use crate::services::tui_o::shadow::{SourceId, identity::UnitContent, unit_plan::split_payload};
use crate::services::tui_o::store::anchor_bindings::AnchorBinding;

const STALE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coord {
    pub source: SourceId,
    pub range: Range<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FinalAnswer {
    pub(super) turn: Option<(i64, i64)>,
    pub(super) raw: String,
    pub(super) version: u32,
    pub(super) count: usize,
    pub(super) display: std::sync::OnceLock<Option<Vec<String>>>,
}

impl FinalAnswer {
    pub(super) async fn project(
        &self,
        index: u32,
        display: impl std::future::Future<Output = Option<String>>,
    ) -> Option<String> {
        if self.display.get().is_none() {
            let text = display.await;
            self.display.get_or_init(|| {
                let text = text?;
                if text.trim().is_empty() {
                    return (self.count == 1).then(|| vec![String::new()]);
                }
                let pieces = split_payload(&UnitContent::Payload(text), self.version).0;
                (pieces.len() == self.count)
                    .then(|| pieces.into_iter().map(|(body, _)| body).collect())
            });
        }
        self.display.get()?.as_ref()?.get(index as usize).cloned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyRef {
    At(Coord),
    Answer(Option<Coord>, Arc<FinalAnswer>),
    Progress(Option<Coord>),
    Thinking(Option<Coord>, bool),
    Fixed(u64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunAnchor {
    pub(crate) start: u64,
    pub(crate) end: Option<u64>,
    pub(crate) opener: Option<u64>,
    pub(crate) merged: bool,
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

pub(crate) fn anchor_of(ticket: &Ticket) -> Option<u64> {
    ticket
        .key
        .primary()
        .filter(|id| crate::services::tui_input::input_key::is_discord_key(*id))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Wait,
    Unbound {
        cause: &'static str,
        turn: usize,
    },
    To {
        binding: AnchorBinding,
        record: bool,
        marks: Vec<u64>,
        inputs: Vec<u64>,
    },
}

struct View {
    settled: u64,
    advanced_at: Instant,
    runs: Vec<RunAnchor>,
    key: Option<(u64, String)>,
}

impl View {
    fn run(&self, coord: &Coord) -> Option<&RunAnchor> {
        let at = coord.range.start;
        self.runs
            .iter()
            .rev()
            .find(|run| run.start <= at && run.end.is_none_or(|end| at < end))
    }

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

#[derive(Clone, Default)]
pub(crate) struct Anchors(Arc<Mutex<State>>);

impl Anchors {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        let state = self.state();
        let runs: usize = state.views.values().map(|view| view.runs.len()).sum();
        let entries = state.views.len() + runs + state.pins.len();
        let bytes = state.views.len() * size_of::<(SourceId, View)>()
            + runs * size_of::<RunAnchor>()
            + state.pins.len() * size_of::<((SourceId, u64), AnchorBinding)>();
        (entries, bytes)
    }

    pub(crate) fn track(&self, source: &SourceId) {
        let view = View {
            settled: 0,
            advanced_at: Instant::now(),
            runs: Vec::new(),
            key: None,
        };
        self.state().views.entry(source.clone()).or_insert(view);
    }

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

    pub(crate) fn single_opener(&self, coord: &Coord) -> Option<u64> {
        let state = self.state();
        let view = state.views.get(&coord.source)?;
        let run = view.run(coord)?;
        let binding = state.pins.get(&(coord.source.clone(), run.start))?;
        run.opener.filter(|id| {
            view.settled >= coord.range.end
                && !run.merged
                && !run.contested
                && run.joined.is_empty()
                && binding.joined.is_empty()
                && *id == binding.anchor
                && crate::services::tui_input::input_key::is_real_discord_message_id_value(*id)
        })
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
        let Some(run) = view.run(coord) else {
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
        let anchor = pin
            .map(|pin| pin.anchor)
            .or(run.opener)
            .or(run.joined.first().map(|(j, _)| *j));
        let Some(anchor) = anchor else {
            return unbound("run_without_input");
        };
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
