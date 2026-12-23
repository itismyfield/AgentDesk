//! Held boot restores: rows taken under the persist lock before a failed merge, the boot stale
//! list, the hold reason, and each settle verdict.

use super::*;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::runtime_bootstrap::test_fixture::queued_intervention as item;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, save_channel_pending_dispatch_marker, save_channel_queue,
};

const TORN: &[u8] = br#"[{"message_id": 1, "te"#;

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
        super::super::restore_and_hold(&http, &task_shared, &ProviderKind::Claude, None).await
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
    save_queue(
        &shared,
        channel,
        &[item(q.get(), format!("input {}", q.get()))],
    );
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
                .enqueue(item(r, format!("input {}", r)), context(&shared, channel))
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
    save_queue(
        &shared,
        channel,
        &[item(q.get(), format!("input {}", q.get()))],
    );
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
        queue: Some(vec![item(q.get(), format!("input {}", q.get()))]),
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

#[test]
fn a_cleared_held_queue_settles_and_cleans_its_card() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(1);
    std::fs::create_dir_all(queue_path(&shared, c, "json").parent().unwrap()).unwrap();
    std::fs::write(queue_path(&shared, c, "json"), TORN).unwrap();
    let mut restore = held(&shared, c, q, p);
    let recorder = Recorder::default();
    runtime().block_on(async {
        shared.mailbox(c).clear(context(&shared, c)).await;
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(report.settled);
        assert_eq!(report.stale, [(c, q, p)]);
        assert_eq!(recorder.deleted(), [p]);
        assert_eq!(mapped(&shared, c, q), None);
    });
}

#[test]
fn a_healed_held_queue_settles_and_keeps_its_card() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(2);
    save_queue(&shared, c, &[item(q.get(), format!("input {}", q.get()))]);
    let mut restore = held(&shared, c, q, p);
    let recorder = Recorder::default();
    runtime().block_on(async {
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(report.settled);
        assert!(report.stale.is_empty() && recorder.deleted().is_empty());
        assert_eq!(mapped(&shared, c, q), Some(p));
        assert!(report.queued.contains(&q.get()));
    });
}

#[test]
fn a_still_unreadable_or_refused_purge_queue_stays_held() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(3);
    save_queue(&shared, c, &[item(q.get(), format!("input {}", q.get()))]);
    std::fs::write(queue_path(&shared, c, "json"), TORN).unwrap();
    let mut restore = held(&shared, c, q, p);
    let recorder = Recorder::default();
    runtime().block_on(async {
        let purged = shared
            .mailbox(c)
            .purge_queue(context(&shared, c), false)
            .await;
        assert!(purged.queued_head_refused, "a torn queue refuses the purge");
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(!report.settled);
        assert_eq!(restore.rows, [(q, p)]);
        assert_eq!(mapped(&shared, c, q), Some(p));
        assert!(recorder.deleted().is_empty());
        assert_eq!(std::fs::read(queue_path(&shared, c, "json")).unwrap(), TORN);
    });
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

#[test]
fn an_orphaned_reservation_with_its_marker_settles_with_the_card_kept() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(4);
    save_queue(&shared, c, &[item(q.get(), format!("input {}", q.get()))]);
    let mut restore = held(&shared, c, q, p);
    let recorder = Recorder::default();
    runtime().block_on(async {
        orphan(&shared, c).await;
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(
            report.settled,
            "the orphan is cleared and its marker restored"
        );
        assert_eq!(mapped(&shared, c, q), Some(p));
        assert!(recorder.deleted().is_empty());
        let queue = shared.mailbox(c).snapshot().await.intervention_queue;
        assert_eq!(queue.first().map(|item| item.message_id), Some(q));
    });
}

#[test]
fn an_orphaned_reservation_without_a_marker_settles_with_the_card_cleaned() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(5);
    save_queue(&shared, c, &[item(q.get(), format!("input {}", q.get()))]);
    let mut restore = held(&shared, c, q, p);
    let recorder = Recorder::default();
    runtime().block_on(async {
        orphan(&shared, c).await;
        std::fs::remove_file(queue_path(&shared, c, "dispatch")).unwrap();
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(report.settled, "no new input or clear is needed");
        assert_eq!(recorder.deleted(), [p]);
        assert_eq!(mapped(&shared, c, q), None);
    });
}

