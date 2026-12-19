#![cfg(unix)]

use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::store::spool::Cursor;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::owed::test_support::{Bindings, Port, Writer, owed_writer};
use crate::services::tui_o::writer::owed::tests::{Collector, kept};
use crate::services::tui_o::writer::owed::{OwedLog, reevaluate};
use sha2::{Digest, Sha256};
use std::io::Write;

struct Fixture {
    root: tempfile::TempDir,
    context: BindingContext,
    proof: ExecutionProofRef,
    episode: TurnEpisodeRef,
    writer: Writer,
    port: Arc<Port>,
    header_end: u64,
    checkpoint: SourceCheckpoint,
    /// The header-only cursor the store first keeps for the proven file.
    cursor: Cursor,
    floor: NativeSubmitFloor,
}

impl Fixture {
    fn new() -> Self {
        let mut fixture = Self::bare();
        fixture.store().init_codex_provenance().unwrap();
        fixture
    }

    /// No sidecar: boot completion must neither use nor create one.
    fn bare() -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.jsonl");
        let header = serde_json::json!({"type":"session_meta","payload":{"id":"native","cwd":root.path(),"source":"cli","originator":"codex-tui"}}).to_string() + "\n";
        std::fs::write(&path, &header).unwrap();
        let (dev, ino) = file_identity(&std::fs::metadata(&path).unwrap());
        let source = SourceId {
            session_id: "native".into(),
            path,
            dev,
            ino,
        };
        let proof = ExecutionProofRef {
            owner_runtime_root: root.path().display().to_string(),
            tmux_session: "test-pane".into(),
            execution_nonce: "a".repeat(32),
            proof_seq: 3,
            source,
        };
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: proof.execution_nonce.clone(),
            tmux_session: proof.tmux_session.clone(),
            channel_id: Some(7),
            owner_runtime_root: proof.owner_runtime_root.clone(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(root.path().into()),
            first_prompt_digest: None,
            source_policy: Some("verified".into()),
            resume_start: None,
        };
        let episode = TurnEpisodeRef {
            channel_id: 7,
            user_message_id: 9,
            request_owner_id: 11,
            turn_nonce: "original-turn".into(),
            native_turn_id: String::new(),
        };
        let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
            .unwrap()
            .unwrap();
        let era = o
            .begin_fixture_era(&[7], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    policy_parent: None,
                    channel,
                    sources: vec![],
                    initial_anchor: 1,
                    build_digest: "test".into(),
                    at: chrono::Utc::now(),
                })
            })
            .unwrap();
        let store = o.open_channel(&era, 7).unwrap().unwrap();
        let header_end = header.len() as u64;
        let checkpoint = SourceCheckpoint {
            through: header_end,
            prefix_hash: hex::encode(Sha256::digest(header.as_bytes())),
        };
        let cursor = Cursor {
            source: proof.source.clone(),
            captured_through: header_end,
            prefix_hash: checkpoint.prefix_hash.clone(),
            retired: false,
            transition_cleanup: None,
        };
        let floor = NativeSubmitFloor::capture_before_submit(&proof, &cursor).unwrap();
        let (writer, port) = owed_writer(store);
        Self {
            root,
            context,
            proof,
            episode,
            writer,
            port,
            header_end,
            checkpoint,
            cursor,
            floor,
        }
    }

    fn store(&mut self) -> &mut ChannelStore {
        self.writer.store()
    }

    fn spans(&mut self) -> Vec<CodexEpisodeSpan> {
        match self.store().codex_provenance() {
            Sidecar::Present(read) => read.spans().to_vec(),
            other => panic!("sidecar not present: {other:?}"),
        }
    }

    /// Owed work of a fresh resume over the retained spool, each origin read from the sidecar.
    fn collect(&mut self) -> OwedLog {
        let resumed = Collector::resumed(&mut self.writer, &Bindings::new());
        let mut log = kept(resumed, "resume").log;
        reevaluate(self.store(), &mut log.work).unwrap();
        log
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.proof.source.path).unwrap().len()
    }

    fn append(&self, value: serde_json::Value) -> (u64, u64) {
        let start = self.len();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.proof.source.path)
            .unwrap();
        writeln!(file, "{value}").unwrap();
        (start, self.len())
    }

    fn event(&self, kind: &str, id: &str) -> (u64, u64) {
        self.append(serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}}))
    }

    fn body(&self) {
        self.reply("recovered-body", "stored reply");
    }

    fn reply(&self, id: &str, text: &str) {
        self.append(serde_json::json!({"type":"response_item", "payload":{
            "type":"message", "role":"assistant", "id":id,
            "content":[{"type":"output_text", "text":text}]
        }}));
    }

    /// Spools the whole file under the cursor's first-stored identity.
    fn spool(&mut self) {
        let source = self.cursor.source.clone();
        self.store().attach_source(&source).unwrap();
        let empty = hex::encode(Sha256::digest(b""));
        let mut capture = SourceCapture::reopen(source, 0, &empty).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
            panic!("capture failed");
        };
        let prefix_hash = capture.prefix_hash();
        self.store().append_spool(&batch, &prefix_hash).unwrap();
    }

    fn row(&self) -> BootOwedRecord {
        BootOwedRecord::from_scanned_row(
            self.proof.clone(),
            self.episode.clone(),
            &self.floor,
            self.len(),
            42,
        )
        .unwrap()
    }

    fn complete(
        &mut self,
        row: Option<&BootOwedRecord>,
    ) -> Result<Option<CodexEpisodeSpan>, &'static str> {
        complete_boot_span(self.writer.store(), row, &self.context, &self.checkpoint)
    }
}

