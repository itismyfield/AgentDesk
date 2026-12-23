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

/// Runs A→B→C with A's backlog longer than one read and B's unread, stopping mid-read when
/// `restart` is set, then grows B after C was bound; returns what was posted.
async fn three_hops(restart: bool) -> (Vec<String>, Harness, [SourceId; 3]) {
    let (harness, a_path, a, bindings) = started(&row("m0", "before the switch"));
    append(&a_path, &[backlog(0), row("m1", "a last")].concat());
    let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &row("n1", "b last"));
    let (_, c) = transcript(&a_path, "c.jsonl", "s3", &row("k1", "c one"));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    bindings.commit(rotate(3, &b, &c, BindingCause::Clear));
    let (mut stop, mut task) =
        spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    tokio::time::sleep(POLL_INTERVAL / 2).await;
    if restart {
        halt(stop, task).await;
        let a_read = harness.channel().cursor(&a).unwrap().captured_through;
        assert!(a_read < len(&a_path), "stopped mid-read");
        (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    }
    polls(4).await;
    append(&b_path, &row("n2", "b late"));
    polls(3).await;
    let posts = harness.port.posts();
    polls(12).await;
    assert_eq!(harness.alarms.taken(), [], "[T2:alarms] restart={restart}");
    halt(stop, task).await;
    (posts, harness, [a, b, c])
}