#[test]
fn a_settle_kicks_and_arms_the_backstop_when_nothing_starts() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(6);
    save_queue(&shared, c, &[item(q.get(), format!("input {}", q.get()))]);
    let mut restore = held(&shared, c, q, p);
    let recorder = Recorder::default();
    let kicked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = kicked.clone();
    let _hook = super::super::super::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |_, _, _, _| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Some(IdleQueueKickoffChannelOutcome { started: false }) })
        },
    ));
    runtime().block_on(async {
        orphan(&shared, c).await;
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(
            report.settled,
            "a kick that starts nothing does not keep the hold"
        );
        assert_eq!(kicked.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(report.kick.is_some_and(|outcome| !outcome.started));
        assert!(report.backstop, "the queued Q arms the backstop");
    });
}

#[test]
fn a_marker_its_clear_could_not_remove_decides_nothing() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (cleared, kept) = (ids(7), ids(8));
    let recorder = Recorder::default();
    for (c, q, _) in [cleared, kept] {
        std::fs::create_dir_all(queue_path(&shared, c, "json").parent().unwrap()).unwrap();
        std::fs::write(queue_path(&shared, c, "json"), TORN).unwrap();
        std::fs::write(queue_path(&shared, c, "dispatch"), format!("torn {q}")).unwrap();
    }
    let mut held_cleared = held(&shared, cleared.0, cleared.1, cleared.2);
    let mut held_kept = held(&shared, kept.0, kept.1, kept.2);
    std::fs::remove_file(queue_path(&shared, kept.0, "json")).unwrap();
    runtime().block_on(async {
        ChannelMailboxRegistry::fail_clear_removals(cleared.0, true, 2, false);
        shared
            .mailbox(cleared.0)
            .clear(context(&shared, cleared.0))
            .await;
        assert!(queue_path(&shared, cleared.0, "dispatch").exists());
        let provider = ProviderKind::Claude;
        let report = settle_once(&shared, &provider, &recorder, &mut held_cleared).await;
        assert!(
            report.settled,
            "the clear discarded the marker it could not remove"
        );
        assert_eq!(recorder.deleted(), [cleared.2]);
        let report = settle_once(&shared, &provider, &recorder, &mut held_kept).await;
        assert!(
            !report.settled,
            "a trusted marker that cannot be read decides nothing"
        );
        assert_eq!(mapped(&shared, kept.0, kept.1), Some(kept.2));
    });
}

#[test]
fn a_settle_rewatches_the_whole_restored_queue() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = root(&[]);
    let shared = root.shared.clone();
    let (c, q, p) = ids(9);
    let m = MessageId::new(q.get() + 5);
    // The boot saw only the marker; the queue holding Q healed later.
    save_queue(&shared, c, &[item(q.get(), format!("input {}", q.get()))]);
    let marker = item(m.get(), format!("input {}", m.get()));
    save_channel_pending_dispatch_marker(
        &ProviderKind::Claude,
        &shared.token_hash,
        c,
        &marker,
        None,
    )
    .unwrap();
    let mut restore = held(&shared, c, q, p);
    restore.queue = None;
    restore.marker = Some((marker, None));
    let recorder = Recorder::default();
    runtime().block_on(async {
        let report = settle_once(&shared, &ProviderKind::Claude, &recorder, &mut restore).await;
        assert!(report.settled);
        assert!(report.queued.contains(&q.get()), "{:?}", report.queued);
        assert!(report.queued.contains(&m.get()), "{:?}", report.queued);
    });
}

