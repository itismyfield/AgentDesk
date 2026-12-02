//! Held boot restores: rows taken under the persist lock before a failed merge, the boot stale
//! list, the hold reason, and each settle verdict.

use super::*;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::turn_orchestrator::{
    Intervention, InterventionMode, save_channel_queue,
};

const TORN: &[u8] = br#"[{"message_id": 1, "te"#;

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("input {id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

/// A test root whose config binds `channels` to this runtime, and the runtime's shared data.
struct Root {
    shared: Arc<SharedData>,
    _env: crate::config::TestEnvVarGuard,
    _dir: tempfile::TempDir,
}

fn root(channels: &[u64]) -> Root {
    let dir = tempfile::tempdir().unwrap();
    let env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        dir.path(),
    );
    let config = crate::runtime_layout::config_file_path(dir.path());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let agents: String = channels
        .iter()
        .map(|id| {
            format!(
                "  - id: held-{id}\n    name: \"held {id}\"\n    provider: claude\n    channels:\n      claude:\n        id: \"{id}\"\n        name: \"held-{id}\"\n"
            )
        })
        .collect();
    std::fs::write(config, format!("server:\n  port: 8791\nagents:\n{agents}")).unwrap();
    Root {
        shared: make_shared_data_for_tests(),
        _env: env,
        _dir: dir,
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn queue_path(shared: &SharedData, channel: ChannelId, ext: &str) -> std::path::PathBuf {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    (root.join("claude").join(&shared.token_hash)).join(format!("{channel}.{ext}"))
}

fn save_queue(shared: &SharedData, channel: ChannelId, items: &[Intervention]) {
    save_channel_queue(
        &ProviderKind::Claude,
        &shared.token_hash,
        channel,
        items,
        None,
    )
    .unwrap();
}

fn save_rows(shared: &SharedData, channel: ChannelId, rows: &[(MessageId, MessageId)]) {
    let save = super::super::super::queued_placeholders_store::save_channel_queued_placeholders;
    save(&ProviderKind::Claude, &shared.token_hash, channel, rows);
}

fn disk_rows(shared: &SharedData) -> std::collections::HashMap<(ChannelId, MessageId), MessageId> {
    let load = super::super::super::queued_placeholders_store::load_queued_placeholders;
    load(&ProviderKind::Claude, &shared.token_hash)
}

fn mapped(shared: &SharedData, channel: ChannelId, owner: MessageId) -> Option<MessageId> {
    let map = &shared.queued.queued_placeholders;
    map.get(&(channel, owner)).map(|card| *card)
}

fn context(shared: &SharedData, channel: ChannelId) -> QueuePersistenceContext {
    crate::services::discord::queue_persistence_context(shared, &ProviderKind::Claude, channel)
}

/// Runs the boot restore with `between` run after its file reads and before its merges.
async fn boot<F: std::future::Future<Output = ()>>(
    shared: &Arc<SharedData>,
    between: F,
) -> (Vec<(ChannelId, MessageId, MessageId)>, Vec<HeldRestore>) {
    let settings = shared.settings.write().await;
    let (http, task_shared) = (Arc::new(serenity::Http::new("Bot test")), shared.clone());
    let restore = tokio::spawn(async move {
        super::super::restore_and_hold(&http, &task_shared, &ProviderKind::Claude).await
    });
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    between.await;
    drop(settings);
    restore.await.unwrap()
}

#[derive(Default)]
struct Recorder(std::sync::Mutex<Vec<MessageId>>);

impl super::super::super::queued_placeholders::StalePlaceholderDeleter for Recorder {
    fn delete<'a>(
        &'a self,
        _channel_id: ChannelId,
        card: MessageId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        self.0.lock().unwrap().push(card);
        Box::pin(async { Ok(()) })
    }
}

impl Recorder {
    fn deleted(&self) -> Vec<MessageId> {
        self.0.lock().unwrap().clone()
    }
}

#[test]
fn a_failed_merge_installs_its_rows_before_a_live_handoff_can_save() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (c, q, p, r) = (6_709_701_u64, 6_709_711, 6_709_712, 6_709_721);
    let root = root(&[c]);
    let (shared, channel) = (root.shared.clone(), ChannelId::new(c));
    let (q, p) = (MessageId::new(q), MessageId::new(p));
    save_queue(&shared, channel, &[item(q.get())]);
    let valid = std::fs::read(queue_path(&shared, channel, "json")).unwrap();
    save_rows(&shared, channel, &[(q, p)]);
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    *PAUSE_AFTER_QUEUE_MERGES.lock().unwrap() = Some((reached_tx, release_rx));
    runtime().block_on(async {
        let restore = tokio::spawn({
            let shared = shared.clone();
            async move {
                boot(&shared, async {
                    std::fs::write(queue_path(&shared, channel, "json"), TORN).unwrap();
                })
                .await
            }
        });
        reached.await.unwrap();
        // The merge failed; before the restore goes on, the file heals and Q runs.
        std::fs::write(queue_path(&shared, channel, "json"), &valid).unwrap();
        let mailbox = shared.mailbox(channel);
        assert!(
            mailbox
                .enqueue(item(r), context(&shared, channel))
                .await
                .enqueued
        );
        let taken = mailbox.take_next_soft(context(&shared, channel)).await;
        assert_eq!(taken.intervention.map(|item| item.message_id), Some(q));
        let handed = shared.remove_queued_placeholder(channel, q).await;
        assert_eq!(handed, Some(p), "Q's handoff takes its card");
        release.send(()).unwrap();
        let (stale, held) = restore.await.unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].reason, HoldReason::QueueRead);
        assert!(!stale.iter().any(|card| card.2 == p), "{stale:?}");
    });
}

