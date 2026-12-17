use std::ffi::OsString;
use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId, UserId};

use super::{IntakeAdmission, IntakeOrigin, IntakeSubmission};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::router::TurnKind;
use crate::services::discord::router::message_handler::{IntakeDeps, IntakeRequest};
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::turn_orchestrator::{Intervention, InterventionMode};

#[cfg(unix)]
mod admission_policy_reentry_tests;
struct ScopedIntakeTestEnv {
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    _root: tempfile::TempDir,
    previous_mode: Option<OsString>,
    previous_root: Option<OsString>,
}

impl ScopedIntakeTestEnv {
    fn enforce() -> Self {
        Self::with_mode("enforce")
    }

    fn with_mode(mode: &str) -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().expect("temporary AgentDesk root");
        let previous_mode = std::env::var_os("ADK_INTAKE_ROUTING_MODE");
        let previous_root = std::env::var_os("AGENTDESK_ROOT_DIR");
        // SAFETY: the crate-wide env lock serializes tests that mutate process
        // environment, and Drop restores both variables before releasing it.
        unsafe {
            std::env::set_var("ADK_INTAKE_ROUTING_MODE", mode);
            std::env::set_var("AGENTDESK_ROOT_DIR", root.path());
        }
        Self {
            _lock: lock,
            _root: root,
            previous_mode,
            previous_root,
        }
    }
}

impl Drop for ScopedIntakeTestEnv {
    fn drop(&mut self) {
        // SAFETY: this guard still owns the crate-wide env lock.
        unsafe {
            restore_env("ADK_INTAKE_ROUTING_MODE", self.previous_mode.take());
            restore_env("AGENTDESK_ROOT_DIR", self.previous_root.take());
        }
    }
}

unsafe fn restore_env(key: &str, value: Option<OsString>) {
    match value {
        Some(value) => unsafe { std::env::set_var(key, value) },
        None => unsafe { std::env::remove_var(key) },
    }
}

async fn seed_foreign_owner(pool: &sqlx::PgPool, channel_id: ChannelId, owner_instance_id: &str) {
    let channel = channel_id.get().to_string();
    let agent_id = format!("agent-{}", channel_id.get());
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id,
         preferred_intake_node_labels) VALUES ($1, 'Test', 'claude', $2, '[]'::jsonb)",
    )
    .bind(&agent_id)
    .bind(&channel)
    .execute(pool)
    .await
    .expect("seed agent");
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, role, effective_role,
         labels, capabilities, last_heartbeat_at, started_at, updated_at)
         VALUES ($1, 'online', 'worker', 'worker', '[]'::jsonb,
         -- A real foreign worker always advertises \"preserve_on_cancel_v1\" via
         -- capabilities_with_runtime_state() (intake_worker_capabilities.rs). Without
         -- it, node_supports_intake_request() treats the node as protocol-incompatible
         -- for preserve_on_cancel=true requests, and resolve_session_owner() classifies
         -- it as LiveForeignIncompatible instead of LiveForeign, blocking the forward
         -- entirely (#4550 multinode preserve tri-state).
         '{\"intake_worker\":{\"enabled\":true,\"providers\":[\"claude\"],\"features\":[\"preserve_on_cancel_v1\"]}}'::jsonb,
         NOW(), NOW(), NOW())",
    )
    .bind(owner_instance_id)
    .execute(pool)
    .await
    .expect("seed worker owner");
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, channel_id,
         instance_id, status, last_heartbeat)
         VALUES ($1, $2, 'claude', $3, $4, 'idle', NOW())",
    )
    .bind(format!("claude-{channel}"))
    .bind(agent_id)
    .bind(channel)
    .bind(owner_instance_id)
    .execute(pool)
    .await
    .expect("seed session owner");
}

fn request(channel_id: ChannelId, message_id: u64, text: &str) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: None,
        channel_id,
        user_msg_id: MessageId::new(message_id),
        source_message_ids: Vec::new(),
        busy_followup_retry_user_msg_id: MessageId::new(message_id),
        request_owner: UserId::new(4350),
        request_owner_name: "owner-affinity-test".to_string(),
        user_text: text.to_string(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: TurnKind::Foreground,
        preserve_on_cancel: false,
    }
}

