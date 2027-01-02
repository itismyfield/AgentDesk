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

fn session_start() -> String {
    HookEventKind::SessionStart.as_str().to_owned()
}

fn resumed(seq: u64, tmux: &str, source: &SourceId) -> BindingEvent {
    let hook = session_start();
    hop_at(seq, tmux, Some(source), source, BindingCause::Resume, &hook)
}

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

pub(super) async fn reader_tend<A: AlarmSink>(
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
async fn a_running_claude_writer_keeps_a_replaced_source_that_vanishes_and_returns() {
    use super::super::super::rotation::{RETIRED_WATCH, Sources};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Guard {
        Ready,
        Behind,
        Unresolved,
        Unread,
        Current,
    }

    for guard in [
        Guard::Ready,
        Guard::Behind,
        Guard::Unresolved,
        Guard::Unread,
        Guard::Current,
    ] {
        let (harness, path, old, bindings) = started(&row("m0", "before"));
        let (_, new) = transcript(&path, "next.jsonl", "s2", b"");
        let mut writer = harness.writer();
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        let mut owed = VecDeque::new();
        sources
            .resume(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        if guard != Guard::Current {
            bindings.commit(hop_at(2, "tmux", Some(&old), &new, BindingCause::Clear, ""));
            sources.follow(&mut writer).unwrap();
        }
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        owed.clear();
        if guard == Guard::Behind {
            bindings.commit(resumed(3, "tmux", &new));
        } else if guard == Guard::Unresolved {
            let store = writer.store();
            let (serial, anchor_id) = (store.ledger().next_serial(), store.ledger().anchor());
            store
                .append_ledger(LedgerEntry::Prepared {
                    tool_card_members: Vec::new(),
                    reply_to: None,
                    summary: None,
                    notice_origin: None,
                    nonce: None,
                    local_retry: None,
                    serial,
                    unit_key: unit("unknown:0"),
                    piece_index: 0,
                    payload: "in flight".into(),
                    anchor_id,
                    epoch: 1,
                })
                .unwrap();
        } else if guard == Guard::Unread {
            append(&path, &row("m-unread", "unread before vanish"));
        }
        let saved = path.with_extension("saved");
        std::fs::rename(&path, &saved).unwrap();
        let result = sources.capture(&mut writer, &mut deriver, &mut owed);
        if guard != Guard::Ready {
            assert!(matches!(
                result,
                Err(WriterAlarm::HaltedMissingSource { .. })
            ));
            assert!(!sources.is_parked(&old));
            assert!(!writer.store().cursor(&old).unwrap().retired);
            if guard != Guard::Behind {
                continue;
            }
            sources.follow(&mut writer).unwrap();
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
        } else {
            result.unwrap();
        }
        assert!(!sources.is_parked(&old));
        assert!(writer.store().cursor(&old).unwrap().retired);
        if guard == Guard::Ready {
            drop((sources, writer, deriver, owed));
            writer = harness.writer();
            sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
            deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            owed = VecDeque::new();
            sources
                .resume(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            owed.clear();
            tokio::time::advance(RETIRED_WATCH + std::time::Duration::from_secs(60)).await;
            sources.tend(&mut writer).unwrap();
        }
        std::fs::rename(&saved, &path).unwrap();
        append(&path, &row("m1", "after return"));
        sources.tend(&mut writer).unwrap();
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        while let Some(item) = owed.pop_front() {
            writer.deliver(&item).await;
        }
        assert_eq!(harness.port.posts(), ["after return"]);
        assert!(!writer.store().cursor(&old).unwrap().retired);
    }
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

#[tokio::test(start_paused = true)]
async fn a_late_codex_error_posts_from_an_ended_source_whose_turn_was_still_open() {
    let fixture =
        include_str!("../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    let rows: Vec<_> = fixture
        .lines()
        .map(|line| {
            let mut row: serde_json::Value = serde_json::from_str(line).unwrap();
            row["timestamp"] = Utc::now().to_rfc3339().into();
            codex_line(row)
        })
        .collect();
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings.clone());
    append(&a_path, &rows[0]);
    polls(3).await;
    let meta = serde_json::json!({"type": "event_msg", "payload": {"type": "token_count"}});
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &codex_line(meta));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(14).await;
    halt(stop, task).await;
    assert!(retired(&harness, &a), "[setup] ended");
    age_segments(&harness, &a, 6);

    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings);
    polls(3).await;
    assert!(
        harness.channel().retained_segments(&a) > 0,
        "the open turn pins the aged spool"
    );
    append(&a_path, &rows[2]);
    polls(4).await;
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 2, "[i10217:open-turn] {posts:?}");
    assert!(posts[0].contains("계정 사용량 한도"));
    assert!(
        posts[1].starts_with("-# 답변 실행 실패\n-# 작업 정보 · "),
        "{posts:?}"
    );
    polls(14).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), posts, "[i10217:open-turn] once");
    assert_eq!(harness.channel().retained_segments(&a), 0, "turn closed");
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

    let (harness, path, old, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings.clone());
    append(
        &path,
        &announced(serde_json::json!({"type": "AgentMessage", "id": "msg_last"})),
    );
    polls(3).await;
    halt(stop, task).await;
    let mut writer = harness.writer();
    let cap = writer.store().spool_bytes();
    writer.store().set_limits_for_test(u64::MAX, cap);
    append(&path, &answer("msg_last", "last part"));
    let (_, next) = transcript(&path, "next.jsonl", "s2", b"");
    bindings.commit(rotate(2, &old, &next, BindingCause::Clear));
    let (_stop, task) = spawn_with(writer, ShadowProvider::Codex, bindings.clone());
    use crate::test_support::wait::{WAIT_CAP, await_within};
    await_within(task, WAIT_CAP)
        .await
        .unwrap()
        .expect("no space for the old tail");
    assert_eq!(
        harness.alarms.taken(),
        [
            WriterAlarm::SpoolFull,
            WriterAlarm::RotationStalled { source: old }
        ]
    );
    assert!(harness.port.posts().is_empty());
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings);
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["last part"]);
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
    age_segments(&harness, &a, 8);
    age_segments(&harness, &b, 8);
    let mut actor = resume_gc_actor(&harness, &bindings);
    actor.collect_settled_for_test();
    let store = actor.writer_mut_for_test().store();
    assert_eq!(
        [&a, &b].map(|source| store.retained_segments(source)),
        [1, 1]
    );
    assert_eq!(harness.port.posts(), posts);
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
    age_segments(&harness, &a, 6);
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
    let (_, next) = transcript(&path, "next.jsonl", "s2", b"");
    bindings.commit(rotate(2, &source, &next, BindingCause::Clear));
    {
        let mut store = harness.channel();
        store.attach_source(&next).unwrap();
        store.set_binding_checkpoint(2).unwrap();
    }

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

