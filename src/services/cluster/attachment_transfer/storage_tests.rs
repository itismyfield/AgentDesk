use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use uploads::{BundleRef, Upload};

fn bundle(names: [&str; 2]) -> ValidatedAttachmentBundle {
    let identity = AttachmentMessageIdentity {
        provider: "claude".into(),
        channel_id: "8120".into(),
        user_msg_id: "8121".into(),
    };
    validate_attachment_bundle_v1(
        AttachmentBundleV1 {
            version: ATTACHMENT_BUNDLE_V1,
            identity: identity.clone(),
            source_attachment_count: 2,
            entries: names
                .into_iter()
                .map(|name| AttachmentEntryV1 {
                    filename: name.into(),
                    sha256: attachment_sha256_hex(b"verified bytes"),
                    bytes: b"verified bytes".to_vec(),
                })
                .collect(),
        },
        &identity,
    )
    .unwrap()
}

#[tokio::test]
async fn read_card_shows_attachment_name_and_masks_opaque_name() {
    let opaque = "Ab3dEf6hIj9lMn2pQr5tUv8xYz1bCd4fGh7j.txt";
    let names = ["response-20261230-183012.txt", opaque];
    let staged = staged::save(bundle(names)).await.unwrap();
    let files = materialize::prepare(&[Upload::Staged(staged)], None)
        .await
        .unwrap();
    let shown = [0, 1].map(|at| {
        let path = files.records[at].split_once(" → ").unwrap().1;
        let input = serde_json::json!({"file_path":path.rsplit_once(" (").unwrap().0});
        crate::domain::tool_summary::safe_tool_summary("Read", &input.to_string(), None).unwrap()
    });
    assert!(shown[0].ends_with(names[0]), "{shown:?}");
    assert!(shown[1].ends_with("\\*\\*\\*.txt"), "{shown:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_bundle_store_restart_identity_integrity_expiry_and_cleanup_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let validated = bundle(["../../escape.png", "C:\\Users\\private\nfile.txt"]);
    let reference = store::put_checked(&pool, &validated).await.unwrap();
    assert_eq!(
        store::put_checked(&pool, &validated).await.unwrap(),
        reference,
        "redelivery is idempotent"
    );
    let mut changed = validated.as_bundle().clone();
    changed.entries[0].filename = "changed".into();
    let changed = validate_attachment_bundle_v1(changed, &reference.identity).unwrap();
    assert!(
        store::put_checked(&pool, &changed)
            .await
            .unwrap_err()
            .to_string()
            .contains("different bytes")
    );

    let encoded = serde_json::to_vec(&vec![Upload::Bundle(reference.clone())]).unwrap();
    let restored: uploads::PendingUploads = serde_json::from_slice(&encoded).unwrap();
    let materialized = materialize::prepare(&restored, Some(&pool)).await.unwrap();
    assert_eq!(materialized.records.len(), 2);
    let first_path = materialized.records[0]
        .split(" → ")
        .nth(1)
        .unwrap()
        .split(" (14 bytes)")
        .next()
        .unwrap();
    let file = std::path::PathBuf::from(first_path);
    assert_eq!(std::fs::read(&file).unwrap(), b"verified bytes");
    assert_eq!(
        file.file_name().unwrap().to_string_lossy(),
        format!("8120-0-{}.png", attachment_sha256_hex(b"verified bytes"))
    );
    assert!(
        !materialized.records[1].contains('\n'),
        "display filenames are escaped"
    );
    drop(materialized);
    assert!(!file.exists(), "provider lifetime owns cleanup");
    let prepared_again = materialize::prepare(&restored, Some(&pool)).await.unwrap();
    assert_eq!(prepared_again.records.len(), 2, "requeue materializes anew");
    drop(prepared_again);

    let mut foreign: BundleRef = reference.clone();
    foreign.identity.provider = "codex".into();
    assert!(store::load(&pool, &foreign).await.is_err());
    assert!(
        store::validate_refs(
            &pool,
            std::slice::from_ref(&reference),
            "claude",
            "other-channel"
        )
        .await
        .is_err()
    );
    let mut incomplete = reference.clone();
    incomplete.source_count = 1;
    assert!(store::load(&pool, &incomplete).await.is_err());
    sqlx::query("UPDATE intake_attachment_bundles SET payload=set_byte(payload,0,0) WHERE id=$1")
        .bind(reference.bundle_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        store::check_refs(
            &pool,
            std::slice::from_ref(&reference),
            &reference.identity.provider,
            &reference.identity.channel_id,
            true
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("HashMismatch")
    );
    assert!(matches!(
        materialize::prepare(&restored, Some(&pool)).await,
        Err(store::ReadError::Rejected(reason)) if reason.contains("HashMismatch")
    ));
    sqlx::query(
        "UPDATE intake_attachment_bundles SET expires_at=NOW()-INTERVAL '1 second' WHERE id=$1",
    )
    .bind(reference.bundle_id)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        store::load(&pool, &reference)
            .await
            .unwrap_err()
            .to_string()
            .contains("expired")
    );
    assert!(matches!(
        materialize::prepare(&restored, Some(&pool)).await,
        Err(store::ReadError::Rejected(reason)) if reason.contains("expired")
    ));
    assert_eq!(store::cleanup(&pool).await.unwrap(), 1);
    assert!(materialize::prepare(&restored, Some(&pool)).await.is_err());
    pool.close().await;
    fixture.drop().await;
}
