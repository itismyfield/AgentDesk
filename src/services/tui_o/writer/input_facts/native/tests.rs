use super::test_support::analyze_batch;
use super::*;
use crate::services::tui_input::human_frame::history::v2::{Registry, Source};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::input_facts::InputFacts;
use serde_json::json;
use sha2::Digest;
use std::io::Write;

pub(crate) struct Fixture {
    _runtime: crate::config::TestRuntimeRootGuard,
    root: tempfile::TempDir,
    pub(crate) binding: SourceBinding,
    pub(crate) history: Registry,
}
impl Fixture {
    pub(crate) fn new() -> Self {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let base = runtime.path().join("runtime");
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::tempdir_in(base).unwrap();
        let path = root.path().join("parent.jsonl");
        std::fs::write(&path, "").unwrap();
        let (dev, ino) = file_identity(&std::fs::metadata(&path).unwrap());
        let history = Registry::at(root.path().join("frames.json"));
        Self {
            root,
            _runtime: runtime,
            history,
            binding: SourceBinding {
                channel_id: 814811,
                provider: ShadowProvider::Claude,
                source: SourceId {
                    session_id: "parent".into(),
                    path,
                    dev,
                    ino,
                },
            },
        }
    }
    pub(crate) fn register(&self, nonce: &str, body: &str) -> Ticket {
        self.register_as(nonce, body, false)
    }
    fn register_as(&self, nonce: &str, body: &str, primary: bool) -> Ticket {
        self.register_from(nonce, body, primary, 0)
    }
    fn register_from(&self, nonce: &str, body: &str, primary: bool, offset: u64) -> Ticket {
        let message_id = 8000000000000814811_u64 + u64::from(primary);
        self.register_message(nonce, body, primary, offset, message_id)
    }
    fn register_message(
        &self,
        nonce: &str,
        body: &str,
        primary: bool,
        offset: u64,
        message_id: u64,
    ) -> Ticket {
        let provider = if self.binding.provider == ShadowProvider::Codex {
            "codex"
        } else {
            "claude"
        };
        let source = Source {
            target: json!({"host":"herdr","owner":"fixture","execution_nonce":"birth-1"}),
            provider: provider.into(),
            session_id: "parent".into(),
            transcript: self.binding.source.path.clone(),
            file: [self.binding.source.dev, self.binding.source.ino],
            offset,
            binding_watermark: None,
        };
        let key = json!({"identity":{"primary":message_id,"sources":[{"message_id":message_id,"queued_generation":1}]},
            "attempt":{"nonce":nonce,"provider":provider,"target":source.target,
                "source":{"kind":"existing","session_id":"parent","transcript":source.transcript,"file":source.file,"offset":offset}}});
        self.history
            .prepare(
                "native-b1",
                &json!({"identity":key["identity"],"attempt":key["attempt"],
            "original":{"author_id":7},"payload":{"frame":body}}),
            )
            .unwrap();
        let owning_episode = primary.then(|| {
            crate::services::tui_input::human_frame::history::v2::native::Episode {
                user_message_id: key["identity"]["primary"].as_u64().unwrap(),
                turn_nonce: format!("episode-{nonce}"),
                generation: 1,
                extra: Default::default(),
            }
        });
        let ticket = Ticket {
            key: key.into(),
            channel_id: self.binding.channel_id,
            source: Some(source),
            owning_episode,
            extra: Default::default(),
        };
        self.history.prepare_native("native-b1", &ticket).unwrap();
        ticket
    }
    pub(crate) fn append(&self, rows: &[Value]) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.binding.source.path)
            .unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    }
    fn settle_with_receipt(&self, ticket: &Ticket, row: &str) -> Vec<Evidence> {
        let ns = "native-b1";
        let projection = self.reopen();
        let registrations = self.history.native_classification_registrations().unwrap();
        let receipts = projection.receipts(&registrations);
        let receipt = receipts
            .iter()
            .find(|r| r.identity() == (ns, ticket))
            .expect("the executed input has a receipt");
        let (kind, found, range, hash) = receipt.record();
        assert_eq!(found, row);
        self.history
            .try_native_receipt(
                ns,
                ticket,
                (kind, found, range, projection.through(), hash),
                &registrations_fingerprint(&registrations).unwrap(),
            )
            .unwrap();
        let registrations = self.history.native_classification_registrations().unwrap();
        projection
            .analyze_for_settlement(&registrations, None)
            .unwrap()
            .evidence
    }
    fn reopen(&self) -> Projection {
        let bytes = std::fs::read(&self.binding.source.path).unwrap();
        let hash = hex::encode(sha2::Sha256::digest(&bytes));
        let (_, projection) =
            Projection::reopen(self.binding.clone(), bytes.len() as u64, &hash).unwrap();
        projection.unwrap()
    }
    fn read(&self) -> Vec<Evidence> {
        let mut facts = InputFacts::open(self.binding.clone()).unwrap();
        facts.observe_native().unwrap();
        facts.poll(u64::MAX).unwrap();
        let registrations = self.history.native_evidence_registrations().unwrap();
        let expected = facts.native_evidence(&registrations).unwrap();
        assert_eq!(
            self.reopen().evidence(&registrations).unwrap(),
            expected,
            "independent B1 batch oracle"
        );
        expected
    }
}
pub(crate) fn queue(operation: &str, body: &str) -> Value {
    json!({"type":"queue-operation","operation":operation,"content":body})
}
pub(crate) fn user(id: &str, body: &str) -> Value {
    json!({"type":"user","uuid":id,"sessionId":"parent","message":{"content":body}})
}
pub(crate) fn close() -> Value {
    json!({"type":"system","subtype":"turn_duration"})
}
fn command(id: &str, body: &str) -> Value {
    json!({"type":"attachment","uuid":id,"attachment":{"type":"queued_command","prompt":body,"commandMode":"prompt","origin":{"kind":"human"}}})
}
fn absorbed(body: &str) -> Value {
    let mut row = queue("remove", body);
    row["reason"] = json!("absorbed_mid_turn");
    row
}