type GcActor =
    crate::services::tui_o::writer::actor::Actor<FakePort, Arc<FakeLease>, Alarms, FakeBindings>;

fn resume_gc_actor(h: &Harness, bindings: &Arc<FakeBindings>) -> GcActor {
    let provider = ShadowProvider::Claude;
    let mut actor = crate::services::tui_o::writer::actor::Actor::new_for_test(
        h.writer(),
        UnitDeriver::new(CHANNEL, provider),
        super::super::super::rotation::Sources::new(CHANNEL, provider, bindings.clone()),
        bindings.clone(),
    );
    actor.resume_sources_for_test().unwrap();
    actor
}

fn age_segments(h: &Harness, source: &SourceId, days: u64) -> Vec<(PathBuf, Vec<u8>)> {
    use std::time::{Duration, SystemTime};
    let dir = ledger_path(h).with_file_name(crate::services::tui_o::store::SPOOL_DIR);
    let prefix = format!("{}-", source_key(source));
    let mut segments: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&prefix)
                && path.extension().is_some_and(|ext| ext == "seg")
        })
        .collect();
    segments.sort();
    assert!(!segments.is_empty());
    segments
        .into_iter()
        .map(|path| {
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(days * 86400))
                .unwrap();
            let body = std::fs::read(&path).unwrap();
            (path, body)
        })
        .collect()
}

async fn spool_gc_fixture(hole: bool) -> (Harness, SourceId, SourceId, Arc<FakeBindings>) {
    let (h, path, old, bindings) = started(b"");
    let (mut sources, mut writer, mut deriver, mut owed) =
        reader_engine(&h, bindings.clone(), None);
    writer.store().set_limits_for_test(1, u64::MAX);
    let body = row("old", "old answer");
    append(&path, &body);
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(work) = owed.pop_front() {
        assert_eq!(writer.deliver(&work).await, Step::Done);
    }
    append(&path, &turn_end());
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(work) = owed.pop_front() {
        assert_eq!(writer.deliver(&work).await, Step::Done);
    }
    if hole {
        let scope = sources
            .replay_scope(&old, deriver.replay_projection(), Some(writer.store()))
            .unwrap();
        writer
            .store()
            .backfill_replay(&old, scope, &[0..body.len() as u64])
            .unwrap();
        assert!(!writer.store().settled_replay_allows_gc(&old));
    }
    let (_, latest) = transcript(
        &path,
        "next.jsonl",
        "next",
        &[row("latest", "latest answer"), turn_end()].concat(),
    );
    bindings.commit(rotate(2, &old, &latest, BindingCause::Clear));
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(work) = owed.pop_front() {
        assert_eq!(writer.deliver(&work).await, Step::Done);
    }
    assert_eq!(h.port.posts(), ["old answer", "latest answer"]);
    assert!(!writer.store().cursor(&old).unwrap().retired);
    assert_eq!(writer.store().retained_segments(&old), 2);
    drop((sources, writer, deriver, owed));
    (h, old, latest, bindings)
}

#[tokio::test(start_paused = true)]
async fn seven_day_spool_gc_is_historical_source_only_and_keeps_ledger_and_originals() {
    use crate::services::tui_o::writer::progress::Publisher;
    for (missing, hole, old_days, last_recent) in [
        (false, false, 8, false),
        (true, false, 8, false),
        (false, true, 8, false),
        (false, true, 6, false),
        (false, true, 8, true),
    ] {
        let (h, old, latest, bindings) = spool_gc_fixture(hole).await;
        let old_body = std::fs::read(&old.path).unwrap();
        let latest_body = std::fs::read(&latest.path).unwrap();
        if missing {
            std::fs::remove_file(&old.path).unwrap();
        }
        let saved_segments = age_segments(&h, &old, old_days);
        if last_recent {
            std::fs::File::open(&saved_segments.last().unwrap().0)
                .unwrap()
                .set_modified(std::time::SystemTime::now())
                .unwrap();
        }
        age_segments(&h, &latest, 8);
        let before = std::fs::read(ledger_path(&h)).unwrap();
        let expected_cursor = h.channel().cursor(&old).unwrap().clone();
        let mut actor = resume_gc_actor(&h, &bindings);
        assert!(actor.owed_for_test().is_empty());
        if hole {
            assert!(
                !actor
                    .writer_mut_for_test()
                    .store()
                    .settled_replay_allows_gc(&old)
            );
        }
        actor.collect_settled_for_test();
        assert!(!actor.writer_for_test().is_stopped());
        let expired = old_days >= 7 && !last_recent;
        let store = actor.writer_mut_for_test().store();
        if expired {
            assert_eq!(
                store.retained_segments(&old),
                0,
                "missing={missing} hole={hole}"
            );
            assert_eq!(store.cursor(&old).unwrap(), &expected_cursor);
        } else {
            assert_eq!(store.retained_segments(&old), 2, "last segment still young");
        }
        assert_eq!(store.retained_segments(&latest), 1);
        assert!(std::fs::read(ledger_path(&h)).unwrap().starts_with(&before));
        assert_eq!(std::fs::read(&latest.path).unwrap(), latest_body);
        if missing {
            assert!(!old.path.exists());
        } else {
            assert_eq!(std::fs::read(&old.path).unwrap(), old_body);
        }
        drop(actor);

        if expired && hole {
            for (path, bytes) in saved_segments {
                std::fs::write(path, bytes).unwrap();
            }
        }
        let mut actor = resume_gc_actor(&h, &bindings);
        let publisher = Publisher::new(CHANNEL);
        actor.deliver_owed_for_test(&publisher).await;
        if expired {
            assert_eq!(
                actor.writer_mut_for_test().store().retained_segments(&old),
                0
            );
        }
        assert_eq!(h.port.posts(), ["old answer", "latest answer"]);
        append(
            &latest.path,
            &[row("novel", "novel answer"), turn_end()].concat(),
        );
        actor
            .refresh_for_test(ShadowProvider::Claude)
            .await
            .unwrap();
        actor.read_sources_for_test();
        actor.deliver_owed_for_test(&publisher).await;
        assert_eq!(
            h.port.posts(),
            ["old answer", "latest answer", "novel answer"]
        );
        assert!(!actor.writer_for_test().is_stopped());
        assert!(std::fs::read(ledger_path(&h)).unwrap().starts_with(&before));
    }
}