#[tokio::test(start_paused = true)]
async fn a_b_c_hops_with_both_old_tails_unread_post_every_row_once_in_order_across_a_restart() {
    let expected = ["a last", "b last", "c one", "b late"];
    let (live, _, _) = three_hops(false).await;
    assert_eq!(live, expected, "[T2:order] live");
    let (restarted, harness, [a, b, c]) = three_hops(true).await;
    assert_eq!(restarted, expected, "[T2:order] restarted");
    let states = [&a, &b, &c].map(|source| retired(&harness, source));
    assert_eq!(states, [true, true, false], "[T2:retired]");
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

#[tokio::test(start_paused = true)]
async fn an_old_checkpoint_upgrades_once_without_losing_unread_or_late_tails() {
    let Legacy {
        harness,
        a_path,
        a,
        b,
        bindings,
    } = legacy_rotation(|old, new| rotate(2, old, new, BindingCause::Clear));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    let upgraded = successor(&harness, &a);
    assert_eq!(upgraded.seq, Some(2));
    assert_eq!(upgraded.drain_to, Some(len(&a_path)));
    assert_eq!(harness.port.posts(), ["a tail", "b first"]);

    bindings.commit(resumed(3, "tmux", &b));
    append(&a_path, &row("m2", "a late"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["a tail", "b first", "a late"]);
    let saved = successor(&harness, &a);
    assert_eq!(saved.proof, Some(3));
    assert_eq!(saved.drain_to, upgraded.drain_to);

    halt(stop, task).await;
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    polls(3).await;
    assert_eq!(successor(&harness, &a), saved);
    assert_eq!(harness.port.posts(), ["a tail", "b first", "a late"]);
    halt(stop, task).await;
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
async fn cleanup_retirement_keeps_health_and_notifications_clear_but_missing_undrained_halts() {
    use super::super::super::{ReaderConfig, rotation::Sources};
    use crate::services::tui_o::alarm::{
        AlarmHealth, AlarmNotification, AlarmNotifier, AlarmRouter, NotificationAttempt,
    };
    use std::time::{Duration, Instant, SystemTime};

    #[derive(Default)]
    struct Notices(AtomicUsize);
    impl AlarmNotifier for Notices {
        fn notify(&self, _: u64, _: AlarmNotification, _: NotificationAttempt) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let health = Arc::new(AlarmHealth::default());
    let notices = Arc::new(Notices::default());
    let router = Arc::new(AlarmRouter::new(
        Some(900),
        Some(notices.clone()),
        health.clone(),
    ));
    for _ in 0..2 {
        router.raise(CHANNEL, WriterAlarm::NotFound { serial: 1 });
    }
    for undrained in [false, false, false, true] {
        let (harness, path, old, bindings) = started(&row("before", "before"));
        let (_, new) = transcript(&path, "next.jsonl", "s2", b"");
        let now = SystemTime::now();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(48 * 3600))
            .unwrap();
        bindings.commit(hop_at(2, "tmux", Some(&old), &new, BindingCause::Clear, ""));
        let mut writer = ChannelWriter::new(
            harness.channel(),
            harness.gate.clone(),
            harness.port.clone(),
            harness.lease.clone(),
            router.clone(),
        );
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings)
            .with_readers(ReaderConfig { dormant: true });
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        let mut owed = VecDeque::new();
        sources
            .resume_at(&mut writer, &mut deriver, &mut owed, now)
            .unwrap();
        sources.follow(&mut writer).unwrap();
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        reader_tend(&mut sources, &mut writer, now).await.unwrap();
        if undrained {
            append(&path, b"partial record");
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
        }
        std::fs::remove_file(&path).unwrap();
        let result = sources.tend_at(&mut writer, now);
        if undrained {
            let alarm = result.unwrap_err();
            assert!(
                matches!(&alarm, WriterAlarm::HaltedMissingSource { source, detail }
                if source == &old && detail.contains("no fresh drained cleanup evidence")),
                "{alarm:?}"
            );
            writer.stop(alarm);
            assert!(!writer.store().cursor(&old).unwrap().retired);
            assert_eq!(health.current_at(Instant::now()), ["tui_o:halted:7"]);
            assert_eq!(notices.0.load(Ordering::SeqCst), 1);
        } else {
            result.unwrap();
            assert!(writer.store().cursor(&old).unwrap().retired);
            assert_eq!(health.current_at(Instant::now()), Vec::<String>::new());
            assert_eq!(notices.0.load(Ordering::SeqCst), 0);
        }
    }
    router.raise(CHANNEL, WriterAlarm::NotFound { serial: 2 });
    assert_eq!(
        health.current_at(Instant::now()),
        ["tui_o:halted:7", "tui_o:not_found_frequent:7"]
    );
    assert_eq!(notices.0.load(Ordering::SeqCst), 2);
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

fn turn_end() -> Vec<u8> {
    codex_line(
        serde_json::json!({"type": "system", "subtype": "stop_hook_summary",
        "timestamp": Utc::now().to_rfc3339()}),
    )
}

fn codex_error_rows() -> Vec<Vec<u8>> {
    let fixture =
        include_str!("../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    fixture
        .lines()
        .map(|line| {
            let mut row: serde_json::Value = serde_json::from_str(line).unwrap();
            row["timestamp"] = Utc::now().to_rfc3339().into();
            codex_line(row)
        })
        .collect()
}

async fn collected_open_codex_turn(
    start: &[u8],
) -> (Harness, PathBuf, SourceId, PathBuf, Arc<FakeBindings>) {
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings.clone());
    append(&a_path, start);
    polls(3).await;
    let meta = serde_json::json!({"type": "event_msg", "payload": {"type": "token_count"}});
    let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &codex_line(meta));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(14).await;
    halt(stop, task).await;
    assert!(retired(&harness, &a), "[setup] ended");
    assert_eq!(
        harness.channel().retained_segments(&a),
        0,
        "[i10217:open-turn] collected before late growth"
    );
    assert!(harness.port.posts().is_empty());
    (harness, a_path, a, b_path, bindings)
}

#[tokio::test(start_paused = true)]
async fn a_late_codex_error_posts_from_an_ended_source_whose_turn_was_still_open() {
    let rows = codex_error_rows();
    let (harness, a_path, a, _, bindings) = collected_open_codex_turn(&rows[0]).await;
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings);
    polls(3).await;
    append(&a_path, &rows[2]);
    polls(4).await;
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 1, "[i10217:open-turn] {posts:?}");
    assert!(posts[0].contains("Codex 계정 사용량 한도"));
    polls(14).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), posts, "[i10217:open-turn] once");
    assert_eq!(harness.channel().retained_segments(&a), 0, "turn closed");
}

