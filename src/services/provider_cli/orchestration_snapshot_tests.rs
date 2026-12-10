use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::services::provider_cli::ProviderCliChannel;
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
