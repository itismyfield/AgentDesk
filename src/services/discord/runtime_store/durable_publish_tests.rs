use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::runtime_store::durable_publish::flush_probe::{
    Gate, Plan, Step, Watch,
};
use crate::services::discord::runtime_store::durable_publish::*;
use crate::services::discord::runtime_store::{
    AtomicWriteContext, PARENT_DIR_FSYNC_FLUSHES, rename_fault,
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem, QueuePersistenceContext,
    v2_queue,
};

const TOKEN: &str = "durable-token";

struct RootEnv {
    temp: tempfile::TempDir,
    previous: Option<String>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl RootEnv {
    fn new() -> Self {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let previous = std::env::var("AGENTDESK_ROOT_DIR").ok();
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        Self {
            temp,
            previous,
            _lock: lock,
        }
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn runtime(&self) -> PathBuf {
        self.root().join("runtime")
    }

    fn queue(&self, channel: u64) -> PathBuf {
        self.runtime()
            .join("discord_pending_queue/codex")
            .join(TOKEN)
            .join(format!("{channel}.json"))
    }
}

impl Drop for RootEnv {
    fn drop(&mut self) {
        match &self.previous {
            Some(previous) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", previous) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn runtime(threads: usize) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()
        .unwrap()
}

fn persistence() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Codex, TOKEN, None)
}

fn intervention(channel: ChannelId, id: u64) -> PendingQueueItem {
    serde_json::from_value(serde_json::json!({
        "author_id": 1, "message_id": id, "source_message_ids": [id], "channel_id": channel.get(),
        "queued_generation": 5, "text": format!("msg-{id}"),
    }))
    .unwrap()
}

async fn adopt(handle: &ChannelMailboxHandle, channel: ChannelId) {
    let (path, namespace) = v2_queue(&persistence(), channel).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
}

fn flushes_of(watch: &Watch, target: &Path, step: Step) -> Vec<(bool, Option<String>)> {
    watch
        .events()
        .into_iter()
        .filter(|event| event.target == target && event.step == step)
        .map(|event| (event.ok, event.target_bytes))
        .collect()
}

fn capture_logs(run: impl FnOnce()) -> String {
    let buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let output = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || Capture(output.clone()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = buffer.lock().unwrap_or_else(|e| e.into_inner()).clone();
    String::from_utf8(bytes).unwrap()
}

struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn publication_failures_at_each_stage() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("runtime");
    let path = root.join("store").join("1.json");
    publish_durable_for_test(&root, &path, "old").unwrap();

    for (step, stage) in [
        (Step::CreateTemp, PrePublishStage::CreateTemp),
        (Step::Write, PrePublishStage::Write),
        (Step::FileSync, PrePublishStage::FileSync),
    ] {
        let plan = Plan {
            fail: vec![step],
            ..Plan::default()
        };
        let watch = Watch::new(temp.path(), plan);
        let error = publish_durable_for_test(&root, &path, "new").unwrap_err();
        assert_eq!(error.stage, stage);
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(watch.count(Step::ParentSync), 0, "{stage:?}");
    }
    let watch = Watch::new(temp.path(), Plan::default());
    let blocked = temp.path().join("file-not-dir");
    fs::write(&blocked, "x").unwrap();
    let error = publish_durable_for_test(&root, &blocked.join("1.json"), "new").unwrap_err();
    assert_eq!(error.stage, PrePublishStage::CreateDir);
    let fault = rename_fault::Armed::new(&path);
    let error = publish_durable_for_test(&root, &path, "new").unwrap_err();
    assert_eq!(error.stage, PrePublishStage::Rename);
    assert_eq!(fault.evidence().1.len(), 1, "the OS refused a real rename");
    drop(fault);
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(
        watch.count(Step::ParentOpen) + watch.count(Step::ParentSync),
        0
    );
    drop(watch);

    for (step, stage) in [
        (Step::ParentOpen, SyncStage::ParentOpen),
        (Step::ParentSync, SyncStage::ParentSync),
        (Step::Ancestors, SyncStage::Ancestors),
    ] {
        let plan = Plan {
            fail: vec![step],
            ..Plan::default()
        };
        let _watch = Watch::new(temp.path(), plan);
        let fresh = root.join(format!("{step:?}")).join("1.json");
        let published = publish_durable_for_test(&root, &fresh, "new").unwrap();
        assert!(
            matches!(&published.flush_status, FlushStatus::SyncFailed { stage: s, .. } if *s == stage),
            "{published:?}"
        );
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "new");
    }
    let published =
        publish_durable_for_test(&root, &root.join("ok").join("1.json"), "new").unwrap();
    assert_eq!(published.flush_status, FlushStatus::Flushed);

    let plan = Plan {
        fail: vec![Step::ParentSync],
        ..Plan::default()
    };
    let _watch = Watch::new(temp.path(), plan);
    let context = AtomicWriteContext::new("probe").durable_root(&root);
    let logs = capture_logs(|| {
        critical_publish(&path, "newest", context).expect("published despite the flush failure");
    });
    assert!(logs.contains("directory sync failed"), "{logs}");
    assert!(logs.contains("published=true"), "{logs}");
    assert!(
        !logs.contains("recovery-critical atomic write failed"),
        "{logs}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "newest");
}

#[test]
fn nested_watch_owns_file_sync_until_dropped() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("runtime");
    let path = root.join("store").join("1.json");
    publish_durable_for_test(&root, &path, "old").unwrap();

    let outer = Watch::new(temp.path(), Plan::default());
    let plan = Plan {
        fail: vec![Step::FileSync],
        ..Plan::default()
    };
    let inner = Watch::new(temp.path(), plan);
    let error = publish_durable_for_test(&root, &path, "new").unwrap_err();
    assert_eq!(error.stage, PrePublishStage::FileSync);
    assert_eq!(inner.count(Step::FileSync), 1);
    assert!(inner.flushed(Step::FileSync).is_empty());
    assert_eq!(outer.count(Step::FileSync), 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");

    drop(inner);
    publish_durable_for_test(&root, &path, "new").unwrap();
    assert_eq!(outer.count(Step::FileSync), 1);
    assert_eq!(outer.flushed(Step::FileSync).len(), 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
}

#[test]
fn b6_sync_only_after_successful_rename() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let env = RootEnv::new();
    let channel = ChannelId::new(7_190_001);
    let queue = env.queue(channel.get());
    runtime(2).block_on(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        adopt(&handle, channel).await;
        let watch = Watch::new(env.root(), Plan::default());
        handle
            .v2_admit_ticket(intervention(channel, 1), "one".into())
            .await
            .unwrap();
        let flushes = flushes_of(&watch, &queue, Step::ParentSync);
        assert_eq!(flushes.len(), 1);
        assert!(flushes[0].1.as_deref().is_some_and(|b| b.contains("msg-1")));
        let fault = rename_fault::Armed::new(&queue);
        assert!(
            handle
                .v2_admit_ticket(intervention(channel, 2), "two".into())
                .await
                .is_err()
        );
        assert_eq!(fault.evidence().1.len(), 1);
        assert_eq!(flushes_of(&watch, &queue, Step::ParentSync).len(), 1);
        drop(fault);
        let before = fs::read(&queue).unwrap();
        let marker = queue.with_extension("dispatch");
        fs::write(&marker, b"unsupported").unwrap();
        let refused = handle.clear(persistence()).await;
        assert_eq!(refused.persistence.failed, ["queue_read_only"]);
        assert_eq!(fs::read(&queue).unwrap(), before);
        assert_eq!(fs::read(&marker).unwrap(), b"unsupported");
        fs::remove_file(&marker).unwrap();
        let cleared = handle.clear(persistence()).await;
        assert!(cleared.persistence.failed.is_empty());
        let flushes = flushes_of(&watch, &queue, Step::ParentSync);
        assert_eq!(flushes.len(), 2);
        assert_eq!(flushes[1].1, fs::read_to_string(&queue).ok());
    });
}

#[test]
fn b6_parent_failure_keeps_published_outcome() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let env = RootEnv::new();
    let channel = ChannelId::new(7_190_002);
    let queue = env.queue(channel.get());
    runtime(2).block_on(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        adopt(&handle, channel).await;
        let watch = Watch::new(
            env.root(),
            Plan {
                fail: vec![Step::ParentSync],
                ..Default::default()
            },
        );
        let result = handle
            .v2_admit_ticket(intervention(channel, 11), "eleven".into())
            .await;
        assert!(result.is_err());
        assert!(fs::read_to_string(&queue).unwrap().contains("msg-11"));
        assert_eq!(
            watch
                .events()
                .into_iter()
                .filter(|e| e.target == queue && e.step == Step::Write)
                .count(),
            1
        );
        assert_eq!(
            flushes_of(&watch, &queue, Step::ParentSync),
            vec![(false, fs::read_to_string(&queue).ok())]
        );
        drop(watch);
        handle
            .v2_admit_ticket(intervention(channel, 11), "eleven".into())
            .await
            .unwrap();
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                .await
                .unwrap(),
            1
        );
    });
}

