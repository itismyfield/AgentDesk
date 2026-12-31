use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

type Range = (u64, u64);

#[derive(Default)]
pub(super) struct Rollout {
    pub(super) closed_through: u64,
    parent: bool,
    open: Option<String>,
    runs: BTreeMap<String, RunRecords>,
    frames: Vec<Frame>,
    last_unmatched_user: Option<u64>,
}

struct Frame {
    turn: Option<String>,
    segment: Option<String>,
    fact: receipt::Fact,
}

struct RunRecords {
    start: u64,
    mirrors: Vec<[u8; 32]>,
    end: Option<(Range, Disposition)>,
    answer: Option<Range>,
    failed: bool,
    aborted: bool,
}

pub(super) fn message_text(parts: &Value) -> Option<String> {
    let texts = parts
        .as_array()?
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn digest(parts: &Value) -> Option<[u8; 32]> {
    message_text(parts).map(|text| Sha256::digest(text).into())
}

pub enum Idle {
    Source,
    Codex { start: u64, turn: String },
}

impl Rollout {
    pub(super) fn closed_turn(&self) -> Option<Idle> {
        let (turn, run) = self.runs.iter().max_by_key(|(_, run)| run.start)?;
        (self.open.is_none() && !run.failed && run.end.is_some()).then(|| Idle::Codex {
            start: run.start,
            turn: turn.clone(),
        })
    }

    pub(super) fn idle_at(&self, through: u64) -> bool {
        through > 0 && self.closed_through == through && self.open.is_none()
    }

    pub(super) fn read(
        &mut self,
        binding: &SourceBinding,
        value: &Value,
        line: &[u8],
        range: Range,
    ) -> Result<(), String> {
        let p = &value["payload"];
        if value["type"] == "session_meta" {
            if self.parent
                || p["id"] != binding.source.session_id
                || p["source"].get("subagent").is_some()
                || p["source"] == "subagent"
            {
                return Err("unverified Codex parent rollout".into());
            }
            self.parent = true;
            return Ok(());
        }
        if !self.parent {
            return Err("Codex session metadata missing".into());
        }
        if MembershipReceipt::codex_user(value) {
            if let Some(hash) = digest(&p["content"]) {
                let turn = p["internal_chat_message_metadata_passthrough"]["turn_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.frames.push(Frame {
                    turn,
                    segment: self.open.clone(),
                    fact: receipt::Fact::rollout(line, range, hash),
                });
            } else {
                self.last_unmatched_user = Some(range.0);
            }
            return Ok(());
        }
        if value["type"] != "event_msg" {
            return Ok(());
        }
        let kind = p["type"].as_str().unwrap_or_default();
        let Some(turn) = p["turn_id"].as_str().filter(|s| !s.is_empty()) else {
            if matches!(
                kind,
                "error" | "turn_aborted" | "task_complete" | "task_started"
            ) && let Some(id) = self.open.take()
                && let Some(run) = self.runs.get_mut(&id)
            {
                run.failed = true;
            }
            return Ok(());
        };
        if kind == "task_started" {
            if self.runs.contains_key(turn) {
                return Err("repeated Codex turn ID".into());
            }
            self.open = Some(turn.to_owned());
            self.runs.insert(
                turn.to_owned(),
                RunRecords {
                    start: range.0,
                    mirrors: Vec::new(),
                    end: None,
                    answer: None,
                    failed: false,
                    aborted: false,
                },
            );
        }
        let Some(run) = self.runs.get_mut(turn) else {
            return Ok(());
        };
        if run.end.is_some() {
            return Ok(());
        }
        match kind {
            "item_completed"
                if self.open.as_deref() == Some(turn) && p["item"]["type"] == "UserMessage" =>
            {
                if let Some(hash) = digest(&p["item"]["content"]) {
                    run.mirrors.push(hash);
                } else {
                    self.last_unmatched_user = Some(range.0);
                }
            }
            "item_completed"
                if p["item"]["type"] == "AgentMessage"
                    && p["item"]["phase"] == "final_answer"
                    && p["item"]["delivery"] != "async" =>
            {
                run.answer = Some(range);
            }
            "error" | "turn_aborted" | "task_complete" => {
                run.aborted = kind == "turn_aborted" && self.open.as_deref() == Some(turn);
                let success = kind == "task_complete"
                    && !run.failed
                    && p["error"].is_null()
                    && !matches!(
                        p["status"].as_str(),
                        Some("failed" | "cancelled" | "aborted")
                    );
                self.closed_through = range.1;
                run.end = Some((
                    range,
                    if success {
                        Disposition::Executed
                    } else {
                        Disposition::Cancelled
                    },
                ));
                if self.open.as_deref() == Some(turn) {
                    self.open = None;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn bound(&self) -> impl Iterator<Item = (&receipt::Fact, &str, &RunRecords)> {
        self.frames.iter().filter_map(|frame| {
            let id = frame.turn.as_ref().or(frame.segment.as_ref())?;
            let run = self.runs.get(id)?;
            let fact = &frame.fact;
            if run.start > fact.range.0
                || run
                    .end
                    .as_ref()
                    .is_some_and(|(end, _)| end.0 < fact.range.1)
            {
                return None;
            }
            if frame.turn.is_none()
                && (run
                    .mirrors
                    .iter()
                    .filter(|hash| fact.hashes.0.contains(&FrameHash::Digest(**hash)))
                    .count()
                    != 1
                    || self
                        .frames
                        .iter()
                        .filter(|other| {
                            other.segment == frame.segment && other.fact.hashes == fact.hashes
                        })
                        .count()
                        != 1)
            {
                return None;
            }
            Some((fact, id.as_str(), run))
        })
    }

    pub(super) fn receipts(
        &self,
        binding: &SourceBinding,
        registrations: &[Registration],
    ) -> Vec<MembershipReceipt> {
        let mut seen = std::collections::HashSet::new();
        let mut joined = std::collections::HashSet::new();
        let facts = self
            .bound()
            .map(|(fact, id, _)| {
                if !seen.insert(id) {
                    joined.insert(fact.range);
                }
                fact
            })
            .collect::<Vec<_>>();
        let mut receipts = receipt::candidates(binding, &facts, registrations);
        for receipt in &mut receipts {
            receipt.joined = joined.contains(&receipt.record().2);
        }
        receipts
    }

    pub(super) fn openers(&self) -> std::collections::HashMap<u64, u64> {
        let mut openers = std::collections::HashMap::new();
        for (fact, _, run) in self.bound() {
            openers.entry(run.start).or_insert(fact.range.1);
        }
        openers
    }

    pub(super) fn analyze(
        &self,
        binding: &SourceBinding,
        registrations: &[Registration],
        through: u64,
        ended: bool,
    ) -> Analysis {
        let mut analysis = Analysis::default();
        if let Some(Idle::Codex { start, turn }) = self.closed_turn()
            && let Some(run) = self.runs.get(&turn).filter(|run| run.aborted)
            && let Some((end, _)) = &run.end
            && let Some(&opening) = self.openers().get(&start)
        {
            for input in registrations {
                let offset = receipt::source_offset(input);
                let FrameHash::Digest(hash) = FrameHash::from(input.exact_frame_hash.as_str())
                else {
                    continue;
                };
                if !input.candidate
                    || input.not_sent
                    || !input.matches(binding)
                    || input.ticket.owning_episode.is_some()
                    || !input.receipts.is_empty()
                    || !(opening..=end.0).contains(&offset)
                    || self.last_unmatched_user.is_some_and(|at| at >= offset)
                    || self.frames.iter().any(|f| {
                        f.fact.range.0 >= offset && f.fact.hashes.contains(&input.exact_frame_hash)
                    })
                    || run.mirrors.contains(&hash)
                {
                    continue;
                }
                analysis.evidence.push(enqueued::removed(
                    input,
                    (offset, end.1),
                    Disposition::WithdrawnNotExecuted,
                ));
            }
        }
        for (fact, id, run) in self.bound() {
            let mut matches = registrations.iter().filter(|r| {
                r.matches(binding)
                    && !r.not_sent
                    && r.candidate
                    && r.receipts.contains(&fact.row)
                    && fact.hashes.contains(&r.exact_frame_hash)
                    && r.ticket
                        .source
                        .as_ref()
                        .is_some_and(|s| s.offset <= fact.range.0)
            });
            let Some(r) = matches.next() else {
                continue;
            };
            if matches.next().is_some() {
                continue;
            }
            let answered = run
                .answer
                .filter(|answer| (ended || run.end.is_some()) && answer.0 >= fact.range.1)
                .map(|answer| (answer, Disposition::Executed));
            let closed = match &run.end {
                Some((_, Disposition::Executed)) => run.end.clone(),
                _ => answered.or(run.end.clone()),
            };
            let Some((end, disposition)) = closed else {
                if self.open.as_deref() == Some(id) {
                    analysis.running.push(Running {
                        namespace: r.namespace.clone(),
                        ticket: r.ticket.clone(),
                        run: run.start,
                        range: (fact.range.1, through),
                    });
                }
                continue;
            };
            analysis.evidence.push(Evidence {
                namespace: r.namespace.clone(),
                ticket: r.ticket.clone(),
                run: Some(Run {
                    start: run.start,
                    native_id: Some(id.to_owned()),
                }),
                range: (fact.range.1, end.1),
                absorbed_range: None,
                membership_range: Some(fact.range),
                membership_row: Some(fact.row.clone()),
                closer_range: Some(end),
                disposition,
                supersedes: None,
                raw: None,
            });
        }
        analysis
    }
}