#[test]
fn native_8148_b2_known_receipt_rejects_the_first_foreign_row() {
    let f = Fixture::new();
    let ticket = f.register("receipt", "same");
    f.append(&[
        queue("enqueue", "same"),
        queue("dequeue", ""),
        user("one", "same"),
        close(),
    ]);
    assert_eq!(
        f.history.receipt(
            "native-b1",
            &ticket.key,
            (&f.binding.source.path, 0, "user", Some("two"), "same")
        ),
        Some(true)
    );
    assert!(
        f.read().is_empty(),
        "the first close cannot override the registered receipt"
    );
    f.append(&[user("two", "same"), close()]);
    let proof = f.read();
    assert_eq!(proof.len(), 1);
    assert_eq!(
        proof[0].run.as_ref().unwrap().native_id.as_deref(),
        Some("two")
    );
    assert_eq!(proof[0].disposition, Disposition::Executed);
}

impl Fixture {
    fn analysis(&self) -> Analysis {
        let mut facts = InputFacts::open(self.binding.clone()).unwrap();
        facts.observe_native().unwrap();
        facts.poll(u64::MAX).unwrap();
        let registrations = self.history.native_classification_registrations().unwrap();
        let expected = analyze_batch(
            &self.binding,
            facts.native_records.as_ref().unwrap(),
            &registrations,
            facts.observation_progress().0,
        )
        .unwrap();
        let actual = self.reopen().analyze(&registrations).unwrap();
        assert_eq!(actual, expected, "B1 batch and compact barrier must agree");
        actual
    }
    pub(crate) fn receipt(&self, ticket: &Ticket, row: &str, body: &str) {
        assert_eq!(
            self.history.receipt(
                "native-b1",
                &ticket.key,
                (&self.binding.source.path, 0, "user", Some(row), body)
            ),
            Some(true)
        );
    }
}

pub(crate) mod terminal_tests;

fn unanswered_input_then_notification(f: &Fixture) {
    let own = f.register_as("own", "first", true);
    f.receipt(&own, "u1", "first");
    let body = "<task-notification>done</task-notification>";
    let mut note = user("note", body);
    note["origin"] = json!({"kind":"task-notification"});
    f.append(&[
        user("u1", "first"),
        queue("enqueue", body),
        queue("dequeue", ""),
        note,
    ]);
}

#[test]
fn a_notification_turn_never_completes_an_unanswered_input() {
    let reply = json!({"type":"assistant","uuid":"answer","sessionId":"parent","apiBlockIndex":0,
        "message":{"id":"reply","stop_reason":"end_turn","content":[{"type":"text","text":"task done"}]}});
    let refused = Fixture::new();
    unanswered_input_then_notification(&refused);
    refused.append(&[api_refusal()]);
    let waiting = refused.analysis();
    assert!(waiting.evidence.is_empty() && waiting.barriers.is_empty());
    refused.append(&[reply.clone(), close()]);
    let resumed = refused.analysis();
    assert_eq!(resumed.evidence.len(), 1);
    assert_eq!(resumed.evidence[0].disposition, Disposition::Executed);

    drop(refused);
    let f = Fixture::new();
    unanswered_input_then_notification(&f);
    f.append(&[reply, close()]);
    f.analysis();
    let registrations = f.history.native_evidence_registrations().unwrap();
    let found = f.reopen().evidence(&registrations).unwrap();
    let kinds: Vec<_> = found.iter().map(|e| &e.disposition).collect();
    assert_eq!(kinds, [&Disposition::Cancelled]);
}

