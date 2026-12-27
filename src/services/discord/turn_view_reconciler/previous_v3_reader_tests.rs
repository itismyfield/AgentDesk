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

#[tokio::test]
async fn reaction_identity_uses_direct_then_persisted_then_current_clients() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_091_060, 100_000_000_091_061);
    let current = Arc::new(serenity::Http::new("test-current"));
    let saved = Arc::new(serenity::Http::new("test-saved"));
    for (identity, available, expected, reads) in [
        (
            TurnViewIdentity::IntakeHttp(saved.clone()),
            false,
            Some(("intake", &saved)),
            0,
        ),
        (TurnViewIdentity::IntakeShared, false, None, 1),
        (
            TurnViewIdentity::IntakeShared,
            true,
            Some(("intake", &current)),
            1,
        ),
    ] {
        let mut count = 0;
        let resolved =
            ResolvedIdentity::live(&shared.token_hash, target.kind, identity, "test", || {
                count += 1;
                available.then(|| current.clone())
            });
        assert_eq!(count, reads);
        assert_eq!(resolved.is_some(), expected.is_some());
        if let Some((label, http)) = expected {
            let resolved = resolved.unwrap();
            assert_eq!(resolved.label, label);
            assert_eq!(resolved.token_hash.as_ref(), Some(&shared.token_hash));
            assert!(Arc::ptr_eq(&resolved.http, http));
        }
    }

    let mut record =
        persisted_record_with_version(&shared, target, shared.provider.as_str(), "queued", 4);
    record.identity_label = "saved-label".into();
    let old = Some("other-hash");
    for (hash, stored, active, expected, reads) in [
        (None, true, true, Some(&current), vec![None]),
        (
            Some(shared.token_hash.as_str()),
            true,
            true,
            Some(&current),
            vec![None],
        ),
        (old, true, true, Some(&saved), vec![old]),
        (old, false, true, Some(&current), vec![old, None]),
        (old, false, false, None, vec![old, None]),
    ] {
        record.token_hash = hash.map(str::to_owned);
        let mut calls = Vec::new();
        let resolved =
            ResolvedIdentity::persisted(&record, &shared.token_hash, "test", |requested| {
                calls.push(requested.map(str::to_owned));
                if requested.is_some() {
                    stored.then(|| saved.clone())
                } else {
                    active.then(|| current.clone())
                }
            });
        assert_eq!(
            calls.iter().map(Option::as_deref).collect::<Vec<_>>(),
            reads
        );
        assert_eq!(resolved.is_some(), expected.is_some());
        if let Some(http) = expected {
            let resolved = resolved.unwrap();
            assert!(Arc::ptr_eq(&resolved.http, http));
            assert_eq!(resolved.label, record.identity_label);
            assert_eq!(resolved.token_hash, record.token_hash);
        }
    }

    let reconciler = &shared.turn_view_reconciler;
    reconciler.enable_test_http_reactions();
    write_persisted(&record, target);
    assert!(
        reconciler
            .load_persisted_target(target, &shared, "test")
            .is_none()
    );
    assert!(
        !reconciler
            .note_turn_started(
                &shared,
                target,
                owner(1, "missing"),
                TurnViewIdentity::IntakeShared,
                "test",
            )
            .await
    );
    assert!(reconciler.ops().is_empty());
}