#[tokio::test(start_paused = true)]
async fn recent_retired_orphan_spool_is_collected_without_a_reader_but_latest_is_not() {
    use crate::services::tui_o::writer::progress::Publisher;
    let (h, path, latest, _) = started(b"");
    let past_body = turn_end();
    let (_, old) = transcript(&path, "old.jsonl", "old", &past_body);
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(bound(
        1,
        None,
        BindingTarget::Source(old.clone()),
        BindingCause::Startup,
        None,
    ));
    bindings.commit(rotate(2, &old, &latest, BindingCause::Clear));
    h.channel().set_binding_checkpoint(2).unwrap();
    let (mut sources, mut writer, mut deriver, mut owed) =
        reader_engine(&h, bindings.clone(), None);
    append(
        &path,
        &[row("latest", "latest answer"), turn_end()].concat(),
    );
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(work) = owed.pop_front() {
        assert_eq!(writer.deliver(&work).await, Step::Done);
    }
    let store = writer.store();
    assert!(store.cursor(&old).is_none());
    store.attach_source(&old).unwrap();
    let mut capture = SourceCapture::open(old.clone(), 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("missing historical batch");
    };
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    store.set_retired(&old, true).unwrap();
    store.set_retired(&latest, true).unwrap();
    drop(writer);
    age_segments(&h, &latest, 8);
    let before = std::fs::read(ledger_path(&h)).unwrap();
    let mut writer = h.writer();
    writer
        .store()
        .backfill_replay(&old, (0, 0, 0), &[])
        .unwrap();
    let mut actor = crate::services::tui_o::writer::actor::Actor::new_for_test(
        writer,
        deriver,
        sources,
        bindings.clone(),
    );
    actor.collect_settled_for_test();
    assert!(!actor.writer_for_test().is_stopped());
    let store = actor.writer_mut_for_test().store();
    assert_eq!(store.retained_segments(&old), 0);
    assert_eq!(store.retained_segments(&latest), 1);
    assert_eq!(std::fs::read(&old.path).unwrap(), past_body);
    assert!(std::fs::read(ledger_path(&h)).unwrap().starts_with(&before));
    drop(actor);

    let mut actor = resume_gc_actor(&h, &bindings);
    actor.deliver_owed_for_test(&Publisher::new(CHANNEL)).await;
    actor.collect_settled_for_test();
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .retained_segments(&latest),
        1
    );
    assert_eq!(h.port.posts(), ["latest answer"]);
    assert!(!actor.writer_for_test().is_stopped());
}