#[test]
fn an_unanswered_notification_leaves_the_input_before_it_waiting() {
    let f = Fixture::new();
    unanswered_input_then_notification(&f);
    let waiting = f.analysis();
    assert!(waiting.evidence.is_empty() && waiting.barriers.is_empty());
}

#[test]
fn native_8487_an_enqueue_without_content_keeps_its_fifo_slot_for_a_later_absorption() {
    let f = Fixture::new();
    let ticket = f.register("absorbed", "busy paste");
    f.append(&[
        queue("enqueue", "earlier"),
        queue("dequeue", ""),
        json!({"type":"queue-operation","operation":"enqueue","sessionId":"parent"}),
        user("u1", "earlier"),
        close(),
        queue("dequeue", ""),
        user("u2", "slot turn"),
        queue("enqueue", "busy paste"),
        absorbed("busy paste"),
        command("c1", "busy paste"),
        close(),
    ]);
    let proof = f.read();
    let found = proof.iter().find(|p| p.ticket == ticket).unwrap();
    assert_eq!(found.disposition, Disposition::Executed);
    assert_eq!(found.run.as_ref().unwrap().native_id.as_deref(), Some("u2"));
}

#[test]
fn native_8487_an_adjacent_unique_prompt_retires_only_the_missed_prefix() {
    let f = Fixture::new();
    let stale = f.register_as("stale", "lost", true);
    let actual = f.register("actual", "answer this");
    f.append(&[
        queue("enqueue", "lost"),
        queue("enqueue", "answer this"),
        queue("dequeue", ""),
    ]);
    let registrations = f.history.native_classification_registrations().unwrap();
    assert!(f.reopen().evidence(&registrations).unwrap().is_empty());
    f.append(&[user("right", "answer this"), close()]);
    let projection = f.reopen();
    let mut foreign = registrations.clone();
    let bound = foreign.iter_mut().find(|r| r.ticket == actual).unwrap();
    std::sync::Arc::make_mut(bound)
        .receipts
        .push("elsewhere".into());
    assert!(projection.evidence(&foreign).unwrap().is_empty());
    let receipts = projection.receipts(&registrations);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].identity().1, &actual);
    assert_eq!(receipts[0].record().1, "right");
    f.receipt(&actual, "right", "answer this");
    let results = f.read();
    assert_eq!(results.len(), 2);
    let stale = results.iter().find(|e| e.ticket == stale).unwrap();
    let actual = results.iter().find(|e| e.ticket == actual).unwrap();
    assert_eq!(stale.disposition, Disposition::WithdrawnNotExecuted);
    assert!(stale.run.is_none());
    assert_eq!(actual.disposition, Disposition::Executed);
    assert_eq!(actual.membership_row.as_deref(), Some("right"));
}

