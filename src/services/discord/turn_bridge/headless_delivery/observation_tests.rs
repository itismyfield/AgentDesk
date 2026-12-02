use super::*;
use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::outbound::raw_output::test_support as recording;
use crate::services::discord::turn_bridge::stream_tick::rollover_guard::{
    GuardedRolloverEditOutcome, guarded_bridge_rollover_edit,
};
use crate::services::legacy_body_census::request_context::census_scope;
use crate::services::message_outbox;
use serde_json::{Value, json};
use std::path::Path;

fn records(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["kind"] == "target")
        .collect()
}

async fn enqueue(
    pool: &sqlx::PgPool,
    origin: &output::Origin,
    key: &str,
    tag: Option<Value>,
) -> i64 {
    let artifact = origin.seal("stored answer");
    let outcome = census_scope(
        tag,
        message_outbox::enqueue_outbox_pg_with_exact_origin(
            pool,
            OutboxMessage {
                target: "channel:72280700",
                content: "stored answer",
                bot: "notify",
                source: "headless_turn",
                reason_code: Some("census.delivery"),
                session_key: None,
            },
            key,
            None,
            None,
            Some(&artifact),
            None,
        ),
    )
    .await
    .unwrap();
    match outcome {
        OutboxEnqueueOutcome::Enqueued { id } => id,
        other => panic!("{other:?}"),
    }
}

fn tag(mode: &str, host: &str) -> Value {
    json!({"site":"W17","binding_mode":mode,"output_class":"LegacyBody",
        "actual_runtime":"fixture-runtime","session_temperature":"unknown",
        "source_incarnation":{"execution_digest":"saved"},"producer_host":host,
        "input_origin":"unknown","provider":null,"body_owner":"Legacy","reason":"NO_CLAIM"})
}

#[tokio::test]
async fn census_write_failure_and_dedupe_preserve_enqueue_authority_pg() {
    if recording::isolated(
        concat!(
            module_path!(),
            "::census_write_failure_and_dedupe_preserve_enqueue_authority_pg"
        )
        .trim_start_matches("agentdesk::"),
    ) {
        return;
    }
    let (_db, pool, origin) = output::tests::fixture("72280700").await;
    let log = recording::journal().await;
    let id = enqueue(
        &pool,
        &origin,
        "original",
        Some(tag("TUI", "original-node")),
    )
    .await;
    let read = || {
        sqlx::query_scalar::<_, Option<Value>>("SELECT body_census FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
    };
    let saved = read().await.unwrap();
    assert_eq!(
        saved.as_ref().unwrap()["tag"]["producer_host"],
        "original-node"
    );
    let (first, second) = tokio::join!(
        enqueue(
            &pool,
            &origin,
            "original",
            Some(tag("NON_TUI", "replacement-a"))
        ),
        enqueue(
            &pool,
            &origin,
            "original",
            Some(tag("NON_TUI", "replacement-b"))
        ),
    );
    assert_eq!((first, second), (id, id));
    assert_eq!(
        read().await.unwrap(),
        saved,
        "a duplicate must retain the first producer"
    );
    let old = enqueue(&pool, &origin, "old-null", None).await;
    assert_eq!(
        enqueue(&pool, &origin, "old-null", Some(tag("NON_TUI", "new-node"))).await,
        old
    );
    let old_tag: Option<Value> =
        sqlx::query_scalar("SELECT body_census FROM message_outbox WHERE id=$1")
            .bind(old)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        old_tag.is_none(),
        "duplicate enqueue is not a headless backfill"
    );
    sqlx::query("CREATE FUNCTION refuse_body_census() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture refuses observation'; END $$").execute(&pool).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_body_census BEFORE UPDATE OF body_census ON message_outbox FOR EACH ROW EXECUTE FUNCTION refuse_body_census()")
        .execute(&pool).await.unwrap();
    let failed = enqueue(
        &pool,
        &origin,
        "write-failed",
        Some(tag("TUI", "original-node")),
    )
    .await;
    let (stored, artifact): (Option<Value>, Option<Value>) =
        sqlx::query_as("SELECT body_census,output_origin FROM message_outbox WHERE id=$1")
            .bind(failed)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(stored.is_none());
    assert_eq!(
        artifact,
        Some(serde_json::to_value(origin.seal("stored answer")).unwrap())
    );
    let mock = Discord::new().await;
    assert_eq!(
        drain_message_outbox_once(
            &Arc::new(pool.clone()),
            &mock.registry().await,
            "write-failed-worker"
        )
        .await,
        3
    );
    assert_eq!(
        mock.posts().len(),
        3,
        "observation failure must not prevent original authorized sends"
    );
    recording::flushed().await;
    let rows = records(&log);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[1]["census"]["binding_mode"], "TUI");
    assert_eq!(rows[3]["census"]["binding_mode"], "UNKNOWN");
    assert_eq!(rows[5]["census"]["binding_mode"], "UNKNOWN");
    assert!(
        rows.iter()
            .filter(|r| r["phase"] == "result")
            .all(|r| r["outcome"] == "confirmed")
    );
}
