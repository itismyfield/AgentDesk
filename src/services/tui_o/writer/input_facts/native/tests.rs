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
            offset: 0,
            binding_watermark: None,
        };
        let message_id = 8000000000000814811_u64 + u64::from(primary);
        let key = json!({"identity":{"primary":message_id,"sources":[{"message_id":message_id,"queued_generation":1}]},
            "attempt":{"nonce":nonce,"provider":provider,"target":source.target,
                "source":{"kind":"existing","session_id":"parent","transcript":source.transcript,"file":source.file,"offset":0}}});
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
            key,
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
            "unconfirmed head",
            "first",
            vec![
                queue("enqueue", "first"),
                enqueue(),
                dequeue(),
                prompt(),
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
fn closed_episode_keeps_a_single_merged_run_and_rejects_new_or_pending_work() {
    let f = Fixture::new();
    let path = &f.binding.source.path;
    let timestamp = "2026-12-15T08:41:55Z";
    let submitted = chrono::DateTime::parse_from_rfc3339(timestamp)
        .unwrap()
        .with_timezone(&chrono::Utc);
    let prompt =
        |id: &str| json!({"type":"user","uuid":id,"timestamp":timestamp,"message":{"content":id}});
    let answer = json!({
        "type":"assistant","uuid":"reply","apiBlockIndex":0,
        "message":{"id":"reply","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}
    });
    let duration = json!({"type":"system","subtype":"turn_duration","durationMs":23});
    let summary =
        json!({"type":"system","subtype":"stop_hook_summary","preventedContinuation":false});
    let merged = [prompt("F1"), prompt("F2"), prompt("F3"), answer, summary];
    let file = (f.binding.source.dev, f.binding.source.ino);
    let range = |start| {
        closed_episode(
            path,
            "parent",
            file,
            start,
            std::fs::metadata(path).unwrap().len(),
            submitted,
        )
    };
    f.append(&[json!({"type":"system","subtype":"metadata"})]);
    let start = std::fs::metadata(path).unwrap().len();
    f.append(&merged[..3]);
    let open = std::fs::metadata(path).unwrap().len();
    assert_eq!(
        range(start),
        Some((start, false)),
        "open run returns to the legacy observer"
    );
    f.append(&merged[3..4]);
    assert_eq!(
        range(start),
        None,
        "an end_turn without its closing record is not known"
    );
    f.append(&merged[4..]);
    assert_eq!(
        range(start),
        Some((start, false)),
        "stop-hook metadata cannot prove this episode closed"
    );
    f.append(std::slice::from_ref(&duration));
    let closed = std::fs::metadata(path).unwrap().len();
    assert_eq!(range(start), Some((start, true)));
    assert_eq!(range(start - 1), None, "start cannot split a line");
    for late in [
        prompt("another-run"),
        duration.clone(),
        json!({"type":"queue-operation","operation":"enqueue","content":"unprocessed"}),
    ] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(closed)
            .unwrap();
        f.append(&[late]);
        assert_eq!(range(start), None);
    }
    for alternate in [
        json!({"type":"user","uuid":"interrupt","message":{"content":"[Request interrupted by user]"}}),
        json!({"type":"assistant","uuid":"api-error","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"temporary provider error"}]}}),
        json!({"type":"system","subtype":"stop_hook_summary","preventedContinuation":true}),
        json!({"type":"result","subtype":"success"}),
    ] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(open)
            .unwrap();
        f.append(&[alternate]);
        assert_eq!(range(start), Some((start, false)));
        f.append(&[prompt("different-episode")]);
        assert_eq!(range(start), None);
    }
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(open)
        .unwrap();
    f.append(&[
        json!({"type":"system","subtype":"stop_hook_summary","preventedContinuation":"unknown"}),
    ]);
    assert_eq!(range(start), None);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(open)
        .unwrap();
    f.append(&merged[3..]);
    f.append(&[duration]);
    assert_eq!(range(start), Some((start, true)));
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"{")
        .unwrap();
    assert_eq!(range(start), None);
}

#[test]
fn codex_consumption_needs_the_matching_named_close_after_restart() {
    let mut f = Fixture::new();
    f.binding.provider = ShadowProvider::Codex;
    let a = f.register("a", "nonce-a same");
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
}

#[test]
fn joined_prompt_survives_paired_classifier_refusal_and_completes() {
    use crate::services::tui_o::shadow::CapturedRecord;
    use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};

    let f = Fixture::new();
    let first = f.register_as("first-refusal", "first", true);
    let joined = f.register("joined-survives", "joined");
    f.receipt(&first, "u1", "first");
    f.receipt(&joined, "u2", "joined");
    let system = json!({"type":"system","subtype":"model_refusal_no_fallback",
        "uuid":"s1","sessionId":"parent","refusedUserMessageUuid":"u1"});
    let api = json!({"type":"assistant","isApiErrorMessage":true,"uuid":"a1","sessionId":"parent",
        "message":{"stop_reason":"refusal","content":[{"type":"text","text":"blocked"}]}});
    f.append(&[
        user("u1", "first"),
        user("u2", "joined"),
        system.clone(),
        api.clone(),
    ]);

    let registrations = f.history.native_evidence_registrations().unwrap();
    let evidence = f.reopen().evidence(&registrations).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].ticket, first);
    assert_eq!(evidence[0].disposition, Disposition::Cancelled);
    assert!(evidence[0].matches_classifier_closer(format!("{system}\n").as_bytes()));

    let mut facts = InputFacts::open(f.binding.clone()).unwrap();
    assert!(matches!(
        facts.poll(u64::MAX).unwrap().state,
        super::super::TurnState::Open { .. }
    ));
    let reply = json!({"type":"assistant","uuid":"u2-reply","sessionId":"parent","apiBlockIndex":0,
        "message":{"id":"reply","stop_reason":"end_turn","content":[{"type":"text","text":"joined answer"}]}});
    f.append(&[reply.clone(), close()]);
    let evidence = f.reopen().evidence(&registrations).unwrap();
    let executed = evidence.iter().find(|row| row.ticket == joined).unwrap();
    assert_eq!(executed.disposition, Disposition::Executed);
    assert_eq!(
        facts.poll(u64::MAX).unwrap().state,
        super::super::TurnState::Idle
    );

    let mut deriver = UnitDeriver::new(f.binding.channel_id, ShadowProvider::Claude);
    deriver.enter_source(&f.binding.source);
    let mut offset = 0;
    let pieces: Vec<_> = [
        user("u1", "first"),
        user("u2", "joined"),
        system,
        api.clone(),
        api,
        reply,
        close(),
    ]
    .into_iter()
    .flat_map(|value| {
        let line = value.to_string().into_bytes();
        let record = CapturedRecord {
            start: offset,
            end: offset + line.len() as u64 + 1,
            line,
        };
        offset = record.end;
        deriver.derive(&record)
    })
    .filter_map(|item| match item {
        Derived::Piece(piece) => Some(piece.unit_key.native_key),
        _ => None,
    })
    .collect();
    assert_eq!(pieces, ["u1#safety_classifier", "reply:0"]);
}