#[test]
fn native_9054_fifo_terminal_boundary() {
    const NS: &str = "native-b1";
    let dequeue = || queue("dequeue", "");
    let enqueue = || queue("enqueue", "second");
    let prompt = || user("b", "second");
    let empty = json!({"type":"queue-operation","operation":"enqueue"});
    for (case, first, rows, expected) in [
        (
            "anonymous",
            "first",
            vec![dequeue(), prompt(), close()],
            Some(("user", "b")),
        ),
        (
            "joined command",
            "first",
            vec![
                dequeue(),
                user("other", "external"),
                command("b", "second"),
                close(),
            ],
            Some(("command", "other")),
        ),
        (
            "empty head",
            "first",
            vec![empty.clone(), enqueue(), dequeue(), prompt(), close()],
            None,
        ),
        (
            "two identical queued bodies behind another head",
            "first",
            vec![
                queue("enqueue", "first"),
                enqueue(),
                enqueue(),
                dequeue(),
                prompt(),
                close(),
            ],
            None,
        ),
        (
            "class hash without an exact body",
            "first",
            vec![
                queue("enqueue", "first"),
                queue("enqueue", " second "),
                dequeue(),
                prompt(),
                close(),
            ],
            None,
        ),
        (
            "unconfirmed nonadjacent head",
            "first",
            vec![
                queue("enqueue", "first"),
                enqueue(),
                dequeue(),
                json!({"type":"progress"}),
                prompt(),
                close(),
            ],
            Some(("user", "b")),
        ),
        (
            "unknown input dequeued before the previous turn closed",
            "first",
            vec![
                user("a", "earlier"),
                empty.clone(),
                dequeue(),
                close(),
                enqueue(),
                prompt(),
                close(),
                queue("enqueue", "later"),
                dequeue(),
                user("c", "later"),
                close(),
            ],
            None,
        ),
        (
            "missing dequeue for an anonymous input",
            "first",
            vec![
                empty.clone(),
                user("a", "earlier"),
                close(),
                enqueue(),
                dequeue(),
                prompt(),
                close(),
                queue("enqueue", "later"),
                dequeue(),
                user("c", "later"),
                close(),
            ],
            None,
        ),
        (
            "second dequeue",
            "first",
            vec![empty, enqueue(), dequeue(), dequeue(), prompt(), close()],
            Some(("user", "b")),
        ),
        (
            "unresolved twin",
            "second",
            vec![enqueue(), dequeue(), prompt(), close()],
            None,
        ),
        (
            "unrelated opener",
            "first",
            vec![enqueue(), dequeue(), user("other", "external"), close()],
            None,
        ),
    ] {
        let f = Fixture::new();
        let primary = f.register_as("primary", first, true);
        let observe = f.register("observe", "second");
        f.history.note_native_any_key(NS, &observe).unwrap();
        let before = f.history.native_settlement(NS, &primary).unwrap();
        f.append(&rows);
        let projection = f.reopen();
        let registrations = f.history.native_classification_registrations().unwrap();
        let analysis = projection
            .analyze_for_settlement(&registrations, None)
            .unwrap();
        assert!(analysis.evidence.is_empty(), "{case}: {analysis:?}");
        let candidates = projection.receipts(&registrations);
        let Some((kind, opener)) = expected else {
            assert!(candidates.is_empty(), "{case}: {candidates:?}");
            continue;
        };
        let [candidate] = candidates.as_slice() else {
            panic!("{case}: {candidates:?}")
        };
        assert_eq!(candidate.identity(), (NS, &observe));
        let (actual, row, range, hash) = candidate.record();
        assert_eq!((actual, row), (kind, "b"));
        let stamp = registrations_fingerprint(&registrations).unwrap();
        f.history
            .try_native_receipt(
                NS,
                &observe,
                (kind, row, range, projection.through(), hash),
                &stamp,
            )
            .unwrap();

        let history = Registry::at(f.root.path().join("frames.json"));
        let registrations = history.native_classification_registrations().unwrap();
        let projection = f.reopen();
        assert!(projection.receipts(&registrations).is_empty());
        let analysis = projection
            .analyze_for_settlement(&registrations, None)
            .unwrap();
        let [e] = analysis.evidence.as_slice() else {
            panic!("{case}: {analysis:?}")
        };
        assert_eq!(
            (&e.ticket, &e.disposition),
            (&observe, &Disposition::Executed)
        );
        assert_eq!(e.run.as_ref().unwrap().native_id.as_deref(), Some(opener));
        assert_eq!(
            (e.membership_row.as_deref(), e.membership_range),
            (Some(row), Some(range))
        );
        let outcome = serde_json::from_value(
            json!({"disposition":e.disposition,"range":e.range,"native_proof":e}),
        )
        .unwrap();
        let stamp = registrations_fingerprint(&registrations).unwrap();
        assert!(
            history
                .record_native_outcome_at_stamp(NS, &e.ticket, &outcome, &stamp)
                .unwrap()
        );
        assert!(history.ack_native_cleanup(NS, &e.ticket, &outcome).unwrap());
        let reopened = Registry::at(f.root.path().join("frames.json"));
        assert!(!reopened.ack_native_cleanup(NS, &observe, &outcome).unwrap());
        assert_eq!(reopened.native_settlement(NS, &primary).unwrap(), before);
        let current = reopened.native_classification_registrations().unwrap();
        assert!(
            f.reopen()
                .analyze_for_settlement(&current, None)
                .unwrap()
                .evidence
                .is_empty()
        );
    }
}