#[test]
fn retirement_syncs_without_resurrecting_memory() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let env = RootEnv::new();
    let channel = ChannelId::new(7_190_003);
    let queue = env.queue(channel.get());
    runtime(2).block_on(async {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        adopt(&handle, channel).await;
        handle
            .v2_admit_ticket(intervention(channel, 21), "twenty-one".into())
            .await
            .unwrap();
        let watch = Watch::new(
            env.root(),
            Plan {
                fail: vec![Step::ParentSync],
                ..Default::default()
            },
        );
        let result = handle.clear(persistence()).await;
        let raw = fs::read_to_string(&queue).unwrap();
        assert_eq!(
            flushes_of(&watch, &queue, Step::ParentSync).first(),
            Some(&(false, Some(raw.clone())))
        );
        assert!(queue.exists());
        assert!(!queue.with_extension("dispatch").exists());
        drop(watch);
        let result = if result.persistence.failed.is_empty() {
            result
        } else {
            handle.clear(persistence()).await
        };
        assert!(result.persistence.failed.is_empty());
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                .await
                .unwrap(),
            0
        );
    });
}

#[test]
fn blocked_sync_other_channel_keeps_progress() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let env = RootEnv::new();
    let (a, b) = (ChannelId::new(7_190_004), ChannelId::new(7_190_005));
    let gate = Arc::new(Gate::default());
    let registry = Arc::new(ChannelMailboxRegistry::default());
    runtime(4).block_on(async {
        let first = registry.handle(a);
        let other = registry.handle(b);
        adopt(&first, a).await;
        adopt(&other, b).await;
        let _blocked = Watch::new(
            &env.queue(a.get()),
            Plan {
                block: Some(gate.clone()),
                ..Default::default()
            },
        );
        let _release = Release(gate.clone());
        let blocked =
            tokio::spawn(
                async move { first.v2_admit_ticket(intervention(a, 31), "a".into()).await },
            );
        let entered = gate.clone();
        assert!(
            tokio::task::spawn_blocking(move || entered.wait_entered(Duration::from_secs(10)))
                .await
                .unwrap()
        );
        let other = other.v2_admit_ticket(intervention(b, 32), "b".into());
        assert!(
            tokio::time::timeout(Duration::from_secs(10), other)
                .await
                .unwrap()
                .is_ok()
        );
        let appended = tokio::task::spawn_blocking(move || {
            crate::services::discord::outbound::completed_turn_ledger::settle_without_turn(
                &ProviderKind::Claude,
                b.get(),
                std::iter::once(32),
            )
        });
        tokio::time::timeout(Duration::from_secs(10), appended)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!blocked.is_finished());
        gate.release();
        assert!(blocked.await.unwrap().is_ok());
    });
}

