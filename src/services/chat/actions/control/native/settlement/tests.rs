use super::{HostLiveness, HostedState, resting_host};

#[test]
fn unplaced_retired_launch_does_not_block_a_move() {
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use crate::services::session_host::registry;

    let owner = test_support::owner("7438999");
    let nonce = "0198f3c27b1c7a10b5e2d4c6a8f01234";
    let _local = crate::config::session_hosts::force_for_test(Some(&owner.owner_node), &[]);
    let mut host = test_support::pending(&owner, nonce);
    assert!(
        host.launch.is_some() && !host.direct && host.location.is_none() && host.expected.is_none()
    );
    assert_eq!(registry::recorded_liveness(&host), HostLiveness::ProbeError);
    host.state = HostedState::Retired;
    assert_eq!(
        registry::recorded_liveness(&host),
        HostLiveness::DeadOrAbsent
    );
    assert!(registry::end_reader(&host).unwrap()().ended);
    assert!(resting_host(&host, 7_438_999));
    host.owner.owner_node = "other-node".into();
    assert_eq!(registry::recorded_liveness(&host), HostLiveness::ProbeError);
}