/// Issues the exact permit P4-2 would for `episode`, opens the gate and runs one actor pass.
async fn deliver_permitted(fixture: &mut Fixture, episodes: &[TurnEpisodeRef]) -> Vec<String> {
    use super::super::super::admission::{issue_for_tests, set_ready_for_tests};
    for episode in episodes {
        let nonce = Some(episode.turn_nonce.clone());
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(nonce));
        issue_for_tests(fixture.proof.clone(), episode.clone(), &token).unwrap();
    }
    set_ready_for_tests(7, true);
    let mut log = fixture.collect();
    crate::services::tui_o::writer::owed::deliver_owed(
        &mut fixture.writer,
        &mut log,
        |_| None,
        |_, _| (),
    )
    .await;
    set_ready_for_tests(7, false);
    fixture.port.posts()
}

/// P2-R1 to POST: each turn posts under its own permit, and the later turn's span starts only at
/// the floor its submit recorded past the cursor, not at the cursor.
#[tokio::test(start_paused = true)]
async fn r1_each_turn_posts_under_its_own_permit_from_its_own_floor() {
    let mut fixture = Fixture::new();
    fixture.episode.user_message_id = 61;
    fixture.episode.turn_nonce = "r1-old".into();
    fixture.event("task_started", "n0");
    fixture.reply("old-body", "old reply");
    fixture.event("task_complete", "n0");
    let row = fixture.row();
    let old = fixture.complete(Some(&row)).unwrap().unwrap();
    fixture.floor =
        NativeSubmitFloor::capture_before_submit(&fixture.proof, &fixture.cursor).unwrap();
    fixture.episode.user_message_id = 62;
    fixture.episode.turn_nonce = "r1-new".into();
    fixture.event("task_started", "n1");
    fixture.reply("new-body", "new reply");
    fixture.event("task_complete", "n1");
    let row = fixture.row();
    let new = fixture.complete(Some(&row));
    fixture.spool();
    let mut episode = fixture.episode.clone();
    episode.native_turn_id = "n1".into();
    let posts = deliver_permitted(&mut fixture, &[old.episode.clone(), episode]).await;
    assert_eq!(posts, ["old reply", "new reply"], "later turn: {new:?}");
}
