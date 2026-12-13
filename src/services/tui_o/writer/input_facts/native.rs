//! Claude native input record classification and inactive source-bound membership evidence.
#[cfg(all(any(test, feature = "test-support"), unix))]
use self::classify as classify_queued_record;
#[cfg(all(any(test, feature = "test-support"), unix))]
use super::Ordered;
#[cfg(unix)]
use super::{ShadowProvider, SourceBinding};
#[cfg(unix)]
use crate::services::tui_input::human_frame::history::v2::native::frame_hashes;
#[cfg(unix)]
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, Ticket};
use serde_json::Value;
#[cfg(unix)]
mod receipt;
#[cfg(unix)]
pub(crate) mod receipt_note;
#[cfg(unix)]
pub mod terminal;
#[cfg(unix)]
pub(crate) use receipt::MembershipReceipt;

/// What one record says about the queue.
pub enum QueueRecord {
    Enqueue(Option<String>),
    /// Removed without running (`remove` other than mid-turn absorption).
    Withdraw(String),
    /// Handed to another agent (`remove`, `delivered_to_agent`); Claude writes no dequeue for it.
    Delivered(String),
    /// Every queued input pulled back to the prompt.
    WithdrawAll,
    Dequeue,
    /// Taken into the turn (`remove`, `absorbed_mid_turn`); Claude writes no dequeue for it, and its
    /// `queued_command` row may come before it, after it, or not at all.
    Absorbed(String),
    /// A human prompt command (`queued_command`, `prompt` mode, human origin).
    Human(String),
    /// Any other `queued_command`, such as a background task's notification drained mid-turn.
    Command(String),
    /// A user prompt row, or a meta row (a notification opening its own turn).
    Prompt(String),
}

pub fn classify(value: &Value) -> Option<QueueRecord> {
    let text = |key: &str| value.get(key).and_then(body);
    match value["type"].as_str()? {
        "queue-operation" => match value["operation"].as_str()? {
            "enqueue" => Some(QueueRecord::Enqueue(text("content"))),
            "remove" if value["reason"] == "absorbed_mid_turn" => {
                Some(QueueRecord::Absorbed(text("content")?))
            }
            "remove" if value["reason"] == "delivered_to_agent" => {
                Some(QueueRecord::Delivered(text("content")?))
            }
            "remove" => Some(QueueRecord::Withdraw(text("content")?)),
            "popAll" => Some(QueueRecord::WithdrawAll),
            "dequeue" => Some(QueueRecord::Dequeue),
            _ => None,
        },
        "attachment" if value["attachment"]["type"] == "queued_command" => {
            let command = &value["attachment"];
            let human = command["commandMode"] == "prompt" && command["origin"]["kind"] == "human";
            let prompt = body(&command["prompt"])?;
            match human {
                true => Some(QueueRecord::Human(prompt)),
                false => Some(QueueRecord::Command(prompt)),
            }
        }
        "user" => body(&value["message"]["content"]).map(QueueRecord::Prompt),
        _ => None,
    }
}

/// A body as Claude records it: a string, or its text blocks joined.
fn body(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_string()),
        Value::Array(blocks) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n").trim().to_string())
        }
        _ => None,
    }
}

#[cfg(unix)]
pub use crate::services::tui_input::human_frame::history::v2::native::{
    EvidenceRegistration, Shared as Registration,
    proof::{Evidence, Run},
    registrations_fingerprint,
};

#[cfg(unix)]
use crate::services::tui_input::human_frame::history::v2::native::same_registered_file;

#[cfg(unix)]
pub fn with_devices(mut registration: Registration, devices: &[u64]) -> Registration {
    if !devices.is_empty() {
        std::sync::Arc::make_mut(&mut registration)
            .devices
            .extend_from_slice(devices);
    }
    registration
}

