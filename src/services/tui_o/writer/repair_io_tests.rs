//! Failed final boot writes keep readiness and stale-halt clearing behind durability.
use super::*;
use crate::services::discord::krx_tui_o_test_host::admission::bind as bind_notice;
use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};
use crate::services::tui_o::store::cleanup_witness::CleanupWitness;
use crate::services::tui_o::store::fault::{self, Keep, Step as FaultStep};
use crate::services::tui_o::store::rotation::{Rotation, Successor};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::actor::{Owing, spawn_projecting};
use crate::services::tui_o::writer::pieces::UnitDeriver;
use crate::services::tui_o::writer::rotation::Sources;
use std::collections::BTreeMap;
use std::io::ErrorKind::StorageFull;
use std::time::{Duration, SystemTime};

fn child_case(name: &str) -> bool {
    const CHILD: &str = "ADK_TEST_REPAIR_IO_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
        .env(CHILD, name)
        .env("AGENTDESK_ROOT_DIR", root.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("1 passed; 0 failed; 0 ignored;"),
        "{stdout}"
    );
    false
}

async fn until(reason: &str, predicate: impl Fn() -> bool) {
    for _ in 0..1500 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(predicate(), "{reason}");
}

fn channel_dir(h: &Harness) -> PathBuf {
    h._runtime.path().join("o_store").join(CHANNEL.to_string())
}

fn evidence(h: &Harness) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(path: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found);
            } else {
                found.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    for dir in ["cursor", "spool"] {
        walk(&channel_dir(h).join(dir), &mut found);
    }
    found
}

fn reports(io: &TestIo) -> Vec<&'static str> {
    io.alarms
        .1
        .lock()
        .unwrap()
        .iter()
        .map(|(_, state)| *state)
        .collect()
}

fn retained_pair() -> (Harness, SourceId, SourceId, Arc<FakeBindings>) {
    let (h, path, old) = switched_over(b"");
    append(
        &path,
        b"{\"type\":\"progress\",\"uuid\":\"repair-retained\"}\n",
    );
    let mut capture = SourceCapture::open(old.clone(), 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("retained record must be captured")
    };
    h.channel()
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    let path = h._runtime.path().join("repair-latest.jsonl");
    std::fs::write(&path, b"").unwrap();
    let latest = source_id_for("repair-latest", &path).unwrap();
    let mut store = h.channel();
    store.attach_source(&latest).unwrap();
    let mut rotation = Rotation::default();
    rotation.successors.insert(
        source_key(&old),
        Successor {
            source: latest.clone(),
            seq: Some(2),
            tmux_session: Some("tmux".into()),
            drain_to: Some(store.cursor(&old).unwrap().captured_through),
            proof: None,
        },
    );
    store.write_rotation(&rotation).unwrap();
    store.set_binding_checkpoint(2).unwrap();
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(bound(
        1,
        None,
        BindingTarget::Source(old.clone()),
        BindingCause::Startup,
        None,
    ));
    bindings.commit(bound(
        2,
        Some(&old),
        BindingTarget::Source(latest.clone()),
        BindingCause::Startup,
        None,
    ));
    h.gate.acquired();
    (h, old, latest, bindings)
}

#[tokio::test(start_paused = true)]
async fn cleanup_retire_io_failure_during_resume_never_publishes_ready() {
    if !child_case(concat!(
        module_path!(),
        "::cleanup_retire_io_failure_during_resume_never_publishes_ready"
    )) {
        return;
    }
    let (h, old, _, bindings) = retained_pair();
    let now = SystemTime::now();
    std::fs::File::open(&old.path)
        .unwrap()
        .set_modified(now - Duration::from_secs(48 * 3600))
        .unwrap();
    let cursor = h.channel().cursor(&old).unwrap().clone();
    let witness = CleanupWitness {
        source: old.clone(),
        captured_through: cursor.captured_through,
        prefix_hash: cursor.prefix_hash.clone(),
        fingerprint: crate::services::tui_o::shadow::capture::Fingerprint::path(&old).unwrap(),
        observed_at: now,
    };
    assert!(witness.eligible(now) && witness.bound_to(&cursor));
    h.channel().prepare_cleanup_witnesses().unwrap();
    h.channel().write_cleanup_witness(&witness).unwrap();
    std::fs::remove_file(&old.path).unwrap();
    let before = evidence(&h);
    assert!(
        before
            .values()
            .any(|bytes| bytes.windows(15).any(|part| part == b"repair-retained")),
        "nonempty spool evidence must be retained"
    );
    let alarms = Raised::default();
    let writer = ChannelWriter::new(
        h.channel(),
        h.gate.clone(),
        h.port.clone(),
        h.lease.clone(),
        alarms.clone(),
    );
    let (stop, stopped) = watch::channel(false);
    let (resumed, ready) = watch::channel(false);
    let config = WriterConfig {
        enabled: true,
        producer_absent: false,
    };
    let full = fault::plant(
        &channel_dir(&h).join("cursor"),
        FaultStep::Write,
        StorageFull,
        None,
    );
    let task = spawn_projecting(
        &config,
        Some(ReaderConfig { dormant: true }),
        writer,
        ShadowProvider::Claude,
        bindings,
        (stopped, resumed, watch::channel(None).0, Owing::default()),
    )
    .unwrap();
    until(
        "cleanup-retire storage failure must halt before readiness",
        || *ready.borrow() || task.is_finished(),
    )
    .await;
    assert!(
        !*ready.borrow(),
        "cleanup write failure must never publish resumed=true"
    );
    assert!(
        !alarms
            .1
            .lock()
            .unwrap()
            .iter()
            .any(|(_, state)| *state == "cleared")
    );
    assert!(
        task.is_finished(),
        "the original I/O failure must stop the actor"
    );
    let cause = task
        .await
        .unwrap()
        .expect("failed retirement must retain the original stop cause");
    assert_eq!(cause.io, Some(StorageFull));
    assert!(
        matches!(cause.alarm, WriterAlarm::Halted { ref detail } if detail.contains("cleanup retire")),
        "{:?}",
        cause.alarm
    );
    assert_eq!(evidence(&h), before);
    assert_eq!(h.channel().cursor(&old).unwrap(), &cursor);
    assert!(h.port.posts().is_empty());
    drop((stop, full));
}
