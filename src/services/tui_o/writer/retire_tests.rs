use super::*;
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::tui_o::store::rotation::{
    BOUNDARY_FILE, Boundary, Rotation, SourceLink, Successor,
};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::test_support::transition::hop_at;

#[path = "resume_time_tests.rs"]
mod resume_time_tests;

#[cfg(unix)]
#[path = "clear_end_proof_tests.rs"]
mod clear_end_proof_tests;
#[cfg(unix)]
#[path = "codex_end_proof_tests.rs"]
mod codex_end_proof_tests;
#[cfg(unix)]
#[path = "codex_fresh_boundary_tests.rs"]
mod codex_fresh_boundary_tests;
#[path = "legacy_hop_retry_tests.rs"]
mod legacy_hop_retry_tests;
#[path = "transition_actor_tests.rs"]
pub(crate) mod transition_actor_tests;

fn session_start() -> String {
    HookEventKind::SessionStart.as_str().to_owned()
}

/// A resume naming the source the pane already reads, as a relaunch's SessionStart records it.
fn resumed(seq: u64, tmux: &str, source: &SourceId) -> BindingEvent {
    let hook = session_start();
    hop_at(seq, tmux, Some(source), source, BindingCause::Resume, &hook)
}

/// Six signature-only records span more than one read and post nothing.
fn backlog(first: u32) -> Vec<u8> {
    let thinking = |i: u32| {
        let text = "x".repeat(256 << 10);
        codex_line(
            serde_json::json!({"type": "assistant", "uuid": format!("u-t{i}"),
            "apiBlockIndex": 0, "message": {"id": format!("t{i}"),
            "content": [{"type": "thinking", "thinking": "", "signature": text}]}}),
        )
    };
    let lines: Vec<u8> = (first..first + 6).flat_map(thinking).collect();
    assert!(lines.len() as u64 > MAX_READ_BYTES);
    lines
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}
fn owed_link(source: &SourceId, seq: u64) -> SourceLink {
    SourceLink {
        source: source.clone(),
        seq,
        parent: None,
        hot_candidate: None,
        committed_at: Utc::now(),
        boundary: Boundary::Owed { from: 0 },
    }
}

fn successor(harness: &Harness, old: &SourceId) -> Successor {
    let rotation = harness.channel().rotation().unwrap();
    rotation.successors[&source_key(old)].clone()
}

fn grew(alarm: &WriterAlarm) -> bool {
    matches!(alarm, WriterAlarm::RetiredSourceGrew { .. })
}

/// A store whose A→B successor record was written before the hop fields were kept: the boundary
/// file holds only B's identity under A. `hop` is the log's seq 2, read up to the checkpoint.
fn legacy_rotation(hop: impl FnOnce(&SourceId, &SourceId) -> BindingEvent) -> Legacy {
    let (harness, a_path, a, bindings) = started(&row("m0", "before the switch"));
    append(&a_path, &row("m1", "a tail"));
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &row("n1", "b first"));
    bindings.commit(hop(&a, &b));
    let mut store = harness.channel();
    let mut rotation = Rotation::default();
    rotation.links.insert(source_key(&b), owed_link(&b, 2));
    store.write_rotation(&rotation).unwrap();
    store.attach_source(&b).unwrap();
    store.set_binding_checkpoint(2).unwrap();
    drop(store);
    let file = (a_path.parent().unwrap().join("o_store"))
        .join(CHANNEL.to_string())
        .join(BOUNDARY_FILE);
    let mut written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    written["successors"] = serde_json::json!({ source_key(&a): {
        "session_id": b.session_id, "path": b.path, "dev": b.dev, "ino": b.ino,
    }});
    std::fs::write(&file, serde_json::to_vec(&written).unwrap()).unwrap();
    Legacy {
        harness,
        a_path,
        a,
        b,
        bindings,
    }
}

struct Legacy {
    harness: Harness,
    a_path: PathBuf,
    a: SourceId,
    b: SourceId,
    bindings: Arc<FakeBindings>,
}

fn reader_outcome(writer: &mut Writer, id: &str) -> Option<PieceOutcome> {
    outcome(writer, &format!("{id}:0"))
}

type ReaderEngine = (
    super::super::super::rotation::Sources<FakeBindings>,
    Writer,
    UnitDeriver,
    VecDeque<Derived>,
);

fn reader_engine(
    harness: &Harness,
    bindings: Arc<FakeBindings>,
    policy: Option<super::super::super::ReaderConfig>,
) -> ReaderEngine {
    reader_engine_at(harness, bindings, policy, std::time::SystemTime::now())
}

