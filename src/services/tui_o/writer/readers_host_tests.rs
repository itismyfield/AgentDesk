//! Installed reader policy through the real host, with one BOOT per child process.

use super::*;
#[path = "archived_host_tests.rs"]
mod archived_host;
#[path = "current_host_tests.rs"]
mod current_host;
use crate::services::tui_o::channel_policy;
use crate::services::tui_o::store::fault::{self, Keep, Step as FaultStep};
use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink, Successor};
use crate::services::tui_o::store::spool::source_key;
use sha2::Digest;
use std::time::{Duration, SystemTime};

fn child_case(name: &str) -> bool {
    const CHILD: &str = "ADK_TEST_READERS_HOST_BOOT_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let qualified = name.split_once("::").unwrap().1;
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", qualified, "--nocapture"])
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

fn install_boot(on: bool) {
    let mut writer = serde_json::json!({"channels": [CHANNEL]});
    if on {
        writer["dormant_channels"] = serde_json::json!([CHANNEL]);
    }
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "tui_o": {"writer": writer},
        "agents": [{"id": "readers", "name": "Readers", "channels": {
            "claude": {"id": CHANNEL.to_string(), "runtime": "tui"}
        }}]
    }))
    .unwrap();
    channel_policy::install(&config).unwrap();
    crate::config_live_reload::install(config);
    assert!(
        channel_policy::boot()
            .unwrap()
            .selected_for_test()
            .contains(&CHANNEL)
    );
}

/// Counts this fixture's inode, so other tests' readers cannot satisfy the assertion.
fn inode_fds(source: &SourceId) -> usize {
    fn identity<D: Into<i128>, I: Into<i128>>(dev: D, ino: I) -> (u64, u64) {
        (dev.into() as u64, ino.into() as u64)
    }
    let directory = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    std::fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<libc::c_int>().ok())
        .filter(|fd| {
            // macOS /dev/fd path metadata reports fdescfs dev, not the opened file's dev.
            // fstat borrows the descriptor and never opens, closes or changes its offset.
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            if unsafe { libc::fstat(*fd, stat.as_mut_ptr()) } != 0 {
                return false;
            }
            let stat = unsafe { stat.assume_init() };
            identity(stat.st_dev, stat.st_ino) == (source.dev, source.ino)
        })
        .count()
}

fn logged(seq: u64, old: Option<&SourceId>, new: &SourceId) -> Vec<u8> {
    logged_on(CHANNEL, seq, old, new)
}

fn logged_on(channel: u64, seq: u64, old: Option<&SourceId>, new: &SourceId) -> Vec<u8> {
    let event = p5::BindingEvent {
        seq,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: "readers-host".into(),
        execution_nonce: None,
        old: old.cloned(),
        new: p5::BindingTarget::Source(new.clone()),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: None,
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    };
    let mut bytes = serde_json::to_vec(&event).unwrap();
    bytes.push(b'\n');
    bytes
}

struct ReaderHost {
    h: Harness,
    old: SourceId,
    latest: SourceId,
    io: Arc<TestIo>,
    ready: Arc<Readiness>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _selected: test_override::ChannelsGuard,
}

async fn missing_predecessor_stays_hosted(readers: bool) {
    let mut scene = ReaderHost::legacy(readers, false);
    std::fs::remove_file(&scene.old.path).unwrap();
    let before = scene.h.channel().cursor(&scene.old).unwrap().clone();
    scene.launch();
    scene
        .wait("a missing superseded source leaves the actor ready", || {
            scene.ready.accepts(CHANNEL)
        })
        .await;
    polls(5).await;
    assert!(scene.ready.accepts(CHANNEL));
    assert!(scene.io.alarms.halted().is_empty());
    assert_eq!(
        serde_json::to_vec(scene.h.channel().cursor(&scene.old).unwrap()).unwrap(),
        serde_json::to_vec(&before).unwrap()
    );
    assert!(!scene.h.channel().cursor(&scene.old).unwrap().retired);
    abort(std::mem::take(&mut scene.tasks));
}