#[test]
fn held_rows_survive_another_save_and_a_restart_judges_them_again() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (c, q, p, r, pr) = (6_709_702_u64, 6_709_731, 6_709_732, 6_709_741, 6_709_742);
    let root = root(&[c]);
    let (shared, channel) = (root.shared.clone(), ChannelId::new(c));
    let (q, p) = (MessageId::new(q), MessageId::new(p));
    save_queue(&shared, channel, &[item(q.get())]);
    let valid = std::fs::read(queue_path(&shared, channel, "json")).unwrap();
    save_rows(&shared, channel, &[(q, p)]);
    runtime().block_on(async {
        let (_, held) = boot(&shared, async {
            std::fs::write(queue_path(&shared, channel, "json"), TORN).unwrap();
        })
        .await;
        assert_eq!(held[0].rows, [(q, p)]);
        assert_eq!(
            mapped(&shared, channel, q),
            Some(p),
            "held rows are installed"
        );
        // Another owner's save writes the channel from the map.
        let (r, pr) = (MessageId::new(r), MessageId::new(pr));
        shared.insert_queued_placeholder_locked(channel, r, pr);
        assert_eq!(
            disk_rows(&shared).get(&(channel, q)),
            Some(&p),
            "Q's row stays on disk"
        );
        // A restart with a readable queue restores the row through the normal filter.
        std::fs::write(queue_path(&shared, channel, "json"), &valid).unwrap();
        let restarted = Arc::new(make_shared_data_for_tests());
        let (_, held) = boot(&restarted, async {}).await;
        assert!(held.is_empty());
        assert_eq!(mapped(&restarted, channel, q), Some(p));
    });
}

/// A channel held with Q → P installed, its queue file holding `queue`.
fn held(shared: &SharedData, channel: ChannelId, q: MessageId, p: MessageId) -> HeldRestore {
    shared.insert_queued_placeholder_locked(channel, q, p);
    HeldRestore {
        channel,
        reason: HoldReason::QueueRead,
        queue: Some(vec![item(q.get())]),
        marker: None,
        rows: vec![(q, p)],
    }
}

fn ids(n: u64) -> (ChannelId, MessageId, MessageId) {
    let base = 6_709_800 + n * 10;
    (
        ChannelId::new(base),
        MessageId::new(base + 1),
        MessageId::new(base + 2),
    )
}

/// Q taken into a reservation whose caller is gone and old enough to be orphaned.
async fn orphan(shared: &SharedData, channel: ChannelId) {
    let mailbox = shared.mailbox(channel);
    let taken = mailbox.take_next_soft(context(shared, channel)).await;
    assert!(taken.intervention.is_some() && taken.dispatch_lease.is_some());
    drop(taken);
    let age = std::time::Duration::from_secs(60);
    mailbox.age_inbound_waits_for_test(age).await;
}
