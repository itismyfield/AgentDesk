use super::transcript::{Frame, Turn};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

pub(super) const TOOL_LEASE: chrono::Duration = chrono::Duration::seconds(30);
pub(super) const PROGRESS_LEASE: chrono::Duration = chrono::Duration::seconds(5);
const PAIR_LIMIT: usize = 4096;
#[derive(Default, Clone, PartialEq, Eq)]
struct Pair {
    pre: Option<DateTime<Utc>>,
    complete: bool,
}
#[derive(Clone, PartialEq, Eq)]
struct Unassigned {
    id: String,
    at: DateTime<Utc>,
    post: bool,
    prompt: Option<String>,
}
#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Tools {
    pairs: HashMap<(Turn, String), Pair>,
    unassigned: Vec<Unassigned>,
    overflow: bool,
}
impl Tools {
    pub(super) fn uncertain(&self) -> bool {
        self.overflow
    }
    pub(super) fn note(&mut self, turn: &Turn, id: &str, at: DateTime<Utc>, post: bool) {
        let key = (turn.clone(), id.to_owned());
        if self.pairs.len() + self.unassigned.len() >= PAIR_LIMIT && !self.pairs.contains_key(&key)
        {
            self.overflow = true;
            return;
        }
        let pair = self.pairs.entry(key).or_default();
        if post {
            pair.complete = true;
        } else if !pair.complete {
            pair.pre = Some(pair.pre.map_or(at, |old| old.min(at)));
        }
    }
    pub(super) fn record(
        &mut self,
        frame: &Frame,
        id: &str,
        at: DateTime<Utc>,
        post: bool,
        prompt: Option<&str>,
    ) {
        if frame.caught_up()
            && frame.uses.contains_key(id)
            && let Some(turn) = &frame.turn
            && at >= turn.at
            && prompt.is_none_or(|prompt| Some(prompt) == turn.prompt.as_deref())
        {
            self.note(turn, id, at, post);
            return;
        }
        let event = Unassigned {
            id: id.into(),
            at,
            post,
            prompt: prompt.map(str::to_owned),
        };
        if self.unassigned.contains(&event) {
            return;
        }
        if self.pairs.len() + self.unassigned.len() >= PAIR_LIMIT {
            self.overflow = true;
            return;
        }
        self.unassigned.push(event);
    }
    pub(super) fn reconcile(&mut self, frame: &Frame) {
        if frame.caught_up()
            && let Some(turn) = &frame.turn
        {
            let pending = std::mem::take(&mut self.unassigned);
            for event in pending {
                if event.at < turn.at {
                    continue;
                }
                if frame.uses.contains_key(&event.id)
                    && event
                        .prompt
                        .as_deref()
                        .is_none_or(|prompt| Some(prompt) == turn.prompt.as_deref())
                {
                    self.note(turn, &event.id, event.at, event.post);
                } else {
                    self.unassigned.push(event);
                }
            }
        }
        for ((turn, id), pair) in &mut self.pairs {
            if frame.turn.as_ref() == Some(turn)
                && (frame.terminal > turn.floor || frame.results.contains(id))
            {
                pair.complete = true;
            }
        }
        if frame.terminal > 0 {
            self.pairs
                .retain(|(turn, _), _| turn.floor >= frame.terminal);
            self.overflow = false;
        }
    }
    pub(super) fn lease_end(
        &self,
        frame: &Frame,
        now: DateTime<Utc>,
        continuation: u64,
    ) -> Option<DateTime<Utc>> {
        let turn = frame.turn.as_ref()?;
        if self.overflow {
            return None;
        }
        frame
            .uses
            .iter()
            .filter(|(_, invocation)| !invocation.background)
            .filter_map(|(id, invocation)| {
                let pair = self.pairs.get(&(turn.clone(), id.clone()));
                let returned = frame.results.contains(id);
                let complete = returned || pair.is_some_and(|pair| pair.complete);
                let hook = pair
                    .and_then(|pair| pair.pre)
                    .filter(|at| {
                        !complete
                            && invocation.offset > continuation
                            && now >= *at
                            && now - *at < TOOL_LEASE
                    })
                    .map(|at| at + TOOL_LEASE);
                let progress = invocation
                    .progress
                    .filter(|(offset, at)| {
                        (!complete || (returned && invocation.name == "REPL"))
                            && *offset > continuation
                            && now >= *at
                            && now - *at < PROGRESS_LEASE
                    })
                    .map(|(_, at)| at + PROGRESS_LEASE);
                hook.max(progress)
            })
            .max()
    }

    pub(super) fn open_for_stop(
        &self,
        frame: &Frame,
        now: DateTime<Utc>,
        continuation: u64,
        asked: bool,
    ) -> bool {
        let Some(turn) = &frame.turn else {
            return false;
        };
        !self.overflow
            && frame.uses.iter().any(|(id, invocation)| {
                (asked || !invocation.background)
                    && !invocation.name.is_empty()
                    && invocation.offset > continuation
                    && !frame.results.contains(id)
                    && self
                        .pairs
                        .get(&(turn.clone(), id.clone()))
                        .map_or(asked, |pair| {
                            !pair.complete && (asked || pair.pre.is_some_and(|at| now >= at))
                        })
            })
    }
}
