#[cfg(all(any(test, feature = "test-support"), unix))]
use self::classify as classify_queued_record;
#[cfg(all(any(test, feature = "test-support"), unix))]
use super::Ordered;
#[cfg(unix)]
use super::{ShadowProvider, SourceBinding};
use crate::services::claude_tui::busy_inject::question_answer;
#[cfg(unix)]
use crate::services::tui_input::human_frame::history;
#[cfg(unix)]
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, Ticket};
use serde_json::Value;
#[cfg(unix)]
mod codex;
#[cfg(unix)]
pub use codex::Idle;
#[cfg(unix)]
mod enqueued;
#[cfg(unix)]
mod receipt;
#[cfg(unix)]
use receipt::{FrameHash, Hashes};
#[cfg(unix)]
pub mod receipt_note;
#[cfg(unix)]
pub mod terminal;
#[cfg(unix)]
pub use receipt::{MembershipReceipt, exact_hashes};

#[cfg(unix)]
fn frame_hashes(body: &str) -> Vec<String> {
    history::v2::native::frame_hashes(&history::transcript_frame("claude", body))
}

pub enum QueueRecord {
    Enqueue(Option<String>),
    Withdraw(String),
    Delivered(String),
    WithdrawAll,
    Dequeue,
    Absorbed(String),
    Human(String),
    Command(String),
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
        "user" => match question_answer(value) {
            Some(answer) => Some(QueueRecord::Human(answer.trim().to_string())),
            None => body(&value["message"]["content"]).map(QueueRecord::Prompt),
        },
        _ => None,
    }
}

pub fn local_command_parent(row: &Value) -> Option<String> {
    let parent = row["parentUuid"].as_str()?;
    super::LocalCommand::output(row).then(|| parent.to_owned())
}

pub fn typed<'a>(record: &'a QueueRecord, value: &Value) -> Option<&'a str> {
    use crate::services::tui_o::shadow::identity::record_is_compact_summary;
    use crate::services::tui_prompt_control as control;
    let row = crate::services::agent_protocol::claude_record::ClaudeRecord::new(value);
    if row.meta || row.sidechain || record_is_compact_summary(value) {
        return None;
    }
    let text = match record {
        QueueRecord::Human(text) => text,
        QueueRecord::Prompt(text)
            if value["promptSource"] != "system"
                && value["turnOrigin"] != "task_notification"
                && value["origin"]["kind"] != "task-notification" =>
        {
            text
        }
        _ => return None,
    };
    control::classify_local_only_slash_control(text)
        .is_none()
        .then_some(text)
}

pub(super) fn exact_body(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) if !blocks.is_empty() => blocks
            .iter()
            .map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
            .collect::<Option<Vec<_>>>()
            .map(|texts| texts.join("\n")),
        _ => None,
    }
}

#[cfg(unix)]
pub fn receipt_input(value: &Value) -> Option<String> {
    if value["type"] == "response_item" && value["payload"]["role"] == "user" {
        codex::message_text(&value["payload"]["content"])
    } else {
        receipt_body(value).map(|(_, _, text)| dequeue_key(&text).to_owned())
    }
}

pub(super) fn receipt_body(value: &Value) -> Option<(&'static str, &str, String)> {
    let record = crate::services::agent_protocol::claude_record::ClaudeRecord::new(value);
    if record.meta || record.sidechain || record.native_notification() {
        return None;
    }
    let (kind, body) = match value["type"].as_str()? {
        "user" => match question_answer(value) {
            Some(answer) => ("command", answer.to_string()),
            None => ("user", exact_body(&value["message"]["content"])?),
        },
        "queue-operation" if value["operation"] == "enqueue" => {
            ("enqueue", exact_body(&value["content"])?)
        }
        "queue-operation" if value["operation"] == "remove" && value.get("reason").is_none() => {
            ("remove", exact_body(&value["content"])?)
        }
        "attachment" if record.queued_prompt() => {
            ("command", exact_body(&value["attachment"]["prompt"])?)
        }
        _ => return None,
    };
    let row = if matches!(kind, "enqueue" | "remove") {
        ""
    } else {
        value["uuid"].as_str().filter(|r| !r.is_empty())?
    };
    Some((kind, row, body))
}

fn dequeue_key(body: &str) -> &str {
    crate::services::claude_tui::busy_inject::pasted_inner(body).unwrap_or(body)
}

