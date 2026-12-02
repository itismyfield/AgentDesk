use crate::domain::intake_identity::OwnerIdentity;
use crate::services::cluster::intake_router_hook::owner_record::event::*;
use crate::services::cluster::intake_router_hook::owner_record::{
    self, custody, snapshot::tests::Fixture,
};
use crate::services::message_outbox::OutboxMessage;

fn description() -> Description<'static> {
    Description {
        home: "mac-a",
        home_label: "device A",
        target_label: "device B",
        new_session: false,
        home_changed: false,
        bot: "notify",
    }
}
async fn acquire(f: &Fixture, id: &OwnerIdentity, target: &str) {
    let mut tx = f.pool.begin().await.unwrap();
    custody::lock(&mut tx, id).await.unwrap();
    assert!(matches!(
        owner_record::acquire_owner_in_tx(&mut tx, id, target, |_| true)
            .await
            .unwrap(),
        owner_record::AcquireOutcome::AcquiredLocal { generation: 0 }
    ));
    tx.commit().await.unwrap();
}

struct Isolation {
    _guards: [crate::config::TestEnvVarGuard; 2],
    _live: crate::config_live_reload::TestLiveGuard,
    _root: tempfile::TempDir,
}
fn isolation() -> Isolation {
    let live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.yaml");
    std::fs::write(&config, "server: {}\n").unwrap();
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let guards = [
        set("AGENTDESK_ROOT_DIR", root.path()),
        set("AGENTDESK_CONFIG", &config),
    ];
    crate::config_live_reload::install(crate::config::Config::default());
    Isolation {
        _guards: guards,
        _live: live,
        _root: root,
    }
}
const DRAIN_CHANNEL: &str = "72280700";
async fn switched(
    f: &Fixture,
    id: &OwnerIdentity,
    from: &str,
    generation: i64,
    to: &str,
) -> Reservation {
    let mut tx = f.pool.begin().await.unwrap();
    custody::lock(&mut tx, id).await.unwrap();
    owner_record::transfer_owner_in_tx(&mut tx, id, from, generation, to)
        .await
        .unwrap();
    let mut described = description();
    if to == "mac-a" {
        described.target_label = "device A";
    }
    let reserved = reserve_on_tx_for_test(&mut tx, id, generation + 1, described)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    reserved
}
async fn general(f: &Fixture, content: &str) -> i64 {
    let mut tx = f.pool.begin().await.unwrap();
    let id = crate::services::message_outbox::enqueue_outbox_pg_on_tx(
        &mut tx,
        OutboxMessage {
            target: "channel:72280700",
            content,
            bot: "notify",
            source: "lifecycle_notifier",
            reason_code: Some("runtime_started"),
            session_key: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}
async fn cursor(f: &Fixture, outbox: i64) -> (String, Option<String>, bool) {
    sqlx::query_as("SELECT routing_notice_delivery_state,routing_notice_message_id,routing_notice_started_at IS NOT NULL FROM intake_session_owners WHERE routing_notice_outbox_id=$1")
        .bind(outbox).fetch_one(&f.pool).await.unwrap()
}
async fn outbox_status(f: &Fixture, outbox: i64) -> String {
    sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(outbox)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn drain(
    f: &Fixture,
    registry: &std::sync::Arc<crate::services::discord::health::HealthRegistry>,
) -> usize {
    crate::server::outbox_worker::drain_message_outbox_once(
        &std::sync::Arc::new(f.pool.clone()),
        registry,
        "routing-notice-drain",
    )
    .await
}

async fn retry_delay(f: &Fixture, outbox: i64) -> f64 {
    sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM next_attempt_at-NOW())::FLOAT8 FROM message_outbox WHERE id=$1 AND status='pending'")
        .bind(outbox).fetch_one(&f.pool).await.unwrap()
}
/// Moves both clocks back as if `seconds` had elapsed since the interrupted attempt.
async fn elapse(f: &Fixture, outbox: i64, seconds: i32) {
    sqlx::query("UPDATE message_outbox SET next_attempt_at=LEAST(next_attempt_at,NOW()),claimed_at=claimed_at-make_interval(secs=>$2::DOUBLE PRECISION) WHERE id=$1")
        .bind(outbox).bind(seconds).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE intake_session_owners SET routing_notice_started_at=routing_notice_started_at-make_interval(secs=>$2::DOUBLE PRECISION) WHERE routing_notice_outbox_id=$1")
        .bind(outbox).bind(seconds).execute(&f.pool).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routing_notice_claim_interrupted_mid_post_resumes_inside_nonce_window_pg() {
    let _isolation = isolation();
    let f = Fixture::new(DRAIN_CHANNEL).await;
    let id = OwnerIdentity::new("grok", &f.channel);
    acquire(&f, &id, "mac-a").await;
    let notice = switched(&f, &id, "mac-a", 0, "mac-b").await;
    // Accepts the POST and never answers, so the worker dies holding a real processing claim.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let held = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });
    let hanging = std::sync::Arc::new(
        poise::serenity_prelude::HttpBuilder::new("hanging-notify-token")
            .proxy(format!("http://{address}"))
            .ratelimiter_disabled(true)
            .build(),
    );
    let registry = std::sync::Arc::new(crate::services::discord::health::HealthRegistry::new());
    registry
        .set_utility_bot_http_for_tests(crate::domain::bot_role::UtilityBotRole::Notify, hanging)
        .await;
    let worker = {
        let pool = std::sync::Arc::new(f.pool.clone());
        tokio::spawn(async move {
            crate::server::outbox_worker::drain_message_outbox_once(&pool, &registry, "dies").await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while cursor(&f, notice.outbox_id).await.0 != "posting" {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    worker.abort();
    held.abort();
    let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(notice.outbox_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        status, "processing",
        "the interrupted worker keeps its real claim"
    );
    elapse(&f, notice.outbox_id, 60).await;
    let discord = crate::server::outbox_worker::origin_fixture::Discord::new().await;
    assert_eq!(
        drain(&f, &discord.registry().await).await,
        1,
        "a routing claim must be reclaimable inside the nonce window"
    );
    let posts = discord.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].1["nonce"].as_str(),
        Some(notice.event.nonce.as_str())
    );
    assert_eq!(
        cursor(&f, notice.outbox_id).await,
        ("sent".into(), Some("72280799".into()), true)
    );
    f.finish().await;
}
