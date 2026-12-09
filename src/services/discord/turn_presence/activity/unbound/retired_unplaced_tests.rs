//! A Herdr create proven unsent retires an execution that never had a pane: presence reads that
//! row as no session, while every other unplaced or busy row still holds.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support::pending;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::herdr_launch::{HerdrLaunchError, retire_unsent_for_test as retire_unsent};

/// The host scope of the configured Herdr channel whose exact row reads `found`.
fn read(
    owner: &HostedOwner,
    key: &str,
    found: &HostedLookup,
    inflight: &Result<Option<InflightTurnState>, String>,
) -> Scope {
    let config = config(CHANNEL, true);
    let evidence = Ok(evidence(found, key, &owner.logical_key));
    let marker = HostKindMarker::Absent;
    scope(
        &config,
        owner,
        key,
        (found, found),
        evidence,
        marker,
        inflight,
    )
}

fn retired(owner: &HostedOwner) -> HostedExecution {
    let mut execution = pending(owner, "n1");
    execution.state = HostedState::Retired;
    execution
}

#[tokio::test]
async fn unsent_create_retire_reads_idle_no_session_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = test_owner(CHANNEL);
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    let raw = Some(wire(&pending(&owner, "n1")));
    inflight::seed_session_row_keyed(&pool, &key, CHANNEL, raw).await;
    let unsent = HerdrLaunchError::NotSent("connect refused".into());
    assert_eq!(
        retire_unsent(&pool, &owner, "n1", unsent.clone()).await,
        unsent
    );
    let found = lookup(&pool, &key).await;
    let HostedLookup::Found(row) = &found else {
        panic!("the unsent create left {found:?}");
    };
    assert_eq!(row.record, HostedRecord::Known(retired(&owner)));
    let result = read(&owner, &key, &found, &Ok(None));
    assert_eq!(result, Scope::HerdrRetired);
    let host = || HostScope {
        channel: CHANNEL,
        provider: ProviderKind::Claude,
        name: owner.logical_key.clone(),
        result: result.clone(),
    };
    let names = candidates(Some("s0u-host"), &[], vec![], None);
    for inventory in [
        Inventory::ProbeFailed("tmux unsupported".into()),
        Inventory::Sessions(vec![ProviderKind::Codex.build_tmux_session_name("orphan")]),
        Inventory::Sessions(vec![ProviderKind::Claude.build_tmux_session_name("orphan")]),
    ] {
        assert_eq!(
            decide_unbound(names.clone(), host(), &inventory, &BTreeMap::new()),
            Verdict::Absent(Absence::HerdrRetired)
        );
    }
    let inventory = Inventory::Sessions(vec![owner.logical_key.clone()]);
    assert_eq!(
        decide_unbound(names, host(), &inventory, &BTreeMap::new()),
        Verdict::Hold("watcher_unbound")
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn unplaced_pending_or_foreign_owner_or_inflight_still_holds_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = test_owner(CHANNEL);
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    let mut foreign = owner.clone();
    foreign.runtime_root = "/other/runtime".into();
    let mut evidenced = retired(&owner);
    evidenced.expected = record(&owner, "n1", HostedState::Retired).expected;
    let busy = Ok(Some(row(CHANNEL, &owner.logical_key)));
    let cases = [
        ("pending", pending(&owner, "n1"), Ok(None)),
        ("foreign owner", retired(&foreign), Ok(None)),
        ("evidence without a pane", evidenced, Ok(None)),
        ("inflight", retired(&owner), busy),
    ];
    for (label, execution, turn) in cases {
        let raw = Some(wire(&execution));
        inflight::seed_session_row_keyed(&pool, &key, CHANNEL, raw).await;
        let found = lookup(&pool, &key).await;
        let result = read(&owner, &key, &found, &turn);
        assert!(matches!(result, Scope::Hold(_)), "{label}: {result:?}");
    }
    pool.close().await;
    db.drop().await;
}

/// A live binding to `name` for this channel at `seq`.
fn bound(name: &str, seq: u64) -> BindingEvent {
    use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
    let source = SourceId {
        session_id: "s0u".into(),
        path: "/adk/s0u.jsonl".into(),
        dev: 1,
        ino: 1,
    };
    BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        tmux_session: name.into(),
        execution_nonce: "n1".into(),
        record: BindingRecord::Resolved {
            resolves_seq: 1,
            source,
        },
        committed_at: chrono::Utc::now(),
    }
}

// Herdr Legacy history ignores unrelated orphan tmux; own name/binding in tmux, an unread
// listing, or a local history (same-provider orphans) still holds.
#[test]
fn historical_absence_ignores_unrelated_orphan_tmux() {
    let name = ProviderKind::Claude.build_tmux_session_name("s0u-host");
    let named = candidates(Some("s0u-host"), &[], vec![], None);
    let binding = candidates(Some("s0u-host"), &[], vec![bound(&name, 1)], None);
    let decide = |names: &Result<Candidates, String>, result: Scope, inventory: Inventory| {
        let host = HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name: name.clone(),
            result,
        };
        decide_unbound(names.clone(), host, &inventory, &BTreeMap::new())
    };
    let live = |name: &str| Inventory::Sessions(vec![name.into()]);
    let codex = ProviderKind::Codex.build_tmux_session_name("orphan");
    let claude = ProviderKind::Claude.build_tmux_session_name("orphan");
    let failed = || Inventory::ProbeFailed("tmux timed out".into());
    for names in [&named, &binding] {
        let herdr = |inventory| decide(names, Scope::HerdrHistorical, inventory);
        let absent = Verdict::Absent(Absence::HerdrHistorical);
        assert_eq!(herdr(live(&codex)), absent);
        assert_eq!(herdr(live(&claude)), absent);
        assert_eq!(herdr(live(&name)), Verdict::Hold("watcher_unbound"));
        assert_eq!(herdr(failed()), Verdict::Hold("probe_failed"));
    }
    let local = |inventory| decide(&named, Scope::HistoricalInventory, inventory);
    assert_eq!(
        local(live(&codex)),
        Verdict::Absent(Absence::LocalInventory)
    );
    assert_eq!(local(live(&claude)), Verdict::Hold("owner_unresolved"));
}

// A Herdr Legacy history still holds while a tmux an earlier binding of its channel named runs.
#[test]
fn historical_absence_holds_on_earlier_binding_tmux() {
    let old = ProviderKind::Claude.build_tmux_session_name("s0u-old");
    let name = ProviderKind::Claude.build_tmux_session_name("s0u-host");
    let orphan = ProviderKind::Claude.build_tmux_session_name("orphan");
    let events = vec![bound(&old, 1), bound(&name, 2)];
    let decide = |live: Vec<String>| {
        let host = HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name: name.clone(),
            result: Scope::HerdrHistorical,
        };
        let names = candidates(Some("s0u-host"), &[], events.clone(), None);
        decide_unbound(names, host, &Inventory::Sessions(live), &BTreeMap::new())
    };
    let held = decide(vec![orphan.clone(), old.clone()]);
    assert_eq!(held, Verdict::Hold("owner_unresolved"));
    let absent = Verdict::Absent(Absence::HerdrHistorical);
    assert_eq!(decide(vec![orphan]), absent);
}
