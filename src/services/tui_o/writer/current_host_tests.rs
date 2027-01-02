use super::*;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::writer::actor::{Owing, spawn_projecting};
use crate::services::tui_o::writer::pieces::UnitDeriver;
use crate::services::tui_o::writer::rotation::Sources;

struct View {
    h: Harness,
    ids: [SourceId; 3],
    log: Arc<FakeBindings>,
}

impl View {
    fn new() -> Self {
        let (h, _, a) = switched_over(b"");
        let make = |session: &str| {
            let path = h._runtime.path().join(format!("{session}.jsonl"));
            std::fs::write(&path, b"").unwrap();
            source_id_for(session, &path).unwrap()
        };
        let ids = [a, make("b"), make("c")];
        append(
            &ids[0].path,
            b"{\"type\":\"progress\",\"uuid\":\"retained-evidence\"}\n",
        );
        let mut capture = SourceCapture::open(ids[0].clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("raw evidence must be captured")
        };
        h.channel()
            .append_spool(&batch, &capture.prefix_hash())
            .unwrap();
        h.gate.acquired();
        Self {
            h,
            ids,
            log: Arc::new(FakeBindings::new()),
        }
    }

    fn bind(&self, seq: u64, old: Option<usize>, new: usize) {
        self.log.commit(bound(
            seq,
            old.map(|i| &self.ids[i]),
            BindingTarget::Source(self.ids[new].clone()),
            BindingCause::Startup,
            None,
        ));
    }

    fn attach(&self, index: usize, seq: Option<u64>) {
        let mut store = self.h.channel();
        store.attach_source(&self.ids[index]).unwrap();
        if let Some(seq) = seq {
            let mut rotation = store.rotation().unwrap();
            rotation.links.insert(
                source_key(&self.ids[index]),
                SourceLink {
                    source: self.ids[index].clone(),
                    seq,
                    parent: None,
                    hot_candidate: None,
                    committed_at: Utc::now(),
                    boundary: Boundary::Owed { from: 0 },
                },
            );
            store.write_rotation(&rotation).unwrap();
        }
    }

    fn checkpoint(&self, seq: u64) {
        self.h.channel().set_binding_checkpoint(seq).unwrap();
    }

    fn resume(&self, absent: bool) -> (Sources<FakeBindings>, Result<(), WriterAlarm>) {
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, self.log.clone())
            .with_producer_absent(absent);
        let result = sources.resume(
            &mut self.h.writer(),
            &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
            &mut VecDeque::new(),
        );
        (sources, result)
    }
}

fn actor(view: &View, absent: bool) -> (watch::Sender<bool>, watch::Receiver<bool>, Actor, Raised) {
    let alarms = Raised::default();
    let writer = ChannelWriter::new(
        view.h.channel(),
        view.h.gate.clone(),
        view.h.port.clone(),
        view.h.lease.clone(),
        alarms.clone(),
    );
    let (stop, stopped) = watch::channel(false);
    let (resumed, ready) = watch::channel(false);
    let config = WriterConfig {
        enabled: true,
        producer_absent: absent,
    };
    let task = spawn_projecting(
        &config,
        None,
        writer,
        ShadowProvider::Claude,
        view.log.clone(),
        (stopped, resumed, Owing::default()),
    )
    .unwrap();
    (stop, ready, task, alarms)
}

async fn until(reason: &str, predicate: impl Fn() -> bool) {
    for _ in 0..120 {
        if predicate() {
            return;
        }
        polls(1).await;
        tokio::task::yield_now().await;
    }
    assert!(predicate(), "{reason}");
}

fn unapplied() -> View {
    let view = View::new();
    view.bind(1, None, 0);
    view.bind(2, Some(0), 1);
    view.checkpoint(1);
    assert!(view.h.channel().cursor(&view.ids[1]).is_none());
    std::fs::remove_file(&view.ids[0].path).unwrap();
    view
}