#[cfg(unix)]
fn queued_intervention(
    message_id: u64,
    pending_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Intervention {
    let queued_generation = crate::services::discord::runtime_store::process_generation();
    Intervention {
        author_id: UserId::new(4350),
        author_is_bot: false,
        message_id: MessageId::new(message_id),
        queued_generation,
        source_message_ids: vec![MessageId::new(message_id)],
        // A genuine human-authored queued message always carries a
        // `user_instruction` source marker from the enqueue path (see
        // intake_gate/queue_effects.rs), so `preserve_on_cancel()` is true.
        // Mirror that here instead of an empty vec so the forwarded outbox
        // row records `Some(true)` for the multinode preserve tri-state (#4550).
        source_message_queued_generations: vec![
            crate::services::turn_orchestrator::SourceMessageQueuedGeneration::user_instruction(
                MessageId::new(message_id),
                queued_generation,
            ),
        ],
        source_text_segments: Vec::new(),
        text: format!("queued-{message_id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads,
    }
}

fn submission_for_admission(channel_id: ChannelId, message_id: u64) -> IntakeSubmission {
    IntakeSubmission {
        provider: ProviderKind::Claude,
        request: request(channel_id, message_id, "admission policy"),
        origin: IntakeOrigin::LiveMessage,
        preserve_on_cancel: false,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    }
}

fn deps<'a>(
    http: &'a Arc<serenity::Http>,
    shared: &'a Arc<crate::services::discord::SharedData>,
) -> IntakeDeps<'a> {
    IntakeDeps {
        http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared,
        token: "Bot intake-dispatch-test",
    }
}

