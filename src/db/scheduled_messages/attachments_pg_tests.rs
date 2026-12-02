use crate::db::scheduled_messages::*;
use chrono::Utc;
use serde_json::json;
use sqlx::PgPool;

async fn image_test_pool(
    prefix: &str,
) -> (
    crate::dispatch::test_support::DispatchPostgresTestDb,
    PgPool,
) {
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        prefix,
        "scheduled image storage",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    (db, pool)
}

#[tokio::test]
async fn postgres_image_attachment_legacy_text_rows_keep_api_shape() {
    let (pg_db, pool) = image_test_pool("agentdesk_smsg_image_legacy").await;
    sqlx::query("INSERT INTO scheduled_messages (id, content, target_channel_id, scheduled_at) VALUES ('legacy-text', 'unchanged text', '123456789', NOW())")
        .execute(&pool).await.expect("old writer omits attachment columns");
    let detail = get_scheduled_message_pg(&pool, "legacy-text")
        .await
        .expect("detail")
        .expect("old row");
    assert!(detail.image_attachment.is_none());
    let json = detail.to_api_json();
    let mut expected_keys = vec![
        "id",
        "content",
        "discordMentionUserIds",
        "title",
        "targetChannelId",
        "bot",
        "deliveryKind",
        "agentId",
        "agentInstruction",
        "onAgentFailure",
        "scheduledAt",
        "schedule",
        "timezone",
        "expiresAt",
        "status",
        "inFlightDeliveryId",
        "fireCount",
        "lastFiredAt",
        "lastError",
        "source",
        "createdBy",
        "dedupeKey",
        "providerTargets",
        "contextStrategy",
        "contextSnapshotId",
        "onContextFailure",
        "createdAt",
        "updatedAt",
    ];
    expected_keys.sort_unstable();
    assert_eq!(
        json.as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        expected_keys
    );
    let rows = list_scheduled_messages_pg(
        &pool,
        &ListFilters {
            limit: 10,
            ..Default::default()
        },
    )
    .await
    .expect("list");
    assert_eq!(
        serde_json::to_vec(&rows[0].to_api_json()).expect("list JSON bytes"),
        serde_json::to_vec(&json).expect("detail JSON bytes")
    );
    let claims = claim_due_fires_pg(&pool, "text-worker", true, 1, 60, Utc::now())
        .await
        .expect("legacy claim");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].message.content, "unchanged text");
    assert!(claims[0].message.image_attachment.is_none());
    pool.close().await;
    pg_db.drop().await;
}

#[test]
fn image_byte_limit_matches_immutable_definition_and_outbox_migrations() {
    let check = format!("BETWEEN 1 AND {}", MAX_IMAGE_BYTES);
    for migration in [
        include_str!("../../../migrations/postgres/0143_scheduled_message_image_attachments.sql"),
        include_str!("../../../migrations/postgres/0144_message_outbox_image_attachments.sql"),
    ] {
        assert!(
            migration.contains(&check),
            "immutable image checks must share MAX_IMAGE_BYTES"
        );
    }
}
