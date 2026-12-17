use super::*;

// Keep the previous reader executable to pin its handling of a newer persisted format.
impl TurnViewReconciler {
    pub(super) fn load_persisted_target_v3(
        &self,
        target: TurnViewTarget,
        shared: &SharedData,
        source: &'static str,
    ) -> Option<AppliedTarget> {
        let path = Self::persisted_target_path(target)?;
        let text = fs::read_to_string(&path).ok()?;
        let record = match serde_json::from_str::<PersistedTargetState>(&text) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    source,
                    "turn view persisted reaction state was malformed; deleting"
                );
                let _ = fs::remove_file(&path);
                return None;
            }
        };
        if !matches!(
            record.version,
            PERSISTED_STATE_VERSION
                | LEGACY_QUEUED_HOURGLASS_STATE_VERSION
                | QUEUED_MARKER_ONLY_STATE_VERSION
        ) || record.provider != shared.provider.as_str()
            || TurnViewTargetKind::from_str(&record.kind) != Some(target.kind)
            || record.channel_id != target.channel_id.get()
            || record.message_id != target.message_id.get()
        {
            tracing::warn!(
                path = %path.display(),
                version = record.version,
                provider = %record.provider,
                kind = %record.kind,
                channel_id = record.channel_id,
                message = record.message_id,
                source,
                "turn view persisted reaction state did not match target; deleting"
            );
            let _ = fs::remove_file(&path);
            return None;
        }
        let Some(recorded_applied) = TurnViewState::from_str(&record.applied) else {
            tracing::warn!(
                path = %path.display(),
                applied = %record.applied,
                source,
                "turn view persisted reaction state had unknown applied value; deleting"
            );
            let _ = fs::remove_file(&path);
            return None;
        };
        if recorded_applied == TurnViewState::None {
            let _ = fs::remove_file(&path);
            return None;
        }
        let identity = self.resolve_persisted_identity(&record, shared, source)?;
        let legacy_queue_reactions = match record.version {
            PERSISTED_STATE_VERSION if recorded_applied.is_queue_marker() => {
                vec![reaction_set::for_state(recorded_applied)[0]]
            }
            LEGACY_QUEUED_HOURGLASS_STATE_VERSION if recorded_applied.is_queue_marker() => vec![
                reaction_set::for_state(recorded_applied)[0],
                reaction_set::for_state(TurnViewState::Pending)[0],
            ],
            _ => Vec::new(),
        };
        let applied = if legacy_queue_reactions.is_empty() {
            recorded_applied
        } else {
            TurnViewState::None
        };
        let mut target = Self::applied_target(
            TurnViewOwner::new(record.owner_generation, record.owner_turn_id),
            applied,
            identity,
            record.start_attempt_id.map(TurnStartAttempt),
        );
        target.legacy_queue_reactions = legacy_queue_reactions;
        Some(target)
    }
}

#[tokio::test]
async fn previous_v3_reader_drops_v4_state_without_removing_its_mailbox() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_540, 100_000_000_078_541);
    let record =
        persisted_record_with_version(&shared, target, shared.provider.as_str(), "queued", 4);
    write_persisted(&record, target);
    let reconciler = TurnViewReconciler::default();
    reg_7832_seed_reactions(&reconciler, target, target.kind.identity_label(), &['📬']);
    let before = reconciler.ops();
    assert!(
        reconciler
            .load_persisted_target_v3(target, &shared, "test_previous_v3")
            .is_none()
    );
    assert!(!persisted_exists(target));
    assert_eq!(
        reconciler.ops(),
        before,
        "the old loader only deletes its state file"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', target.kind.identity_label())]
    );
}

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
        (TurnViewIdentity::ProviderBot, false, None, 1),
        (
            TurnViewIdentity::IntakeShared,
            true,
            Some(("intake", &current)),
            1,
        ),
        (
            TurnViewIdentity::ProviderBot,
            true,
            Some(("provider", &current)),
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
