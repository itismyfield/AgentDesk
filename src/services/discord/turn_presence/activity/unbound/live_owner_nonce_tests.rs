use super::*;

#[tokio::test(flavor = "current_thread")]
async fn a2_foreign_spawn_nonce_only_change_rejects_saved_idle_publication_pg() {
    let fixture = Fixture::connect_and_migrate_fixture(69_184_121).await;
    let rig = &fixture.rig;
    let marker = marker_path(&rig.name(), "spawn_nonce");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"opaque-before").unwrap();
    let read = || reading_now(&rig.shared, &ProviderKind::Claude, rig.channel);
    let reading = read().await;
    assert_eq!(reading.observed, observed(Activity::Idle, "no_session"));
    assert!(reading.publish_if_current(|| ()).await.is_some());
    let generation = fixture.registry.unbound_runtime_snapshot().await.generation;
    std::fs::write(&marker, b"opaque-after").unwrap();
    assert_eq!(
        fixture.registry.unbound_runtime_snapshot().await.generation,
        generation
    );
    assert!(reading.publish_if_current(|| ()).await.is_none());
    let fresh = read().await;
    assert_eq!(fresh.observed, observed(Activity::Idle, "no_session"));
    assert!(fresh.publish_if_current(|| ()).await.is_some());
    std::fs::write(marker, [0xff]).unwrap();
    assert!(fresh.publish_if_current(|| ()).await.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn a2_foreign_receipt_only_self_change_rejects_saved_idle_publication_pg() {
    let fixture = Fixture::connect_and_migrate_fixture(69_184_122).await;
    let rig = &fixture.rig;
    let read = || reading_now(&rig.shared, &ProviderKind::Claude, rig.channel);
    let reading = read().await;
    assert_eq!(reading.observed, observed(Activity::Idle, "no_session"));
    assert!(reading.publish_if_current(|| ()).await.is_some());
    let generation = fixture.registry.unbound_runtime_snapshot().await.generation;
    fixture.claim(0, rig.channel).await;
    assert_eq!(
        fixture.registry.unbound_runtime_snapshot().await.generation,
        generation
    );
    assert!(reading.publish_if_current(|| ()).await.is_none());
    assert_eq!(
        read().await.observed,
        observed(Activity::Unknown, "session_identity_unresolved")
    );
}
