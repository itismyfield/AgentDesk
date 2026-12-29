use crate::db::dispatched_sessions::hosted_execution::test_support::{location, owner, record};
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::services::session_host::{
    HostedCurrentExecution, HostedMarkerEvidence, compare_hosted_execution,
};
use crate::services::session_host::{HostedExecutionMatch, HostedMismatch, HostedUnknown};
use HostedExecutionMatch::{Match, Mismatch, Unknown};

fn bound() -> HostedExecution {
    record(&owner("100"), "n1", HostedState::Bound)
}

fn unchanged(stored: &HostedExecution) -> HostedCurrentExecution {
    let evidence = stored.expected.clone().unwrap();
    HostedCurrentExecution {
        location: stored.location.clone().unwrap(),
        binding_nonce: Some(stored.execution_nonce.clone()),
        root: Some(evidence.root),
        provider_process: Some(evidence.provider_process),
        marker: HostedMarkerEvidence::Recorded,
    }
}

#[test]
fn hosted_stored_execution_matches_only_when_every_stored_field_is_confirmed() {
    let stored = bound();
    assert_eq!(
        compare_hosted_execution(&stored, &unchanged(&stored)),
        Match
    );

    type ExecutionMutation = fn(&mut HostedCurrentExecution);
    let cases: Vec<(&str, ExecutionMutation, HostedExecutionMatch)> = vec![
        (
            "same nonce, provider process replaced",
            |c| c.provider_process.as_mut().unwrap().pid += 7,
            Mismatch(HostedMismatch::ProviderReplaced),
        ),
        (
            "same nonce, provider restarted under the same pid",
            |c| c.provider_process.as_mut().unwrap().start = "1700009999".into(),
            Mismatch(HostedMismatch::ProviderReplaced),
        ),
        (
            "root pid reused with a new start",
            |c| c.root.as_mut().unwrap().start = "1700009999".into(),
            Mismatch(HostedMismatch::RootReplaced),
        ),
        (
            "root replaced",
            |c| c.root.as_mut().unwrap().pid += 50,
            Mismatch(HostedMismatch::RootReplaced),
        ),
        (
            "another nonce in the pane",
            |c| c.binding_nonce = Some("n2".into()),
            Mismatch(HostedMismatch::OtherNonce),
        ),
        (
            "another pane on the same endpoint",
            |c| c.location.pane_id = "pane-2".into(),
            Mismatch(HostedMismatch::OtherPane),
        ),
        (
            "same pane id on another endpoint",
            |c| c.location.endpoint_config_key = "hosted.other".into(),
            Unknown(HostedUnknown::EndpointChanged),
        ),
        (
            "same pane id behind another socket",
            |c| c.location.socket_addr = "/adk/other.sock".into(),
            Unknown(HostedUnknown::EndpointChanged),
        ),
        (
            "same pane id in another named session",
            |c| c.location.named_session = "other".into(),
            Unknown(HostedUnknown::EndpointChanged),
        ),
        (
            "same pane id on another node",
            |c| c.location.execution_node = "other-node".into(),
            Unknown(HostedUnknown::EndpointChanged),
        ),
        (
            "lost marker",
            |c| c.marker = HostedMarkerEvidence::Lost,
            Unknown(HostedUnknown::MarkerLost),
        ),
        (
            "lost marker, root replaced on the same endpoint and pane",
            |c| {
                c.marker = HostedMarkerEvidence::Lost;
                c.root.as_mut().unwrap().pid += 50;
            },
            Mismatch(HostedMismatch::RootReplaced),
        ),
        (
            "lost marker, provider restarted under the same pid",
            |c| {
                c.marker = HostedMarkerEvidence::Lost;
                c.provider_process.as_mut().unwrap().start = "1700009999".into();
            },
            Mismatch(HostedMismatch::ProviderReplaced),
        ),
        (
            "lost marker, another nonce only",
            |c| {
                c.marker = HostedMarkerEvidence::Lost;
                c.binding_nonce = Some("n2".into());
            },
            Unknown(HostedUnknown::MarkerLost),
        ),
        (
            "lost marker, root pid differs behind another socket",
            |c| {
                c.marker = HostedMarkerEvidence::Lost;
                c.root.as_mut().unwrap().pid += 50;
                c.location.socket_addr = "/adk/other.sock".into();
            },
            Unknown(HostedUnknown::EndpointChanged),
        ),
        (
            "root pid differs behind another socket",
            |c| {
                c.root.as_mut().unwrap().pid += 50;
                c.location.socket_addr = "/adk/other.sock".into();
            },
            Unknown(HostedUnknown::EndpointChanged),
        ),
        (
            "marker names tmux",
            |c| c.marker = HostedMarkerEvidence::OtherHost,
            Mismatch(HostedMismatch::OtherHostMarker),
        ),
        (
            "root not observed",
            |c| c.root = None,
            Unknown(HostedUnknown::NotObserved),
        ),
        (
            "provider not observed",
            |c| c.provider_process = None,
            Unknown(HostedUnknown::NotObserved),
        ),
        (
            "nonce not observed",
            |c| c.binding_nonce = None,
            Unknown(HostedUnknown::NotObserved),
        ),
    ];
    for (name, change, verdict) in cases {
        let mut current = unchanged(&stored);
        change(&mut current);
        assert_eq!(
            compare_hosted_execution(&stored, &current),
            verdict,
            "{name}"
        );
    }
}

#[test]
fn hosted_pending_without_launch_evidence_is_never_a_match() {
    let owner = owner("100");
    let mut pending = record(&owner, "n1", HostedState::Pending);
    let current = unchanged(&bound());
    assert_eq!(
        compare_hosted_execution(&pending, &current),
        Unknown(HostedUnknown::NoStoredEvidence)
    );
    pending.location = Some(location("pane-1"));
    assert_eq!(
        compare_hosted_execution(&pending, &current),
        Unknown(HostedUnknown::NoStoredEvidence)
    );
}