#[tokio::test(start_paused = true)]
async fn old_spool_gc_respects_undecided_boundaries_and_provisional_parent_pins() {
    use crate::services::tui_o::store::rotation::HotCandidate;
    for hot in [false, true] {
        let marker = codex_line(serde_json::json!({"type":"file-history-snapshot"}));
        let (h, path, a, bindings) = started(b"");
        append(&path, &marker);
        let (_, b) = transcript(&path, "b.jsonl", "s2", &marker);
        let (_, c) = transcript(&path, "c.jsonl", "s3", &marker);
        bindings.commit(rotate(
            2,
            &a,
            &b,
            if hot {
                BindingCause::Unknown
            } else {
                BindingCause::Clear
            },
        ));
        bindings.commit(rotate(3, &b, &c, BindingCause::Clear));
        let mut store = h.channel();
        for source in [&a, &b, &c] {
            store.attach_source(source).unwrap();
            let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
            let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
                panic!("missing spool batch");
            };
            store.append_spool(&batch, &capture.prefix_hash()).unwrap();
            store.set_retired(source, source != &c).unwrap();
            age_segments(&h, source, 8);
        }
        let mut rotation = Rotation::default();
        for (source, seq) in [(&a, 1), (&b, 2), (&c, 3)] {
            rotation
                .links
                .insert(source_key(source), owed_link(source, seq));
        }
        if hot {
            let link = rotation.links.get_mut(&source_key(&b)).unwrap();
            link.boundary = Boundary::Pending {
                candidates: vec![0],
            };
            link.hot_candidate = Some(HotCandidate {
                channel: CHANNEL,
                pane: "tmux".into(),
                nonce: "nonce".into(),
                parent: a.clone(),
            });
        } else {
            rotation.links.get_mut(&source_key(&a)).unwrap().boundary = Boundary::Undecided;
            rotation.links.get_mut(&source_key(&b)).unwrap().boundary = Boundary::Pending {
                candidates: vec![0],
            };
        }
        store.write_rotation(&rotation).unwrap();
        store.set_binding_checkpoint(3).unwrap();
        drop(store);
        let mut actor = resume_gc_actor(&h, &bindings);
        assert!(actor.owed_for_test().is_empty());
        let rotation = actor.writer_mut_for_test().store().rotation().unwrap();
        assert!(matches!(
            rotation.link(&b).map(|link| &link.boundary),
            Some(Boundary::Pending { .. })
        ));
        assert_eq!(rotation.link(&b).unwrap().hot_candidate.is_some(), hot);
        actor.collect_settled_for_test();
        assert!(!actor.writer_for_test().is_stopped());
        let store = actor.writer_mut_for_test().store();
        assert_eq!(
            [&a, &b, &c].map(|source| store.retained_segments(source)),
            [1, 1, 1],
            "hot={hot}"
        );
        assert!(h.port.posts().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn idle_writer_collects_at_the_seven_day_threshold_without_a_new_input() {
    use crate::services::tui_o::writer::actor::run_channel_at;
    use std::time::{Duration, SystemTime};

    let (h, old, latest, bindings) = spool_gc_fixture(false).await;
    let now = SystemTime::now();
    for (segment, _) in age_segments(&h, &old, 8) {
        std::fs::File::open(segment)
            .unwrap()
            .set_modified(now - Duration::from_secs(7 * 86400 - 4))
            .unwrap();
    }
    let before = std::fs::read(ledger_path(&h)).unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(run_channel_at(
        h.writer(),
        ShadowProvider::Claude,
        bindings.clone(),
        stopped,
        now.into(),
    ));
    polls(2).await;
    assert!(
        h.channel().retained_segments(&old) > 0,
        "the last segment is too young"
    );
    polls(5).await;
    let store = h.channel();
    assert!(
        !store.cursor(&old).unwrap().retired,
        "before the ordinary retirement window"
    );
    assert_eq!(
        store.retained_segments(&old),
        0,
        "age crossed without new input or binding"
    );
    assert_eq!(store.retained_segments(&latest), 1);
    assert_eq!(h.port.posts(), ["old answer", "latest answer"]);
    assert!(std::fs::read(ledger_path(&h)).unwrap().starts_with(&before));
    drop(store);
    halt(stop, task).await;
    let (stop, task) = spawn_with(h.writer(), ShadowProvider::Claude, bindings);
    polls(3).await;
    assert_eq!(h.port.posts(), ["old answer", "latest answer"]);
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn a_full_single_segment_can_be_collected_to_accept_a_pending_active_batch() {
    use crate::services::tui_o::writer::actor::Actor;
    use crate::services::tui_o::writer::progress::Publisher;

    let (h, path, source, bindings) = started(b"");
    let (mut sources, mut writer, mut deriver, mut owed) =
        reader_engine(&h, bindings.clone(), None);
    let body = "x".repeat(800);
    append(&path, &[row("one", &body), turn_end()].concat());
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(work) = owed.pop_front() {
        assert_eq!(writer.deliver(&work).await, Step::Done);
    }
    let cap = writer.store().spool_bytes();
    writer.store().set_limits_for_test(u64::MAX, cap);
    let before = writer.store().cursor(&source).unwrap().clone();
    assert_eq!(writer.store().retained_segments(&source), 1);
    append(&path, &[row("two", "pending answer"), turn_end()].concat());
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    assert_eq!(h.alarms.taken(), [WriterAlarm::SpoolFull]);
    assert!(owed.is_empty());
    assert_eq!(writer.store().cursor(&source).unwrap(), &before);
    let mut actor = Actor::new_for_test(writer, deriver, sources, bindings);
    actor.collect_settled_for_test();
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .retained_segments(&source),
        0
    );
    assert_eq!(
        actor.writer_mut_for_test().store().cursor(&source).unwrap(),
        &before
    );
    actor
        .refresh_for_test(ShadowProvider::Claude)
        .await
        .unwrap();
    actor.read_sources_for_test();
    actor.deliver_owed_for_test(&Publisher::new(CHANNEL)).await;
    assert_eq!(h.port.posts(), [body, "pending answer".into()]);
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .retained_segments(&source),
        1
    );
    assert!(!actor.writer_for_test().is_stopped());
}

#[tokio::test(start_paused = true)]
async fn a_waiting_binding_prevents_age_gc_from_using_an_outdated_current_source() {
    let (h, old, latest, bindings) = spool_gc_fixture(false).await;
    age_segments(&h, &old, 8);
    let mut actor = resume_gc_actor(&h, &bindings);
    bindings.commit(bound(
        3,
        Some(&latest),
        BindingTarget::Pending {
            payload_session_id: "returning".into(),
            payload_transcript_path: latest.path.with_file_name("returning.jsonl"),
        },
        BindingCause::Resume,
        None,
    ));
    actor.collect_settled_for_test();
    assert!(actor.writer_mut_for_test().store().retained_segments(&old) > 0);
    actor
        .refresh_for_test(ShadowProvider::Claude)
        .await
        .unwrap();
    actor.read_sources_for_test();
    actor.collect_settled_for_test();
    assert!(actor.writer_mut_for_test().store().retained_segments(&old) > 0);
    assert!(!actor.writer_for_test().is_stopped());
    assert_eq!(h.port.posts(), ["old answer", "latest answer"]);
}

const EXPIRED: &str = "output_expired";

fn typed(session: &str, id: &str, text: &str) -> Vec<u8> {
    codex_line(
        serde_json::json!({"type": "user", "uuid": id, "sessionId": session,
        "message": {"role": "user", "content": text}}),
    )
}

fn notice_key(id: &str) -> UnitKey {
    UnitKey {
        kind: UnitKind::InputNotice,
        ..unit(id)
    }
}

fn unpublished(source: &SourceId, id: &str, text: &str) -> LedgerEntry {
    recorded(source, id, text, Some(notice_key(id)))
}

fn recorded(source: &SourceId, id: &str, text: &str, unit_key: Option<UnitKey>) -> LedgerEntry {
    use crate::services::tui_o::shadow::SourceRange;
    use crate::services::tui_o::store::ledger::input_notices::{NoticeEntry, NoticeEvidence};

    let line = typed(&source.session_id, id, text);
    let evidence = Box::new(NoticeEvidence {
        record: SourceRange {
            source: source.clone(),
            start: 0,
            end: line.len() as u64,
        },
        raw_record: line[..line.len() - 1].to_vec(),
        prompt: Some(text.into()),
        prompt_sha256: Some(hex::encode(Sha256::digest(text))),
        unit_key,
        payload: None,
        origin: None,
    });
    LedgerEntry::InputNotice {
        entry: Box::new(NoticeEntry::Materialized { evidence }),
    }
}

const FOOTER: &str = "-# ✅ 완료";

fn answers(harness: &Harness) -> Vec<String> {
    let mut posts = harness.port.posts();
    posts.retain(|post| !post.starts_with(FOOTER));
    posts
}

fn closed_as(harness: &Harness, key: &UnitKey) -> Option<String> {
    let store = harness.channel();
    store.ledger().excluded(key).map(str::to_owned)
}

async fn ended(
    provider: ShadowProvider,
    old: &[u8],
    latest: &[u8],
) -> (Harness, SourceId, SourceId, Arc<FakeBindings>) {
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    append(&a_path, old);
    polls(3).await;
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", latest);
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(14).await;
    halt(stop, task).await;
    assert!(retired(&harness, &a), "[setup] ended");
    (harness, a, b, bindings)
}

async fn reopened_with(
    harness: &Harness,
    provider: ShadowProvider,
    bindings: &Arc<FakeBindings>,
    sources: [&SourceId; 2],
) -> [usize; 2] {
    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    polls(14).await;
    halt(stop, task).await;
    sources.map(|source| harness.channel().retained_segments(source))
}

#[tokio::test(start_paused = true)]
async fn a_turn_an_ended_session_left_open_closes_at_seven_days_and_frees_its_spool() {
    let provider = ShadowProvider::Claude;
    let unanswered = typed("s1", "a-typed", "a input");
    let unfinished = [unanswered.clone(), row("a1", "a answer")].concat();
    let latest = [typed("s2", "b-typed", "b input"), row("b1", "b answer")].concat();
    for old in [unanswered, unfinished] {
        for (days, left) in [(6, 1), (8, 0)] {
            let (harness, a, b, bindings) = ended(provider, &old, &latest).await;
            let posts = harness.port.posts();
            age_segments(&harness, &a, days);
            age_segments(&harness, &b, 8);
            let retained = reopened_with(&harness, provider, &bindings, [&a, &b]).await;
            assert_eq!(retained, [left, 1], "days={days}");
            assert_eq!(harness.port.posts(), posts, "days={days}");
            assert_eq!(harness.alarms.taken(), [], "days={days}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_an_ended_session_only_announced_expires_without_a_post() {
    let provider = ShadowProvider::Codex;
    let event = |payload| codex_line(serde_json::json!({"type": "event_msg", "payload": payload}));
    let announced = event(serde_json::json!({"type": "item_completed", "item": {
        "type": "AgentMessage", "id": "msg_a",
        "content": [{"type": "Text", "text": "never sealed"}]}}));
    let latest = event(serde_json::json!({"type": "token_count"}));
    for (days, left) in [(6, 1), (8, 0)] {
        let (harness, a, b, bindings) = ended(provider, &announced, &latest).await;
        age_segments(&harness, &a, days);
        age_segments(&harness, &b, 8);
        let retained = reopened_with(&harness, provider, &bindings, [&a, &b]).await;
        assert_eq!(retained, [left, 1], "days={days}");
        assert!(harness.port.posts().is_empty(), "days={days}");
    }
}

async fn left_unposted() -> (Harness, PathBuf, [SourceId; 2], Arc<FakeBindings>) {
    let (harness, a_path, a, bindings) = started(b"");
    harness.lease.busy.store(true, Ordering::SeqCst);
    let provider = ShadowProvider::Claude;
    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    append(&a_path, &[row("old", "old answer"), turn_end()].concat());
    polls(3).await;
    let latest = [row("latest", "latest answer"), turn_end()].concat();
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &latest);
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(3).await;
    halt(stop, task).await;
    assert!(harness.port.posts().is_empty(), "[setup] nothing posted");
    harness.lease.busy.store(false, Ordering::SeqCst);
    (harness, a_path, [a, b], bindings)
}

#[tokio::test(start_paused = true)]
async fn an_answer_an_ended_session_left_unposted_is_not_posted_after_seven_days() {
    for (days, grown) in [(6, false), (8, false), (8, true)] {
        let case = format!("days={days} grown={grown}");
        let (harness, a_path, [a, b], bindings) = left_unposted().await;
        age_segments(&harness, &a, days);
        if grown {
            append(&a_path, &row("tail", "tail answer"));
        }
        let sources = [&a, &b];
        let [retained, _] =
            reopened_with(&harness, ShadowProvider::Claude, &bindings, sources).await;
        let mut posts = harness.port.posts();
        posts.retain(|post| post != "tail answer");
        for post in &mut posts {
            if post.starts_with(FOOTER) {
                post.truncate(FOOTER.len());
            }
        }
        let closed = closed_as(&harness, &unit("old:0"));
        if days == 6 {
            assert_eq!(
                posts,
                ["old answer", FOOTER, "latest answer", FOOTER],
                "{case}"
            );
            assert_eq!(closed, None, "{case}");
        } else {
            assert_eq!(posts, ["latest answer", FOOTER], "{case}");
            assert_eq!(closed.as_deref(), Some(EXPIRED), "{case}");
        }
        if days == 8 && !grown {
            assert_eq!(retained, 0, "{case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn stale_binding_must_not_expire_a_resumed_source() {
    let (harness, _, [a, b], bindings) = left_unposted().await;
    age_segments(&harness, &a, 8);
    let (mut sources, mut writer, mut deriver, _owed) =
        reader_engine(&harness, bindings.clone(), None);
    let now = std::time::SystemTime::now();
    let judged = sources.expire_turns(&mut deriver, writer.store(), now);
    assert!(
        judged.unwrap().contains(&a),
        "[setup] b is the latest source"
    );

    bindings.commit(rotate(3, &b, &a, BindingCause::Resume));
    assert!(!sources.retention_caught_up());
    let judged = sources.expire_turns(&mut deriver, writer.store(), now);
    let undecided = judged.expect_err("the log already names a again");
    assert!(undecided.contains(&a));

    sources.follow(&mut writer).unwrap();
    assert!(sources.retention_caught_up());
    let judged = sources.expire_turns(&mut deriver, writer.store(), now);
    assert!(!judged.unwrap().contains(&a), "a is the latest source");
}

#[tokio::test(start_paused = true)]
async fn an_old_answer_waits_for_an_unapplied_binding_then_posts_or_expires() {
    use crate::services::tui_o::store::ledger::LocalRetryMark;
    use crate::services::tui_o::writer::actor::WAIT_LIMIT_FOR_TEST;
    use crate::services::tui_o::writer::progress::Publisher;

    let later = Utc::now() + chrono::TimeDelta::minutes(5);
    for (returned, refused) in [(true, false), (false, false), (true, true), (false, true)] {
        let case = format!("returned={returned} refused={refused}");
        let (harness, a_path, [a, b], bindings) = left_unposted().await;
        if refused {
            let mut store = harness.channel();
            let (serial, anchor_id) = (store.ledger().next_serial(), store.ledger().anchor());
            let prepared = LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                nonce: None,
                local_retry: Some(LocalRetryMark::Budget),
                serial,
                unit_key: unit("old:0"),
                piece_index: 0,
                payload: "old answer".into(),
                anchor_id,
                epoch: 1,
            };
            store.append_ledger(prepared).unwrap();
            store
                .append_ledger(LedgerEntry::NotFound { serial })
                .unwrap();
        }
        age_segments(&harness, &a, 8);
        let mut actor = resume_gc_actor(&harness, &bindings);
        let (_, c) = transcript(&a_path, "c.jsonl", "s3", b"");
        bindings.commit(if returned {
            rotate(3, &b, &a, BindingCause::Resume)
        } else {
            rotate(3, &b, &c, BindingCause::Clear)
        });
        let progress = Publisher::new(CHANNEL);
        let now = std::time::SystemTime::now();
        actor.expire_sources_for_test(now).await;
        let writer = actor.writer_mut_for_test();
        writer.retry_local_for_test(later).await;
        actor.deliver_owed_for_test(&progress).await;
        let held: &[&str] = if refused { &[] } else { &["latest answer"] };
        assert_eq!(harness.port.posts(), held, "{case}");
        assert_eq!(closed_as(&harness, &unit("old:0")), None, "{case}");
        actor.observe_waiting_for_test(true);
        tokio::time::advance(WAIT_LIMIT_FOR_TEST * 2).await;
        actor.observe_waiting_for_test(true);
        let alarms = harness.alarms.taken();
        let reported = matches!(alarms[..], [WriterAlarm::WaitingTooLong { .. }]);
        assert!(reported, "{case}: {alarms:?}");

        let provider = ShadowProvider::Claude;
        actor.refresh_for_test(provider).await.unwrap();
        actor.read_sources_for_test();
        actor.expire_sources_for_test(now).await;
        let writer = actor.writer_mut_for_test();
        writer.retry_local_for_test(later).await;
        actor.deliver_owed_for_test(&progress).await;
        assert!(!actor.writer_for_test().is_stopped(), "{case}");
        let closed = closed_as(&harness, &unit("old:0"));
        let expected: &[&str] = match (returned, refused) {
            (true, false) => &["latest answer", "old answer"],
            (true, true) => &["old answer", "latest answer"],
            (false, _) => &["latest answer"],
        };
        assert_eq!(harness.port.posts(), expected, "{case}");
        assert_eq!(closed.as_deref(), (!returned).then_some(EXPIRED), "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn live_local_retry_from_aged_source_waits_and_expires() {
    use crate::services::tui_o::writer::progress::Publisher;

    let provider = ShadowProvider::Claude;
    for returned in [true, false] {
        let (harness, a_path, a, bindings) = started(b"");
        harness.lease.busy.store(true, Ordering::SeqCst);
        let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
        append(&a_path, &[row("old", "old answer"), turn_end()].concat());
        polls(3).await;
        halt(stop, task).await;
        assert!(harness.port.posts().is_empty(), "[setup] nothing posted");
        harness.lease.busy.store(false, Ordering::SeqCst);
        age_segments(&harness, &a, 8);

        harness.port.say(BOT + 1, "readable");
        harness
            .port
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Unsent);
        let mut actor = resume_gc_actor(&harness, &bindings);
        let progress = Publisher::new(CHANNEL);
        actor.deliver_owed_for_test(&progress).await;
        let writer = actor.writer_mut_for_test();
        assert!(writer.has_local_retry_for_test(), "[setup] not found");
        assert_eq!(harness.port.posts(), ["old answer"], "[setup] sent once");

        let (_, b) = transcript(&a_path, "b.jsonl", "s2", b"");
        bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
        if returned {
            bindings.commit(rotate(3, &b, &a, BindingCause::Resume));
        }
        let now = std::time::SystemTime::now();
        let later = Utc::now() + chrono::TimeDelta::minutes(5);
        actor.expire_sources_for_test(now).await;
        let writer = actor.writer_mut_for_test();
        writer.retry_local_for_test(later).await;
        let case = format!("returned={returned}");
        assert_eq!(harness.port.posts(), ["old answer"], "{case}: undecided");

        actor.refresh_for_test(provider).await.unwrap();
        actor.read_sources_for_test();
        actor.expire_sources_for_test(now).await;
        let writer = actor.writer_mut_for_test();
        writer.retry_local_for_test(later).await;
        actor.deliver_owed_for_test(&progress).await;
        assert!(!actor.writer_for_test().is_stopped(), "{case}");
        let sent = harness.port.posts().len();
        assert_eq!(sent, if returned { 2 } else { 1 }, "{case}: decided");
        let closed = closed_as(&harness, &unit("old:0"));
        assert_eq!(closed.as_deref(), (!returned).then_some(EXPIRED), "{case}");
        assert_eq!(actor.progress_for_test().debt, 0, "{case}: nothing owed");
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_answer_waits_until_a_pending_binding_names_its_source() {
    for returned in [true, false] {
        let (harness, a_path, [a, b], bindings) = left_unposted().await;
        age_segments(&harness, &a, 8);
        let (_, c) = transcript(&a_path, "c.jsonl", "s3", b"");
        let named = if returned { &a } else { &c };
        let target = BindingTarget::Pending {
            payload_session_id: named.session_id.clone(),
            payload_transcript_path: named.path.clone(),
        };
        bindings.commit(bound(3, Some(&b), target, BindingCause::Resume, None));
        let provider = ShadowProvider::Claude;
        let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
        polls(14).await;
        let closed = closed_as(&harness, &unit("old:0"));
        assert_eq!(answers(&harness), ["latest answer"], "{returned}");
        assert_eq!(closed, None, "returned={returned}");

        let resolved = BindingRecord::Resolved {
            resolves_seq: 3,
            source: named.clone(),
        };
        bindings.commit(event(4, resolved, Utc::now()));
        polls(14).await;
        halt(stop, task).await;
        let closed = closed_as(&harness, &unit("old:0"));
        if returned {
            assert_eq!(answers(&harness), ["latest answer", "old answer"]);
            assert_eq!(closed, None);
        } else {
            assert_eq!(answers(&harness), ["latest answer"]);
            assert_eq!(closed.as_deref(), Some(EXPIRED));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_damaged_binding_log_never_expires_an_old_answer_by_guess() {
    for cut in [true, false] {
        let (harness, _, [a, b], bindings) = left_unposted().await;
        age_segments(&harness, &a, 8);
        if cut {
            bindings.events.lock().unwrap().pop();
        } else {
            bindings.fail(Some("unreadable"));
        }
        let provider = ShadowProvider::Claude;
        let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
        polls(14).await;
        let posts: &[&str] = if cut {
            &["old answer", "latest answer"]
        } else {
            &["latest answer"]
        };
        assert_eq!(answers(&harness), posts, "cut={cut}");
        let unreadable = |alarm| matches!(alarm, WriterAlarm::BindingLogUnavailable { .. });
        let alarmed = harness.alarms.taken().into_iter().any(unreadable);
        assert_eq!(alarmed, !cut);
        if !cut {
            bindings.fail(None);
            bindings.commit(rotate(3, &b, &a, BindingCause::Resume));
            polls(14).await;
            assert_eq!(answers(&harness), ["latest answer", "old answer"]);
        }
        halt(stop, task).await;
        assert_eq!(closed_as(&harness, &unit("old:0")), None, "cut={cut}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_answer_whose_post_result_is_unknown_is_settled_and_never_sent_again() {
    for reached in [false, true] {
        let (harness, _, [a, b], bindings) = left_unposted().await;
        let mut store = harness.channel();
        let (serial, anchor_id) = (store.ledger().next_serial(), store.ledger().anchor());
        store
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                nonce: None,
                local_retry: None,
                serial,
                unit_key: unit("old:0"),
                piece_index: 0,
                payload: "old answer".into(),
                anchor_id,
                epoch: 1,
            })
            .unwrap();
        drop(store);
        if reached {
            harness.port.say(BOT, "old answer");
        }
        harness.port.use_fast_settlement();
        age_segments(&harness, &a, 8);
        let sources = [&a, &b];
        let [retained, _] =
            reopened_with(&harness, ShadowProvider::Claude, &bindings, sources).await;
        assert_eq!(answers(&harness), ["latest answer"], "reached={reached}");
        let closed = closed_as(&harness, &unit("old:0"));
        assert_eq!(closed.as_deref(), Some(EXPIRED), "reached={reached}");
        let store = harness.channel();
        assert_eq!(store.ledger().unresolved(), None, "reached={reached}");
        assert_eq!(retained, 0, "reached={reached}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_closed_turn_its_last_input_row_reopens_at_the_proof_end_expires_at_seven_days() {
    use crate::services::tui_o::writer::actor::{Actor, fresh_resume::configured_deriver};
    use crate::services::tui_o::writer::rotation::Sources;

    let provider = ShadowProvider::Claude;
    let last = typed("s1", "a-last", "last input");
    let rows = [
        typed("s1", "a-first", "first input"),
        turn_end(),
        last.clone(),
    ]
    .concat();
    let through = rows.len() as u64;
    let hole = through - last.len() as u64..through;
    for (days, left) in [(6, 1), (8, 0)] {
        let (harness, a_path, a, bindings) = started(b"");
        append(&a_path, &rows);
        let mut capture = SourceCapture::open(a.clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("missing batch")
        };
        let (_, b) = transcript(&a_path, "b.jsonl", "s2", b"");
        bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
        let mut store = harness.channel();
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
        store.set_retired(&a, true).unwrap();
        store.attach_source(&b).unwrap();
        store.set_binding_checkpoint(2).unwrap();
        drop(store);
        age_segments(&harness, &a, days);

        let mut writer = harness.writer();
        let deriver = configured_deriver(CHANNEL, provider, writer.store().ledger());
        let scope = (0, 0, deriver.replay_projection());
        let store = writer.store();
        store
            .backfill_replay(&a, scope, std::slice::from_ref(&hole))
            .unwrap();
        assert!(store.full_spool_proof(&a, scope), "[setup] certified");
        assert_eq!(store.cursor(&a).unwrap().captured_through, hole.end);
        let sources = Sources::new(CHANNEL, provider, bindings.clone());
        let mut actor = Actor::new_for_test(writer, deriver, sources, bindings.clone());
        actor.resume_sources_for_test().unwrap();
        assert!(
            actor.deriver_mut_for_test().needs_rows_of(&a),
            "[setup] the row ending at the proof end reopened its turn"
        );
        drop(actor);

        let [retained, _] = reopened_with(&harness, provider, &bindings, [&a, &b]).await;
        assert_eq!(retained, left, "days={days}");
        assert!(harness.port.posts().is_empty(), "days={days}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_idle_writer_closes_an_open_turn_at_the_seven_day_threshold() {
    use crate::services::tui_o::writer::actor::run_channel_at;
    use std::time::{Duration, SystemTime};

    let provider = ShadowProvider::Claude;
    let latest = [row("b1", "b answer"), turn_end()].concat();
    let (harness, a, b, bindings) =
        ended(provider, &typed("s1", "a-typed", "a input"), &latest).await;
    let posts = harness.port.posts();
    let now = SystemTime::now();
    for (segment, _) in age_segments(&harness, &a, 8) {
        std::fs::File::open(segment)
            .unwrap()
            .set_modified(now - Duration::from_secs(7 * 86400 - 4))
            .unwrap();
    }
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(run_channel_at(
        harness.writer(),
        provider,
        bindings,
        stopped,
        now.into(),
    ));
    polls(2).await;
    assert_eq!(harness.channel().retained_segments(&a), 1, "too young");
    polls(5).await;
    assert_eq!(harness.channel().retained_segments(&a), 0, "no new input");
    assert_eq!(harness.channel().retained_segments(&b), 1);
    assert_eq!(harness.port.posts(), posts);
    halt(stop, task).await;
}

async fn three_sessions() -> (Harness, PathBuf, [SourceId; 3], Arc<FakeBindings>) {
    let provider = ShadowProvider::Claude;
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    append(&a_path, &typed("s1", "a-typed", "a input"));
    polls(3).await;
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &typed("s2", "b-typed", "b input"));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    polls(3).await;
    let (c_path, c) = transcript(&a_path, "c.jsonl", "s3", &typed("s3", "c-typed", "c input"));
    bindings.commit(rotate(3, &b, &c, BindingCause::Clear));
    polls(14).await;
    halt(stop, task).await;
    assert_eq!([&a, &b].map(|source| retired(&harness, source)), [true; 2]);
    (harness, c_path, [a, b, c], bindings)
}

#[tokio::test(start_paused = true)]
async fn a_younger_ended_source_and_the_latest_source_lose_nothing_to_expiry() {
    let provider = ShadowProvider::Claude;
    let (harness, c_path, [a, b, c], bindings) = three_sessions().await;
    let mut writer = harness.writer();
    for (source, id, text) in [
        (&a, "a-typed", "a input"),
        (&b, "b-typed", "b input"),
        (&c, "c-typed", "c input"),
    ] {
        writer
            .record_for_test(unpublished(source, id, text))
            .unwrap();
    }
    drop(writer);
    age_segments(&harness, &a, 8);
    let kept = [age_segments(&harness, &b, 6), age_segments(&harness, &c, 8)].concat();

    let (stop, task) = spawn_with(harness.writer(), provider, bindings);
    polls(14).await;
    let store = harness.channel();
    let retained = [&a, &b, &c].map(|source| store.retained_segments(source));
    assert_eq!(retained, [0, 1, 1]);
    for (segment, body) in kept {
        assert_eq!(std::fs::read(segment).unwrap(), body);
    }
    drop(store);
    let reasons = ["a-typed", "b-typed", "c-typed"].map(|id| closed_as(&harness, &notice_key(id)));
    assert_eq!(reasons, [Some(EXPIRED.to_owned()), None, None]);
    assert!(harness.port.posts().is_empty());
    append(&c_path, &row("c1", "c answer"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["c answer"]);
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn expired_partial_notice_releases_its_source() {
    let provider = ShadowProvider::Claude;
    let (harness, _, [a, b, c], bindings) = three_sessions().await;
    let mut writer = harness.writer();
    for (source, id, text) in [
        (&a, "a-typed", "a input"),
        (&b, "b-typed", "b input"),
        (&c, "c-typed", "c input"),
    ] {
        let partial = recorded(source, id, text, None);
        writer.record_for_test(partial).unwrap();
    }
    drop(writer);
    for (source, days) in [(&a, 8), (&b, 6), (&c, 8)] {
        age_segments(&harness, source, days);
    }
    let [a_left, b_left] = reopened_with(&harness, provider, &bindings, [&a, &b]).await;
    let c_left = harness.channel().retained_segments(&c);
    assert_eq!([a_left, b_left, c_left], [0, 1, 1]);
    assert_eq!(harness.alarms.taken(), []);

    let mut writer = harness.writer();
    let keyed = unpublished(&a, "a-typed", "a input");
    writer.record_for_test(keyed).unwrap();
    assert_eq!(writer.store().ledger().violation(), None);
    drop(writer);
    let closed = closed_as(&harness, &notice_key("a-typed"));
    assert_eq!(closed.as_deref(), Some(EXPIRED));
    let left = reopened_with(&harness, provider, &bindings, [&a, &b]).await;
    assert_eq!(left, [0, 1]);
    assert!(harness.port.posts().is_empty());
}
