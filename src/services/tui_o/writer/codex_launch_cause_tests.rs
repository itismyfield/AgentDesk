//! Fresh Codex discovery reaches O through the production registration and binding log.

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
use crate::services::tmux_common as tc;
use crate::services::tui_o::store::rotation::Boundary;
use crate::services::tui_o::writer::binding::BindingLog;
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_prompt_dedupe::{
    self as dedupe, binding_context, binding_events as events,
};
use binding_context::PreparedIncarnation;
use serde_json::json;
use sha2::{Digest, Sha256};

const PROMPT: &str = "  fresh Codex launch prompt\n첫 입력\n  ";
const ANSWER: &str = "fresh Codex answer";

struct Fixture {
    runtime: tempfile::TempDir,
    _env: [crate::config::TestEnvVarGuard; 2],
    _sessions: tempfile::TempDir,
    prepared: PreparedIncarnation,
    tmux: String,
    id: String,
    path: PathBuf,
    harness: Harness,
    writer: Writer,
    sources: Sources<BindingLog>,
    deriver: UnitDeriver,
    owed: VecDeque<Derived>,
}

impl Fixture {
    fn new() -> Self {
        let (runtime, env) = binding_context::tests::fixture_after_shared_test_env_lock();
        dedupe::reset_state_for_tests();
        events::set_test_root(Some(runtime.path()));
        let sessions = tempfile::tempdir().unwrap();
        let tmux = format!("codex-launch-cause-{}", uuid::Uuid::new_v4().simple());
        let prepared = PreparedIncarnation::prepare_pinned(
            "codex",
            &tmux,
            Some(CHANNEL),
            None,
            false,
            Some(sessions.path().canonicalize().unwrap()),
            (
                Some(format!("sha256:{:x}", Sha256::digest(PROMPT.as_bytes()))),
                Some("shadow".into()),
            ),
        )
        .unwrap();
        std::fs::write(
            tc::session_temp_path(&tmux, "spawn_nonce"),
            &prepared.context.execution_nonce,
        )
        .unwrap();
        dedupe::register_tmux_channel(&tmux, CHANNEL);
        let id = uuid::Uuid::new_v4().to_string();
        let path = sessions.path().join(format!("rollout-test-{id}.jsonl"));
        let harness = Harness::new();
        harness.channel().set_binding_checkpoint(0).unwrap();
        harness.gate.acquired();
        let mut fixture = Self {
            writer: harness.writer(),
            sources: Sources::new(CHANNEL, ShadowProvider::Codex, Arc::new(BindingLog)),
            deriver: UnitDeriver::new(CHANNEL, ShadowProvider::Codex),
            owed: VecDeque::new(),
            runtime,
            _env: env,
            _sessions: sessions,
            prepared,
            tmux,
            id,
            path,
            harness,
        };
        fixture
            .sources
            .resume(&mut fixture.writer, &mut fixture.deriver, &mut fixture.owed)
            .unwrap();
        fixture.write_complete();
        fixture
    }

    fn header(&self) -> serde_json::Value {
        json!({"type":"session_meta","payload":{
            "id":self.id,"cwd":"/synthetic","source":"cli",
            "timestamp":(self.prepared.context.created_at + chrono::Duration::seconds(1)).to_rfc3339()
        }})
    }

    fn write_complete(&self) {
        self.write_rows(&[
            self.header(),
            json!({"type":"response_item","payload":{
                "type":"message","role":"user","id":"user-first",
                "content":[{"type":"input_text","text":PROMPT}]
            }}),
            json!({"type":"response_item","payload":{
                "type":"message","role":"assistant","id":"answer-first",
                "content":[{"type":"output_text","text":ANSWER}]
            }}),
            json!({"type":"event_msg","payload":{
                "type":"task_complete","last_agent_message":ANSWER
            }}),
        ]);
    }

    fn write_rows(&self, rows: &[serde_json::Value]) {
        let bytes = rows
            .iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>();
        std::fs::write(&self.path, bytes).unwrap();
    }

    fn binding(&self) -> dedupe::TuiRuntimeBinding {
        dedupe::TuiRuntimeBinding {
            runtime_kind: CodexTui,
            output_path: self.path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(self.id.clone()),
            last_offset: 0,
            relay_last_offset: None,
        }
    }

    fn register(&self) -> bool {
        dedupe::register_rehydrated_tmux_runtime_binding(
            "codex",
            &self.tmux,
            CHANNEL,
            self.binding(),
        )
    }

    fn step(&mut self) {
        self.sources.follow(&mut self.writer).unwrap();
        self.sources
            .capture(&mut self.writer, &mut self.deriver, &mut self.owed)
            .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                while let Some(item) = self.owed.pop_front() {
                    assert_eq!(self.writer.deliver(&item).await, Step::Done);
                }
            });
    }

    fn history(&self) -> Vec<events::BindingEvent> {
        events::records_strict(CHANNEL).unwrap().unwrap_or_default()
    }

    fn write_context(&self, change: impl FnOnce(&mut binding_context::BindingContext)) {
        let mut context = self.prepared.context.clone();
        change(&mut context);
        std::fs::write(&self.prepared.path, serde_json::to_vec(&context).unwrap()).unwrap();
    }

    fn restart_at(&mut self, checkpoint: u64) {
        self.harness
            .channel()
            .set_binding_checkpoint(checkpoint)
            .unwrap();
        self.writer = self.harness.writer();
        self.sources = Sources::new(CHANNEL, ShadowProvider::Codex, Arc::new(BindingLog));
        self.deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        self.owed.clear();
        self.sources
            .resume(&mut self.writer, &mut self.deriver, &mut self.owed)
            .unwrap();
    }

    fn posted(&mut self) -> usize {
        let ledger = self.writer.store().ledger();
        (0..ledger.next_serial())
            .filter_map(|serial| ledger.piece(serial))
            .filter(|piece| matches!(piece.outcome, Some(PieceOutcome::Posted(_))))
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        events::forget_channel_for_tests(CHANNEL);
        events::set_test_root(None);
        dedupe::reset_state_for_tests();
    }
}

#[test]
fn discovery_first_fresh_codex_posts_once_through_production_registration() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _state = dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut fixture = Fixture::new();
    assert!(fixture.register());
    fixture.step();
    assert_eq!(
        fixture.harness.port.posts(),
        [ANSWER],
        "fresh body reaches Discord"
    );
    assert_eq!(
        fixture.posted(),
        1,
        "delivery is durably Posted, not merely captured"
    );
    let history = fixture.history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].cause, events::BindingCause::Startup);
    assert_eq!(
        history[0].evidence.hook_event, None,
        "no native hook is needed"
    );
    let links = fixture.writer.store().rotation().unwrap().links;
    assert_eq!(links.len(), 1);
    assert!(
        links
            .values()
            .all(|link| link.boundary == Boundary::Owed { from: 0 })
    );
    assert!(
        !fixture
            .harness
            .alarms
            .taken()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::BoundaryPending { .. }))
    );
    assert!(fixture.register());
    fixture.step();
    assert_eq!(fixture.harness.port.posts(), [ANSWER]);
    assert_eq!(fixture.posted(), 1);
}
