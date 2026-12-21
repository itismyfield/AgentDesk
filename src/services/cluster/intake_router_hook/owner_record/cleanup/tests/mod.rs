use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
#[cfg(test)]
use crate::services::cluster::intake_router_hook::owner_record;
use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::tui_o::ownership::execution;

pub struct Fixture {
    _db: TestPostgresDb,
    pub pool: PgPool,
    id: OwnerIdentity,
    generation: i64,
    #[cfg(test)]
    pending: i64,
}
impl Fixture {
    #[cfg(test)]
    async fn new(channel: u64) -> Self {
        Self::with_native(channel, None).await
    }
    pub async fn with_native(channel: u64, native: Option<Value>) -> Self {
        Self::with_native_provider(channel, "claude", native).await
    }
    pub async fn with_native_provider(channel: u64, provider: &str, native: Option<Value>) -> Self {
        Self::on_executor(channel, provider, native, "mac-a").await
    }
    pub async fn on_executor(
        channel: u64,
        provider: &str,
        native: Option<Value>,
        executor: &str,
    ) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let id = OwnerIdentity::new(provider, &channel.to_string());
        let old = execution::tests::admission(&pool, provider, channel, executor).await;
        if let Some(binding) = native {
            use crate::db::intake_outbox;
            use crate::services::cluster::intake_router_hook::owner_record::input_start;
            let claimed = intake_outbox::claim_pending_for_target_except(
                &pool,
                executor,
                provider,
                "cleanup-fixture",
                &[],
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(claimed.id, old);
            assert!(
                intake_outbox::mark_accepted(&pool, old, "cleanup-fixture")
                    .await
                    .unwrap()
            );
            assert!(
                intake_outbox::mark_spawned(&pool, old, "cleanup-fixture")
                    .await
                    .unwrap()
            );
            let permit = input_start::prepare(
                &pool,
                input_start::StartRequest {
                    delivery_id: old,
                    executor,
                    claim_owner: "cleanup-fixture",
                    incarnation: "cleanup-runtime",
                    frame: "old frame",
                    native_binding: &binding,
                },
            )
            .await
            .unwrap();
            permit
                .submit("old frame", &binding, |_| async {})
                .await
                .unwrap();
        }
        sqlx::query("UPDATE intake_outbox SET status='done' WHERE id=$1")
            .bind(old)
            .execute(&pool)
            .await
            .unwrap();
        let mut payload = output::tests::payload(&channel.to_string(), "90200", "gateway");
        payload.provider = provider.into();
        let pending = custody::stage(
            &pool,
            custody::StageRequest {
                payload: &payload,
                home_revision: 0,
                wait_generation: Some(0),
                grace_seconds: 0,
            },
        )
        .await
        .unwrap();
        sqlx::query("UPDATE intake_outbox SET target_instance_id='mac-b' WHERE id=$1")
            .bind(pending)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            request(&pool, &id, (executor, 0), pending, "mac-b", 12)
                .await
                .unwrap()
        );
        Self {
            _db: db,
            pool,
            id,
            generation: 0,
            #[cfg(test)]
            pending,
        }
    }
    pub async fn row(&self) -> Record {
        sqlx::query_as("SELECT * FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2 AND generation=$3").bind(self.id.provider()).bind(self.id.raw_channel_id()).bind(self.generation).fetch_one(&self.pool).await.unwrap()
    }
    pub async fn wake(&self) {
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_next=NOW()-INTERVAL '1 second' WHERE provider=$1 AND raw_channel_id=$2").bind(self.id.provider()).bind(self.id.raw_channel_id()).execute(&self.pool).await.unwrap();
    }
}

