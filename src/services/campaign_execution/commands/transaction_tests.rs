use std::sync::atomic::{AtomicUsize, Ordering};

use sqlx::PgPool;

use crate::db::server_campaigns::{
    self as store, CommandOutcome, ReceiptResponse, StoreError, StoreResult,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::campaign::model::{Command, CommandEnvelope};
use crate::services::campaign_execution::control::test_support as domain;

fn render(outcome: &CommandOutcome) -> StoreResult<ReceiptResponse> {
    Ok(ReceiptResponse {
        status: match outcome {
            CommandOutcome::Decided(Ok(_)) => 200,
            CommandOutcome::Decided(Err(_)) => 409,
            CommandOutcome::NotFound => 404,
        },
        body: serde_json::to_value(outcome)?,
    })
}

#[test]
fn internal_and_http_not_found_receipts_share_only_the_body() {
    let outcome = CommandOutcome::NotFound;
    let internal = super::render_internal_receipt(&outcome).unwrap();
    let http = render(&outcome).unwrap();
    assert_eq!(internal.status, 200);
    assert_eq!(http.status, 404);
    assert_eq!(internal.body, http.body);
    assert_eq!(internal.body, serde_json::to_value(outcome).unwrap());
}

fn edit(key: &str, revision: u64, title: &str) -> CommandEnvelope {
    let mut definition = domain::input();
    definition.title = title.into();
    CommandEnvelope {
        idempotency_key: key.into(),
        observed_at: domain::now(),
        command: Command::EditDefinition {
            expected_revision: revision,
            definition,
            change: None,
        },
    }
}

struct Harness {
    fixture: TestPostgresDb,
    pool: PgPool,
}

impl Harness {
    async fn new() -> Self {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let reply = super::create(
            &pool,
            "campaign",
            &domain::input(),
            "create",
            domain::now(),
            render,
        )
        .await
        .unwrap();
        assert!(matches!(reply.outcome, CommandOutcome::Decided(Ok(_))));
        Self { fixture, pool }
    }

    async fn close(self) {
        self.pool.close().await;
        self.fixture.drop().await;
    }
}

static RENDER_CALLS: AtomicUsize = AtomicUsize::new(0);

fn counted_render(outcome: &CommandOutcome) -> StoreResult<ReceiptResponse> {
    RENDER_CALLS.fetch_add(1, Ordering::SeqCst);
    render(outcome)
}

#[tokio::test]
async fn persist_failure_precedes_renderer_and_receipt_pg() {
    let h = Harness::new().await;
    let before = store::get(&h.pool, "campaign").await.unwrap().unwrap();
    sqlx::query(
        "CREATE FUNCTION reject_definition_write() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RAISE EXCEPTION 'injected definition write failure'; END $$",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_definition_write BEFORE UPDATE ON server_campaign_definitions \
         FOR EACH ROW EXECUTE FUNCTION reject_definition_write()",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    RENDER_CALLS.store(0, Ordering::SeqCst);
    let result = super::execute(
        &h.pool,
        "campaign",
        &edit("persist-failure", 1, "Must roll back"),
        counted_render,
    )
    .await;
    assert!(matches!(result, Err(StoreError::Sql(_))));
    assert_eq!(RENDER_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(store::get(&h.pool, "campaign").await.unwrap(), Some(before));
    assert_eq!(
        store::events(&h.pool, "campaign", None, 0, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let receipts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM server_campaign_receipts WHERE campaign_id = 'campaign'",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(receipts, 1);
    h.close().await;
}