impl ReaderHost {
    fn legacy(on: bool, pending: bool) -> Self {
        let mut ids = Vec::new();
        let h = Harness::build(|root| {
            [
                ("old", row("before", "before the switch")),
                ("latest", Vec::new()),
            ]
            .into_iter()
            .map(|(session, body)| {
                let path = root.join(format!("{session}.jsonl"));
                std::fs::write(&path, &body).unwrap();
                let source_id = source_id_for(session, &path).unwrap();
                ids.push(source_id.clone());
                InitSource {
                    source_id,
                    delivery_start: body.len() as u64,
                    prefix_hash: hex::encode(sha2::Sha256::digest(&body)),
                }
            })
            .collect()
        });
        let old = ids.remove(0);
        let latest = ids.remove(0);
        std::fs::File::open(&old.path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(48 * 3600))
            .unwrap();
        p5_log(
            h._runtime.path(),
            CHANNEL,
            &[logged(1, None, &old), logged(2, Some(&old), &latest)].concat(),
        );
        let mut store = h.channel();
        let mut rotation = Rotation::default();
        rotation.successors.insert(
            source_key(&old),
            Successor {
                source: latest.clone(),
                seq: Some(2),
                tmux_session: Some("readers-host".into()),
                drain_to: Some(store.cursor(&old).unwrap().captured_through),
                proof: None,
            },
        );
        if pending {
            rotation.links.insert(
                source_key(&old),
                SourceLink {
                    source: old.clone(),
                    seq: 1,
                    parent: None,
                    hot_candidate: None,
                    committed_at: Utc::now(),
                    boundary: Boundary::Undecided,
                },
            );
        }
        store.write_rotation(&rotation).unwrap();
        store.set_binding_checkpoint(2).unwrap();
        drop(store);
        let selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        install_boot(on);
        let io = TestIo::over(&h);
        let ready = Arc::new(Readiness::default());
        let scene = Self {
            h,
            old,
            latest,
            io,
            ready,
            tasks: Vec::new(),
            _selected: selected,
        };
        assert!(
            !scene.witness_dir().exists(),
            "fixture is an old store without witness storage"
        );
        let probe = std::fs::File::open(&scene.old.path).unwrap();
        assert_eq!(
            inode_fds(&scene.old),
            1,
            "FD probe sees this fixture's owned inode"
        );
        drop(probe);
        assert_eq!(inode_fds(&scene.old), 0, "FD probe sees its actual close");
        scene.h.gate.acquired();
        scene
    }

    fn witness_dir(&self) -> PathBuf {
        root(&self.h)
            .join("o_store")
            .join(CHANNEL.to_string())
            .join("cleanup_witness")
    }

    fn launch(&mut self) {
        assert!(self.tasks.is_empty());
        self.tasks = hosted(&self.h, &self.io, true, &self.ready);
        assert_eq!(self.tasks.len(), 1, "a real selected host was launched");
    }

