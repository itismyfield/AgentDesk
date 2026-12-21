use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::services::provider_cli::ProviderCliChannel;
use crate::services::provider_cli::registry::ProviderChannels;
use crate::services::provider_cli::upgrade::{advance_to, new_migration_state, transition};

#[test]
fn migration_advance_skips_retries_and_validates_distinct_terminal_states() {
    use MigrationState::{CurrentSnapshotted, Failed, Planned, RolledBack};

    let channel = ProviderCliChannel {
        path: "/test/codex".into(),
        canonical_path: "/test/codex".into(),
        version: "1.0.0".into(),
        version_output: None,
        source: "current_path".into(),
        checked_at: chrono::Utc::now(),
        evidence: Default::default(),
    };
    for (current, next, added_history) in [
        (CurrentSnapshotted, CurrentSnapshotted, Some(0)),
        (CurrentSnapshotted, Planned, Some(0)),
        (Failed, Failed, Some(0)),
        (RolledBack, RolledBack, Some(0)),
        (Failed, RolledBack, Some(1)),
        (RolledBack, Failed, None),
    ] {
        let mut migration = new_migration_state("codex", channel.clone());
        transition(&mut migration, current.clone(), None).unwrap();
        let before = migration.clone();

        let result = advance_to(&mut migration, next.clone(), Some("retry evidence".into()));
        assert_eq!(
            result.is_ok(),
            added_history.is_some(),
            "{current:?} -> {next:?}"
        );
        assert_eq!(
            migration.history.len(),
            before.history.len() + added_history.unwrap_or(0)
        );
        if added_history == Some(1) {
            assert_eq!(migration.state, next);
        } else {
            assert_eq!(migration, before);
        }
    }
}

#[test]
fn configured_provider_agents_use_validated_snapshot() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.install(
            "agents: [{id: snapshot-a, name: Snapshot A, provider: claude}]",
            "agents: [{id: disk-b, name: Disk B, provider: claude}]",
        );
        assert_eq!(
            configured_provider_agents("claude")
                .into_iter()
                .map(|a| a.agent_id)
                .collect::<Vec<_>>(),
            ["snapshot-a"]
        );
        fixture.reload();
        assert_eq!(
            configured_provider_agents("claude")
                .into_iter()
                .map(|a| a.agent_id)
                .collect::<Vec<_>>(),
            ["disk-b"]
        );
    });
}

#[test]
fn configured_provider_agents_preserve_standalone_file_fallback() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.write("agents: [{id: disk-b, name: Disk B, provider: claude}]");
        assert_eq!(configured_provider_agents("claude")[0].agent_id, "disk-b");
    });
}

fn test_channel(version: &str, path: &str) -> ProviderCliChannel {
    ProviderCliChannel {
        path: path.into(),
        canonical_path: path.into(),
        version: version.into(),
        version_output: None,
        source: "test".into(),
        checked_at: chrono::Utc::now(),
        evidence: Default::default(),
    }
}

#[test]
fn promote_migration_error_is_compact() {
    assert!(std::mem::size_of::<PromoteMigrationError>() < 128);
}

#[test]
fn promote_provider_migration_short_circuits_when_already_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = new_migration_state("codex", test_channel("1.0.0", "/test/codex"));
    state.state = MigrationState::ProviderAgentsMigrated;
    let before = state.clone();

    promote_provider_migration(
        dir.path(),
        "codex",
        &mut state,
        None,
        PromotePolicy {
            clear_all_overrides: true,
            propagate_guard_errors: false,
        },
    )
    .unwrap();

    assert_eq!(state, before);
    assert!(
        super::super::registry::load_migration_state(dir.path(), "codex")
            .unwrap()
            .is_none()
    );
}

#[test]
fn promote_provider_migration_rejects_invalid_starting_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = new_migration_state("codex", test_channel("1.0.0", "/test/codex"));
    let err = promote_provider_migration(
        dir.path(),
        "codex",
        &mut state,
        None,
        PromotePolicy {
            clear_all_overrides: false,
            propagate_guard_errors: true,
        },
    )
    .unwrap_err();

    assert_eq!(
        err,
        PromoteMigrationError::Validation(
            "promotion requires canary_active, canary_passed, or awaiting_operator_promote state; current state is Planned"
                .to_string()
        )
    );
}