#[tokio::test(start_paused = true)]
async fn unapplied_new_bind_whose_source_is_missing_never_publishes_ready() {
    if !child_case(concat!(
        module_path!(),
        "::unapplied_new_bind_whose_source_is_missing_never_publishes_ready"
    )) {
        return;
    }
    let view = unapplied();
    std::fs::remove_file(&view.ids[1].path).unwrap();
    let (stop, ready, task, alarms) = actor(&view, false);
    until("failed unapplied bind must halt", || task.is_finished()).await;
    for _ in 0..3 {
        assert!(
            !*ready.borrow(),
            "an attach failure must never publish resumed"
        );
        assert!(!alarms.halted().is_empty());
        assert!(
            !alarms
                .1
                .lock()
                .unwrap()
                .iter()
                .any(|(_, state)| *state == "cleared"),
            "stale halt must survive failed pre-ready follow"
        );
        polls(1).await;
    }
    assert!(view.h.port.posts().is_empty());
    assert!(task.await.unwrap().is_some());
    drop(stop);
}

#[tokio::test(start_paused = true)]
async fn unresolved_pending_suffix_keeps_missing_source_halted() {
    if !child_case(concat!(
        module_path!(),
        "::unresolved_pending_suffix_keeps_missing_source_halted"
    )) {
        return;
    }
    for absent in [false, true] {
        let view = View::new();
        view.bind(1, None, 0);
        let mut pending = bound(
            2,
            Some(&view.ids[0]),
            BindingTarget::Pending {
                payload_session_id: "waiting".into(),
                payload_transcript_path: view.h._runtime.path().join("waiting.jsonl"),
            },
            BindingCause::Startup,
            None,
        );
        pending.tmux_session = "waiting-pane".into();
        view.log.commit(pending);
        let mut other = bound(
            3,
            None,
            BindingTarget::Source(view.ids[2].clone()),
            BindingCause::Startup,
            None,
        );
        other.tmux_session = "other-pane".into();
        view.log.commit(other);
        view.attach(2, Some(3));
        view.checkpoint(1);
        std::fs::remove_file(&view.ids[0].path).unwrap();
        let (sources, result) = view.resume(absent);
        assert_eq!(
            result.is_ok(),
            absent,
            "unresolved suffix makes current Unknown: {result:?}"
        );
        assert_eq!(sources.is_parked(&view.ids[0]), absent);
    }
}

#[tokio::test(start_paused = true)]
async fn rebound_current_source_lost_without_absence_stays_halted() {
    if !child_case(concat!(
        module_path!(),
        "::rebound_current_source_lost_without_absence_stays_halted"
    )) {
        return;
    }
    let view = View::new();
    view.bind(1, None, 0);
    view.checkpoint(1);
    view.bind(2, Some(0), 1);
    view.bind(3, Some(1), 0);
    let (mut sources, resumed) = view.resume(false);
    resumed.unwrap();
    sources.follow(&mut view.h.writer()).unwrap();
    drop(sources);
    assert_eq!(view.h.channel().binding_checkpoint().unwrap(), Some(3));
    std::fs::remove_file(&view.ids[0].path).unwrap();
    let (mut sources, result) = view.resume(false);
    result.unwrap();
    assert!(view.h.channel().cursor(&view.ids[0]).unwrap().retired);
    std::fs::write(&view.ids[0].path, b"{}\n").unwrap();
    let result = sources.tend(&mut view.h.writer());
    assert!(
        result.is_err(),
        "another file at the lost path must stay visible"
    );
    assert!(!sources.is_parked(&view.ids[0]));
}