fn reader_engine_at(
    harness: &Harness,
    bindings: Arc<FakeBindings>,
    policy: Option<super::super::super::ReaderConfig>,
    now: std::time::SystemTime,
) -> ReaderEngine {
    let mut sources =
        super::super::super::rotation::Sources::new(CHANNEL, ShadowProvider::Claude, bindings);
    if let Some(policy) = policy {
        sources = sources.with_readers(policy);
    }
    let mut writer = harness.writer();
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = VecDeque::new();
    sources
        .resume_at(&mut writer, &mut deriver, &mut owed, now)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    (sources, writer, deriver, owed)
}

async fn reader_tend<A: AlarmSink>(
    sources: &mut super::super::super::rotation::Sources<FakeBindings>,
    writer: &mut ChannelWriter<FakePort, Arc<FakeLease>, A>,
    now: std::time::SystemTime,
) -> Result<(), WriterAlarm> {
    use super::super::super::rotation::probe;
    for _ in 0..1000 {
        sources.tend_at(writer, now)?;
        if !probe::validating(sources) {
            return Ok(());
        }
        tokio::task::yield_now().await;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("bounded prefix validation did not finish");
}

#[tokio::test(start_paused = true)]
async fn readers_s1a_hourly_witness_survives_missing_restart_after_25h() {
    reader_cleanup_25h(true).await;
}

async fn reader_cleanup_25h(restart: bool) {
    use super::super::super::{ReaderConfig, rotation::Sources};
    use std::time::{Duration, SystemTime};
    let (harness, path, old, bindings) = started(&row("m0", "before"));
    let (next_path, new) = transcript(&path, "next.jsonl", "s2", b"");
    let t0 = SystemTime::now();
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(t0 - Duration::from_secs(48 * 3600))
        .unwrap();
    bindings.commit(hop_at(2, "tmux", Some(&old), &new, BindingCause::Clear, ""));
    let (mut sources, mut writer, mut deriver, mut owed) = reader_engine_at(
        &harness,
        bindings.clone(),
        Some(ReaderConfig { dormant: true }),
        t0,
    );
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    reader_tend(&mut sources, &mut writer, t0).await.unwrap();
    for hour in 1..=25 {
        tokio::time::advance(Duration::from_secs(3600)).await;
        reader_tend(
            &mut sources,
            &mut writer,
            t0 + Duration::from_secs(hour * 3600),
        )
        .await
        .unwrap();
    }
    let witness = path
        .parent()
        .unwrap()
        .join("o_store")
        .join(CHANNEL.to_string())
        .join("cleanup_witness")
        .join(format!("{}.json", source_key(&old)));
    assert!(
        witness.exists(),
        "verified observation is durable, including unchanged files"
    );
    let observed = super::super::super::rotation::probe::observed_at(&sources, &old);
    let durable: crate::services::tui_o::store::cleanup_witness::CleanupWitness =
        serde_json::from_slice(&std::fs::read(&witness).unwrap()).unwrap();
    let now = t0 + Duration::from_secs(25 * 3600);
    assert_eq!(
        observed,
        Some(now),
        "unchanged observations advance memory time"
    );
    assert_eq!(
        durable.observed_at, now,
        "hourly refresh advances durable time"
    );
    std::fs::remove_file(&path).unwrap();
    if restart {
        drop((sources, writer, deriver, owed));
        writer = harness.writer();
        sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone())
            .with_readers(ReaderConfig { dormant: true });
        deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        owed = VecDeque::new();
        sources
            .resume_at(&mut writer, &mut deriver, &mut owed, now)
            .unwrap();
    } else {
        tokio::time::advance(Duration::from_secs(60)).await;
        reader_tend(&mut sources, &mut writer, now + Duration::from_secs(60))
            .await
            .unwrap();
    }
    assert!(
        durable.bound_to(&crate::services::tui_o::store::spool::Cursor {
            retired: false,
            ..writer.store().cursor(&old).unwrap().clone()
        })
    );
    assert!(
        writer.store().cursor(&old).unwrap().retired,
        "cleanup retires durably"
    );
    assert!(
        harness
            .alarms
            .taken()
            .iter()
            .any(|a| matches!(a, WriterAlarm::CleanupRetired { source, .. } if source == &old))
    );
    append(&next_path, &row("fresh", "latest continues"));
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(item) = owed.pop_front() {
        writer.deliver(&item).await;
    }
    assert_eq!(harness.port.posts(), ["latest continues"]);
    assert!(matches!(
        reader_outcome(&mut writer, "fresh"),
        Some(PieceOutcome::Posted(_))
    ));
    drop((sources, writer, deriver, owed));
    let mut writer = harness.writer();
    let mut restored = Sources::new(CHANNEL, ShadowProvider::Claude, bindings)
        .with_readers(ReaderConfig { dormant: true });
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = VecDeque::new();
    restored
        .resume_at(&mut writer, &mut deriver, &mut owed, now)
        .unwrap();
    restored
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(item) = owed.pop_front() {
        writer.deliver(&item).await;
    }
    assert!(writer.store().cursor(&old).unwrap().retired);
    assert_eq!(harness.port.posts(), ["latest continues"]);
}