#[test]
fn promote_provider_migration_advances_and_promotes_registry_when_guard_clear() {
    let dir = tempfile::tempdir().unwrap();
    let current = test_channel("1.0.0", "/test/codex-old");
    let candidate = test_channel("2.0.0", "/test/codex-new");

    let mut registry = super::super::registry::ProviderCliRegistry::default();
    let mut channels = ProviderChannels {
        current: Some(current.clone()),
        candidate: Some(candidate.clone()),
        ..Default::default()
    };
    channels
        .agent_overrides
        .insert("agent-a".to_string(), "candidate".to_string());
    registry.providers.insert("codex".to_string(), channels);
    save_registry(dir.path(), &registry).unwrap();

    let mut state = new_migration_state("codex", current);
    state.candidate_channel = Some(candidate.clone());
    state.selected_agent_id = Some("agent-a".to_string());
    state.state = MigrationState::CanaryPassed;

    promote_provider_migration(
        dir.path(),
        "codex",
        &mut state,
        Some("verified canary"),
        PromotePolicy {
            clear_all_overrides: true,
            propagate_guard_errors: false,
        },
    )
    .unwrap();

    assert_eq!(state.state, MigrationState::ProviderAgentsMigrated);
    let persisted = super::super::registry::load_migration_state(dir.path(), "codex")
        .unwrap()
        .unwrap();
    assert_eq!(persisted.state, MigrationState::ProviderAgentsMigrated);
    let updated_registry = load_registry(dir.path()).unwrap().unwrap();
    let updated_channels = updated_registry.providers.get("codex").unwrap();
    assert_eq!(updated_channels.current.as_ref(), Some(&candidate));
    assert_eq!(updated_channels.default.as_ref(), Some(&candidate));
    assert!(updated_channels.agent_overrides.is_empty());
}

#[test]
fn promote_provider_migration_respects_guard_blocked_override_scope() {
    for (clear_all_overrides, propagate_guard_errors, expected_remaining_override) in
        [(true, false, false), (false, true, true)]
    {
        let dir = tempfile::tempdir().unwrap();
        let launch_path = super::super::registry::launch_artifacts_dir(dir.path());
        std::fs::create_dir_all(launch_path.parent().unwrap()).unwrap();
        std::fs::write(&launch_path, "not-a-directory").unwrap();

        let current = test_channel("1.0.0", "/test/codex-old");
        let candidate = test_channel("2.0.0", "/test/codex-new");
        let mut registry = super::super::registry::ProviderCliRegistry::default();
        let mut channels = ProviderChannels {
            current: Some(current.clone()),
            candidate: Some(candidate.clone()),
            ..Default::default()
        };
        channels
            .agent_overrides
            .insert("canary-1".to_string(), "candidate".to_string());
        channels
            .agent_overrides
            .insert("other-2".to_string(), "candidate".to_string());
        registry.providers.insert("codex".to_string(), channels);
        save_registry(dir.path(), &registry).unwrap();

        let mut state = new_migration_state("codex", current);
        state.candidate_channel = Some(candidate);
        state.selected_agent_id = Some("canary-1".to_string());
        state.state = MigrationState::AwaitingOperatorPromote;

        let err = promote_provider_migration(
            dir.path(),
            "codex",
            &mut state,
            Some("promote"),
            PromotePolicy {
                clear_all_overrides,
                propagate_guard_errors,
            },
        )
        .unwrap_err();

        assert!(matches!(
            err,
            PromoteMigrationError::GuardBlocked {
                override_clear_error: None,
                ..
            }
        ));
        assert_eq!(state.state, MigrationState::Failed);
        let updated_registry = load_registry(dir.path()).unwrap().unwrap();
        let overrides = &updated_registry
            .providers
            .get("codex")
            .unwrap()
            .agent_overrides;
        assert!(!overrides.contains_key("canary-1"));
        assert_eq!(
            overrides.contains_key("other-2"),
            expected_remaining_override
        );
    }
}