#[test]
fn standalone_classifier_api_refusal_has_evidence_and_is_not_an_assistant_in_v13() {
    use crate::services::tui_o::shadow::IDENTITY_VERSION;
    use crate::services::tui_o::shadow::identity::{
        RecordFact, UnitContent, classify_with_version,
    };

    let f = Fixture::new();
    let ticket = f.register("api-refusal", "prompt");
    f.receipt(&ticket, "u1", "prompt");
    let api = json!({"type":"assistant","isApiErrorMessage":true,"uuid":"a1","sessionId":"parent",
        "message":{"stop_reason":"refusal","content":[{"type":"text","text":"blocked"}]}});
    f.append(&[user("u1", "prompt"), api.clone()]);
    let registrations = f.history.native_evidence_registrations().unwrap();
    let evidence = f.reopen().evidence(&registrations).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].ticket, ticket);
    assert_eq!(evidence[0].disposition, Disposition::Cancelled);
    assert!(evidence[0].matches_classifier_closer(format!("{api}\n").as_bytes()));
    let modern = classify_with_version(ShadowProvider::Claude, &api, IDENTITY_VERSION);
    assert!(matches!(
        modern.as_slice(),
        [RecordFact::Unit(
            _,
            _,
            UnitContent::Excluded("safety_classifier_refusal")
        )]
    ));
    let old = classify_with_version(ShadowProvider::Claude, &api, 12);
    assert!(
        matches!(old.as_slice(), [RecordFact::Assistant, RecordFact::Unit(_, _, UnitContent::Payload(text))] if text == "blocked")
    );
}
