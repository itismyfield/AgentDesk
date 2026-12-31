use super::pg_tests::{
    ctx_for_channel, seed_agent_with_preference, seed_worker_node_with_capabilities,
};
use super::*;
use crate::db::intake_outbox::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::attachment_transfer::*;
use serde_json::json;

async fn image_ref(pool: &sqlx::PgPool, provider: &str) -> uploads::BundleRef {
    let identity = AttachmentMessageIdentity {
        provider: provider.into(),
        channel_id: "8220".into(),
        user_msg_id: "8221".into(),
    };
    let bundle = validate_attachment_bundle_v1(
        AttachmentBundleV1 {
            version: 1,
            identity: identity.clone(),
            source_attachment_count: 1,
            entries: vec![AttachmentEntryV1 {
                filename: "image.png".into(),
                bytes: b"png fixture".to_vec(),
                sha256: attachment_sha256_hex(b"png fixture"),
            }],
        },
        &identity,
    )
    .unwrap();
    store::put_checked(pool, &bundle).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switched_attachment_keeps_source_identity_through_remote_custody_pg() {
    use super::owner_record::{custody, output};
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut payload = output::tests::payload("8220", "8221", "gateway");
    seed_agent_with_preference(&pool, &payload.agent_id, "8220", json!([])).await;
    let reference = image_ref(&pool, "codex").await;
    assert_eq!(payload.provider, "claude");
    payload.attachment_refs = json!([reference]);
    let id = custody::stage(
        &pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        custody::promote(&pool, id, "worker", None, custody::SwitchReadiness::Wait)
            .await
            .unwrap()
    );
    let row = claim_pending_for_target(&pool, "worker", "claude", "owner")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.attachment_refs, json!([reference]));
    let uploads = worker_uploads(&pool, &row).await.unwrap();
    assert_eq!(
        materialize::prepare(&uploads, Some(&pool))
            .await
            .unwrap()
            .records
            .len(),
        1
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_route_requires_consumer_and_preserves_bytes_through_retry_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed_agent_with_preference(&pool, "attachment-agent", "8220", json!(["worker"])).await;
    let caps = json!({"intake_worker":{"enabled":true,"providers":["claude"],"features":["preserve_on_cancel_v1"]}});
    seed_worker_node_with_capabilities(&pool, "win", json!(["worker"]), "online", caps.clone())
        .await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, "8220");
    ctx.user_msg_id = "8221";
    ctx.node_override_instance_id = Some("win");
    let refs = vec![image_ref(&pool, "claude").await];
    ctx.attachment_refs = &refs;
    assert!(
        matches!(
            try_route_intake(&pool, &ctx).await,
            IntakeRouterDecision::Blocked { .. }
        ),
        "a type-only legacy worker must not receive files"
    );
    let mut caps = caps;
    caps["intake_worker"]["features"]
        .as_array_mut()
        .unwrap()
        .push(json!(CAPABILITY));
    sqlx::query("UPDATE worker_nodes SET capabilities=$1 WHERE instance_id='win'")
        .bind(caps)
        .execute(&pool)
        .await
        .unwrap();
    let id = match try_route_intake(&pool, &ctx).await {
        IntakeRouterDecision::Forwarded { outbox_id, .. } => outbox_id,
        other => panic!("unexpected admission: {other:?}"),
    };
    let row = claim_pending_for_target(&pool, "win", "claude", "test-owner")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.attachment_refs, json!(refs));
    let uploads = worker_uploads(&pool, &row).await.unwrap();
    assert_eq!(
        materialize::prepare(&uploads, Some(&pool))
            .await
            .unwrap()
            .records
            .len(),
        1
    );
    assert!(
        mark_failed_pre_accept(&pool, id, "test-owner", "transient test failure")
            .await
            .unwrap()
    );
    let retry = sweep_failed_pre_accept_once(&pool, 4, 60, None)
        .await
        .unwrap();
    assert!(matches!(retry, FailedPreAcceptSweepOutcome::Retried { .. }));
    let child = claim_pending_for_target(&pool, "win", "claude", "retry-owner")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.attachment_refs, row.attachment_refs);
    assert!(mark_accepted(&pool, child.id, "retry-owner").await.unwrap());
    assert!(mark_spawned(&pool, child.id, "retry-owner").await.unwrap());
    sqlx::query("UPDATE intake_attachment_bundles SET expires_at=NOW()-INTERVAL '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        worker_uploads(&pool, &child).await.is_err(),
        "expiry never turns an attachment request into text only"
    );
    pool.close().await;
    fixture.drop().await;
}
