use super::*;
use crate::db::{intake_outbox as outbox, test_postgres_db::TestPostgresDb};
use crate::services::cluster::intake_router_hook::owner_record::{custody, output};
use custody::SwitchReadiness::{Unavailable, Wait};
use serde_json::json;

fn payload(channel: &str, message: &str, gateway: &str) -> outbox::InsertPendingPayload {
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
async fn promote_fixture(
    pool: &sqlx::PgPool,
    delivery: i64,
    target: &str,
    expected: Option<(&str, i64)>,
    readiness: custody::SwitchReadiness,
) -> Result<bool, sqlx::Error> {
    if let Some((owner, generation)) = expected
        && readiness != Wait
    {
        use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, cleanup};
        let (provider, channel): (String, String) =
            sqlx::query_as("SELECT provider,channel_id FROM intake_outbox WHERE id=$1")
                .bind(delivery)
                .fetch_one(pool)
                .await?;
        sqlx::query(
            "UPDATE intake_outbox SET target_instance_id=$2 WHERE id=$1 AND routing_state='held'",
        )
        .bind(delivery)
        .bind(target)
        .execute(pool)
        .await?;
        cleanup::request(
            pool,
            &OwnerIdentity::new(&provider, &channel),
            (owner, generation),
            delivery,
            target,
            12,
        )
        .await?;
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE provider=$1 AND raw_channel_id=$2 AND generation=$3").bind(provider).bind(channel).bind(generation).execute(pool).await?;
    }
    custody::promote(pool, delivery, target, expected, readiness).await
}

async fn stage(
    pool: &sqlx::PgPool,
    p: &outbox::InsertPendingPayload,
    generation: Option<i64>,
    grace: i32,
) -> i64 {
    custody::stage(
        pool,
        custody::StageRequest {
            payload: p,
            home_revision: 0,
            wait_generation: generation,
            grace_seconds: grace,
        },
    )
    .await
    .unwrap()
}
async fn claim(pool: &sqlx::PgPool, target: &str) -> outbox::IntakeOutboxRow {
    outbox::claim_pending_for_target_except(pool, target, "claude", "worker-token", &[])
        .await
        .unwrap()
        .expect("actual claim must accept routed local as well as forwarded")
}
async fn seed(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','custody','claude')")
        .execute(pool)
        .await
        .unwrap();
}
fn request(row: &outbox::IntakeOutboxRow) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: Some(row.id),
        channel_id: ChannelId::new(row.channel_id.parse().unwrap()),
        user_msg_id: MessageId::new(row.user_msg_id.parse().unwrap()),
        source_message_ids: vec![MessageId::new(row.user_msg_id.parse().unwrap())],
        request_owner: UserId::new(100),
        request_owner_name: "operator".into(),
        user_text: row.user_text.clone(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: crate::services::cluster::intake_turn::TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: false,
    }
}
async fn start(pool: &sqlx::PgPool, id: i64, executor: &str) {
    let status: String = sqlx::query_scalar("SELECT status FROM intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    if status == "accepted" {
        assert!(
            outbox::mark_spawned(pool, id, "worker-token")
                .await
                .unwrap()
        );
    }
    output::tests::start_delivery(
        pool,
        id,
        (executor, "worker-token", "runtime-one"),
        &json!({"native":"exact-session","driver":"tui"}),
    )
    .await;
}

struct RuntimeRoot {
    _live: crate::config_live_reload::TestLiveGuard,
    root: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}
