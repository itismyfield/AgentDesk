use crate::db::calendar_sync::*;
use serde_json::Value;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

async fn fixture() -> (
    crate::dispatch::test_support::DispatchPostgresTestDb,
    PgPool,
    Vec<Binding>,
) {
    let db =
        crate::dispatch::test_support::DispatchPostgresTestDb::create("calendar", "calendar sync")
            .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let a = bind_account(&pool, "default", 10, 100).await.unwrap();
    let b = bind_account(&pool, "friend", 10, 200).await.unwrap();
    (db, pool, vec![a, b])
}
fn content() -> Value {
    json!({"title":"meeting","time":{"startAt":"2026-09-30T10:00:00+09:00","endAt":"2026-09-30T11:00:00+09:00","timeZone":"Asia/Seoul"}})
}
fn accounts() -> Vec<String> {
    vec!["default".into(), "friend".into()]
}

#[tokio::test]
async fn durable_replay_two_account_crud_and_tombstone_pg() {
    let (db, pool, bindings) = fixture().await;
    let initial = content();
    let (first, repeated) = tokio::join!(
        create(&pool, "create-1", "fp1", &initial, &bindings),
        create(&pool, "create-1", "fp1", &initial, &bindings)
    );
    let first = first.unwrap();
    let repeated = repeated.unwrap();
    assert_eq!(first.event_id, repeated.event_id);
    assert!(matches!(
        create(&pool, "create-1", "different", &content(), &bindings).await,
        Err(CalendarDbError::Conflict)
    ));
    for remote in ["remote-a", "remote-b"] {
        let c = claim(&pool, &accounts()).await.unwrap().unwrap();
        assert!(dispatch(&pool, &c).await.unwrap());
        assert!(complete(&pool, &c, Some(remote)).await.unwrap());
    }
    assert_eq!(
        get(&pool, first.event_id).await.unwrap()["status"],
        "success"
    );
    let mut changed = content();
    changed["title"] = json!("changed");
    let updated = mutate(
        &pool,
        Mutation {
            event: first.event_id,
            key: "update-1",
            fingerprint: "fp2",
            expected_revision: 1,
            content: &changed,
            delete: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(
        mutate(
            &pool,
            Mutation {
                event: first.event_id,
                key: "update-1",
                fingerprint: "fp2",
                expected_revision: 1,
                content: &changed,
                delete: false
            }
        )
        .await
        .unwrap()
        .revision,
        2
    );
    assert!(matches!(
        mutate(
            &pool,
            Mutation {
                event: first.event_id,
                key: "racing",
                fingerprint: "fp3",
                expected_revision: 1,
                content: &changed,
                delete: false
            }
        )
        .await,
        Err(CalendarDbError::Conflict)
    ));
    for _ in 0..2 {
        let c = claim(&pool, &accounts()).await.unwrap().unwrap();
        assert!(c.remote_id.is_some());
        assert!(dispatch(&pool, &c).await.unwrap());
        complete(&pool, &c, c.remote_id.as_deref()).await.unwrap();
    }
    mutate(
        &pool,
        Mutation {
            event: first.event_id,
            key: "delete-1",
            fingerprint: "fp4",
            expected_revision: 2,
            content: &changed,
            delete: true,
        },
    )
    .await
    .unwrap();
    for _ in 0..2 {
        let c = claim(&pool, &accounts()).await.unwrap().unwrap();
        assert_eq!(c.action, "delete");
        assert!(dispatch(&pool, &c).await.unwrap());
        complete(&pool, &c, None).await.unwrap();
    }
    let event = get(&pool, first.event_id).await.unwrap();
    assert_eq!(event["deleted"], true);
    assert_eq!(event["status"], "success");
    assert!(claim(&pool, &accounts()).await.unwrap().is_none());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn unknown_create_blocks_only_its_target_and_accepts_late_evidence_pg() {
    let (db, pool, bindings) = fixture().await;
    let receipt = create(&pool, "create", "fp", &content(), &bindings)
        .await
        .unwrap();
    let c = claim(&pool, &accounts()).await.unwrap().unwrap();
    assert!(dispatch(&pool, &c).await.unwrap());
    sqlx::query("UPDATE kakao_calendar_operations SET lease_expires_at=NOW()-INTERVAL '1 second' WHERE id=$1").bind(c.id).execute(&pool).await.unwrap();
    // Credential unavailability must not hide an interrupted write or claim
    // the other account's queued operation.
    assert!(claim(&pool, &[]).await.unwrap().is_none());
    assert_eq!(
        get(&pool, receipt.event_id).await.unwrap()["status"],
        "unknown"
    );
    assert_eq!(
        recovery_target(&pool, receipt.event_id, c.id)
            .await
            .unwrap()
            .id,
        c.id
    );
    let other = claim(&pool, &accounts()).await.unwrap().unwrap();
    assert_ne!(c.target_id, other.target_id);
    let mut stale = recovery_target(&pool, receipt.event_id, c.id)
        .await
        .unwrap();
    stale.claim_token = Uuid::new_v4();
    assert!(matches!(
        recover(
            &pool,
            &stale,
            RecoveryResolution::ConfirmNotApplied,
            None,
            "stale recovery must not apply"
        )
        .await,
        Err(CalendarDbError::Conflict)
    ));
    assert!(matches!(
        recover(
            &pool,
            &c,
            RecoveryResolution::Retry,
            None,
            "unknown write cannot be retried"
        )
        .await,
        Err(CalendarDbError::Conflict)
    ));
    assert!(dispatch(&pool, &other).await.unwrap());
    complete(&pool, &other, Some("other")).await.unwrap();
    assert_eq!(
        get(&pool, receipt.event_id).await.unwrap()["status"],
        "unknown"
    );
    mutate(
        &pool,
        Mutation {
            event: receipt.event_id,
            key: "delete",
            fingerprint: "del",
            expected_revision: 1,
            content: &content(),
            delete: true,
        },
    )
    .await
    .unwrap();
    let delete = claim(&pool, &accounts()).await.unwrap().unwrap();
    assert_eq!(delete.target_id, other.target_id);
    assert!(dispatch(&pool, &delete).await.unwrap());
    complete(&pool, &delete, None).await.unwrap();
    assert!(claim(&pool, &accounts()).await.unwrap().is_none());
    assert!(complete(&pool, &c, Some("late-created")).await.unwrap());
    let final_delete = claim(&pool, &accounts()).await.unwrap().unwrap();
    assert_eq!(final_delete.remote_id.as_deref(), Some("late-created"));
    assert_eq!(final_delete.action, "delete");
    pool.close().await;
    db.drop().await;
}
