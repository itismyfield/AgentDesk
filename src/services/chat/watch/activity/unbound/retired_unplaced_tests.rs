use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support::pending;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::hosted_launch::{HostedLaunchError, retire_unsent_for_test as retire_unsent};

fn read(owner: &HostedOwner, found: &HostedLookup) -> Scope {
    scope(
        &config(CHANNEL, true),
        owner,
        (found, found),
        HostKindMarker::Absent,
    )
}

fn retired(owner: &HostedOwner) -> HostedExecution {
    let mut execution = pending(owner, "n1");
    execution.state = HostedState::Retired;
    execution
}

#[tokio::test]
async fn unsent_create_retire_reads_idle_no_session_pg() {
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
    let unsent = HostedLaunchError::NotSent("connect refused".into());
    assert_eq!(
        retire_unsent(&pool, &owner, "n1", unsent.clone()).await,
        unsent
    );
    let found = lookup(&pool, &key).await;
    let HostedLookup::Found(row) = &found else {
        panic!("the unsent create left {found:?}");
    };
    assert_eq!(row.record, HostedRecord::Known(Box::new(retired(&owner))));
    let result = read(&owner, &found);
    assert_eq!(result, Scope::HostedRetired);
    let host = || HostScope {
        channel: CHANNEL,
        provider: ProviderKind::Claude,
        name: owner.logical_key.clone(),
        result: result.clone(),
    };
    let names = candidates(Some("s0u-host"), &[], vec![]);
    assert_eq!(
        decide_unbound(names.clone(), host(), &BTreeMap::new()),
        Verdict::Absent(Absence::HostedRetired)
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
fn history_without_a_live_hosted_record_reads_absent() {
    let name = ProviderKind::Claude.build_tmux_session_name("s0u-host");
    for result in [Scope::HostedHistorical, Scope::HistoricalInventory] {
        let host = |result| HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name: name.clone(),
            result,
        };
        let names = candidates(Some("s0u-host"), &[], vec![]);
        assert_eq!(
            decide_unbound(names.clone(), host(result.clone()), &BTreeMap::new()),
            Verdict::Absent(Absence::HostedFirstCreate),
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
        let host = HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name: owner.logical_key.clone(),
            result: read(&owner, &found),
        };
        let verdict = decide_unbound(
            candidates(Some("s0u-host"), &[], vec![]),
            host,
            &BTreeMap::new(),
        );
        assert!(matches!(verdict, Verdict::Hold(_)), "{label}: {verdict:?}");
    }
    pool.close().await;
    db.drop().await;
}
