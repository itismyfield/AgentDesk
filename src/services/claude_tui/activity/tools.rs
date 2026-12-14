//! Completion tombstones outlive the activity lease; replay never refreshes a Pre.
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
        // A current terminal is a high-water mark, not a timeout-based tombstone eviction.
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
        submitted_stream: bool,
    ) -> bool {
        let Some(turn) = &frame.turn else {
            return false;
        };
        !self.overflow
            && frame.uses.iter().any(|(id, invocation)| {
                !invocation.background
                    && !invocation.name.is_empty()
                    && invocation.offset > continuation
                    && !frame.results.contains(id)
                    && self
                        .pairs
                        .get(&(turn.clone(), id.clone()))
                        .map_or(submitted_stream, |pair| {
                            !pair.complete && pair.pre.is_some_and(|at| now >= at)
                        })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{source::Stamp, transcript::Invocation};
    use super::*;
    use std::{collections::HashSet, time::SystemTime};
    fn frame() -> Frame {
        Frame {
            stamp: Stamp {
                len: 200,
                modified: SystemTime::UNIX_EPOCH,
            },
            input_floor: 0,
            turn: Some(Turn {
                floor: 10,
                prompt: Some("root-a".into()),
                at: DateTime::from_timestamp(100, 0).unwrap(),
            }),
            uses: HashMap::from([(
                "same-id".into(),
                Invocation {
                    background: false,
                    name: "Bash".into(),
                    offset: 20,
                    progress: None,
                },
            )]),
            results: HashSet::new(),
            terminal: 0,
            progress: None,
            through: 200,
            partial: Vec::new(),
            children: Default::default(),
        }
    }
    #[test]
    fn long_bash_stop_requires_an_open_matched_pre() {
        let frame = frame();
        let turn = frame.turn.as_ref().unwrap();
        let at = turn.at;
        let later = at + chrono::Duration::seconds(31);
        let mut pairs = Tools::default();
        assert!(!pairs.open_for_stop(&frame, later, 0, false));
        assert!(pairs.open_for_stop(&frame, later, 0, true));
        pairs.note(turn, "same-id", at, false);
        assert!(!pairs.open_for_stop(&frame, at - chrono::Duration::seconds(1), 0, false));
        assert!(pairs.open_for_stop(&frame, later, 0, false));
        assert!(pairs.lease_end(&frame, later, 0).is_none());
        assert!(!pairs.open_for_stop(&frame, later, 20, false));
        assert!(!pairs.open_for_stop(&frame, later, 20, true));
        assert!(pairs.lease_end(&frame, at, 20).is_none());
        pairs.note(turn, "same-id", later, true);
        assert!(!pairs.open_for_stop(&frame, later, 0, false));
        assert!(!pairs.open_for_stop(&frame, later, 0, true));
    }

    #[test]
    fn lost_hooks_exact_result_and_terminal_high_water_recover() {
        let mut frame = frame();
        let turn = frame.turn.clone().unwrap();
        let at = turn.at;
        let mut pairs = Tools::default();
        assert!(
            pairs.lease_end(&frame, at, 0).is_none(),
            "restart/lost Pre cannot invent a fresh lease"
        );
        pairs.note(&turn, "same-id", at, false);
        pairs.note(&turn, "other-id", at, true);
        assert!(pairs.lease_end(&frame, at, 0).is_some());
        frame.results.insert("other-id".into());
        pairs.reconcile(&frame);
        assert!(pairs.lease_end(&frame, at, 0).is_some());
        frame.results.insert("same-id".into());
        pairs.reconcile(&frame);
        frame.results.clear();
        assert!(
            pairs.lease_end(&frame, at, 0).is_none(),
            "a transcript result closes the lost Post"
        );
        let mut pairs = Tools::default();
        pairs.note(&turn, "same-id", at, false);
        frame.terminal = 100;
        pairs.reconcile(&frame);
        assert!(pairs.lease_end(&frame, at, 0).is_none());
    }
}