#[test]
fn codex_consumption_needs_the_matching_named_close_after_restart() {
    let mut f = Fixture::new();
    f.binding.provider = ShadowProvider::Codex;
    let a = f.register_message("a", "nonce-a same", false, 0, 1_585_470_000_000_000_005);
    let b = f.register_as("b", "nonce-b same", true);
    let event =
        |kind: &str, turn: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}});
    let prompt = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    let mut first = prompt("nonce-a same");
    first["payload"]["internal_chat_message_metadata_passthrough"] = json!({"turn_id":"one"});
    f.append(&[
        json!({"type":"session_meta","payload":{"id":"parent"}}),
        event("task_started", "one"),
        first,
        event("task_complete", "other"),
    ]);
    let registrations = || f.history.native_evidence_registrations().unwrap();
    let first = f.reopen().receipts(&registrations());
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].identity().1, &a);
    f.receipt(&a, first[0].record().1, "nonce-a same");
    assert!(
        f.reopen()
            .analyze_for_settlement(&registrations(), None)
            .unwrap()
            .evidence
            .is_empty()
    );
    f.append(&[event("task_complete","one"),event("task_started","two"),prompt("nonce-b same"),
        json!({"type":"event_msg","payload":{"type":"user_message","turn_id":"two","message":"nonce-b same"}})]);
    assert!(f.reopen().receipts(&registrations()).is_empty());
    f.append(&[json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"two","item":{"type":"UserMessage","content":[{"text":"nonce-b same"}]}}}),event("turn_aborted","two")]);
    let second = f.reopen().receipts(&registrations());
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].identity().1, &b);
    assert!(!second[0].joined);
    f.receipt(&b, second[0].record().1, "nonce-b same");
    let result = f
        .reopen()
        .analyze_for_settlement(&registrations(), None)
        .unwrap()
        .evidence;
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].ticket, a);
    assert_eq!(result[0].disposition, Disposition::Executed);

    assert_eq!(result[1].ticket, b);
    assert_eq!(result[1].disposition, Disposition::Cancelled);
    let answers: Vec<_> = f
        .reopen()
        .memberships(&registrations())
        .unwrap()
        .iter()
        .flat_map(|run| run.answers())
        .map(|s| (s.discord.unwrap().0, s.end))
        .collect();
    assert_eq!(answers, [(a.key.primary().unwrap(), result[0].range.1)]);
}

#[test]
fn a_message_taken_as_a_question_answer_settles_with_the_turn_it_joined() {
    let f = Fixture::new();
    let text = "[User: ann (ID: 7)] left";
    let ticket = f.register("answer", text);
    f.history.note_native_any_key("native-b1", &ticket).unwrap();
    f.append(&[
        user("u1", "which way should it go"),
        json!({"type":"user","uuid":"a1","sessionId":"parent",
            "message":{"content":[{"type":"tool_result","tool_use_id":"ask","content":"answered"}]},
            "toolUseResult":{"answers":{"Which way?":text}}}),
        close(),
    ]);
    let settled = f.settle_with_receipt(&ticket, "a1");
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].ticket, ticket);
    assert_eq!(settled[0].disposition, Disposition::Executed);
    let run = settled[0].run.as_ref().unwrap();
    assert_eq!(run.native_id.as_deref(), Some("u1"));
}

fn keyed_refusal(prompt: &str) -> Value {
    json!({"type":"system","subtype":"model_refusal_no_fallback","uuid":"stop",
        "sessionId":"parent","refusedUserMessageUuid":prompt})
}

fn api_refusal() -> Value {
    json!({"type":"assistant","isApiErrorMessage":true,"uuid":"api","sessionId":"parent",
        "message":{"stop_reason":"refusal","content":[{"type":"text","text":"blocked"}]}})
}

fn failed(code: &str) -> Value {
    json!({"type":"assistant","isApiErrorMessage":true,"error":code,"uuid":"error","sessionId":"parent",
        "message":{"id":"error","content":[{"type":"text","text":"API Error"}]}})
}

#[test]
fn a_failure_recorded_before_its_error_row_closes_the_turn_on_that_row() {
    use crate::services::tui_o::shadow::CapturedRecord;
    let f = Fixture::new();
    f.append(&[user("u1", "question")]);
    let mut live = f.reopen();
    let start = live.through();
    let line = failed("rate_limit").to_string().into_bytes();
    let end = start + line.len() as u64 + 1;
    live.install_failures(vec![start]);
    assert!(!live.idle(), "the error row is not captured yet");
    live.append(&CapturedRecord { start, end, line }).unwrap();
    assert!(live.idle());
}

#[test]
fn a_late_failure_closes_its_own_turn_and_leaves_the_next_one_open() {
    let f = Fixture::new();
    f.append(&[user("u1", "first")]);
    let first = f.reopen().through();
    f.append(&[failed("rate_limit")]);
    let first_end = f.reopen().through();
    f.append(&[user("u2", "second"), failed("authentication_failed")]);
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let mut live = f.reopen();
    live.install_failures(vec![first]);
    let reopened = Projection::reopen_with_failures(
        f.binding.clone(),
        bytes.len() as u64,
        &hex::encode(sha2::Sha256::digest(&bytes)),
        vec![first],
    );
    for (case, projection) in [("live", live), ("reopened", reopened.unwrap().1.unwrap())] {
        assert_eq!(projection.closed_through(), first_end, "{case}");
        assert!(!projection.idle(), "{case}: the second turn has no end yet");
    }
}

