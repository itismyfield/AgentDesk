use super::*;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;

struct Root {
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

async fn save_queue(shared: &SharedData, channel: ChannelId, source: u64) {
    let handle = ChannelMailboxRegistry::default().handle(channel);
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&context(shared, channel), channel).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
    let original = serde_json::from_value(serde_json::json!({
        "author_id": 7, "message_id": source, "source_message_ids": [source],
        "channel_id": channel.get(), "queued_generation": 5, "text": format!("input {source}"),
    }))
    .unwrap();
    handle
        .v2_admit_ticket(original, format!("t-{source}"))
        .await
        .unwrap();
}

fn context(shared: &SharedData, channel: ChannelId) -> QueuePersistenceContext {
    crate::services::discord::queue_persistence_context(shared, &ProviderKind::Claude, channel)
}

struct WakeHook(ChannelId, Option<Arc<dyn Fn() + Send + Sync>>);

impl Drop for WakeHook {
    fn drop(&mut self) {
        crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            self.0,
            self.1.take(),
        );
    }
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
    let previous =
        crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            ChannelId::new(channel),
            Some(Arc::new(|| {})),
        );
    (
        local,
        shared,
        (WakeHook(ChannelId::new(channel), previous), rest, boot),
    )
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
            save_queue(&shared, channel, source).await;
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
        let local_path = queue_path(&shared, ChannelId::new(ids[0]), "json");
        let local_before = std::fs::read(&local_path).unwrap();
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
        if cfg!(unix) {
            let mailbox = shared.mailbox_peek(channel).expect("owned old queue restored before intake");
            assert_eq!(mailbox.v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].message_id)).await.unwrap(), ids[0] + 100);
            assert!(!shared.channel_restart_recovery_pending(channel));
            let original = serde_json::from_value(serde_json::json!({
                "author_id": 7, "message_id": ids[0] + 200, "source_message_ids": [ids[0] + 200],
                "channel_id": ids[0], "queued_generation": 5, "text": "newer input",
            })).unwrap();
            mailbox.v2_admit_ticket(original, "newer".into()).await.unwrap();
            let queued_ids: Vec<_> = mailbox.v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.iter().map(|item| item.message_id).collect())).await.unwrap();
            assert_eq!(queued_ids, [8_701_101, 8_701_201]);
        } else {
            assert!(shared.mailbox_peek(channel).is_none());
            assert!(shared.channel_restart_recovery_pending(channel));
            assert_eq!(std::fs::read(&local_path).unwrap(), local_before);
            let kept = crate::services::turn_orchestrator::read_channel_queue(
                &ProviderKind::Claude, &shared.token_hash, channel,
            ).unwrap().unwrap();
            assert_eq!(kept.items.iter().map(|item| item.message_id).collect::<Vec<_>>(), [ids[0] + 100]);
            assert!(kept.holds_input());
        }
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
