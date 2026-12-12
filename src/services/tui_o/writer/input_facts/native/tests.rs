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
        let source = Source {
            target: json!({"host":"herdr","owner":"fixture","execution_nonce":"birth-1"}),
            provider: "claude".into(),
            session_id: "parent".into(),
            transcript: self.binding.source.path.clone(),
            file: [self.binding.source.dev, self.binding.source.ino],
            offset: 0,
            binding_watermark: None,
        };
        let key = json!({"identity":{"primary":8000000000000814811_u64,"sources":[{"message_id":8000000000000814811_u64,"queued_generation":1}]},
            "attempt":{"nonce":nonce,"provider":"claude","target":source.target,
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
    fn read(&self) -> Vec<Evidence> {
        let mut facts = InputFacts::open(self.binding.clone()).unwrap();
        facts.observe_native().unwrap();
        facts.poll(u64::MAX).unwrap();
        let registrations = self.history.native_evidence_registrations().unwrap();
        let expected = facts.native_evidence(&registrations).unwrap();
        let bytes = std::fs::read(&self.binding.source.path).unwrap();
        let hash = hex::encode(sha2::Sha256::digest(&bytes));
        let (_, projection) =
            Projection::reopen(self.binding.clone(), bytes.len() as u64, &hash).unwrap();
        assert_eq!(
            projection.unwrap().evidence(&registrations).unwrap(),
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

#[test]
fn native_8471_replay_reports_projection_bytes() {
    use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource};

    let fixtures: [(&str, &[u8]); 2] = [
        (
            "claude-2.1.281.jsonl",
            include_bytes!("../../../../../../tests/fixtures/tui_input/claude-2.1.281.jsonl"),
        ),
        (
            "claude-2.1.283.jsonl",
            include_bytes!("../../../../../../tests/fixtures/tui_input/claude-2.1.283.jsonl"),
        ),
    ];
    for (fixture, bytes) in fixtures {
        let mut f = Fixture::new();
        let prefix = bytes.iter().position(|&byte| byte == b'\n').unwrap() + 1;
        let first: Value = serde_json::from_slice(&bytes[..prefix]).unwrap();
        f.binding.source.session_id = first["sessionId"].as_str().unwrap().to_owned();
        std::fs::write(&f.binding.source.path, bytes).unwrap();
        let hash = hex::encode(sha2::Sha256::digest(&bytes[..prefix]));
        let (mut capture, projection) =
            Projection::reopen(f.binding.clone(), prefix as u64, &hash).unwrap();
        let mut projection = projection.unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(u64::MAX) else {
            panic!("could not replay {fixture}");
        };
        for record in &batch.records {
            projection.append(record).unwrap();
        }
        let size_old = projection.legacy_bytes();
        let (facts, size_new) = projection.size();
        eprintln!(
            "I8471_PROJECTION_BYTES fixture={fixture} facts={facts} size_old={size_old} size_new={size_new}"
        );
        assert!(size_new >= size_old);
    }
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
        let bytes = std::fs::read(&self.binding.source.path).unwrap();
        let (_, projection) = Projection::reopen(
            self.binding.clone(),
            bytes.len() as u64,
            &hex::encode(sha2::Sha256::digest(&bytes)),
        )
        .unwrap();
        let actual = projection.unwrap().analyze(&registrations).unwrap();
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