impl RuntimeRoot {
    fn new() -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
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
            root,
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

#[tokio::test]
async fn queued_human_input_survives_the_end_of_a_project_turn_pg() {
    finish_with_queued_input(false).await;
}

#[tokio::test]
async fn cancelled_waiting_input_does_not_keep_a_finished_project_thread_pg() {
    finish_with_queued_input(true).await;
}

async fn finish_with_queued_input(cancelled: bool) {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::domain::intake_identity::InputWriter;
    use crate::services::chat::input::dispatch::replay_admission::discord_input;
    use crate::services::cluster::intake_router_hook::owner_record::input_start::admit_source;
    let _root = RuntimeRoot::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool).await;
    let node = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let channel = "940000007438001";
    let p = payload(channel, "940000007438101", "gateway");
    let id = stage(&pool, &p, None, 0).await;
    assert!(promote_fixture(&pool, id, &node, None, Wait).await.unwrap());
    let r = request(&claim(&pool, &node).await);
    assert!(
        outbox::mark_accepted(&pool, id, "worker-token")
            .await
            .unwrap()
    );
    assert!(
        outbox::mark_spawned(&pool, id, "worker-token")
            .await
            .unwrap()
    );
    let run = uuid::Uuid::new_v4();
    let origin = format!("project-run:{run}");
    sqlx::query("UPDATE intake_session_owners SET project_run_id=$1, project_origin_id=$2 WHERE raw_channel_id=$3")
        .bind(run).bind(&origin).bind(channel).execute(&pool).await.unwrap();
    let first = output::Scope {
        pool: pool.clone(),
        provider: "claude".into(),
        execution: Some((node, 0)),
    }
    .execution_origin(r.channel_id.get())
    .unwrap();
    first.start_prompt(&pool).await.unwrap();
    if cancelled {
        let item = crate::services::chat::input::start::input_payload::owned_original(
            &r,
            false,
            vec![],
            false,
        );
        let missing = adk_engine::services::turn_cancel_queue_guard::record_cancelled_inputs(
            Some(&pool),
            r.channel_id,
            &[&item],
            "cancel_queued",
        )
        .await;
        assert!(missing.is_empty());
    }
    let receipt = TurnReceipt {
        turn_id: "project-turn",
        channel_id: channel,
        agent_id: None,
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[origin],
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    if cancelled {
        let status: String = sqlx::query_scalar(
            "SELECT status FROM intake_session_owners WHERE raw_channel_id=$1 ORDER BY generation DESC LIMIT 1",
        ).bind(channel).fetch_one(&pool).await.unwrap();
        assert_eq!(status, "released", "취소한 글은 기다릴 입력이 아니다");
        pool.close().await;
        db.drop().await;
        return;
    }
    let input = discord_input(
        "claude",
        r.channel_id.get(),
        r.user_msg_id.get(),
        [],
        &r.user_text,
    );
    let front = Some((json!(["front"]), false));
    let stored = admit_source(&pool, &input, None, front, |_, _, _| {
        InputWriter::Managed(Some(0))
    })
    .await
    .unwrap()
    .unwrap();
    assert!(stored.local, "접수한 컴퓨터에서 대기 글을 시작해야 한다");
    assert_eq!(stored.id, id);
    assert!(matches!(
        first.start_prompt(&pool).await,
        Err(output::AcquireError::Withheld("output owner revoked"))
    ));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn custody_pg_preexisting_unreceipted_open_delivery_is_preserved_not_replayed_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, acquire_owner_in_tx,
    };
    let runtime = RuntimeRoot::new();
    assert!(runtime.root.path().exists());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool).await;
    for (index, (status, released)) in [("accepted", false), ("spawned", false), ("spawned", true)]
        .into_iter()
        .enumerate()
    {
        let channel = (733670 + index).to_string();
        let identity = OwnerIdentity::new("claude", &channel);
        let mut tx = pool.begin().await.unwrap();
        custody::lock(&mut tx, &identity).await.unwrap();
        acquire_owner_in_tx(&mut tx, &identity, "old")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let old:i64=sqlx::query_scalar("INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status,claim_owner) VALUES('old','gateway',$1,'401','100','old input','foreground','custody-agent','claude',$2,'gone-control') RETURNING id")
            .bind(&channel).bind(status).fetch_one(&pool).await.unwrap();
        if released {
            sqlx::query("UPDATE intake_session_owners SET status='released' WHERE provider='claude' AND raw_channel_id=$1").bind(&channel).execute(&pool).await.unwrap();
        }
        let p = payload(&channel, "402", "gateway");
        let fresh = stage(&pool, &p, Some(0), 0).await;
        assert!(
            promote_fixture(&pool, fresh, "home", Some(("old", 0)), Unavailable)
                .await
                .unwrap()
        );
        let row = claim(&pool, "home").await;
        assert_eq!(row.id, fresh);
        assert!(
            outbox::mark_accepted(&pool, fresh, "worker-token")
                .await
                .unwrap()
        );
        start(&pool, fresh, "home").await;
        let preserved: (String, String) =
            sqlx::query_as("SELECT status,replay_disposition FROM intake_outbox WHERE id=$1")
                .bind(old)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(preserved, ("unknown".into(), "withheld".into()));
        assert!(
            outbox::claim_pending_for_target_except(&pool, "old", "claude", "old-restart", &[])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            sqlx::query("UPDATE intake_outbox SET status='pending' WHERE id=$1")
                .bind(old)
                .execute(&pool)
                .await
                .is_err(),
            "old source cannot rearm even with old control restored"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn owner_cleanup_unclaimed_legacy_pending_keeps_fifo_and_executes_once_pg() {
    let _runtime = RuntimeRoot::new();
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, acquire_owner_in_tx,
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool).await;
    for (index, (old, target)) in [("mac-a", "mac-b"), ("mac-b", "mac-a")]
        .into_iter()
        .enumerate()
    {
        let channel = (73369410 + index).to_string();
        let identity = OwnerIdentity::new("claude", &channel);
        let mut tx = pool.begin().await.unwrap();
        acquire_owner_in_tx(&mut tx, &identity, old).await.unwrap();
        tx.commit().await.unwrap();
        let original = payload(&channel, "701", old);
        let old_id = outbox::insert_pending(&pool, &original, 1, None)
            .await
            .unwrap();
        let newer = payload(&channel, "702", "gateway");
        let later = stage(&pool, &newer, Some(0), 0).await;
        assert!(
            !promote_fixture(&pool, later, target, Some((old, 0)), Unavailable)
                .await
                .unwrap(),
            "older unstarted input must remain first"
        );
        let preserved: (String, String, serde_json::Value) = sqlx::query_as(
            "SELECT status,user_text,attachment_refs FROM intake_outbox WHERE id=$1",
        )
        .bind(old_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            preserved,
            (
                "unknown".into(),
                original.user_text.clone(),
                original.attachment_refs.clone()
            )
        );
        assert!(
            outbox::claim_pending_for_target_except(&pool, old, "claude", "old-control", &[])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            promote_fixture(&pool, old_id, target, Some((target, 1)), Wait)
                .await
                .unwrap()
        );
        let row = claim(&pool, target).await;
        assert_eq!(row.id, old_id);
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        let http = Arc::new(serenity::Http::new("fixture"));
        assert!(matches!(
            execute_intake_turn_core(
                crate::services::chat::outbound::channel::turn_io(&http),
                &shared,
                "fixture",
                request(&row),
                vec![]
            )
            .await
            .unwrap(),
            IntakeExecution::Deferred
        ));
        assert!(
            outbox::mark_accepted(&pool, old_id, "worker-token")
                .await
                .unwrap()
        );
        start(&pool, old_id, target).await;
        assert!(
            outbox::claim_pending_for_target_except(&pool, old, "claude", "old-control", &[])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !promote_fixture(&pool, later, target, Some((target, 1)), Wait)
                .await
                .unwrap(),
            "newer source must wait while older delivery is open"
        );
    }
    pool.close().await;
}
