//! Current-source safety through retained cursors, real resume, and the actor's ready boundary.
use super::*;
use crate::services::tui_o::writer::actor::{Owing, spawn_projecting};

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
        // Keep a nonempty raw spool whose excluded record cannot manufacture an answer.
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

    fn checkpoint(&self, seq: u64) {
        self.h.channel().set_binding_checkpoint(seq).unwrap();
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
        (stopped, resumed, watch::channel(None).0, Owing::default()),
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
async fn missing_parked_source_skips_replay_and_warning_after_restart() {
    const NAME: &str = concat!(
        module_path!(),
        "::missing_parked_source_skips_replay_and_warning_after_restart"
    );
    const PHASE: &str = "ADK_TEST_MISSING_PARK_BOOT_PHASE";
    const OWED: &str = "still owed from the missing source";
    const SUMMARY: &str = "-# ✅ 완료";
    const RETURNED: &str = "only the returned source tail";
    const REPLAYED: &str = "resume replay records=";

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
            h.port.say(BOT, SUMMARY);
        }
        let io = TestIo::over(&h);
        let ready = Arc::new(Readiness::default());
        let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        install_boot(false);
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
            "first" => &[OWED, SUMMARY],
            "second" => &[],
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
        assert_eq!(h.port.posts(), expected);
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
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("fixture must retain the unposted source row");
    };
    assert_eq!(batch.records.len(), 2);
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
        let warnings = stderr
            .lines()
            .filter(|line| {
                line.contains("WARN")
                    && line.contains("missing source parked; later bytes cannot be recovered")
                    && line.contains(scene.old.path.to_str().unwrap())
            })
            .count();
        (records, warnings)
    };
    let (first_records, first_warnings) = boot("first");
    assert_eq!(first_records, 2, "unposted spool output still needs replay");
    assert!(first_warnings <= 1, "first BOOT WARN: {first_warnings}");
    let second = boot("second");

    std::fs::rename(&held, &scene.old.path).unwrap();
    append(&scene.old.path, &row("returned-parked-tail", RETURNED));
    assert_eq!(boot("returned").1, 0);
    assert_eq!(
        second,
        (0, 0),
        "second BOOT (replayed records, missing WARNs)"
    );
}
