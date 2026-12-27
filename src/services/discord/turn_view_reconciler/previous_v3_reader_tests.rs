use super::*;

#[tokio::test]
async fn persisted_queue_versions_distinguish_live_mailbox_from_legacy_mailbox() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    for version in [3, 4] {
        let target = target_with(
            100_000_000_078_530,
            100_000_000_078_530 + u64::from(version),
        );
        let record = persisted_record_with_version(
            &shared,
            target,
            shared.provider.as_str(),
            "queued",
            version,
        );
        write_persisted(&record, target);
        let reconciler = TurnViewReconciler::default();
        let loaded = reconciler
            .load_persisted_target(target, &shared, "test_queue_version")
            .unwrap();
        assert_eq!(
            loaded.applied,
            if version == 4 {
                TurnViewState::Queued
            } else {
                TurnViewState::None
            }
        );
        assert_eq!(
            loaded.legacy_queue_reactions,
            if version == 4 { vec![] } else { vec!['📬'] }
        );
        reg_7832_seed_reactions(&reconciler, target, target.kind.identity_label(), &['📬']);
        reconciler
            .note_queue_marker_removed(
                &shared,
                target,
                TurnViewOwner::new(record.owner_generation, record.owner_turn_id.clone()),
                TurnViewIdentity::Test("unused"),
                '📬',
                "test_queue_version_exit",
            )
            .await;
        assert!(
            snapshot_reactions(&reconciler, target).is_empty(),
            "version {version} exits cleanly"
        );
        assert!(!persisted_exists(target));
    }
}
