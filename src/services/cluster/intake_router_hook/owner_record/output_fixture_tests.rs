use super::*;
use crate::db::{intake_outbox as outbox, test_postgres_db::TestPostgresDb};
use crate::services::cluster::intake_router_hook::owner_record::{custody, transfer_owner_in_tx};
use serde_json::json;

pub fn payload(channel: &str, message: &str, gateway: &str) -> outbox::InsertPendingPayload {
    outbox::InsertPendingPayload {
        target_instance_id: gateway.into(),
        forwarded_by_instance_id: gateway.into(),
        required_labels: json!([]),
        execution_requirements: json!({}),
        attachment_refs: json!([]),
        channel_id: channel.into(),
        user_msg_id: message.into(),
        replay_source_message_ids: Some(vec![message.into()]),
        verified_human: None,
        request_owner_id: "100".into(),
        request_owner_name: Some("operator".into()),
        user_text: format!("original {message}"),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "foreground".into(),
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "custody-agent".into(),
        provider: "claude".into(),
    }
}
struct RuntimeRoot {
    _root: tempfile::TempDir,
    _config: crate::config::TestEnvVarGuard,
    previous: Option<std::ffi::OsString>,
    _live: crate::config_live_reload::TestLiveGuard,
}
impl RuntimeRoot {
    fn new() -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
        let config_path = root.path().join("config.yaml");
        std::fs::write(&config_path, "server: {}\n").unwrap();
        let config_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &config_path,
        );
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        // SAFETY: the process-wide test environment lock is held until Drop restores the root.
        unsafe {
            std::env::set_var("AGENTDESK_ROOT_DIR", root.path());
        }
        let mut config = crate::config::Config::default();
        config.data.dir = root.path().join("data");
        crate::config_live_reload::install(config);
        Self {
            _live: live,
            _root: root,
            _config: config_guard,
            previous,
        }
    }
}
impl Drop for RuntimeRoot {
    fn drop(&mut self) {
        // SAFETY: the environment lock still belongs to this fixture.
        unsafe {
            match self.previous.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

pub struct FixtureDb {
    pub _db: TestPostgresDb,
    _root: RuntimeRoot,
}

pub async fn fixture(channel: &str) -> (FixtureDb, PgPool, Origin) {
    fixture_for_provider(channel, "claude").await
}

#[tokio::test]
async fn completed_delivery_with_an_unclassified_receipt_releases_ai_switch_pg() {
    use crate::db::agents::{answering, update_channel};
    let (fixture, pool, origin) = fixture("93721").await;
    update_channel(&pool, 93721, |state| {
        state["provider"] = "codex".into();
        state["previous"] = "claude".into();
    })
    .await
    .unwrap();
    assert!(answering(&pool, 93721, "claude").await.unwrap());
    assert!(!answering(&pool, 93721, "codex").await.unwrap());
    let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
        .await
        .unwrap();
    listener.listen("adk_cluster_intake").await.unwrap();
    assert!(
        outbox::mark_done(&pool, origin.delivery, "worker-token")
            .await
            .unwrap()
    );
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let notice = listener.recv().await.unwrap();
            if serde_json::from_str::<serde_json::Value>(notice.payload()).ok()
                == Some(json!(["channel-ai", "93721"]))
            {
                break;
            }
        }
    })
    .await
    .expect("closing the delivery must wake the pending channel switch");
    drop(listener);
    assert!(!answering(&pool, 93721, "claude").await.unwrap());
    pool.close().await;
    fixture._db.drop().await;
}

pub async fn fixture_for_provider(channel: &str, provider: &str) -> (FixtureDb, PgPool, Origin) {
    let root = RuntimeRoot::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','custody',$1)")
        .bind(provider)
        .execute(&pool)
        .await
        .unwrap();
    let mut p = payload(channel, "90001", "gateway");
    p.provider = provider.into();
    let delivery = custody::stage(
        &pool,
        custody::StageRequest {
            payload: &p,
            home_revision: 0,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        custody::promote(
            &pool,
            delivery,
            "executor",
            None,
            custody::SwitchReadiness::Wait
        )
        .await
        .unwrap()
    );
    let row =
        outbox::claim_pending_for_target_except(&pool, "executor", provider, "worker-token", &[])
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.id, delivery);
    assert!(
        outbox::mark_accepted(&pool, delivery, "worker-token")
            .await
            .unwrap()
    );
    assert!(
        outbox::mark_spawned(&pool, delivery, "worker-token")
            .await
            .unwrap()
    );
    let origin = start_delivery(
        &pool,
        delivery,
        ("executor", "worker-token", "origin-runtime"),
        &json!({"native":"original","nonce":"fixed"}),
    )
    .await;
    (
        FixtureDb {
            _db: db,
            _root: root,
        },
        pool,
        origin,
    )
}

pub async fn start_delivery(
    pool: &PgPool,
    delivery: i64,
    (executor, claim_owner, incarnation): (&str, &str, &str),
    binding: &serde_json::Value,
) -> Origin {
    let started = sqlx::query("UPDATE intake_outbox r SET replay_disposition='started_unclassified',replay_owner_incarnation=$4,replay_preserved=COALESCE(r.replay_preserved,'{}'::jsonb)||jsonb_build_object('projection',jsonb_build_object('nonce',r.replay_episode_nonce,'binding',$5::jsonb)) FROM intake_outbox d JOIN intake_session_owners o ON o.provider=d.provider AND o.raw_channel_id=d.channel_id AND o.owner_instance_id=d.owner_instance_id AND o.generation=d.owner_generation AND o.status='active' AND o.routing_cleanup IS NULL WHERE d.id=$1 AND r.id=d.routing_receipt_id AND d.routing_state='admitted' AND d.status='spawned' AND d.target_instance_id=$2 AND d.claim_owner=$3 AND r.replay_disposition='registered_not_started'")
        .bind(delivery)
        .bind(executor)
        .bind(claim_owner)
        .bind(incarnation)
        .bind(binding)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(started.rows_affected(), 1);
    let row: (String, String) =
        sqlx::query_as("SELECT provider, channel_id FROM intake_outbox WHERE id=$1")
            .bind(delivery)
            .fetch_one(pool)
            .await
            .unwrap();
    source_origin(Some(pool), &row.0, &row.1, "", Some(delivery))
        .await
        .unwrap()
        .unwrap()
}

pub async fn revoke(pool: &PgPool, origin: &Origin) {
    let mut tx = pool.begin().await.unwrap();
    let id = OwnerIdentity::new(&origin.provider, &origin.channel);
    custody::lock(&mut tx, &id).await.unwrap();
    let result = transfer_owner_in_tx(
        &mut tx,
        &id,
        &origin.executor,
        origin.generation,
        "returned-home",
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        super::super::TransferOutcome::Transferred { .. }
    ));
    tx.commit().await.unwrap();
}