async fn replay_late_codex_error_after_collection(raw_missing: bool) {
    let rows = codex_error_rows();
    let (harness, a_path, a, b_path, bindings) = collected_open_codex_turn(&rows[0]).await;
    let mut store = harness.channel();
    let cursor = store.cursor(&a).unwrap().clone();
    assert_eq!(cursor.captured_through, rows[0].len() as u64);
    append(&a_path, &rows[2]);
    let mut capture =
        SourceCapture::reopen(a.clone(), cursor.captured_through, &cursor.prefix_hash).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("missing late terminal batch")
    };
    assert_eq!(batch.records.len(), 1);
    assert_eq!(batch.records[0].start, cursor.captured_through);
    assert_eq!(batch.records[0].line, rows[2][..rows[2].len() - 1]);
    store.set_retired(&a, false).unwrap();
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    assert_eq!(store.retained_segments(&a), 1);
    assert_eq!(
        store.cursor(&a).unwrap().captured_through,
        (rows[0].len() + rows[2].len()) as u64
    );
    drop((store, capture));
    assert!(
        harness.port.posts().is_empty(),
        "[setup] crashed before delivery"
    );
    if raw_missing {
        std::fs::remove_file(&a_path).unwrap();
    }

    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings.clone());
    polls(4).await;
    let restored = harness.port.posts();
    if raw_missing {
        assert!(restored.is_empty(), "[i10217:missing-prefix] {restored:?}");
    } else {
        assert_eq!(restored.len(), 1, "[i10217:crash-replay] {restored:?}");
        assert!(restored[0].contains("Codex 계정 사용량 한도"));
    }
    let independent = codex_line(serde_json::json!({"type": "response_item",
        "timestamp": Utc::now().to_rfc3339(), "payload": {
            "type": "message", "role": "assistant", "id": "msg_independent",
            "content": [{"type": "output_text", "text": "independent answer"}]}}));
    append(&b_path, &independent);
    polls(4).await;
    let mut expected = restored;
    expected.push("independent answer".into());
    assert_eq!(harness.port.posts(), expected, "[i10217:independent]");
    polls(14).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), expected, "[i10217:once]");
    let logged = std::fs::read_to_string(log.path()).unwrap();
    let skipped = logged
        .lines()
        .filter(|line| {
            line.contains("[tui_o] collected turn prefix missing; late row skipped")
        })
        .count();
    assert_eq!(
        skipped,
        usize::from(raw_missing),
        "[i10217:skip-log] {logged}"
    );
    if !raw_missing {
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings);
        polls(4).await;
        halt(stop, task).await;
        assert_eq!(harness.port.posts(), expected, "[i10217:second-restart]");
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_codex_error_spooled_after_collection_survives_a_crash() {
    replay_late_codex_error_after_collection(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_late_codex_error_with_a_missing_collected_prefix_skips_only_that_row() {
    replay_late_codex_error_after_collection(true).await;
}

#[tokio::test(start_paused = true)]
async fn ended_sources_at_the_cap_are_collected_and_stay_settled_across_a_restart() {
    let body = |id: &str| format!("{id} {}", "x".repeat(1500));
    let turn = |id: &str| [row(id, &body(id)), turn_end()].concat();
    let trailing = codex_line(serde_json::json!({"type": "file-history-snapshot"}));
    let (harness, a_path, a, bindings) = started(b"");
    let last_post = || harness.port.posts().pop().unwrap();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&a_path, &turn("a1"));
    polls(3).await;
    append(&a_path, &trailing);
    polls(2).await;
    let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &turn("b1"));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(3).await;
    append(&b_path, &trailing);
    polls(2).await;
    let (c_path, c) = transcript(&a_path, "c.jsonl", "s3", &row("c1", "c first"));
    bindings.commit(rotate(3, &b, &c, BindingCause::Clear));
    polls(3).await;
    assert_eq!(last_post(), "c first");
    halt(stop, task).await;

    let mut writer = harness.writer();
    let store = writer.store();
    for ended in [&a, &b] {
        assert!(!store.cursor(ended).unwrap().retired);
        assert!(!store.settled_replay_allows_gc(ended), "[setup] proof lag");
    }
    let cap = store.spool_bytes();
    store.set_limits_for_test(u64::MAX, cap);
    let (stop, task) = spawn_with(writer, ShadowProvider::Claude, bindings.clone());
    append(&c_path, &row("c2", &body("c2")));
    polls(14).await;
    halt(stop, task).await;
    assert_eq!([&a, &b].map(|ended| retired(&harness, ended)), [true; 2]);
    assert_eq!(harness.alarms.taken(), [WriterAlarm::SpoolFull]);
    assert_eq!(last_post(), body("c2"), "[i10217:cap] output continues");
    let retained = [&a, &b].map(|ended| harness.channel().retained_segments(ended));
    assert_eq!(retained, [0, 0], "[i10217:retired] no segment stays");

    let mut posts = harness.port.posts();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    append(&c_path, &row("c3", "next answer"));
    polls(3).await;
    append(&a_path, &row("a2", "a late"));
    polls(4).await;
    posts.extend(["next answer", "a late"].map(String::from));
    assert_eq!(harness.port.posts(), posts, "[i10217:restart] once each");
    assert!(matches!(harness.alarms.taken().as_slice(), [alarm] if grew(alarm)));
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn a_codex_channel_full_in_mid_sentence_frees_only_settled_ended_sources() {
    let answer = |id: &str, text: &str| {
        codex_line(serde_json::json!({"type": "response_item",
            "timestamp": Utc::now().to_rfc3339(), "payload": {
                "type": "message", "role": "assistant", "id": id,
                "content": [{"type": "output_text", "text": text}]}}))
    };
    let event = |payload| codex_line(serde_json::json!({"type": "event_msg", "payload": payload}));
    let announced = |item| event(serde_json::json!({"type": "item_completed", "item": item}));
    let (mut outcomes, mut runs) = (Vec::new(), Vec::new());
    for cleared in [false, true] {
        let (harness, a_path, a, bindings) = started(b"");
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings.clone());
        append(&a_path, &answer("msg_a", &"a".repeat(1500)));
        polls(3).await;
        append(&a_path, &event(serde_json::json!({"type": "token_count"})));
        let only_copy = announced(serde_json::json!({"type": "AgentMessage", "id": "msg_b",
            "content": [{"type": "Text", "text": "never sealed"}]}));
        let (_, b) = transcript(&a_path, "b.jsonl", "s2", &only_copy);
        bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
        polls(2).await;
        harness.lease.busy.store(true, Ordering::SeqCst);
        let open = announced(serde_json::json!({"type": "AgentMessage", "id": "msg_c2"}));
        let rows = [answer("msg_c1", "first part"), open].concat();
        let (mut live, c) = transcript(&a_path, "c.jsonl", "s3", &rows);
        bindings.commit(rotate(3, &b, &c, BindingCause::Clear));
        polls(13).await;
        halt(stop, task).await;

        let mut writer = harness.writer();
        let store = writer.store();
        for ended in [&a, &b] {
            assert!(store.cursor(ended).unwrap().retired, "[setup] ended");
            assert_eq!(store.retained_segments(ended), 1, "[setup] retained");
        }
        assert!(!store.settled_replay_allows_gc(&a), "[setup] proof lag");
        let cap = store.spool_bytes();
        store.set_limits_for_test(u64::MAX, cap);
        append(&live, &answer("msg_c2", "second part"));
        if cleared {
            let (path, d) = transcript(&a_path, "d.jsonl", "s4", &answer("msg_d", "new session"));
            bindings.commit(rotate(4, &c, &d, BindingCause::Clear));
            live = path;
        }
        let (stop, task) = spawn_with(writer, ShadowProvider::Codex, bindings.clone());
        polls(3).await;
        harness.lease.busy.store(false, Ordering::SeqCst);
        polls(6).await;
        let _ = stop.send(true);
        task.await.unwrap();
        let retained = [&a, &b].map(|ended| harness.channel().retained_segments(ended));
        let posts = harness.port.posts().split_off(1);
        outcomes.push((posts, harness.alarms.taken(), retained));
        runs.push((harness, bindings, live));
    }
    let expected = |posts: &[&str]| {
        let posts = posts.iter().map(ToString::to_string).collect::<Vec<_>>();
        (posts, vec![WriterAlarm::SpoolFull], [0, 1])
    };
    let through_the_sentence = expected(&["first part", "second part"]);
    let through_the_clear = expected(&["first part", "second part", "new session"]);
    assert_eq!(outcomes, [through_the_sentence, through_the_clear]);

    for (harness, bindings, live) in runs {
        let mut posts = harness.port.posts();
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings);
        append(&live, &answer("msg_next", "next answer"));
        polls(3).await;
        posts.push("next answer".into());
        assert_eq!(harness.port.posts(), posts, "[i10217:restart] once each");
        halt(stop, task).await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_ended_fork_without_a_settled_proof_and_its_parent_keep_their_spool() {
    let shared = [row("a1", "shared"), turn_end()].concat();
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&a_path, &shared);
    polls(3).await;
    let copied = [shared, row("b1", "fork answer"), turn_end()].concat();
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &copied);
    bindings.commit(rotate(2, &a, &b, BindingCause::Fork));
    polls(4).await;
    let (_, c) = transcript(&a_path, "c.jsonl", "s3", &row("c1", "new session"));
    bindings.commit(rotate(3, &b, &c, BindingCause::Clear));
    polls(14).await;
    halt(stop, task).await;
    let posts = harness.port.posts();
    for body in ["shared", "fork answer", "new session"] {
        let delivered = posts.iter().filter(|post| *post == body).count();
        assert_eq!(delivered, 1, "[setup] {body} once: {posts:?}");
    }
    assert_eq!([&a, &b].map(|ended| retired(&harness, ended)), [true; 2]);
    let retained = [&a, &b].map(|ended| harness.channel().retained_segments(ended));
    assert_eq!(retained, [1, 1], "[i10217:fork] the child still needs them");
}