#[cfg(unix)]
impl EvidenceRegistration {
    pub fn matches(&self, binding: &SourceBinding) -> bool {
        self.ticket.matches_binding(binding, &self.devices)
    }
}

#[cfg(unix)]
impl Ticket {
    pub fn matches_binding(&self, binding: &SourceBinding, devices: &[u64]) -> bool {
        binding.provider == super::ShadowProvider::Claude
            && self.channel_id == binding.channel_id
            && self.source.as_ref().is_some_and(|s| {
                s.provider == "claude"
                    && s.session_id == binding.source.session_id
                    && s.transcript == binding.source.path
                    && same_registered_file(
                        s.file,
                        [binding.source.dev, binding.source.ino],
                        devices,
                    )
                    && s.target == self.key["attempt"]["target"]
                    && s.target["execution_nonce"]
                        .as_str()
                        .is_some_and(|n| !n.is_empty())
            })
    }
}

/// A candidate batch is read-only; its stamp is rechecked before any future actor mutation.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Observation {
    pub binding: SourceBinding,
    pub generation: u64,
    pub binding_seq: u64,
    pub revision: u64,
    pub through: u64,
    pub registrations_fingerprint: String,
    pub devices: Vec<u64>,
    /// A verified raw EOF closer at `through`; it never moves `through` itself.
    pub terminal: Option<terminal::RawWitness>,
    pub evidence: Vec<Evidence>,
    pub receipts: Vec<MembershipReceipt>,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) struct Record {
    pub(super) range: (u64, u64),
    pub(super) value: Value,
    pub(super) boundaries: Vec<Ordered>,
}

#[cfg(unix)]
pub use crate::services::tui_input::human_frame::history::v2::native::barrier::Barrier;
#[cfg(unix)]
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Analysis {
    pub evidence: Vec<Evidence>,
    pub barriers: Vec<Barrier>,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) use test_support::fold;

/// The reference fold tests compare against, shared with upper-crate finalizer tests (KRX-TS).
#[cfg(all(any(test, feature = "test-support"), unix))]
mod test_support;

#[cfg(all(test, unix))]
pub(crate) mod tests;

#[cfg(unix)]
pub type Projection = projection::Projection;

#[cfg(unix)]
mod projection {
    mod fold;
    mod membership;
    use super::*;
    use crate::services::tui_o::shadow::capture::{
        MAX_PARTIAL_BYTES, PrefixConsumer, SourceCapture,
    };
    use crate::services::tui_o::shadow::identity::{RecordFact, row_key};
    use crate::services::tui_o::shadow::seal::{TurnEvent, TurnTracker};
    use std::io;

    use fold::{BodyIndex, reduce, same_body};
    mod notice_absorption;