#[test]
fn an_error_row_of_another_session_ends_no_turn() {
    let f = Fixture::new();
    f.append(&[user("u1", "first")]);
    let start = f.reopen().through();
    let mut foreign = failed("rate_limit");
    foreign["sessionId"] = json!("foreign");
    f.append(&[foreign]);
    let mut facts = InputFacts::open(f.binding.clone()).unwrap();
    facts.failed_openers.push(start);
    facts.poll(u64::MAX).unwrap();
    assert!(facts.open_window().is_some());
}

#[test]
fn a_failed_turn_never_reads_as_executed() {
    let f = Fixture::new();
    let own = f.register_as("own", "first", true);
    f.receipt(&own, "u1", "first");
    f.append(&[user("u1", "first")]);
    let start = f.reopen().through();
    f.append(&[failed("authentication_failed")]);
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let registrations = f.history.native_evidence_registrations().unwrap();
    let hooked = Projection::reopen_with_failures(
        f.binding.clone(),
        bytes.len() as u64,
        &hex::encode(sha2::Sha256::digest(&bytes)),
        vec![start],
    );
    let hooked = hooked.unwrap().1.unwrap().evidence(&registrations).unwrap();
    f.append(&[close()]);
    let native = f.read();
    for (case, proof) in [("hook", hooked), ("native closer", native)] {
        assert_eq!(proof.len(), 1, "{case}");
        assert_ne!(proof[0].disposition, Disposition::Executed, "{case}");
        assert_ne!(proof[0].disposition, Disposition::Cancelled, "{case}");
    }
}

fn posted(f: &Fixture, rows: &[Value], version: u32) -> Vec<String> {
    use crate::services::tui_o::shadow::CapturedRecord;
    use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
    let mut deriver = UnitDeriver::new(f.binding.channel_id, ShadowProvider::Claude);
    let mut end = 0;
    rows.iter()
        .flat_map(|row| {
            let line = row.to_string().into_bytes();
            let start = end;
            end = start + line.len() as u64 + 1;
            deriver.derive_with_version(&CapturedRecord { start, end, line }, version)
        })
        .filter_map(|item| match item {
            Derived::Piece(piece) => Some(piece.unit_key.native_key),
            _ => None,
        })
        .collect()
}

#[test]
fn a_refused_prompt_leaves_the_joined_prompt_to_complete() {
    use crate::services::provider::ProviderKind::Claude;
    use crate::services::tui_o::shadow::IDENTITY_VERSION;
    use crate::services::tui_turn_state::jsonl_completion_scan_idle;

    let f = Fixture::new();
    let first = f.register_as("refused", "first", true);
    let joined = f.register("joined", "second");
    f.receipt(&first, "u1", "first");
    f.receipt(&joined, "u2", "second");
    let mut rows = vec![
        user("u1", "first"),
        user("u2", "second"),
        keyed_refusal("u1"),
        api_refusal(),
    ];
    f.append(&rows);
    let registrations = f.history.native_evidence_registrations().unwrap();
    let refused = f.reopen().evidence(&registrations).unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].ticket, first);
    assert_eq!(refused[0].disposition, Disposition::Cancelled);
    let path = &f.binding.source.path;
    assert!(!jsonl_completion_scan_idle(&Claude, path));

    let reply = json!({"type":"assistant","uuid":"answer","sessionId":"parent","apiBlockIndex":0,
        "message":{"id":"reply","stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}});
    let rest = [reply, close()];
    f.append(&rest);
    rows.extend(rest);
    let settled = f.reopen().evidence(&registrations).unwrap();
    let disposition = |ticket: &Ticket| {
        let found = settled.iter().find(|evidence| evidence.ticket == *ticket);
        found.map(|evidence| &evidence.disposition)
    };
    assert_eq!(disposition(&first), Some(&Disposition::Cancelled));
    assert_eq!(disposition(&joined), Some(&Disposition::Executed));
    assert!(jsonl_completion_scan_idle(&Claude, path));
    assert_eq!(
        posted(&f, &rows, IDENTITY_VERSION),
        ["u1#safety_classifier", "reply:0"]
    );
}

#[test]
fn an_api_refusal_alone_closes_its_turn_with_one_notice() {
    use crate::services::provider::ProviderKind::Claude;
    use crate::services::tui_o::shadow::{IDENTITY_VERSION, SAFETY_REFUSAL_VERSION};
    use crate::services::tui_turn_state::jsonl_completion_scan_idle;

    let f = Fixture::new();
    let ticket = f.register("api-refused", "first");
    f.receipt(&ticket, "u1", "first");
    let rows = [user("u1", "first"), api_refusal()];
    f.append(&rows);
    let evidence = f.read();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].disposition, Disposition::Cancelled);
    assert!(jsonl_completion_scan_idle(&Claude, &f.binding.source.path));
    assert_eq!(
        posted(&f, &rows, IDENTITY_VERSION),
        ["u1#safety_classifier"]
    );
    assert_eq!(posted(&f, &rows, SAFETY_REFUSAL_VERSION - 1), ["api"]);
}