/// Restored cards the boot could not install go to the stale-card cleanup, and that cleanup still
/// asks who owns each card: only a card no live input owns is deleted.
#[test]
fn uninstalled_restored_cards_reach_cleanup_and_a_live_owner_keeps_its_card() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (c, d) = (6_709_705_u64, 6_709_706_u64);
    let root = root(&[c, d]);
    let shared = root.shared.clone();
    let (lone, spare) = (ChannelId::new(c), ChannelId::new(d));
    let m = |id: u64| MessageId::new(6_709_900 + id);
    // Each queued head already owns a newer card in memory, while its file still names an old one.
    let (q, p, p2) = (m(1), m(2), m(3));
    save_queue(
        &shared,
        lone,
        &[item(q.get(), format!("input {}", q.get()))],
    );
    shared.insert_queued_placeholder_locked(lone, q, p2);
    save_rows(&shared, lone, &[(q, p)]);
    // Here a cardless queued input V can still take the old card over.
    let (r, pr, pr2, v) = (m(11), m(12), m(13), m(14));
    save_queue(
        &shared,
        spare,
        &[
            item(r.get(), format!("input {}", r.get())),
            item(v.get(), format!("input {}", v.get())),
        ],
    );
    shared.insert_queued_placeholder_locked(spare, r, pr2);
    save_rows(&shared, spare, &[(r, pr)]);
    runtime().block_on(async {
        let (stale, held) = boot(&shared, async {}).await;
        assert_eq!(held.len(), 0, "both queue files merge");
        let recorder = Recorder::default();
        let delete =
            super::super::super::queued_placeholders::delete_stale_queued_placeholder_cards_with;
        delete(&recorder, &shared, &stale).await;
        assert_eq!(
            recorder.deleted(),
            [p],
            "only the old card no live input owns is deleted: {stale:?}"
        );
        assert_eq!(mapped(&shared, lone, q), Some(p2));
        assert_eq!(mapped(&shared, spare, r), Some(pr2));
        assert_eq!(
            mapped(&shared, spare, v),
            Some(pr),
            "the live input took the old card"
        );
    });
}

async fn standby(pool: &sqlx::PgPool, channel: u64) -> (String, Arc<SharedData>, impl Sized) {
    use crate::services::discord::{
        make_shared_data_for_tests_with_storage, shared_state::test_rest,
    };
    use crate::services::tui_o::{
        channel_policy::BootChannels, cutover::test_override::force_boot,
    };
    let local = crate::services::cluster::node_registry::SELF_INSTANCE_ID
        .get()
        .cloned()
        .unwrap_or_else(|| "standby-local".into());
    let mut config = crate::config::Config::default();
    config.cluster.enabled = true;
    config.cluster.instance_id = Some(local.clone());
    let boot = force_boot(BootChannels::validate(&config).unwrap());
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let reconciled = &shared.restart.reconcile_done;
    reconciled.store(false, std::sync::atomic::Ordering::Release);
    let rest = test_rest::recording_mock(8_702_000, channel).await;
    let kick = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        |_, _, _, _| Box::pin(async { Some(IdleQueueKickoffChannelOutcome::default()) }),
    ));
    (local, shared, (kick, rest, boot))
}