#[tokio::test]
async fn advance_pending_admits_first_held_after_empty_pass_pg() {
    use crate::db::intake_outbox;
    use crate::logging::pg_census::tests::count_statements;
    use owner_record::{plan, snapshot};

    const CHANNEL: &str = "73369209";
    const PROVIDER: &str = "claude";
    const TARGET: &str = "mac-b";
    let f = snapshot::tests::Fixture::new(CHANNEL).await;
    for _ in 0..2 {
        let (result, statements) = count_statements(advance_pending(&f.pool, PROVIDER)).await;
        assert!(!result.unwrap());
        assert_eq!(statements, 1, "the empty pass checks for held rows once");
    }

    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW()-INTERVAL '10 minutes' WHERE instance_id='mac-a'")
        .execute(&f.pool).await.unwrap();
    let open = intake_outbox::insert_pending(
        &f.pool,
        &output::tests::payload(CHANNEL, "7336920901", TARGET),
        1,
        None,
    )
    .await
    .unwrap();
    let id = OwnerIdentity::new(PROVIDER, CHANNEL);
    let mut context = f.context();
    context.gateway = Some(TARGET.into());
    let observed = f.observe(&id, &context).await;
    let held = custody::stage(
        &f.pool,
        custody::StageRequest {
            payload: &output::tests::payload(CHANNEL, "7336920902", TARGET),
            home_revision: observed.raw_revision,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    let stored = plan::save_on_tx(&mut tx, &id, held, &observed)
        .await
        .unwrap()
        .expect("the first held delivery has a promotion plan");
    tx.commit().await.unwrap();
    assert_eq!(stored.target, TARGET);

    sqlx::query("UPDATE intake_outbox SET status='done' WHERE id=$1")
        .bind(open)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(advance_pending(&f.pool, PROVIDER).await.unwrap());

    let row: (String, String, String) = sqlx::query_as(
        "SELECT routing_state,status,target_instance_id FROM intake_outbox WHERE id=$1",
    )
    .bind(held)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    f.finish().await;
    assert_eq!(
        (row.0.as_str(), row.1.as_str(), row.2.as_str()),
        ("admitted", "pending", TARGET),
        "the next pass admits the stored delivery without another input"
    );
}

#[tokio::test]
async fn held_replan_avoids_duplicate_custody_lock_pg() {
    use crate::db::intake_outbox;
    use crate::logging::pg_census::tests::count_statements;
    use owner_record::{plan, snapshot};

    const CHANNEL: &str = "73369210";
    const TARGET: &str = "mac-b";
    let f = snapshot::tests::Fixture::new(CHANNEL).await;
    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW()-INTERVAL '10 minutes' WHERE instance_id='mac-a'")
        .execute(&f.pool).await.unwrap();
    let payload = output::tests::payload(CHANNEL, "7336921001", TARGET);
    intake_outbox::insert_pending(&f.pool, &payload, 1, None)
        .await
        .unwrap();
    let id = OwnerIdentity::new("claude", CHANNEL);
    let mut context = f.context();
    context.gateway = Some(TARGET.into());
    let observed = f.observe(&id, &context).await;
    let held = custody::stage(
        &f.pool,
        custody::StageRequest {
            payload: &output::tests::payload(CHANNEL, "7336921002", TARGET),
            home_revision: observed.raw_revision,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    let (head, statements) = count_statements(plan::replan_held(&f.pool, &id, &context)).await;
    let (delivery, saved) = head.unwrap().expect("the held head is re-planned");
    let mut tx = f.pool.begin().await.unwrap();
    let stored = plan::read_on_tx(&mut tx, &id, held).await.unwrap();
    tx.commit().await.unwrap();
    f.finish().await;
    assert_eq!(
        (delivery, saved.target.as_str(), stored.as_ref()),
        (held, TARGET, Some(&saved))
    );
    assert_eq!(statements, 12, "one custody lock guards the re-plan");
}

#[tokio::test]
async fn owner_cleanup_protected_pending_preserves_body_and_reuses_deadline_for_next_input_pg() {
    use crate::db::{intake_outbox, replay_disposition::write};
    use crate::services::cluster::intake_router_hook::owner_record::input_start;
    let fx = Fixture::new(73369207).await;
    let original = fx.row().await;
    let receipt: i64 =
        sqlx::query_scalar("SELECT routing_receipt_id FROM intake_outbox WHERE id=$1")
            .bind(fx.pending)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    custody::lock(&mut tx, &fx.id).await.unwrap();
    write::withhold_owner_loss_on_tx(&mut tx, receipt)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let payload = output::tests::payload(fx.id.raw_channel_id(), "90300", "mac-b");
    let next = custody::stage(
        &fx.pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: Some(0),
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE id=$1").bind(original.id).execute(&fx.pool).await.unwrap();
    let deadline = fx.row().await.routing_cleanup_deadline;
    advance_pending(&fx.pool, "claude").await.unwrap();
    let restored = fx.row().await;
    assert_eq!(
        restored.routing_cleanup.operation,
        original.routing_cleanup.operation
    );
    assert_eq!(restored.routing_cleanup_deadline, deadline);
    let old: (String, String) =
        sqlx::query_as("SELECT routing_state,user_text FROM intake_outbox WHERE id=$1")
            .bind(fx.pending)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(old.0, "superseded");
    assert!(!old.1.is_empty());
    let row = intake_outbox::claim_pending_for_target_except(
        &fx.pool,
        "mac-b",
        "claude",
        "next-input",
        &[],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.id, next);
    intake_outbox::mark_accepted(&fx.pool, next, "next-input")
        .await
        .unwrap();
    intake_outbox::mark_spawned(&fx.pool, next, "next-input")
        .await
        .unwrap();
    let binding = serde_json::json!({"native":"new-input"});
    let frame = payload.user_text.clone();
    let permit = input_start::prepare(
        &fx.pool,
        input_start::StartRequest {
            delivery_id: next,
            executor: "mac-b",
            claim_owner: "next-input",
            incarnation: "next-runtime",
            frame: &frame,
            native_binding: &binding,
        },
    )
    .await
    .unwrap();
    let count = std::sync::atomic::AtomicUsize::new(0);
    permit
        .submit(&frame, &binding, |_| async {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
        .await
        .unwrap();
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    fx.pool.close().await;
}
