use serde_json::json;

use super::*;
use crate::services::tui_o::shadow::IDENTITY_VERSION;
use crate::services::tui_o::shadow::identity::V3Rule;
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::rotation::{MAX_READERS, RETIRE_QUIET, Sources};

pub(super) fn fixture(count: usize) -> (Harness, Vec<SourceId>, Arc<FakeBindings>) {
    let mut sources = Vec::new();
    let harness = Harness::build(|root| {
        (0..count)
            .map(|i| {
                let path = root.join(format!("{i}.jsonl"));
                std::fs::write(&path, b"").unwrap();
                let source_id = source_id_for(&format!("s{i}"), &path).unwrap();
                sources.push(source_id.clone());
                InitSource {
                    source_id,
                    delivery_start: 0,
                    prefix_hash: hex::encode(sha2::Sha256::digest(b"")),
                }
            })
            .collect()
    });
    harness.gate.acquired();
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(bound(
        1,
        None,
        BindingTarget::Source(sources[0].clone()),
        BindingCause::Startup,
        None,
    ));
    (harness, sources, bindings)
}

pub(super) fn resume(
    harness: &Harness,
    bindings: Arc<FakeBindings>,
) -> (
    Sources<FakeBindings>,
    Writer,
    UnitDeriver,
    VecDeque<Derived>,
) {
    let mut writer = harness.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings);
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    (sources, writer, deriver, owed)
}

fn checkpoint(harness: &Harness, seq: u64) {
    harness.channel().set_binding_checkpoint(seq).unwrap();
}

fn hop(seq: u64, a: &SourceId, b: &SourceId) -> BindingEvent {
    bound(
        seq,
        Some(a),
        BindingTarget::Source(b.clone()),
        BindingCause::Startup,
        None,
    )
}

#[test]
fn h6_failed_rotation_write_aborts_resume_and_restart_keeps_cursor_hash_and_frontier() {
    use std::os::unix::fs::PermissionsExt;
    let (harness, ids, bindings) = fixture(2);
    bindings.commit(hop(2, &ids[0], &ids[1]));
    checkpoint(&harness, 2);
    let dir = harness
        ._runtime
        .path()
        .join("o_store")
        .join(CHANNEL.to_string());
    let cursors: Vec<_> = harness.channel().cursors().cloned().collect();
    let mut writer = harness.writer();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
    let result = sources.resume(
        &mut writer,
        &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
        &mut VecDeque::new(),
    );
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(result, Err(WriterAlarm::Halted { .. })),
        "rotation write must fail resume: {result:?}"
    );
    drop(writer);
    let (_, mut writer, _, _) = resume(&harness, bindings.clone());
    let mut rotation = writer.store().rotation().unwrap();
    let key = source_key(&ids[0]);
    rotation.successors.get_mut(&key).unwrap().proof = Some(12);
    writer.store().write_rotation(&rotation).unwrap();
    append(&ids[0].path, &row("late", "late growth"));
    drop(writer);
    let (_, mut writer, _, _) = resume(&harness, bindings);
    assert_eq!(
        writer.store().rotation().unwrap(),
        rotation,
        "saved drain/proof must not be recalculated"
    );
    assert_eq!(
        writer.store().cursors().cloned().collect::<Vec<_>>(),
        cursors
    );
}

#[derive(Clone)]
struct HealthSink {
    router: Arc<crate::services::tui_o::alarm::AlarmRouter>,
    reconciled: Arc<Mutex<Vec<usize>>>,
}
impl AlarmSink for HealthSink {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        self.router.raise(channel, alarm);
    }
    fn reconcile_retained_readers(&self, channel: u64, reading: usize, retained: &[String]) {
        self.router
            .reconcile_retained_readers(channel, reading, retained);
    }
    fn reconcile_reader_count(&self, channel: u64, count: usize) {
        self.reconciled.lock().unwrap().push(count);
        self.router.reconcile_reader_count(channel, count);
    }
}

type HealthyWriter = (
    ChannelWriter<FakePort, Arc<FakeLease>, HealthSink>,
    Arc<crate::services::tui_o::alarm::AlarmHealth>,
    Arc<Mutex<Vec<usize>>>,
);

fn health_writer(harness: &Harness) -> HealthyWriter {
    let health = Arc::new(crate::services::tui_o::alarm::AlarmHealth::default());
    let router = Arc::new(crate::services::tui_o::alarm::AlarmRouter::new(
        None,
        None,
        health.clone(),
    ));
    let reconciled = Arc::new(Mutex::new(Vec::new()));
    let sink = HealthSink {
        router,
        reconciled: reconciled.clone(),
    };
    (
        ChannelWriter::new(
            harness.channel(),
            harness.gate.clone(),
            harness.port.clone(),
            harness.lease.clone(),
            sink,
        ),
        health,
        reconciled,
    )
}

fn active(health: &crate::services::tui_o::alarm::AlarmHealth) -> Vec<String> {
    health.current_at(std::time::Instant::now())
}

fn codex(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn body(id: &str, text: &str) -> Vec<u8> {
    codex(json!({"type": "response_item", "payload": {
        "type": "message", "role": "assistant", "id": id,
        "content": [{"type": "output_text", "text": text}]}}))
}

pub(super) fn segments(harness: &Harness) -> Vec<PathBuf> {
    let dir = harness._runtime.path().join("o_store");
    let dir = dir.join(CHANNEL.to_string()).join("spool");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .collect();
    paths.sort();
    paths
}

pub(super) fn payloads(owed: &VecDeque<Derived>) -> Vec<String> {
    let pieces = owed.iter().filter_map(|item| match item {
        Derived::Piece(piece) => Some(piece.payload.clone()),
        _ => None,
    });
    pieces.collect()
}

fn tool_list() -> Vec<u8> {
    codex(
        json!({"type": "response_item", "payload": {"type": "additional_tools", "id": "at_1",
        "role": "developer", "tools": [{"type": "namespace", "name": "ns", "description": "d",
        "tools": [{"type": "function", "name": "t"}]}]}}),
    )
}

#[path = "reader_owner_tests.rs"]
mod reader_owner_tests;