#[tokio::test(start_paused = true)]
async fn an_ended_source_with_an_unpublished_notice_keeps_its_spool_until_it_settles() {
    use crate::services::tui_o::shadow::SourceRange;
    use crate::services::tui_o::store::ledger::input_notices::{NoticeEntry, NoticeEvidence};
    use sha2::{Digest, Sha256};

    let prompt = "typed input";
    let typed = codex_line(serde_json::json!({"type": "user", "uuid": "typed",
        "message": {"role": "user", "content": prompt}}));
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&a_path, &[typed.clone(), turn_end()].concat());
    polls(3).await;
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &row("b1", "b first"));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(3).await;
    halt(stop, task).await;

    let unit_key = UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: "typed".into(),
        kind: UnitKind::InputNotice,
    };
    let evidence = Box::new(NoticeEvidence {
        record: SourceRange {
            source: a.clone(),
            start: 0,
            end: typed.len() as u64,
        },
        raw_record: typed[..typed.len() - 1].to_vec(),
        prompt: Some(prompt.into()),
        prompt_sha256: Some(hex::encode(Sha256::digest(prompt))),
        unit_key: Some(unit_key.clone()),
        payload: None,
        origin: None,
    });
    let unpublished = LedgerEntry::InputNotice {
        entry: Box::new(NoticeEntry::Materialized { evidence }),
    };
    let settled = LedgerEntry::Excluded {
        unit_key,
        reason: "settled by the operator".into(),
        settled_coord: None,
    };
    for (entry, kept) in [(unpublished, 1), (settled, 0)] {
        let mut writer = harness.writer();
        writer.record_for_test(entry).unwrap();
        let (stop, task) = spawn_with(writer, ShadowProvider::Claude, bindings.clone());
        polls(14).await;
        halt(stop, task).await;
        assert!(retired(&harness, &a));
        let retained = harness.channel().retained_segments(&a);
        assert_eq!(retained, kept, "[i10217:notice]");
    }
    assert_eq!(harness.port.posts(), ["b first"]);
}