    async fn wait(&self, reason: &str, satisfied: impl Fn() -> bool) {
        for _ in 0..180 {
            if satisfied() {
                return;
            }
            polls(1).await;
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!(
            "{reason}; ready={}; accepts={}; old_fds={}; latest_fds={}; calls={:?}; posts={:?}; alarms={:?}",
            self.ready.is_ready(CHANNEL),
            self.ready.accepts(CHANNEL),
            inode_fds(&self.old),
            inode_fds(&self.latest),
            self.io.calls(),
            self.h.port.posts(),
            self.io.alarms.0.lock().unwrap()
        );
    }

    async fn policy(&self, on: bool) {
        self.wait("actor ready and old FD matches installed BOOT", || {
            self.ready.accepts(CHANNEL)
                && inode_fds(&self.latest) > 0
                && if on {
                    inode_fds(&self.old) == 0 && self.witness_dir().is_dir()
                } else {
                    inode_fds(&self.old) > 0
                }
        })
        .await;
        let store = self.h.channel();
        assert_eq!(store.cursors().count(), 2);
        assert!(!store.cursor(&self.old).unwrap().retired);
        assert_eq!(
            store.rotation().unwrap().successors[&source_key(&self.old)].proof,
            None
        );
        if on {
            let witness = store.cleanup_witness(&self.old).unwrap().unwrap();
            assert!(witness.bound_to(store.cursor(&self.old).unwrap()));
        } else {
            assert!(!self.witness_dir().exists());
        }
    }

    async fn validated_reload_while_hosted(&self, on: bool) {
        use crate::config_live_reload::{self as live, ReloadOutcome};
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("agentdesk.yaml");
        let write = |dormant: bool| {
            let members = if dormant {
                format!("[{CHANNEL}]")
            } else {
                "[]".into()
            };
            std::fs::write(&path, format!(
                "server: {{}}\nagents:\n  - id: readers\n    name: Readers\n    channels:\n      claude: {{id: '{CHANNEL}', runtime: tui}}\ntui_o:\n  writer:\n    channels: [{CHANNEL}]\n    dormant_channels: {members}\n"
            )).unwrap();
        };
        let boot = channel_policy::boot().unwrap();
        let installed = boot.clone();
        write(!on);
        let candidate = crate::config::load_from_path(&path).unwrap();
        channel_policy::BootChannels::validate(&candidate).unwrap();
        let expected = if on {
            None
        } else {
            Some(serde_json::json!([CHANNEL]))
        };
        for attempt in 0..2 {
            assert!(
                matches!(live::reload_from_path(&path),
                ReloadOutcome::Applied { restart_required }
                    if restart_required.contains(&"tui_o.writer.dormant_channels")),
                "every opposite reload compares against the installed BOOT"
            );
            let published = serde_json::to_value(&*live::current().unwrap()).unwrap();
            assert_eq!(
                published.pointer("/tui_o/writer/dormant_channels"),
                expected.as_ref()
            );
            assert!(std::ptr::eq(channel_policy::boot().unwrap(), boot));
            assert_eq!(channel_policy::boot().unwrap(), &installed);
            // Cross the next 30-second quiet boundary while the live policy is opposite.
            polls(if attempt == 0 { 35 } else { 2 }).await;
            self.policy(on).await;
            assert_eq!(
                self.io.leases.lock().unwrap().len(),
                1,
                "reload neither replaced nor silently restarted this actor"
            );
        }
        append(
            &self.latest.path,
            &row("reload", "latest during validated reload"),
        );
        self.wait(
            "actual latest POST while live policy differs from BOOT",
            || self.posted("reload"),
        )
        .await;
        assert_eq!(
            self.h.port.posts(),
            [
                "latest runs",
                "old late tail",
                "latest during validated reload"
            ]
        );
        write(on);
        assert!(
            matches!(live::reload_from_path(&path),
            ReloadOutcome::Applied { restart_required }
                if !restart_required.contains(&"tui_o.writer.dormant_channels")),
            "returning to installed reader policy clears restart-required"
        );
        let published = serde_json::to_value(&*live::current().unwrap()).unwrap();
        let restored = if on {
            Some(serde_json::json!([CHANNEL]))
        } else {
            None
        };
        assert_eq!(
            published.pointer("/tui_o/writer/dormant_channels"),
            restored.as_ref()
        );
        assert!(std::ptr::eq(channel_policy::boot().unwrap(), boot));
        assert_eq!(channel_policy::boot().unwrap(), &installed);
        self.policy(on).await;
    }

    fn posted(&self, id: &str) -> bool {
        self.h
            .channel()
            .ledger()
            .latest_piece(&unit(&format!("{id}:0")), 0)
            .is_some_and(|(_, piece)| matches!(piece.outcome, Some(PieceOutcome::Posted(_))))
    }

    async fn shutdown(&mut self) {
        abort(std::mem::take(&mut self.tasks));
        self.wait("last writer and both source FDs ended", || {
            Arc::strong_count(&self.h.lease) == 2
                && inode_fds(&self.old) == 0
                && inode_fds(&self.latest) == 0
        })
        .await;
        self.ready = Arc::new(Readiness::default());
    }
}

impl Drop for ReaderHost {
    fn drop(&mut self) {
        abort(std::mem::take(&mut self.tasks));
    }
}

async fn policy_and_restart(on: bool) {
    let mut scene = ReaderHost::legacy(on, false);
    scene.launch();
    scene.policy(on).await;
    append(&scene.latest.path, &row("fresh", "latest runs"));
    scene
        .wait("latest POST proves the actor actually captured", || {
            scene.posted("fresh")
        })
        .await;
    assert_eq!(scene.h.port.posts(), ["latest runs"]);
    let before = scene.h.channel().cursor(&scene.old).unwrap().clone();
    let mut partial = row("late", "old late tail");
    assert_eq!(partial.pop(), Some(b'\n'));
    append(&scene.old.path, &partial);
    scene
        .wait("late partial reopened the old source", || {
            inode_fds(&scene.old) > 0
        })
        .await;
    polls(2).await;
    assert_eq!(scene.h.channel().cursor(&scene.old).unwrap(), &before);
    assert!(!scene.posted("late"));
    assert_eq!(scene.h.port.posts(), ["latest runs"]);
    append(&scene.old.path, b"\n");
    scene
        .wait("completed old tail posts once", || scene.posted("late"))
        .await;
    assert_eq!(scene.h.port.posts(), ["latest runs", "old late tail"]);
    assert_eq!(
        scene
            .h
            .channel()
            .cursor(&scene.old)
            .unwrap()
            .captured_through,
        std::fs::metadata(&scene.old.path).unwrap().len()
    );
    assert!(
        inode_fds(&scene.old) > 0,
        "late tail is active before the next quiet transition"
    );
    scene.validated_reload_while_hosted(on).await;
    scene.policy(on).await;
    let full = fault::plant(
        &root(&scene.h)
            .join("o_store")
            .join(CHANNEL.to_string())
            .join("spool"),
        FaultStep::Append(Keep::Nothing),
        std::io::ErrorKind::StorageFull,
        Some(1),
    );
    append(
        &scene.latest.path,
        &row("restart", "after transient restart"),
    );
    scene
        .wait("host observed a real transient halt", || {
            !scene.io.alarms.halted().is_empty()
        })
        .await;
    drop(full);
    scene
        .wait("a second actor delivered after recovery", || {
            scene.io.leases.lock().unwrap().len() >= 2 && scene.posted("restart")
        })
        .await;
    scene.policy(on).await;
    assert!(
        scene
            .io
            .leases
            .lock()
            .unwrap()
            .iter()
            .all(|(_, writers, _)| *writers == 0)
    );
    assert_eq!(
        scene.h.port.posts(),
        [
            "latest runs",
            "old late tail",
            "latest during validated reload",
            "after transient restart"
        ]
    );
    scene.shutdown().await;
    scene.launch();
    scene.policy(on).await;
    assert_eq!(
        scene.io.leases.lock().unwrap().len(),
        3,
        "initial start, transient restart and external restart each started a writer"
    );
    polls(3).await;
    assert_eq!(
        scene.h.port.posts().len(),
        4,
        "external restart never reposts delivered rows"
    );
    scene.shutdown().await;
}

/// A channel store whose old source rotated to a latest one, both open to its writer.
fn fixture(channel: u64, name: &str) -> (Harness, SourceId, SourceId) {
    let mut ids = Vec::new();
    let h = Harness::build_channel(channel, |root| {
        [
            ("old", row(&format!("{name}-before"), "before the switch")),
            ("latest", Vec::new()),
        ]
        .into_iter()
        .map(|(kind, body)| {
            let session = format!("{name}-{kind}");
            let path = root.join(format!("{session}.jsonl"));
            std::fs::write(&path, &body).unwrap();
            let source_id = source_id_for(&session, &path).unwrap();
            ids.push(source_id.clone());
            InitSource {
                source_id,
                delivery_start: body.len() as u64,
                prefix_hash: hex::encode(sha2::Sha256::digest(&body)),
            }
        })
        .collect()
    });
    let (old, latest) = (ids.remove(0), ids.remove(0));
    let mut channel_store = h.channel();
    let mut rotation = Rotation::default();
    rotation.successors.insert(
        source_key(&old),
        Successor {
            source: latest.clone(),
            seq: Some(2),
            tmux_session: Some("readers-host".into()),
            drain_to: Some(channel_store.cursor(&old).unwrap().captured_through),
            proof: None,
        },
    );
    channel_store.write_rotation(&rotation).unwrap();
    channel_store.set_binding_checkpoint(2).unwrap();
    drop(channel_store);
    (h, old, latest)
}
