// close 송신 시험(fake rig)
use std::cell::Cell;

use super::*;
use crate::config::session_hosts::EndpointMode;
use crate::services::session_host::herdr_for_test::policy::Unverified;
use crate::services::session_host::herdr_for_test::policy::permit::{
    ExistingMutationEvidence, grant_for_test,
};

thread_local! {
    static RESTORE_READS: Cell<usize> = const { Cell::new(0) };
}

fn counted_off(transport: &dyn HerdrTransport, endpoint: &HerdrEndpoint) -> RestoreResume {
    RESTORE_READS.with(|reads| reads.set(reads.get() + 1));
    off_where_dialled(transport, endpoint)
}

fn counted_invalid(_: &dyn HerdrTransport, _: &HerdrEndpoint) -> RestoreResume {
    RESTORE_READS.with(|reads| reads.set(reads.get() + 1));
    RestoreResume::Unverified(RestoreUnverified::ConfigNotCanonical)
}

fn witness(rig: &Rig, pid: u32) -> ServerWitness {
    ServerWitness {
        socket: rig.server.path.clone(),
        pid,
        start: start(1_000).identity,
    }
}

fn policy_target(
    rig: &Rig,
    mode: EndpointMode,
    evidence: ExistingMutationEvidence,
    restore: Restore,
    os: Arc<dyn ProcessOs>,
) -> HerdrTarget {
    let configured = endpoint(&rig.server).with_mode_for_test(mode);
    let registry = HerdrRegistry::with_transport(configured, transport(&rig.server, vec![SERVER]))
        .with_reads((restore, os));
    registry
        .target_with_evidence_for_test(&stored(&rig.server, HostedState::Bound), evidence)
        .expect("complete recorded execution makes a target")
}

fn admitted(rig: &Rig, nonce: &str, pid: u32) -> ExistingMutationEvidence {
    ExistingMutationEvidence {
        startup: None,
        grant: Some(grant_for_test(
            &crate::services::herdr_launch::HerdrLaunchEndpoint {
                execution_node: endpoint(&rig.server).execution_node_for_test().into(),
                config_key: endpoint(&rig.server).config_key_for_test().into(),
                socket_addr: rig.server.path.to_string_lossy().into_owned(),
                herdr_session: endpoint(&rig.server).herdr_session_for_test().into(),
            },
            nonce,
            witness(rig, pid),
        )),
    }
}

#[test]
fn policy_missing_or_foreign_grant_refuses_before_any_exact_probe() {
    let rig = rig();
    for evidence in [
        ExistingMutationEvidence::default(),
        admitted(&rig, "another-nonce", SERVER),
        admitted(&rig, NONCE, SERVER + 1),
    ] {
        let target = policy_target(
            &rig,
            EndpointMode::UserDefault,
            evidence,
            counted_off,
            launched_os(&rig),
        );
        for mutation in [Mutation::Input, Mutation::Cancel, Mutation::Terminate] {
            assert_eq!(
                target.pin(mutation),
                Err(HerdrGateRefusal::PolicyUnverified(Unverified::Identity)),
                "permit refusal must precede exact identity probe"
            );
        }
    }
    assert_eq!(RESTORE_READS.with(Cell::get), 0);
    assert!(
        rig.server.mutations().is_empty(),
        "no Input/Cancel/Close after missing evidence"
    );
    assert!(
        rig.server.conns().iter().all(|seen| seen.request.is_none()),
        "no pane evidence probe before a permit"
    );
}

#[test]
fn policy_grant_does_not_adopt_replaced_root_or_provider() {
    let rig = rig();
    for (os, refusal) in [
        (replaced_root as Os, HerdrGateRefusal::RootReplaced),
        (replaced_provider as Os, HerdrGateRefusal::ProviderReplaced),
    ] {
        let target = policy_target(
            &rig,
            EndpointMode::UserDefault,
            admitted(&rig, NONCE, SERVER),
            counted_invalid,
            os(&rig),
        );
        for mutation in [Mutation::Input, Mutation::Cancel, Mutation::Terminate] {
            assert_eq!(
                target.pin(mutation),
                Err(refusal),
                "a grant cannot replace exact process identity"
            );
        }
    }
    assert!(rig.server.mutations().is_empty());
}

#[test]
fn policy_remembered_grant_after_boot_failure_reaches_only_exact_nonce_input() {
    use crate::services::herdr_launch::HerdrLaunchHost;
    RESTORE_READS.with(|reads| reads.set(0));
    let rig = rig();
    let configured = endpoint(&rig.server).with_mode_for_test(EndpointMode::UserDefault);
    let host = crate::services::session_host::SocketHerdrLaunchHost::new(
        vec![configured.clone()],
        Default::default(),
    )
    .with_prepared_for_test(Err(Unverified::Cache));
    host.remember_grant(admitted(&rig, NONCE, SERVER).grant.unwrap());
    let registry = HerdrRegistry::with_transport(configured, transport(&rig.server, vec![SERVER]))
        .with_launch_host(host)
        .with_reads((counted_invalid, launched_os(&rig)));
    let mut other = stored(&rig.server, HostedState::Bound);
    other.execution_nonce = "unremembered-nonce".into();
    other.expected.as_mut().unwrap().binding_nonce = other.execution_nonce.clone();
    let target = registry.target(&other).unwrap();
    assert_eq!(
        target.pin(Mutation::Input),
        Err(HerdrGateRefusal::PolicyUnverified(Unverified::Cache)),
        "unremembered_nonce_boot_failure_refuses_input_contract"
    );
    assert!(
        rig.server.conns().is_empty(),
        "unremembered_nonce_boot_failure_probe_zero_contract"
    );
    let target = registry
        .target(&stored(&rig.server, HostedState::Bound))
        .unwrap();
    assert_eq!(
        target.pin(Mutation::Input),
        Ok(()),
        "remembered_grant_after_boot_failure_allows_input_contract"
    );
    assert_eq!(
        target
            .send_text_for_test("remembered durable grant")
            .unwrap(),
        HostMutation::Confirmed,
        "remembered_grant_after_boot_failure_confirms_input_contract"
    );
    assert_eq!(
        rig.server.mutations().len(),
        1,
        "remembered_grant_after_boot_failure_mutates_once_contract"
    );
    assert_eq!(
        RESTORE_READS.with(Cell::get),
        0,
        "remembered_grant_after_boot_failure_does_not_read_e7_contract"
    );
}