#[test]
fn consecutive_refusals_settle_both_joined_prompts() {
    use crate::services::tui_o::shadow::IDENTITY_VERSION;
    use crate::services::tui_o::writer::input_facts::TurnState;

    let f = Fixture::new();
    let first = f.register_as("refused", "first", true);
    let joined = f.register("joined", "second");
    f.receipt(&first, "u1", "first");
    f.receipt(&joined, "u2", "second");
    let mut second_stop = keyed_refusal("u2");
    second_stop["uuid"] = json!("stop2");
    let mut second_api = api_refusal();
    second_api["uuid"] = json!("api2");
    let rows = [
        user("u1", "first"),
        user("u2", "second"),
        keyed_refusal("u1"),
        api_refusal(),
        second_stop,
        second_api,
    ];
    let mut facts = InputFacts::open(f.binding.clone()).unwrap();
    f.append(&rows[..4]);
    let pending = facts.poll(u64::MAX).unwrap().state;
    f.append(&rows[4..]);
    let registrations = f.history.native_evidence_registrations().unwrap();
    let evidence = f.reopen().evidence(&registrations).unwrap();
    assert_eq!(evidence.len(), 2);
    for (ticket, id) in [(first, "u1"), (joined, "u2")] {
        let result = evidence.iter().find(|item| item.ticket == ticket).unwrap();
        assert_eq!(result.disposition, Disposition::Cancelled);
        assert_eq!(result.membership_row.as_deref(), Some(id));
    }
    assert_eq!(
        pending,
        TurnState::Open {
            native_turn_id: Some("u2".into())
        }
    );
    assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Idle);
    assert_eq!(
        posted(&f, &rows, IDENTITY_VERSION),
        ["u1#safety_classifier", "u2#safety_classifier"]
    );
}

#[test]
fn native_8487_dequeue_preserves_receipted_execution() {
    for (closed, queued) in [(true, "first"), (false, "first"), (true, " first ")] {
        let f = Fixture::new();
        let first = f.register_as("first", "first", true);
        let second = f.register("second", "second");
        f.receipt(&first, "u1", "first");
        f.receipt(&second, "u2", "second");
        f.append(&[queue("enqueue", queued), user("u1", "first")]);
        if closed {
            f.append(&[close()]);
        }
        f.append(&[
            queue("enqueue", "second"),
            queue("dequeue", ""),
            user("u2", "second"),
        ]);
        assert!(
            !f.read().iter().any(|e| {
                e.ticket == first && e.disposition == Disposition::WithdrawnNotExecuted
            })
        );
        f.append(&[close()]);
        let results = f.read();
        let evidence = results.iter().find(|e| e.ticket == first).unwrap();
        assert_eq!(evidence.disposition, Disposition::Executed);
        assert_eq!(evidence.membership_row.as_deref(), Some("u1"));
    }
}

#[test]
fn native_8487_an_executed_front_input_is_not_withdrawn_without_a_receipt() {
    let f = Fixture::new();
    let first = f.register_as("first", "first", true);
    let second = f.register("second", "second");
    f.append(&[
        queue("enqueue", "first"),
        user("u1", "first"),
        close(),
        queue("enqueue", "second"),
        queue("dequeue", ""),
        user("u2", "second"),
        close(),
    ]);
    let results = f.read();
    for (ticket, row) in [(first, "u1"), (second, "u2")] {
        let evidence = results.iter().find(|e| e.ticket == ticket).unwrap();
        assert_eq!(evidence.disposition, Disposition::Executed);
        assert_eq!(evidence.membership_row.as_deref(), Some(row));
    }
}