    #[derive(Clone)]
    enum Event {
        Enqueue(Vec<String>),
        Withdraw(Vec<String>),
        Delivered(Vec<String>),
        WithdrawAll,
        Dequeue,
        Absorbed(Vec<String>),
        Human(Vec<String>),
        Command(Vec<String>),
        Prompt(Vec<String>),
    }
    enum Edge {
        Opened {
            range: (u64, u64),
            native_turn_id: Option<String>,
        },
        Closed {
            range: (u64, u64),
            aborted: bool,
            classifier: Option<String>,
        },
    }
    struct Fact {
        range: (u64, u64),
        row: Option<String>,
        meta: bool,
        classifier_task: bool,
        event: Option<Event>,
        boundaries: Vec<Edge>,
        receipt: Option<receipt::Fact>,
        notice_absorption: Option<Box<notice_absorption::Removal>>,
        interrupt: Option<Vec<String>>,
    }
    /// Source-owned input hashes and native ranges, without output bodies or raw JSON records.
    pub struct Projection {
        binding: SourceBinding,
        facts: Vec<Fact>,
        classifier_task: bool,
        task_open: bool,
        task_classifier_idle: bool,
        tracker: TurnTracker,
        state: super::super::TurnState,
        through: u64,
    }
    struct Decoder {
        projection: Projection,
        partial: Vec<u8>,
        error: Option<String>,
    }
    impl Projection {
        /// Kept facts and an estimate of their bytes, rows and boundaries included.
        pub fn size(&self) -> (usize, usize) {
            let heap = self.facts.iter().map(|fact| {
                fact.row.as_ref().map_or(0, String::len) + size_of_val(fact.boundaries.as_slice())
            });
            (
                self.facts.len(),
                size_of_val(self.facts.as_slice()) + heap.sum::<usize>(),
            )
        }
        /// Only the existing reopen hash pass can publish an authenticated seed.
        pub fn reopen(
            binding: SourceBinding,
            through: u64,
            hash: &str,
        ) -> io::Result<(SourceCapture, Result<Self, String>)> {
            let decoder = Decoder {
                projection: Self {
                    binding: binding.clone(),
                    facts: Vec::new(),
                    classifier_task: false,
                    task_open: false,
                    task_classifier_idle: false,
                    tracker: TurnTracker::starting_at(0),
                    state: super::super::TurnState::Unknown,
                    through: 0,
                },
                partial: Vec::new(),
                error: None,
            };
            let (capture, decoder) =
                SourceCapture::reopen_with_prefix(binding.source.clone(), through, hash, decoder)?;
            let result = if let Some(error) = decoder.error {
                Err(error)
            } else if !decoder.partial.is_empty() || decoder.projection.through != through {
                Err("native prefix ends inside a record or has incomplete coverage".into())
            } else if decoder.projection.binding.provider != super::super::ShadowProvider::Claude {
                Err("native prefix requires Claude".into())
            } else {
                Ok(decoder.projection)
            };
            Ok((capture, result))
        }
        #[cfg(test)]
        pub(crate) fn evidence(
            &self,
            registrations: &[Registration],
        ) -> Result<Vec<Evidence>, String> {
            self.analyze(registrations).map(|a| a.evidence)
        }
        pub fn analyze(&self, registrations: &[Registration]) -> Result<Analysis, String> {
            self.analyze_closed(registrations, None)
        }
        pub(crate) fn analyze_for_settlement(
            &self,
            registrations: &[Registration],
            raw: Option<&terminal::RawWitness>,
        ) -> Result<Analysis, String> {
            let mut analysis = self.analyze_closed(registrations, raw)?;
            analysis.evidence.retain(|e| {
                !e.membership_range
                    .is_some_and(|(start, _)| self.classifier_task_at(start))
                    && (e.disposition != Disposition::Executed
                        || e.membership_row.as_ref().is_some_and(|row| {
                            registrations.iter().any(|r| {
                                r.namespace == e.namespace
                                    && r.ticket == e.ticket
                                    && r.receipts.contains(row)
                            })
                        }))
            });
            // A bare remove at the prefix edge can still acquire its command row.
            if self.raw_closer(raw).is_none()
                && let Some(last) = self.facts.last()
                && matches!(last.event, Some(Event::Withdraw(_)))
                && last.receipt.is_some()
            {
                analysis.evidence.retain(|evidence| {
                    evidence.disposition != Disposition::WithdrawnNotExecuted
                        || evidence.range.1 != last.range.1
                });
            }
            Ok(analysis)
        }
        fn raw_closer<'a>(
            &self,
            raw: Option<&'a terminal::RawWitness>,
        ) -> Option<&'a terminal::RawWitness> {
            raw.filter(|raw| !self.idle() && raw.tail.through == self.through)
        }
        /// `raw` adds one closing edge after the last complete record; it is never a record.
        pub fn analyze_closed(
            &self,
            registrations: &[Registration],
            raw: Option<&terminal::RawWitness>,
        ) -> Result<Analysis, String> {
            let raw = self.raw_closer(raw);
            let closer = raw.map(|raw| Fact {
                range: raw.range(),
                row: None,
                meta: false,
                classifier_task: false,
                event: None,
                boundaries: vec![Edge::Closed {
                    range: raw.range(),
                    aborted: raw.aborted,
                    classifier: None,
                }],
                receipt: None,
                notice_absorption: None,
                interrupt: None,
            });
            let facts = (self.facts.as_slice(), closer.as_ref());
            let mut analysis = reduce(
                &self.binding,
                facts,
                registrations,
                self.through,
                None,
                None,
            )?;
            if let Some(raw) = raw {
                terminal::attach(&mut analysis.evidence, raw);
            }
            Ok(analysis)
        }
        pub(crate) fn receipts(&self, registrations: &[Registration]) -> Vec<MembershipReceipt> {
            self.confirmed_receipts(registrations, None)
        }
        pub fn classifier_receipts(
            &self,
            registrations: &[Registration],
            owner: (&str, &str),
        ) -> Vec<MembershipReceipt> {
            self.confirmed_receipts(registrations, Some(owner))
        }
        fn confirmed_receipts(
            &self,
            registrations: &[Registration],
            classifier_owner: Option<(&str, &str)>,
        ) -> Vec<MembershipReceipt> {
            receipt::candidates(
                &self.binding,
                &self
                    .facts
                    .iter()
                    .filter(|fact| classifier_owner.is_some() || !fact.classifier_task)
                    .filter_map(|f| f.receipt.as_ref())
                    .collect::<Vec<_>>(),
                registrations,
                classifier_owner,
            )
            .into_iter()
            .filter(|receipt| {
                let (namespace, ticket) = receipt.identity();
                let (kind, row, range, _) = receipt.record();
                let mut scoped = registrations.to_vec();
                for registration in &mut scoped {
                    let registration = std::sync::Arc::make_mut(registration);
                    registration.candidate =
                        registration.namespace == namespace && registration.ticket == *ticket;
                    registration.barrier = None;
                    if registration.candidate {
                        // Confirmation cannot require the receipt being confirmed.
                        registration.receipts.clear();
                    }
                }
                let mut matched = false;
                let confirmed = reduce(
                    &self.binding,
                    (&self.facts, None),
                    &scoped,
                    self.through,
                    Some(&mut |registration, admitted_range, admitted_row| {
                        matched |= registration.namespace == namespace
                            && registration.ticket == *ticket
                            && admitted_range == range
                            && admitted_row == Some(row);
                    }),
                    None,
                )
                .is_ok()
                    && matched;
                if !confirmed {
                    let note = format!("{kind} row {row} at {}", range.0);
                    receipt_note::held(ticket.channel_id, (Some(ticket), 0), "unconfirmed", &note);
                }
                confirmed
            })
            .collect()
        }
        pub(crate) fn has_classifier_task(&self) -> bool {
            self.classifier_task
        }
        fn classifier_task_at(&self, start: u64) -> bool {
            self.facts
                .binary_search_by_key(&start, |fact| fact.range.0)
                .is_ok_and(|at| self.facts[at].classifier_task)
        }
        pub fn classifier_refusal(
            &self,
            evidence: &Evidence,
            registration: &Registration,
        ) -> Option<[u64; 2]> {
            let (id, member, (start, end)) = (
                evidence.membership_row.as_deref()?,
                evidence.membership_range?,
                evidence.closer_range?,
            );
            if !registration.matches(&self.binding)
                || evidence.namespace != registration.namespace
                || evidence.ticket != registration.ticket
                || !registration.receipts.iter().any(|row| row == id)
                || evidence.disposition != Disposition::Cancelled
                || evidence.range != (member.1, end)
                || evidence.run.as_ref()?.native_id.as_deref() != Some(id)
                || evidence.run.as_ref()?.start != member.0
            {
                return None;
            }
            self.facts
                .binary_search_by_key(&start, |fact| fact.range.0)
                .ok()
                .filter(|&at| {
                    self.facts[at].boundaries.iter().any(|edge| {
                        matches!(edge, Edge::Closed { range, classifier: Some(target), .. }
                        if *range == (start, end) && target == id)
                    })
                })
                .map(|_| [start, end])
        }
        pub fn idle(&self) -> bool {
            self.state == super::super::TurnState::Idle
        }
        pub(crate) fn idle_for_settlement(&self) -> bool {
            self.idle() && !self.task_classifier_idle
        }
        pub(crate) fn append(
            &mut self,
            record: &crate::services::tui_o::shadow::CapturedRecord,
        ) -> Result<(), String> {
            if record.end <= self.through {
                return Ok(());
            }
            if record.start != self.through
                || record.end != record.start + record.line.len() as u64 + 1
            {
                return Err("native capture has a gap or overlapping record".into());
            }
            self.read(&record.line)
        }
        pub(crate) fn through(&self) -> u64 {
            self.through
        }
        fn read(&mut self, line: &[u8]) -> Result<(), String> {
            let range = (self.through, self.through + line.len() as u64 + 1);
            self.through = range.1;
            if line.iter().all(u8::is_ascii_whitespace) {
                return Ok(());
            }
            let value: Value = serde_json::from_slice(line).map_err(|e| e.to_string())?;
            // A child row advances the captured offset without opening or closing a root turn.
            if !terminal::parent_row(&self.binding, &value)? {
                return Ok(());
            }
            let row = row_key(&value);
            let mut boundaries = Vec::new();
            let facts = super::super::scoped_facts(&self.binding, &self.state, range.0, &value);
            let strict = terminal::strict(&facts);
            let task = matches!(facts.as_slice(), [RecordFact::TurnStart(Some(_))])
                && crate::services::tui_turn_state::TuiTurnState::claude_classifier_task_notice(
                    &value,
                );
            for fact in facts {
                if let (
                    RecordFact::Idle(Some(close)),
                    super::super::TurnState::Open {
                        native_turn_id: Some(open),
                    },
                ) = (&fact, &self.state)
                    && open != close
                {
                    continue;
                }
                let next = match self.tracker.observe(&fact, row.as_ref()) {
                    TurnEvent::Opened(id) => Some(super::super::TurnState::Open {
                        native_turn_id: Some(id),
                    }),
                    TurnEvent::Closed(_) | TurnEvent::StrayIdle | TurnEvent::EdgeTurn => {
                        Some(super::super::TurnState::Idle)
                    }
                    TurnEvent::None => {
                        if let RecordFact::Blocked(reason) = &fact {
                            return Err(reason.clone());
                        }
                        if matches!(fact, RecordFact::TurnStart(_))
                            || (self.state == super::super::TurnState::Idle
                                && matches!(fact, RecordFact::Assistant))
                            || (row.is_none() && matches!(fact, RecordFact::Prompt(true, _)))
                        {
                            Some(super::super::TurnState::Open {
                                native_turn_id: None,
                            })
                        } else {
                            matches!(fact, RecordFact::Idle(_))
                                .then_some(super::super::TurnState::Idle)
                        }
                    }
                };
                if let Some(next) = next {
                    match &next {
                        super::super::TurnState::Open { native_turn_id } => {
                            self.task_open = task && native_turn_id.is_some();
                            self.task_classifier_idle = false;
                            boundaries.push(Edge::Opened {
                                range,
                                native_turn_id: native_turn_id.clone(),
                            })
                        }
                        _ if self.state != super::super::TurnState::Idle => {
                            let classifier = super::super::classifier_closer(&self.binding, &value)
                                .map(str::to_owned);
                            self.task_classifier_idle = self.task_open && classifier.is_some();
                            self.task_open = false;
                            boundaries.push(Edge::Closed {
                                range,
                                aborted: super::super::aborted(self.binding.provider, &value),
                                classifier,
                            })
                        }
                        _ if strict => self.task_classifier_idle = false,
                        _ => {}
                    }
                    self.state = next;
                }
            }
            let classifier_task = task
                && boundaries.iter().any(|edge| {
                    matches!(
                        edge,
                        Edge::Opened {
                            native_turn_id: Some(_),
                            ..
                        }
                    )
                });
            let queued = (!strict && !classifier_task)
                .then(|| super::classify(&value))
                .flatten();
            let event = queued.map(|event| match event {
                QueueRecord::Enqueue(b) => {
                    Event::Enqueue(b.as_deref().map(frame_hashes).unwrap_or_default())
                }
                QueueRecord::Withdraw(b) => Event::Withdraw(frame_hashes(&b)),
                QueueRecord::Delivered(b) => Event::Delivered(frame_hashes(&b)),
                QueueRecord::WithdrawAll => Event::WithdrawAll,
                QueueRecord::Dequeue => Event::Dequeue,
                QueueRecord::Absorbed(b) => Event::Absorbed(frame_hashes(&b)),
                QueueRecord::Human(b) => Event::Human(frame_hashes(&b)),
                QueueRecord::Command(b) => Event::Command(frame_hashes(&b)),
                QueueRecord::Prompt(b) => Event::Prompt(frame_hashes(&b)),
            });
            if event.is_some() || !boundaries.is_empty() {
                self.classifier_task |= classifier_task;
                self.facts.push(Fact {
                    range,
                    row: value["uuid"].as_str().map(str::to_string),
                    receipt: (!strict)
                        .then(|| receipt::read(&value, line, range, classifier_task))
                        .flatten(),
                    classifier_task,
                    notice_absorption: notice_absorption::removal(&value, line),
                    interrupt: strict.then(|| terminal::interrupt_hashes(&value)).flatten(),
                    event,
                    boundaries,
                    meta: value["isMeta"] == true
                        || crate::services::tui_o::shadow::identity::record_is_compact_summary(
                            &value,
                        ),
                });
            }
            Ok(())
        }
    }
    impl PrefixConsumer for Decoder {
        fn prefix_bytes(&mut self, bytes: &[u8]) {
            if self.error.is_some() {
                return;
            }
            for part in bytes.split_inclusive(|b| *b == b'\n') {
                if self.partial.len() + part.len() > MAX_PARTIAL_BYTES {
                    self.error = Some("native prefix record exceeds the partial cap".into());
                    self.partial.clear();
                    break;
                }
                self.partial.extend_from_slice(part);
                if self.partial.last() == Some(&b'\n') {
                    self.partial.pop();
                    if let Err(error) = self.projection.read(&self.partial) {
                        self.error = Some(error);
                        self.partial.clear();
                        break;
                    }
                    self.partial.clear();
                }
            }
        }
    }
    #[test]
    fn native_8385_index_candidates_equal_a_linear_same_body_scan() {
        fn hashes(names: &[&str]) -> Vec<String> {
            names.iter().map(|name| name.to_string()).collect()
        }

        // Two hashes per wrapped frame, a hash shared across inputs and a repeated body.
        let bodies = [
            hashes(&["b"]),
            hashes(&["a", "x"]),
            hashes(&["a"]),
            hashes(&["c"]),
            hashes(&["x", "a"]),
            hashes(&["b"]),
        ];
        let mut index = BodyIndex::default();
        for (at, body) in bodies.iter().enumerate() {
            index.push(at, body);
        }
        let queries = [
            vec!["a", "x"],
            vec!["x", "a"],
            vec!["c", "b"],
            vec!["a", "a"],
            vec!["z"],
            vec![],
        ];
        for query in queries.map(|query| hashes(&query)) {
            let linear: Vec<usize> = (0..bodies.len())
                .filter(|&at| same_body(&bodies[at], &query))
                .collect();
            assert_eq!(index.candidates(&query), linear, "query={query:?}");
        }
    }
}