#[tokio::test(flavor = "current_thread")]
async fn raw_attachment_foreign_owner_blocks_before_outbox_or_local_state_pg() {
    let _env = ScopedIntakeTestEnv::enforce();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let channel_id = ChannelId::new(4_350_151);
    seed_foreign_owner(&pool, channel_id, "worker-owner-4350-raw-attachment").await;

    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let http = Arc::new(serenity::Http::new("Bot intake-dispatch-test"));
    let deps = deps(&http, &shared);
    let submission = IntakeSubmission {
        provider: ProviderKind::Claude,
        request: request(channel_id, 4_350_161, "inspect the attachment"),
        origin: IntakeOrigin::LiveMessage,
        preserve_on_cancel: false,
        has_nonportable_uploads: false,
        attachments: vec![super::super::message_handler::AttachmentDescriptor {
            filename: "report.txt".to_string(),
            url: "https://example.invalid/report.txt".to_string(),
        }],
        preloaded_uploads: Vec::new(),
        owner: None,
    };

    assert!(matches!(
        super::admit_text_intake(&deps, &submission).await,
        super::IntakeAdmission::Blocked {
            reason: crate::services::cluster::intake_router_hook::IntakeBlockedReason::AttachmentUnavailable { .. }
        }
    ));
    let outbox_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM intake_outbox WHERE channel_id = $1")
            .bind(channel_id.get().to_string())
            .fetch_one(&pool)
            .await
            .expect("count raw attachment routes");
    assert_eq!(
        outbox_count, 0,
        "raw attachments never enter a foreign outbox"
    );
    assert!(
        shared.core.lock().await.sessions.is_empty(),
        "blocked raw attachment admission must not create local session state"
    );

    pool.close().await;
    pg_db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn intake_admission_pre_kickoff_defer_release_starts_next_pg() {
    deferred_release(false, false).await;
    deferred_release(false, true).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn intake_route_reconnect_reconciles_missed_terminal_edge_pg() {
    deferred_release(true, false).await;
}

#[cfg(unix)]
async fn deferred_release(reconnect: bool, unread: bool) {
    use crate::db::intake_outbox;
    use crate::services::discord::{self, pg_wakeup, queue_dispatch, queue_io};
    use crate::services::provider::CancelToken;
    use std::time::Duration;
    use tokio::time::timeout;

    let env = ScopedIntakeTestEnv::enforce();
    let config = super::queued::local_admission_config_after_shared_test_env_lock(env._root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(8_997_110 + u64::from(reconnect) + 2 * u64::from(unread));
    let next = channel.get() + 10;
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Release);
    let http = Arc::new(serenity::Http::new("Bot intake-dispatch-test"));
    let deps = deps(&http, &shared);
    let mut wake = pg_wakeup::subscribe_intake(&pool, &channel.to_string(), "");
    let limit = Duration::from_secs(5);
    timeout(limit, wake.changed()).await.unwrap();
    let target = "route-worker";
    seed_foreign_owner(&pool, channel, target).await;
    let mut route = None;
    if unread {
        sqlx::query("ALTER TABLE intake_outbox RENAME COLUMN replay_preserved TO unavailable")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            super::admit_text_intake(&deps, &submission_for_admission(channel, next)).await,
            IntakeAdmission::Transient(_)
        ));
    } else {
        let first = submission_for_admission(channel, next - 1);
        assert!(matches!(
            super::admit_text_intake(&deps, &first).await,
            IntakeAdmission::Forwarded { .. }
        ));
        let row = intake_outbox::claim_pending_for_target(&pool, target, "claude", target)
            .await
            .unwrap()
            .unwrap();
        assert!(
            intake_outbox::mark_accepted(&pool, row.id, target)
                .await
                .unwrap()
        );
        assert!(
            intake_outbox::mark_spawned(&pool, row.id, target)
                .await
                .unwrap()
        );
        route = Some(row.id);
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let hook =
        queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(move |shared, provider, ch, _| {
            let tx = tx.clone();
            Box::pin(async move {
                if ch != channel {
                    return None;
                }
                let take =
                    queue_dispatch::mailbox_take_next_soft_intervention(&shared, &provider, ch)
                        .await;
                let item = take.intervention?;
                queue_dispatch::mailbox_abandon_unclaimed_dispatch_after_success(
                    &shared,
                    &provider,
                    ch,
                    item.message_id,
                    take.dispatch_lease.unwrap(),
                )
                .await;
                let started = discord::mailbox_try_start_turn(
                    &shared,
                    ch,
                    Arc::new(CancelToken::new()),
                    item.author_id,
                    item.message_id,
                )
                .await;
                tx.send((started, item.message_id.get())).unwrap();
                Some(discord::IdleQueueKickoffChannelOutcome { started })
            })
        }));
    let item = queued_intervention(next, Vec::new());
    let persistence = discord::queue_persistence_context(&shared, &provider, channel);
    assert!(
        shared
            .mailbox(channel)
            .enqueue(item, persistence)
            .await
            .enqueued
    );
    let take =
        queue_dispatch::mailbox_take_next_soft_intervention(&shared, &provider, channel).await;
    let item = take.intervention.unwrap();
    let result = super::admit_queued_intake(
        &deps,
        provider,
        channel,
        &item,
        item.author_id,
        "owner".into(),
        false,
        false,
        take.dispatch_lease,
    )
    .await;
    assert!(matches!(
        result,
        super::QueuedAdmissionDisposition::Deferred
    ));
    if let Some(id) = route {
        assert!(!shared.restart.deferred_hook_channels.contains_key(&channel));
        if reconnect {
            sqlx::query("ALTER TABLE intake_outbox DISABLE TRIGGER adk_intake_release_wakeup")
                .execute(&pool)
                .await
                .unwrap();
        }
        wake.begin_read();
        assert!(intake_outbox::mark_done(&pool, id, target).await.unwrap());
        if reconnect {
            wake.reconnect_for_test();
        } else {
            timeout(limit, wake.changed()).await.unwrap();
        }
    } else {
        sqlx::query("ALTER TABLE intake_outbox RENAME COLUMN unavailable TO replay_preserved")
            .execute(&pool)
            .await
            .unwrap();
    }
    assert_eq!(timeout(limit, rx.recv()).await.unwrap(), Some((true, next)));
    let after = shared.mailbox(channel).snapshot().await;
    assert!(after.intervention_queue.is_empty());
    assert_eq!(after.active_user_message_id, Some(MessageId::new(next)));
    assert_eq!(
        queue_io::cancel_backstop_test_support::completed_fires(channel),
        0
    );
    drop((hook, wake));
    pool.close().await;
    db.drop().await;
    drop((config, env));
}