#[test]
fn native_8487_an_unfinished_slot_does_not_hide_an_executed_input() {
    for (case, earlier) in [
        (
            "bookkeeping row after the dequeue",
            vec![
                queue("enqueue", "lost"),
                queue("enqueue", "first"),
                queue("dequeue", ""),
                json!({"type":"api-request-route"}),
            ],
        ),
        (
            "earlier enqueue without content",
            vec![
                json!({"type":"queue-operation","operation":"enqueue"}),
                queue("dequeue", ""),
                user("u0", "pasted"),
                close(),
                queue("enqueue", "first"),
            ],
        ),
        (
            "earlier input without an open ticket",
            vec![
                queue("enqueue", "typed"),
                user("u0", "typed"),
                close(),
                queue("enqueue", "first"),
            ],
        ),
    ] {
        let f = Fixture::new();
        let first = f.register_as("first", "first", true);
        let second = f.register("second", "second");
        f.append(&earlier);
        f.append(&[
            user("u1", "first"),
            close(),
            queue("enqueue", "second"),
            queue("dequeue", ""),
            user("u2", "second"),
            close(),
        ]);
        let results = f.read();
        for (ticket, row) in [(first, "u1"), (second, "u2")] {
            let evidence = results.iter().find(|e| e.ticket == ticket).unwrap();
            assert_eq!(evidence.disposition, Disposition::Executed, "{case}");
            assert_eq!(evidence.membership_row.as_deref(), Some(row), "{case}");
        }
    }
}

#[test]
fn native_8487_dequeue_preserves_execution_before_late_enqueue() {
    let f = Fixture::new();
    let first = f.register_as("first", "first", true);
    f.register("second", "second");
    f.append(&[
        user("u1", "first"),
        close(),
        queue("enqueue", "first"),
        queue("enqueue", "second"),
        queue("dequeue", ""),
        user("u2", "second"),
        close(),
    ]);
    let results = f.read();
    let evidence = results.iter().find(|e| e.ticket == first).unwrap();
    assert_eq!(evidence.disposition, Disposition::Executed);
    assert_eq!(evidence.membership_row.as_deref(), Some("u1"));
}

#[test]
fn native_8487_rejected_prompt_keeps_the_next_ticket_queued() {
    let f = Fixture::new();
    let first = f.register_as("first", "first", true);
    let second = f.register("second", "second");
    f.receipt(&first, "u1", "first");
    f.append(&[
        queue("enqueue", "first"),
        queue("enqueue", "second"),
        user("foreign", "first"),
        close(),
        queue("dequeue", ""),
        user("other", "external"),
        close(),
        user("u2", "second"),
        close(),
    ]);
    let results = f.read();
    let evidence = results.iter().find(|e| e.ticket == second).unwrap();
    assert_eq!(evidence.disposition, Disposition::Executed);
    assert_eq!(evidence.membership_row.as_deref(), Some("u2"));
}

#[test]
fn native_8487_the_same_text_sent_twice_in_one_turn_settles_both() {
    let f = Fixture::new();
    let first = f.register_as("first", "again", true);
    f.append(&[user("u1", "again")]);
    f.receipt(&first, "u1", "again");
    let offset = std::fs::metadata(&f.binding.source.path).unwrap().len();
    let second = f.register_from("second", "again", false, offset);
    f.history.note_native_any_key("native-b1", &second).unwrap();
    f.append(&[user("u2", "again"), close()]);
    let settled = f.settle_with_receipt(&second, "u2");
    for (ticket, row) in [(first, "u1"), (second, "u2")] {
        let evidence = settled.iter().find(|e| e.ticket == ticket).unwrap();
        assert_eq!(evidence.disposition, Disposition::Executed);
        assert_eq!(evidence.membership_row.as_deref(), Some(row));
    }
}

#[test]
fn native_8487_same_text_after_barrier_settles_the_new_ticket() {
    let f = Fixture::new();
    f.append(&[user("u0", "start")]);
    let offset = std::fs::metadata(&f.binding.source.path).unwrap().len();
    let first = f.register_from("first", "again", false, offset);
    f.history.note_native_any_key("native-b1", &first).unwrap();
    f.append(&[user("u1", "again")]);
    f.settle_with_receipt(&first, "u1");

    f.append(&[user("ext", "manual"), close()]);
    let registrations = f.history.native_classification_registrations().unwrap();
    let analysis = f
        .reopen()
        .analyze_for_settlement(&registrations, None)
        .unwrap();
    let barrier = analysis
        .barriers
        .iter()
        .find(|b| b.ticket == first)
        .unwrap();
    assert!(f.history.record_native_barrier(barrier).unwrap());

    let offset = std::fs::metadata(&f.binding.source.path).unwrap().len();
    let second = f.register_from("second", "again", false, offset);
    f.history.note_native_any_key("native-b1", &second).unwrap();
    f.append(&[user("u2", "again"), close()]);
    let settled = f.settle_with_receipt(&second, "u2");
    let evidence = settled.iter().find(|e| e.ticket == second).unwrap();
    assert_eq!(evidence.disposition, Disposition::Executed);
    assert_eq!(evidence.membership_row.as_deref(), Some("u2"));
}