#[tokio::test(start_paused = true)]
async fn parked_source_bound_again_halts_until_a_restart_reopens_it() {
    if !child_case(concat!(
        module_path!(),
        "::parked_source_bound_again_halts_until_a_restart_reopens_it"
    )) {
        return;
    }
    let view = View::new();
    view.bind(1, None, 0);
    view.checkpoint(1);
    view.bind(2, Some(0), 1);
    let held = view.ids[0].path.with_extension("held");
    std::fs::rename(&view.ids[0].path, &held).unwrap();
    let (stop, ready, task, alarms) = actor(&view, false);
    until("the historical source must park", || {
        *ready.borrow() || task.is_finished()
    })
    .await;
    assert!(*ready.borrow(), "{:?}", alarms.halted());
    view.bind(3, Some(1), 0);
    until("a parked source bound again must halt", || {
        task.is_finished()
    })
    .await;
    assert!(!alarms.halted().is_empty());
    assert_eq!(view.h.channel().binding_checkpoint().unwrap(), Some(2));
    assert!(task.await.unwrap().is_some());
    drop(stop);
    std::fs::rename(&held, &view.ids[0].path).unwrap();
    let (stop, ready, task, alarms) = actor(&view, false);
    until("a restart must reopen the returned source", || {
        *ready.borrow() || task.is_finished()
    })
    .await;
    assert!(*ready.borrow(), "{:?}", alarms.halted());
    assert_eq!(view.h.channel().binding_checkpoint().unwrap(), Some(3));
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn missing_parked_source_skips_replay_and_warning_after_restart() {
    use crate::services::tui_o::store::ledger::input_notices::{
        MigrationHistory, MigrationSnapshot, NoticeEntry,
    };

    const NAME: &str = concat!(
        module_path!(),
        "::missing_parked_source_skips_replay_and_warning_after_restart"
    );
    const PHASE: &str = "ADK_TEST_MISSING_PARK_BOOT_PHASE";
    const OWED: &str = "still owed from the missing source";
    const FOOTER: &str = "-# ✅ 완료";
    const RETURNED: &str = "only the returned source tail";
    const REPLAYED: &str = "resume replay records=";
    const NOTICE: &str = "pending-native-notice";

    if !child_case(NAME) {
        return;
    }
    if let Ok(phase) = std::env::var(PHASE) {
        let runtime = PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::io::stderr)
            .finish();
        let _logging = tracing::subscriber::set_default(subscriber);
        let h = Harness::new();
        *h.port.ledger.lock().unwrap() =
            Some(runtime.join(ledger_path(&h).strip_prefix(h._runtime.path()).unwrap()));
        if phase != "first" {
            h.port.say(BOT, OWED);
            h.port.say(BOT, FOOTER);
        }
        if phase == "missing_again" {
            h.port.say(BOT, RETURNED);
        }
        let io = TestIo::over(&h);
        let ready = Arc::new(Readiness::default());
        let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        install_boot(false);
        let _turns = matches!(phase.as_str(), "legacy" | "second")
            .then(|| crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL));
        p5::set_test_root(Some(&runtime));
        h.gate.acquired();
        crate::services::tui_o::writer::boot::capture();
        let tasks = start(ShadowProvider::Claude, true, || HostParts {
            io: io.clone(),
            runtime_root: Some(runtime.clone()),
            gate: h.gate.clone(),
            readiness: ready.clone(),
        });
        assert_eq!(tasks.len(), 1);
        until("writer must finish resume on the shared store", || {
            ready.accepts(CHANNEL) || !io.alarms.halted().is_empty()
        })
        .await;
        assert!(ready.accepts(CHANNEL), "{:?}", io.alarms.halted());
        let expected: &[&str] = match phase.as_str() {
            "first" => &[OWED, FOOTER],
            "legacy" | "second" | "missing_again" => &[],
            "returned" => &[RETURNED],
            _ => panic!("unknown fixture BOOT phase {phase}"),
        };
        if !expected.is_empty() {
            until("all owed output must post", || {
                h.port.posts().len() >= expected.len()
            })
            .await;
            polls(3).await;
        }
        let posts = h.port.posts();
        assert_eq!(posts.len(), expected.len(), "{posts:?}");
        assert!(
            expected
                .iter()
                .all(|text| posts.iter().any(|post| post.as_str() == *text)),
            "{posts:?}"
        );
        let records = crate::services::tui_o::writer::boot::events()
            .into_iter()
            .find(|event| event.channel == CHANNEL && event.stage == "resume_replay")
            .expect("writer must report resume replay")
            .details
            .records;
        println!("{REPLAYED}{records}");
        abort(tasks);
        return;
    }

    let scene = ReaderHost::legacy(false, false);
    let mut channel = scene.h.channel();
    let cursor = channel.cursor(&scene.old).unwrap();
    let mut capture = SourceCapture::reopen(
        scene.old.clone(),
        cursor.captured_through,
        &cursor.prefix_hash,
    )
    .unwrap();
    append(&scene.old.path, &row("owed-at-first-boot", OWED));
    append(
        &scene.old.path,
        b"{\"type\":\"system\",\"subtype\":\"stop_hook_summary\"}\n",
    );
    append(&scene.old.path, format!("{{\"type\":\"user\",\"uuid\":\"{NOTICE}\",\"message\":{{\"role\":\"user\",\"content\":\"held terminal input\"}}}}\n").as_bytes());
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("fixture must retain the unposted source row");
    };
    assert_eq!(batch.records.len(), 3);
    let captured_through = batch.captured_through;
    channel
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    drop((capture, channel));
    let held = scene.old.path.with_extension("held");
    std::fs::rename(&scene.old.path, &held).unwrap();
    let boot = |phase: &str| {
        let output = child_command(NAME, scene.h._runtime.path())
            .env(PHASE, phase)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed; 0 ignored;"),
            "{phase} BOOT: {stdout}\n{stderr}"
        );
        let records = stdout
            .lines()
            .find_map(|line| line.split_once(REPLAYED).map(|(_, records)| records))
            .expect("child must report replay records")
            .parse::<u64>()
            .unwrap();
        let warnings: Vec<_> = stderr
            .lines()
            .filter(|line| {
                line.contains("WARN")
                    && line.contains("missing source parked; later bytes cannot be recovered")
                    && line.contains(scene.old.path.to_str().unwrap())
            })
            .collect();
        (
            records,
            warnings.len(),
            warnings.first().map(|line| line.to_string()),
        )
    };
    let (first_records, first_warnings, first_warning) = boot("first");
    assert_eq!(first_records, 3, "unposted spool output still needs replay");
    assert_eq!(first_warnings, 1);
    assert!(
        first_warning
            .unwrap()
            .contains(&format!("captured_through={captured_through}"))
    );

    let mut channel = scene.h.channel();
    let mut rotation = serde_json::to_value(channel.rotation().unwrap()).unwrap();
    let key = source_key(&scene.old);
    assert!(
        rotation["missing_parked"][&key].is_object(),
        "the first boot must persist settlement"
    );
    rotation["missing_parked"][&key] = serde_json::Value::Null;
    channel
        .write_rotation(&serde_json::from_value(rotation).unwrap())
        .unwrap();
    drop(channel);
    crate::services::tui_o::store::ledger::append(
        &ledger_path(&scene.h),
        Utc::now(),
        &LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted {
                snapshot: MigrationSnapshot {
                    sources: Vec::new(),
                    binding_checkpoint: 0,
                    history: MigrationHistory::Fixed { lower: 0, upper: 0 },
                },
            }),
        },
    )
    .unwrap();
    assert_eq!(boot("legacy").1, 0, "a legacy warning mark is still valid");
    let (records, warnings, _) = boot("second");
    assert_eq!(
        (records, warnings),
        (0, 0),
        "second BOOT (replayed records, missing WARNs)"
    );
    let channel = scene.h.channel();
    let ledger = channel.ledger();
    let key = ledger
        .input_notices()
        .evidence
        .values()
        .find_map(|evidence| {
            evidence
                .unit_key
                .as_ref()
                .filter(|key| key.native_key == NOTICE)
        })
        .expect("the held notice still has its own durable evidence");
    assert!(ledger.latest_piece(key, 0).is_none());
    assert!(ledger.excluded(key).is_none());
    drop(channel);

    std::fs::rename(&held, &scene.old.path).unwrap();
    append(&scene.old.path, &row("returned-parked-tail", RETURNED));
    let (records, warnings, _) = boot("returned");
    assert_eq!(
        (records, warnings),
        (3, 0),
        "restored source revalidates its retained prefix"
    );
    std::fs::rename(&scene.old.path, &held).unwrap();
    assert_eq!(
        boot("missing_again").1,
        1,
        "another loss gets its own warning"
    );
}