#[test]
fn standby_boot_restores_local_fifo_without_replaying_foreign_completed_sources_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let ids = [8_701_001_u64, 8_701_002, 8_701_003, 8_701_004];
    let _root = root(&ids);
    runtime().block_on(async {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (local, shared, _guards) = standby(&pool, ids[0]).await;
        let remote = format!("{local}-remote");
        sqlx::query("INSERT INTO agents (id,name,provider) VALUES ('standby-test','Standby','claude')")
            .execute(&pool).await.unwrap();
        for (index, &id) in ids.iter().enumerate() {
            let channel = ChannelId::new(id);
            let source = id + 100;
            save_queue(&shared, channel, &[item(source, format!("input {source}"))]);
            if index != 3 {
                sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
                             VALUES('claude',$1,$2,1,'active')")
                    .bind(id.to_string()).bind(if index == 1 { &remote } else { &local })
                    .execute(&pool).await.unwrap();
            }
            if index == 0 || index == 2 {
                sqlx::query("INSERT INTO intake_outbox
                    (target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,replay_source_message_ids,
                     request_owner_id,user_text,turn_kind,agent_id,provider,status,claim_owner,claimed_at,
                     accepted_at,spawned_at,completed_at,admission_kind)
                    VALUES ($1,'leader',$2,$3,$4,'7','old input','standard','standby-test','claude',
                            'done','fixture',NOW(),NOW(),NOW(),NOW(),'forwarded')")
                    .bind(if index == 2 { &remote } else { &local }).bind(id.to_string())
                    .bind((source + 1_000).to_string())
                    .bind(vec![(source + 1_000).to_string(), source.to_string()])
                    .execute(&pool).await.unwrap();
            }
        }
        let protected: Vec<_> = ids[1..].iter().map(|&id| {
            let path = queue_path(&shared, ChannelId::new(id), "json");
            (path.clone(), std::fs::read(path).unwrap())
        }).collect();
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        super::super::super::register_standby_and_settle_reconcile(
            &registry, &ProviderKind::Claude, &shared,
            || assert!(!shared.restart.reconcile_done.load(std::sync::atomic::Ordering::Acquire)),
        ).await;
        let channel = ChannelId::new(ids[0]);
        let mailbox = shared.mailbox_peek(channel).expect("owned old queue restored before intake");
        let snapshot = mailbox.snapshot().await;
        assert_eq!(snapshot.intervention_queue[0].message_id.get(), ids[0] + 100);
        assert!(!shared.channel_restart_recovery_pending(channel));
        assert!(mailbox.enqueue(item(ids[0] + 200, "newer input"), context(&shared, channel)).await.enqueued);
        let next = mailbox.take_next_soft(context(&shared, channel)).await;
        assert_eq!(next.intervention.unwrap().message_id.get(), ids[0] + 100);
        for (&id, (path, before)) in ids[1..].iter().zip(protected) {
            assert!(shared.mailbox_peek(ChannelId::new(id)).is_none());
            assert!(shared.channel_restart_recovery_pending(ChannelId::new(id)));
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
        pool.close().await;
        db.drop().await;
    });
}

#[cfg(unix)]
#[test]
fn standby_clear_receipts_do_not_hold_the_next_input_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::turn_orchestrator::v2_queue;

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let id = 8_701_011_u64;
    let _root = root(&[id]);
    runtime().block_on(async {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (local, shared, _guards) = standby(&pool, id).await;
        let channel = ChannelId::new(id);
        sqlx::query(
            "INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
             VALUES('claude',$1,$2,1,'active')",
        )
        .bind(id.to_string())
        .bind(&local)
        .execute(&pool)
        .await
        .unwrap();
        let stopped = ChannelMailboxRegistry::default().handle(channel);
        let (path, namespace) = v2_queue(&context(&shared, channel), channel).unwrap();
        stopped.v2_adopt(path, namespace).await.unwrap();
        for source in [id + 100, id + 101] {
            let original = serde_json::from_value(serde_json::json!({
                "author_id": 1, "message_id": source, "source_message_ids": [source],
                "channel_id": id, "queued_generation": 5, "text": format!("input {source}"),
            }))
            .unwrap();
            let origin = serde_json::json!({
                "origin": "headless",
                "metadata": {"human_input": {"origin_id": format!("standby-{source}")}},
            });
            stopped
                .v2_admit_ticket_with_context(original, format!("t-{source}"), origin)
                .await
                .unwrap();
        }
        let cleared = stopped.clear(context(&shared, channel)).await;
        assert_eq!(cleared.discarded_message_ids.len(), 2);
        let owed = stopped
            .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops().len()))
            .await;
        assert_eq!(owed, Ok(2), "the clear must stop before its receipts settle");
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        super::super::super::register_standby_and_settle_reconcile(
            &registry,
            &ProviderKind::Claude,
            &shared,
            || {},
        )
        .await;
        assert!(
            !shared.channel_restart_recovery_pending(channel),
            "a settled clear must not hold the channel's next input"
        );
        let outcomes: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT terminal_outcome FROM turns WHERE channel_id = $1",
        )
        .bind(id.to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(outcomes, [Some("cancelled".into()), Some("cancelled".into())]);
        pool.close().await;
        db.drop().await;
    });
}
