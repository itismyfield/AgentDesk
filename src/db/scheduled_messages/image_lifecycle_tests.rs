use crate::db::scheduled_messages::*;
use chrono::Utc;

#[tokio::test]
async fn postgres_terminal_image_retention_reclaims_one_shots_and_preserves_recurring() {
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "image_retention",
        "image retention boundaries",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(2).await;
    let cutoff = Utc::now() - chrono::Duration::days(7);
    for (id, status, schedule, updated) in [
        (
            "old-one-shot",
            "sent",
            None,
            cutoff - chrono::Duration::microseconds(1),
        ),
        (
            "old-failed",
            "failed",
            None,
            cutoff - chrono::Duration::microseconds(1),
        ),
        ("exact-boundary", "sent", None, cutoff),
        (
            "fresh-one-shot",
            "sent",
            None,
            cutoff + chrono::Duration::microseconds(1),
        ),
        (
            "recurring",
            "sent",
            Some("0 9 * * *"),
            cutoff - chrono::Duration::days(1),
        ),
        (
            "active",
            "scheduled",
            None,
            cutoff - chrono::Duration::days(1),
        ),
        ("firing", "firing", None, cutoff - chrono::Duration::days(1)),
    ] {
        sqlx::query("INSERT INTO scheduled_messages (id,content,target_channel_id,scheduled_at,status,schedule,updated_at,image_filename,image_content_type,image_data) VALUES ($1,'body','7001',NOW(),$2,$3,$4,'image.png','image/png',$5)")
            .bind(id).bind(status).bind(schedule).bind(updated).bind(&b"image"[..]).execute(&pool).await.unwrap();
    }
    assert_eq!(
        reclaim_terminal_images_pg(&pool, cutoff, true)
            .await
            .unwrap(),
        2
    );
    let before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM scheduled_messages WHERE image_data IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before, 7, "dry run must retain bytes");
    reclaim_terminal_images_pg(&pool, cutoff, false)
        .await
        .unwrap();
    for id in ["old-one-shot", "old-failed"] {
        let cleared:bool=sqlx::query_scalar("SELECT image_filename IS NULL AND image_content_type IS NULL AND image_data IS NULL FROM scheduled_messages WHERE id=$1").bind(id).fetch_one(&pool).await.unwrap();
        assert!(cleared, "aged terminal one-shot image must be reclaimed");
    }
    let recurring: bool = sqlx::query_scalar(
        "SELECT image_data IS NOT DISTINCT FROM $1 FROM scheduled_messages WHERE id='recurring'",
    )
    .bind(&b"image"[..])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(recurring, "recurring image bytes must survive retention");
    let kept: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM scheduled_messages WHERE image_data IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        kept, 5,
        "active, firing and exact/newer boundary rows must survive"
    );
    assert_eq!(
        reclaim_terminal_images_pg(&pool, cutoff, false)
            .await
            .unwrap(),
        0
    );
    pool.close().await;
    db.drop().await;
}
