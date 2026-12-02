use super::*;
use crate::services::tui_input::human_frame::history::v2::{Registry, Source};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use serde_json::json;
use sha2::Digest;
use std::io::Write;

pub(crate) struct Fixture {
    _runtime: crate::config::TestRuntimeRootGuard,
    _root: tempfile::TempDir,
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
            _runtime: runtime,
            _root: root,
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
        let ticket = Ticket {
            key,
            channel_id: self.binding.channel_id,
            source: Some(source),
            owning_episode: None,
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

#[test]
fn native_8148_projection_rejects_hash_torn_fifo_and_foreign_source_without_results() {
    for kind in ["hash", "torn", "fifo", "session", "sidechain", "invalid"] {
        let f = Fixture::new();
        f.register("reject", "one");
        let mut rows = vec![
            queue("enqueue", "one"),
            queue("dequeue", ""),
            user("one", "one"),
            close(),
        ];
        if kind == "fifo" {
            rows.remove(0);
        }
        if kind == "session" {
            rows[2]["sessionId"] = json!("other");
        }
        if kind == "sidechain" {
            rows[2]["isSidechain"] = json!(true);
        }
        f.append(&rows);
        if kind == "torn" || kind == "invalid" {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&f.binding.source.path)
                .unwrap();
            file.write_all(if kind == "torn" { b"{" } else { b"invalid\n" })
                .unwrap();
        }
        let bytes = std::fs::read(&f.binding.source.path).unwrap();
        let hash = if kind == "hash" {
            "wrong".into()
        } else {
            hex::encode(sha2::Sha256::digest(&bytes))
        };
        match Projection::reopen(f.binding.clone(), bytes.len() as u64, &hash) {
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::InvalidData),
            Ok((_, Err(_))) => assert_ne!(kind, "hash"),
            Ok((_, Ok(seed))) => assert!(
                seed.evidence(&f.history.native_evidence_registrations().unwrap())
                    .is_err(),
                "{kind}"
            ),
        }
    }
}