#[tokio::test(start_paused = true)]
async fn settled_notice_hole_does_not_reopen_a_closed_retired_turn() {
    use crate::services::tui_o::writer::{actor::Actor, input_notices::Projection};

    let guard = crate::config::TestRuntimeRootGuard::new();
    let (harness, path, source, bindings) = started(b"");
    let typed = codex_line(serde_json::json!({"type":"user","uuid":"typed",
        "message":{"role":"user","content":"typed input"}}));
    append(&path, &[typed, turn_end()].concat());
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("missing batch")
    };
    let mut store = harness.channel();
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    store.set_retired(&source, true).unwrap();
    drop(store);

    let resume = || {
        let provider = ShadowProvider::Claude;
        let mut actor = Actor::new_for_test(
            harness.writer(),
            UnitDeriver::new(CHANNEL, provider)
                .with_input_notices_for_test(Projection::for_tests()),
            super::super::super::rotation::Sources::new(CHANNEL, provider, bindings.clone()),
            bindings.clone(),
        );
        actor.resume_sources_for_test().unwrap();
        actor
    };
    let mut actor = resume();
    let keys = actor.persist_notice_evidence_for_test();
    assert_eq!(keys.len(), 1);
    drop(actor);

    let mut actor = resume();
    assert_eq!(actor.owed_for_test().len(), 1);
    actor.collect_settled_for_test();
    let writer = actor.writer_mut_for_test();
    assert_eq!(writer.store().retained_segments(&source), 1);
    assert!(!writer.store().settled_replay_allows_gc(&source));
    writer
        .record_for_test(LedgerEntry::Excluded {
            unit_key: keys[0].clone(),
            reason: "settled by the operator".into(),
            settled_coord: None,
        })
        .unwrap();
    actor.owed_mut_for_test().clear();
    actor.collect_settled_for_test();
    drop(actor);
    assert_eq!(harness.channel().retained_segments(&source), 0);
    assert!(resume().owed_for_test().is_empty());
    assert!(harness.port.posts().is_empty());
    drop(guard);
}

