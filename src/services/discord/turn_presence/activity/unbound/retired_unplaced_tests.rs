use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support::pending;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::herdr_launch::{HerdrLaunchError, retire_unsent_for_test as retire_unsent};

fn read(owner: &HostedOwner, key: &str, found: &HostedLookup) -> Scope {
    let config = config(CHANNEL, true);
    let evidence = Ok(evidence(found, key, &owner.logical_key));
    let marker = HostKindMarker::Absent;
    scope(&config, owner, key, (found, found), evidence, marker)
}

fn retired(owner: &HostedOwner) -> HostedExecution {
    let mut execution = pending(owner, "n1");
    execution.state = HostedState::Retired;
    execution
}

#[tokio::test]
async fn unsent_create_retire_reads_idle_no_session_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = test_owner(CHANNEL);
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    let raw = Some(wire(&pending(&owner, "n1")));
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
        &pool, &key, CHANNEL, raw,
    )
    .await;
    let unsent = HerdrLaunchError::NotSent("connect refused".into());
    assert_eq!(
        retire_unsent(&pool, &owner, "n1", unsent.clone()).await,
        unsent
    );
    let found = lookup(&pool, &key).await;
    let HostedLookup::Found(row) = &found else {
        panic!("the unsent create left {found:?}");
    };
    assert_eq!(row.record, HostedRecord::Known(Box::new(retired(&owner))));
    let result = read(&owner, &key, &found);
    assert_eq!(result, Scope::HerdrRetired);
    let host = || HostScope {
        channel: CHANNEL,
        provider: ProviderKind::Claude,
        name: owner.logical_key.clone(),
        result: result.clone(),
    };
    let names = candidates(Some("s0u-host"), &[], vec![]);
    assert_eq!(
        decide_unbound(names.clone(), host(), &BTreeMap::new()),
        Verdict::Absent(Absence::HerdrRetired)
    );
    assert_eq!(
        decide_unbound(
            names,
            host(),
            &[(owner.logical_key.clone(), Some(CHANNEL))]
                .into_iter()
                .collect(),
        ),
        Verdict::Hold("owner_unresolved")
    );
    pool.close().await;
    db.drop().await;
}

#[test]
fn history_without_a_live_herdr_record_reads_absent() {
    let name = ProviderKind::Claude.build_tmux_session_name("s0u-host");
    for result in [Scope::HerdrHistorical, Scope::HistoricalInventory] {
        let host = |result| HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name: name.clone(),
            result,
        };
        let names = candidates(Some("s0u-host"), &[], vec![]);
        assert_eq!(
            decide_unbound(names.clone(), host(result.clone()), &BTreeMap::new()),
            Verdict::Absent(Absence::HerdrFirstCreate),
            "{result:?}"
        );
        assert_eq!(
            decide_unbound(names, host(Scope::Hold("probe_failed")), &BTreeMap::new()),
            Verdict::Hold("probe_failed")
        );
    }
}

#[tokio::test]
async fn unplaced_pending_or_foreign_owner_still_holds_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = test_owner(CHANNEL);
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    let mut foreign = owner.clone();
    foreign.runtime_root = "/other/runtime".into();
    let mut evidenced = retired(&owner);
    evidenced.expected = record(&owner, "n1", HostedState::Retired).expected;
    let cases = [
        ("pending", pending(&owner, "n1")),
        ("foreign owner", retired(&foreign)),
        ("evidence without a pane", evidenced),
    ];
    for (label, execution) in cases {
        let raw = Some(wire(&execution));
        crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
            &pool, &key, CHANNEL, raw,
        )
        .await;
        let found = lookup(&pool, &key).await;
        let result = read(&owner, &key, &found);
        assert!(matches!(result, Scope::Hold(_)), "{label}: {result:?}");
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn moved_retired_execution_is_absent_and_stale_or_live_row_is_kept_pg() {
    use crate::db::dispatched_sessions::hosted_execution::unplace_retired_pg;
    use crate::services::session_host::registry::session_core_rig_tests::{FakeCore, boot_config};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = test_owner(CHANNEL);
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    let seed = |record: &HostedExecution| Some(wire(record));
    let mut prior = record(&owner, "n1", HostedState::Bound);
    let seed_row = |raw| {
        crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
            &pool, &key, CHANNEL, raw,
        )
    };
    seed_row(seed(&prior)).await;
    let HostedLookup::Found(old) = lookup(&pool, &key).await else {
        panic!("source not found")
    };
    assert!(!unplace_retired_pg(&pool, old.clone()).await);
    assert_eq!(lookup(&pool, &key).await, HostedLookup::Found(old.clone()));
    let successor = record(&owner, "n2", HostedState::Retired);
    seed_row(seed(&successor)).await;
    assert!(!unplace_retired_pg(&pool, old.clone()).await);
    let HostedLookup::Found(other) = lookup(&pool, &key).await else {
        panic!("successor not found")
    };
    assert_eq!(other.record, HostedRecord::Known(Box::new(successor)));
    prior.state = HostedState::Retired;
    seed_row(seed(&prior)).await;
    for core in [
        FakeCore::start(HostKind::HerdrCore),
        FakeCore::start(HostKind::Rex),
    ] {
        let config = boot_config(
            ("test-node", &CHANNEL.to_string(), &ProviderKind::Claude),
            core.kind(),
            &[&core],
        );
        let found = lookup(&pool, &key).await;
        let result = scope(
            &config,
            &owner,
            &key,
            (&found, &found),
            Ok(evidence(&found, &key, &owner.logical_key)),
            HostKindMarker::Absent,
        );
        assert_eq!(result, Scope::Hold("hosted_active_or_unknown"));
        assert!(unplace_retired_pg(&pool, old.clone()).await);
        let found = lookup(&pool, &key).await;
        let result = scope(
            &config,
            &owner,
            &key,
            (&found, &found),
            Ok(evidence(&found, &key, &owner.logical_key)),
            HostKindMarker::Absent,
        );
        assert_eq!(result, Scope::HerdrRetired);
        let host = HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name: owner.logical_key.clone(),
            result,
        };
        assert_eq!(
            decide_unbound(
                candidates(Some("s0u-host"), &[], vec![]),
                host,
                &BTreeMap::new()
            ),
            Verdict::Absent(Absence::HerdrRetired)
        );
        seed_row(seed(&prior)).await;
    }
    pool.close().await;
    db.drop().await;
}