pub(super) trait DequeueKey: Eq + ToOwned {
    fn key(&self) -> &Self {
        self
    }
}

impl DequeueKey for str {
    fn key(&self) -> &Self {
        dequeue_key(self)
    }
}

pub(super) fn dequeue_target<I, K: DequeueKey + ?Sized>(
    inputs: &[I],
    body: &K,
    queued: impl Fn(&I) -> bool,
    exact: impl Fn(&I) -> Option<&K>,
) -> Option<usize> {
    let body = body.key();
    if exact(inputs.first()?)?.key() == body {
        return Some(0);
    }
    let mut possible = inputs
        .iter()
        .enumerate()
        .filter(|(_, i)| queued(i) && exact(i).is_none_or(|key| key.key() == body));
    match (possible.next(), possible.next()) {
        (Some((at, i)), None) if exact(i).is_some() => Some(at),
        _ => None,
    }
}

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
        self.channel_id == binding.channel_id
            && self.source.as_ref().is_some_and(|s| {
                matches!(
                    (binding.provider, s.provider.as_str()),
                    (ShadowProvider::Claude, "claude") | (ShadowProvider::Codex, "codex")
                ) && self.key.provider() == Some(s.provider.as_str())
                    && s.session_id == binding.source.session_id
                    && s.transcript == binding.source.path
                    && same_registered_file(
                        s.file,
                        [binding.source.dev, binding.source.ino],
                        devices,
                    )
                    && self.key.targets(&s.target.value())
                    && s.target["execution_nonce"]
                        .as_str()
                        .is_some_and(|n| !n.is_empty())
            })
    }
}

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
    pub terminal: Option<terminal::RawWitness>,
    pub evidence: Vec<Evidence>,
    pub running: Vec<Running>,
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
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Running {
    pub namespace: String,
    pub ticket: Ticket,
    pub run: u64,
    pub range: (u64, u64),
}

#[cfg(unix)]
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Analysis {
    pub evidence: Vec<Evidence>,
    pub running: Vec<Running>,
    pub barriers: Vec<Barrier>,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) use test_support::fold;

#[cfg(all(any(test, feature = "test-support"), unix))]
mod test_support;

#[cfg(all(test, unix))]
pub(crate) mod tests;

#[cfg(unix)]
#[derive(Clone)]
struct PendingMembership {
    range: (u64, u64),
    row: Option<String>,
}

#[cfg(unix)]
#[derive(Clone)]
struct Member {
    absorbed_range: Option<(u64, u64)>,
    run: Run,
    range: (u64, u64),
    row: Option<String>,
}

#[cfg(unix)]
impl Member {
    fn close(
        &self,
        registration: &Registration,
        range: (u64, u64),
        disposition: Disposition,
    ) -> Evidence {
        Evidence {
            namespace: registration.namespace.clone(),
            ticket: registration.ticket.clone(),
            run: Some(self.run.clone()),
            range: (self.range.1, range.1),
            absorbed_range: self.absorbed_range,
            membership_range: Some(self.range),
            membership_row: self.row.clone(),
            closer_range: Some(range),
            disposition,
            supersedes: None,
            stopped_before_generation: false,
            raw: None,
        }
    }
}

#[cfg(unix)]
pub type Projection = projection::Projection;

#[cfg(unix)]
mod projection {
    mod fold;
    mod membership;
    use super::*;
    use crate::services::agent_protocol::claude_record::{ClaudeKind, ClaudeRecord, OpenPrompts};
    use crate::services::tui_o::shadow::capture::{
        MAX_CAPTURED_ROW_BYTES, PrefixConsumer, SourceCapture,
    };
    use crate::services::tui_o::shadow::identity::{RecordFact, row_key};
    use crate::services::tui_o::shadow::seal::{TurnEvent, TurnTracker};
    use std::io;

    use fold::{BodyIndex, reduce};
    mod window;