#[tokio::test(start_paused = true)]
async fn a_final_prompt_hole_accepts_a_late_classifier_stop() {
    let (harness, path, source, bindings) = started(b"");
    let prompt = codex_line(
        serde_json::json!({"type":"user","uuid":"typed","sessionId":"s1",
        "message":{"role":"user","content":"typed input"}}),
    );
    let (mut sources, mut writer, mut deriver, mut owed) =
        reader_engine(&harness, bindings.clone(), None);
    append(&path, &prompt);
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    for item in &owed {
        writer.deliver(item).await;
    }
    assert!(harness.port.posts().is_empty());
    let scope = sources
        .replay_scope(&source, deriver.replay_projection(), Some(writer.store()))
        .unwrap();
    let range = 0..prompt.len() as u64;
    writer
        .store()
        .backfill_replay(&source, scope, std::slice::from_ref(&range))
        .unwrap();
    assert!(!writer.store().settled_replay_allows_gc(&source));
    drop((sources, writer, deriver, owed));

    let (mut sources, mut writer, mut deriver, mut owed) = reader_engine(&harness, bindings, None);
    append(
        &path,
        &codex_line(
            serde_json::json!({"type":"system","subtype":"model_refusal_no_fallback",
        "uuid":"stop","isSidechain":false,"sessionId":"s1","content":"",
        "refusedUserMessageUuid":"typed"}),
        ),
    );
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    for item in owed {
        writer.deliver(&item).await;
    }
    assert_eq!(harness.port.posts(), [SAFETY_REFUSAL_NOTICE]);
}