struct Release(Arc<Gate>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[test]
fn checkpoint_publication_flushes_and_stays_best_effort() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let env = RootEnv::new();
    let watch = Watch::new(env.root(), Plan::default());
    crate::services::discord::runtime_store::save_last_message_id("codex", 7_190_006, 41);
    let path = env.runtime().join("last_message/codex/7190006.txt");
    assert_eq!(
        flushes_of(&watch, &path, Step::ParentSync),
        vec![(true, Some("41".into()))]
    );
    let runtime_dir = env.runtime();
    assert!(watch.flushed(Step::Ancestors).contains(&runtime_dir));
    drop(watch);

    let plan = Plan {
        fail: vec![Step::ParentSync],
        ..Plan::default()
    };
    let _failing = Watch::new(env.root(), plan);
    crate::services::discord::runtime_store::save_last_message_id("codex", 7_190_006, 42);
    assert_eq!(fs::read_to_string(&path).unwrap(), "42");
}

#[test]
fn existing_durable_writers_do_not_double_flush() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return;
    }
    let env = RootEnv::new();
    let watch = Watch::new(env.root(), Plan::default());
    let append = |user_msg_id| {
        crate::services::discord::outbound::completed_turn_ledger::settle_without_turn(
            &ProviderKind::Claude,
            7_190_007,
            std::iter::once(user_msg_id),
        )
        .unwrap()
    };
    append(1);
    let ledger_root = env.runtime().join("discord_completed_turn_ledger");
    assert_eq!(
        watch.flushed(Step::Ancestors),
        vec![ledger_root, env.runtime()]
    );
    assert_eq!(
        watch.count(Step::ParentOpen) + watch.count(Step::ParentSync),
        0
    );
    append(2);
    assert_eq!(
        watch.count(Step::Ancestors),
        2,
        "steady cancellations add no flush"
    );
}