    #[derive(Clone)]
    enum Event {
        Enqueue(Hashes),
        Withdraw(Hashes),
        Delivered(Hashes),
        WithdrawAll,
        Dequeue,
        Absorbed(Hashes),
        Human(Hashes),
        Command(Hashes),
        Prompt {
            hashes: Hashes,
            followed_by_reply: bool,
        },
    }
    impl Event {
        fn heap_bytes(&self) -> usize {
            match self {
                Self::Enqueue(hashes)
                | Self::Withdraw(hashes)
                | Self::Delivered(hashes)
                | Self::Absorbed(hashes)
                | Self::Human(hashes)
                | Self::Command(hashes)
                | Self::Prompt { hashes, .. } => hashes.heap_bytes(),
                Self::WithdrawAll | Self::Dequeue => 0,
            }
        }
    }
    enum Edge {
        Opened {
            range: (u64, u64),
            native_turn_id: Option<String>,
        },
        Closed {
            range: (u64, u64),
            disposition: Disposition,
            partial_refusal: Option<String>,
        },
    }
    struct Fact {
        range: (u64, u64),
        row: Option<String>,
        meta: bool,
        typed: bool,
        notification: bool,
        event: Option<Event>,
        boundaries: Box<[Edge]>,
        receipt: Option<Box<receipt::Fact>>,
        absorbed_hashes: Option<Hashes>,
        interrupt: Option<Hashes>,
        interrupted_tool: Option<(u64, u64)>,
    }
    impl Fact {
        fn closing(range: (u64, u64), disposition: Disposition) -> Self {
            Self {
                range,
                row: None,
                meta: false,
                typed: false,
                notification: false,
                event: None,
                boundaries: Box::new([Edge::Closed {
                    range,
                    disposition,
                    partial_refusal: None,
                }]),
                receipt: None,
                absorbed_hashes: None,
                interrupt: None,
                interrupted_tool: None,
            }
        }
    }
    pub struct Projection {
        rollout: codex::Rollout,
        binding: SourceBinding,
        facts: Vec<Fact>,
        local_command: super::super::LocalCommand,
        tracker: TurnTracker,
        prompts: OpenPrompts,
        awaiting_first_reply: Option<usize>,
        last_tool: Option<(u64, u64)>,
        state: super::super::TurnState,
        through: u64,
        closed_through: u64,
        open_after: u64,
        failure: Option<(u64, u64)>,
        failed_openers: Vec<u64>,
        latest_prompt: Option<u64>,
    }
    struct Decoder {
        projection: Projection,
        partial: Vec<u8>,
        error: Option<String>,
    }
    impl Projection {
        pub fn size(&self) -> (usize, usize) {
            let heap = self.facts.iter().map(|fact| {
                fact.row.as_ref().map_or(0, String::len)
                    + size_of_val(fact.boundaries.as_ref())
                    + fact.receipt.as_deref().map_or(0, receipt::Fact::bytes)
                    + fact.event.as_ref().map_or(0, Event::heap_bytes)
                    + fact.absorbed_hashes.as_ref().map_or(0, Hashes::heap_bytes)
                    + fact.interrupt.as_ref().map_or(0, Hashes::heap_bytes)
            });
            (
                self.facts.len(),
                size_of_val(self.facts.as_slice()) + heap.sum::<usize>(),
            )
        }
        pub fn reopen(
            binding: SourceBinding,
            through: u64,
            hash: &str,
        ) -> io::Result<(SourceCapture, Result<Self, String>)> {
            Self::reopen_with_failures(binding, through, hash, Vec::new())
        }
        pub(crate) fn reopen_with_failures(
            binding: SourceBinding,
            through: u64,
            hash: &str,
            failed_openers: Vec<u64>,
        ) -> io::Result<(SourceCapture, Result<Self, String>)> {
            let decoder = Decoder {
                projection: Self {
                    binding: binding.clone(),
                    rollout: Default::default(),
                    facts: Vec::new(),
                    local_command: Default::default(),
                    tracker: TurnTracker::starting_at(0),
                    prompts: OpenPrompts::default(),
                    awaiting_first_reply: None,
                    last_tool: None,
                    state: super::super::TurnState::Unknown,
                    through: 0,
                    closed_through: 0,
                    open_after: 0,
                    failure: None,
                    failed_openers,
                    latest_prompt: None,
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
            } else {
                let mut projection = decoder.projection;
                projection.facts.shrink_to_fit();
                Ok(projection)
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
        pub fn analyze_for_settlement(
            &self,
            registrations: &[Registration],
            raw: Option<&terminal::RawWitness>,
        ) -> Result<Analysis, String> {
            Ok(self.confirmed(self.analyze_closed(registrations, raw)?, registrations, raw))
        }
        fn confirmed(
            &self,
            mut analysis: Analysis,
            registrations: &[Registration],
            raw: Option<&terminal::RawWitness>,
        ) -> Analysis {
            let confirmed = |namespace: &str, ticket: &Ticket, row: &str| {
                registrations.iter().any(|r| {
                    r.namespace == namespace
                        && r.ticket == *ticket
                        && r.receipts.iter().any(|known| known == row)
                })
            };
            analysis.evidence.retain(|e| match &e.membership_row {
                Some(row) => confirmed(&e.namespace, &e.ticket, row),
                None => !e.disposition.ran(),
            });
            analysis
                .barriers
                .retain(|b| confirmed(&b.namespace, &b.ticket, &b.membership_row));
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
            analysis
        }
        pub fn analyze_ended(&self, registrations: &[Registration]) -> Result<Analysis, String> {
            if self.binding.provider != ShadowProvider::Codex {
                return self.analyze_for_settlement(registrations, None);
            }
            let analysis = self
                .rollout
                .analyze(&self.binding, registrations, self.through, true);
            Ok(self.confirmed(analysis, registrations, None))
        }
        fn raw_closer<'a>(
            &self,
            raw: Option<&'a terminal::RawWitness>,
        ) -> Option<&'a terminal::RawWitness> {
            raw.filter(|raw| !self.idle() && raw.tail.through == self.through)
        }
        pub fn analyze_closed(
            &self,
            registrations: &[Registration],
            raw: Option<&terminal::RawWitness>,
        ) -> Result<Analysis, String> {
            if self.binding.provider == ShadowProvider::Codex {
                return Ok(self
                    .rollout
                    .analyze(&self.binding, registrations, self.through, false));
            }
            let raw = self.raw_closer(raw);
            let closer = raw.map(|raw| Fact::closing(raw.range(), self.closed_as(raw.aborted)));
            let facts = (self.facts.as_slice(), closer.as_ref());
            let mut analysis = reduce(&self.binding, facts, registrations, self.through, None)?;
            if let Some(raw) = raw {
                terminal::attach(&mut analysis.evidence, raw);
            }
            Ok(analysis)
        }
        pub fn receipts(&self, registrations: &[Registration]) -> Vec<MembershipReceipt> {
            if self.binding.provider == ShadowProvider::Codex {
                return self.rollout.receipts(&self.binding, registrations);
            }
            let mut receipts: Vec<_> = receipt::candidates(
                &self.binding,
                &self
                    .facts
                    .iter()
                    .filter_map(|f| f.receipt.as_deref())
                    .collect::<Vec<_>>(),
                registrations,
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
                )
                .is_ok()
                    && matched;
                if !confirmed {
                    let note = format!("{kind} row {row} at {}", range.0);
                    receipt_note::held(ticket.channel_id, (Some(ticket), 0), "unconfirmed", &note);
                }
                confirmed
            })
            .collect();
            if receipts.is_empty() {
                return receipts;
            }
            let mut confirmed = registrations.to_vec();
            for receipt in &receipts {
                let (namespace, ticket) = receipt.identity();
                if let Some(registration) = confirmed
                    .iter_mut()
                    .find(|r| r.namespace == namespace && r.ticket == *ticket)
                {
                    std::sync::Arc::make_mut(registration)
                        .receipts
                        .push(receipt.record().1.to_owned());
                }
            }
            if let Ok(runs) = self.memberships(&confirmed) {
                for receipt in &mut receipts {
                    let id = receipt.identity().1.key.primary();
                    let (start, end) = receipt.record().2;
                    receipt.joined = runs.iter().any(|run| {
                        !run.contested
                            && run.start <= start
                            && run.end.is_none_or(|limit| end <= limit)
                            && run
                                .joined
                                .iter()
                                .any(|(message, at)| Some(*message) == id && *at <= start)
                    });
                }
            }
            receipts
        }
        pub fn idle_proof(&self) -> Option<Idle> {
            self.idle()
                .then(|| self.rollout.closed_turn().unwrap_or(Idle::Source))
        }
        pub fn claude_stop_start(&self, offset: u64) -> Option<u64> {
            if self.provider() != ShadowProvider::Claude || !self.idle() {
                return None;
            }
            let mut turns = self.facts.iter().filter(|fact| {
                let input = matches!(
                    fact.event,
                    Some(Event::Prompt { .. } | Event::Human(_) | Event::Absorbed(_))
                );
                fact.range.1 > offset && (!fact.boundaries.is_empty() || input && !fact.meta)
            });
            let open = turns.next()?;
            let close = turns.next()?;
            (open.range.0 >= offset
                && open.typed
                && matches!(open.event, Some(Event::Prompt { .. }))
                && matches!(
                    &*open.boundaries,
                    [Edge::Opened {
                        native_turn_id: Some(_),
                        ..
                    }]
                )
                && matches!(
                    &*close.boundaries,
                    [Edge::Closed {
                        disposition: Disposition::Executed,
                        ..
                    }]
                )
                && turns.next().is_none())
            .then_some(open.range.0)
        }
        pub fn idle(&self) -> bool {
            self.state == super::super::TurnState::Idle || self.rollout.idle_at(self.through)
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
        fn closed_as(&self, aborted: bool) -> Disposition {
            match (aborted, self.failure) {
                (true, _) => Disposition::Cancelled,
                (false, Some(_)) => Disposition::Failed,
                (false, None) => Disposition::Executed,
            }
        }
        pub(crate) fn install_failures(&mut self, openers: Vec<u64>) -> bool {
            self.failed_openers = openers;
            self.close_failed(false)
        }
        fn close_failed(&mut self, superseded: bool) -> bool {
            let open = matches!(self.state, super::super::TurnState::Open { .. })
                && (superseded
                    || self.latest_prompt.is_some_and(|end| {
                        end >= self.open_after && self.failed_openers.contains(&end)
                    }));
            let Some(range) = self.failure.filter(|_| open) else {
                return false;
            };
            let at = self.facts.partition_point(|fact| fact.range.1 <= range.1);
            self.facts
                .insert(at, Fact::closing(range, Disposition::Failed));
            self.state = super::super::TurnState::Idle;
            self.tracker = TurnTracker::starting_at(0);
            self.prompts = OpenPrompts::default();
            self.awaiting_first_reply = None;
            self.last_tool = None;
            self.closed_through = range.1;
            true
        }
        pub(crate) fn closed_through(&self) -> u64 {
            self.closed_through.max(self.rollout.closed_through)
        }
        pub(crate) fn provider(&self) -> ShadowProvider {
            self.binding.provider
        }
        pub(crate) fn through(&self) -> u64 {
            self.through
        }
        fn streamed(&self, start: u64) -> bool {
            use crate::services::session_host::terminal_choice::streamed;
            let (channel, source) = (self.binding.channel_id, &self.binding.source);
            let session_meta = self.binding.provider == ShadowProvider::Codex && start == 0;
            !session_meta && streamed(channel, &source.session_id, &source.path, start)
        }
        fn read(&mut self, line: &[u8]) -> Result<(), String> {
            let range = (self.through, self.through + line.len() as u64 + 1);
            self.through = range.1;
            if line.iter().all(u8::is_ascii_whitespace) || self.streamed(range.0) {
                return Ok(());
            }
            let value: Value = serde_json::from_slice(line).map_err(|e| e.to_string())?;
            if self.binding.provider == ShadowProvider::Codex {
                return self.rollout.read(&self.binding, &value, line, range);
            }
            if !terminal::parent_row(&self.binding, &value)? {
                return Ok(());
            }
            if ClaudeRecord::new(&value).root_prompt() {
                self.close_failed(true);
                self.latest_prompt = Some(range.1);
            }
            let (facts, partial) = super::super::scoped_facts(
                &self.binding,
                &self.state,
                &value,
                &mut self.local_command,
                &mut self.prompts,
                range.0 == 0,
            );
            self.read_value(range, &value, line, facts, partial)?;
            self.close_failed(false);
            Ok(())
        }
        fn read_value(
            &mut self,
            range: (u64, u64),
            value: &Value,
            line: &[u8],
            facts: Vec<RecordFact>,
            partial: Option<String>,
        ) -> Result<(), String> {
            let row = row_key(value);
            let mut boundaries = Vec::new();
            let strict = terminal::strict(&facts);
            let closed_as = self.closed_as(super::super::aborted(self.binding.provider, value));
            if !facts.is_empty() {
                let session = &self.binding.source.session_id;
                self.failure = (ClaudeRecord::new(value).failed_reply(session)).then_some(range);
            }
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
                        _ if partial.is_some() => boundaries.push(Edge::Closed {
                            range,
                            disposition: Disposition::Cancelled,
                            partial_refusal: partial.clone(),
                        }),
                        super::super::TurnState::Open { native_turn_id } => {
                            self.open_after = range.1;
                            boundaries.push(Edge::Opened {
                                range,
                                native_turn_id: native_turn_id.clone(),
                            })
                        }
                        _ if self.state != super::super::TurnState::Idle => {
                            self.closed_through = range.1;
                            boundaries.push(Edge::Closed {
                                range,
                                disposition: closed_as.clone(),
                                partial_refusal: None,
                            })
                        }
                        _ => {}
                    }
                    self.state = next;
                }
            }
            let queued = (!strict).then(|| super::classify(value)).flatten();
            let claude = ClaudeRecord::new(value);
            let meta = claude.meta
                || crate::services::tui_o::shadow::identity::record_is_compact_summary(value);
            let typed = row.is_some()
                && queued
                    .as_ref()
                    .is_some_and(|queued| super::typed(queued, value).is_some());
            let hashes = |body: &str| Hashes::from(frame_hashes(body));
            let event = queued.map(|event| match event {
                QueueRecord::Enqueue(b) => {
                    Event::Enqueue(b.as_deref().map(hashes).unwrap_or_default())
                }
                QueueRecord::Withdraw(b) => Event::Withdraw(hashes(&b)),
                QueueRecord::Delivered(b) => Event::Delivered(hashes(&b)),
                QueueRecord::WithdrawAll => Event::WithdrawAll,
                QueueRecord::Dequeue => Event::Dequeue,
                QueueRecord::Absorbed(b) => Event::Absorbed(hashes(&b)),
                QueueRecord::Human(b) => Event::Human(hashes(&b)),
                QueueRecord::Command(b) => Event::Command(hashes(&b)),
                QueueRecord::Prompt(b) => Event::Prompt {
                    hashes: hashes(&b),
                    followed_by_reply: false,
                },
            });
            if (claude.assistant_reply()
                || (strict && value["type"] == "system" && value["subtype"] == "turn_duration"))
                && let Some(start) = self.awaiting_first_reply.take()
            {
                for fact in &mut self.facts[start + 1..] {
                    if !fact.meta
                        && let Some(Event::Prompt {
                            followed_by_reply, ..
                        }) = &mut fact.event
                    {
                        *followed_by_reply = true;
                    }
                }
            }
            let mut interrupted_tool = None;
            if !boundaries.is_empty() {
                let tool = self.last_tool.take();
                if claude.kind == ClaudeKind::User && closed_as == Disposition::Cancelled {
                    interrupted_tool = tool;
                }
            }
            match claude.kind {
                ClaudeKind::Assistant => {
                    self.last_tool = (claude.assistant_reply()
                        && claude
                            .blocks_of("tool_use")
                            .any(|b| b["id"].as_str().is_some_and(|id| !id.is_empty())))
                    .then_some((range.1, u64::MAX));
                }
                ClaudeKind::User if claude.blocks_of("tool_result").next().is_some() => {
                    if let Some((_, end)) = &mut self.last_tool {
                        *end = (*end).min(range.0);
                    }
                }
                ClaudeKind::Missing
                | ClaudeKind::Other
                | ClaudeKind::CompactBoundary
                | ClaudeKind::Refusal
                | ClaudeKind::Result => self.last_tool = None,
                _ => {}
            }
            if !boundaries.is_empty()
                || value["type"] == "Stop"
                || value["data"]["hookEvent"] == "Stop"
                || value["attachment"]["hookEvent"] == "Stop"
            {
                self.awaiting_first_reply = None;
            }
            if matches!(event, Some(Event::Prompt { .. }))
                && matches!(boundaries.as_slice(), [Edge::Opened { .. }])
            {
                self.awaiting_first_reply = Some(self.facts.len());
            }
            if event.is_some() || !boundaries.is_empty() {
                self.facts.push(Fact {
                    range,
                    row: value["uuid"].as_str().map(str::to_string),
                    receipt: (!strict)
                        .then(|| receipt::read(value, line, range))
                        .flatten()
                        .map(Box::new),
                    absorbed_hashes: window::absorbed_hashes(value),
                    interrupted_tool,
                    interrupt: strict.then(|| terminal::interrupt_hashes(value)).flatten(),
                    event,
                    boundaries: boundaries.into_boxed_slice(),
                    meta,
                    typed,
                    notification: claude.native_notification(),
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
                if self.partial.len() + part.len() > MAX_CAPTURED_ROW_BYTES {
                    self.error = Some("native prefix record exceeds the captured row limit".into());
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
}
