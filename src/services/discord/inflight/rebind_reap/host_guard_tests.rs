use crate::services::discord::inflight::rebind_reap::sweep_reap_dead_watcher_rebind_origin;
use crate::services::discord::inflight::{
    InflightTurnState, RelayOwnerKind, TurnSource, inflight_runtime_root, load_inflight_state,
    save_inflight_state_in_root,
};
use crate::services::provider::ProviderKind;

// row, or no row with no other-host trace, loses its orphan; a failed pane probe keeps it.
#[tokio::test]
async fn dead_watcher_rebind_reap_unlinks_only_a_row_the_host_guard_admits_pg() {
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
    use crate::services::session_host::test_support::InjectedLivenessGuard;
    use crate::services::session_host::{HostLiveness, HostSessionRef};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let probe_error = (Stored::Legacy, HostLiveness::ProbeError);
    let cases = Stored::ALL
        .into_iter()
        .map(|stored| (stored, HostLiveness::DeadOrAbsent))
        .chain([probe_error]);
    for (n, (stored, pane)) in cases.enumerate() {
        let channel = 1_479_671_301_387_080_000 + n as u64;
        let name = provider.build_tmux_session_name(&format!("p4b1-reap-{n}"));
        seed(&pool, &channel_key(&shared, &name), &name, channel, stored).await;
        let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), pane);
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            0,
            0,
            0,
            String::new(),
            None,
            Some(name.clone()),
            None,
            None,
            0,
        );
        row.rebind_origin = true;
        row.turn_source = TurnSource::ExternalAdopted;
        row.set_relay_owner_kind(RelayOwnerKind::Watcher);
        row.turn_start_offset = Some(0);
        row.rebind_origin_birth_generation = Some(1);
        let root = inflight_runtime_root().expect("runtime root");
        save_inflight_state_in_root(&root, &row).expect("persist the orphan");

        let reaped = sweep_reap_dead_watcher_rebind_origin(&shared, &provider, &row, 0, 2).await;
        let admitted = pane == HostLiveness::DeadOrAbsent
            && matches!(stored, Stored::Legacy | Stored::Missing);
        let label = format!("{stored:?} {pane:?}");
        assert_eq!(reaped, admitted, "{label}");
        let left = load_inflight_state(&provider, channel).is_some();
        assert_eq!(left, !admitted, "{label}");
    }
    pool.close().await;
    db.drop().await;
}
