//! A standby owner node sends its input-not-sent notices to a thread whose parent alone is
//! allowed, through the registered owner drain, while it is not the cluster leader.

use super::{SupervisedWorkerRegistry, WORKER_SPECS};
use crate::server::outbox_worker::drain_message_outbox_once;
use crate::services::cluster::node_registry::ClusterRuntime;
use crate::services::discord::custody_owner_test_support::{
    OwnerRoot, ThreadDiscord, boot_notice_pass, install_standby_runtime, seed_input_episode,
    seed_unowned_notice,
};
use crate::services::discord::health::HealthRegistry;
use crate::services::message_outbox::{self, OutboxMessage};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const T1: u64 = 72_281_030;
const T2: u64 = 72_281_031;
const P: u64 = 72_281_032;

async fn status(pool: &PgPool, id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn general_row(pool: &PgPool) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    let message = OutboxMessage {
        target: "channel:72281039",
        content: "general fixture answer",
        bot: "notify",
        source: "headless_turn",
        reason_code: Some("headless.delivery"),
        session_key: None,
    };
    let id = message_outbox::enqueue_outbox_pg_on_tx(&mut tx, message);
    let id = id.await.unwrap();
    tx.commit().await.unwrap();
    id
}

fn worker_registry(
    dir: &std::path::Path,
    registry: Arc<HealthRegistry>,
    pool: Arc<PgPool>,
) -> SupervisedWorkerRegistry {
    let mut config = crate::config::Config::default();
    config.policies.dir = dir.join("policies");
    config.policies.hot_reload = false;
    config.data.dir = dir.join("data");
    std::fs::create_dir_all(&config.policies.dir).unwrap();
    let engine = crate::engine::PolicyEngine::new(&config).unwrap();
    let follower = ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(false)));
    SupervisedWorkerRegistry::new(config, engine, Some(registry), Some(pool), follower)
}

#[tokio::test]
async fn standby_owner_sends_thread_notice_through_registered_worker_pg() {
    let env = OwnerRoot::new();
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::try_create(
        "adk_custody_owner",
        "standby owner drain",
    )
    .await
    .expect("custody owner contracts require real isolated PostgreSQL; never skip");
    let pool = Arc::new(db.connect_and_migrate().await);
    seed_input_episode(&env, T1);
    seed_input_episode(&env, T2);
    // Host B, which holds no copy, leads first and meets a notice an earlier build left unowned.
    let other_host = tempfile::tempdir().unwrap();
    let unowned = env
        .as_host(other_host.path(), async {
            let id = seed_unowned_notice(&env, &pool, T2).await;
            let leader = Arc::new(HealthRegistry::new());
            drain_message_outbox_once(&pool, &leader, "other-host-leader").await;
            id
        })
        .await;
    let held_on_other_host = status(&pool, unowned).await;
    assert_eq!(boot_notice_pass(&env, &pool).await, 2);
    let fresh = sqlx::query_scalar("SELECT id FROM message_outbox WHERE target = $1");
    let fresh: i64 = fresh
        .bind(format!("channel:{T1}"))
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    let general = general_row(&pool).await;

    let discord = ThreadDiscord::new(&[T1, T2], P, "p-fixture-cc").await;
    let registry = Arc::new(HealthRegistry::new());
    install_standby_runtime(&registry, "claude", vec![P], None, Some((*pool).clone())).await;
    let config_dir = tempfile::tempdir().unwrap();
    let mut workers = worker_registry(config_dir.path(), registry, pool.clone());
    for spec in WORKER_SPECS
        .into_iter()
        .filter(|spec| spec.name == "custody_notice_owner_loop")
    {
        workers.start_worker(spec, None).unwrap();
    }
    let sent = crate::test_support::wait::poll_within(
        async || {
            let statuses = (status(&pool, unowned).await, status(&pool, fresh).await);
            match statuses {
                (ref a, ref b) if a == "sent" && b == "sent" && discord.posts().len() == 2 => {
                    Ok(())
                }
                other => Err(format!("owner drain has not sent both notices: {other:?}")),
            }
        },
        Duration::from_secs(30),
        "standby owner drain",
    )
    .await;
    let (posts, general_status) = (discord.posts(), status(&pool, general).await);
    workers
        .shutdown
        .store(true, std::sync::atomic::Ordering::Release);
    pool.close().await;
    db.drop().await;

    assert_eq!(held_on_other_host, "held");
    sent.unwrap();
    let mut posts = posts;
    posts.sort();
    let expected = [
        format!("/channels/{T1}/messages"),
        format!("/channels/{T2}/messages"),
    ];
    assert_eq!(posts, expected);
    assert_eq!(
        general_status, "pending",
        "only the owner drain ran; the follower leader loop did not"
    );
}
