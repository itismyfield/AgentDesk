use super::*;
use crate::domain::campaign::execution_pin::{
    ExecutionPin, IssueObservation, PinError, RequirementsSnapshot,
};
use crate::domain::campaign::model::Repository;
use crate::domain::campaign::verification_run::CommandPolicy;
use crate::services::campaign_execution::adk_profile::{
    ObservedModel, ProviderCapability, ResolvedAdkProfile, RoleSettingObservation,
};

use crate::services::campaign_execution::control::test_support::{now, prepared};

type Sources = Vec<(String, Vec<u8>)>;

#[test]
fn unconfirmed_effort_does_not_resolve_minimal_roles() {
    let inputs = sources();
    assert!(matches!(
        resolve(&settings(), scope(), &inputs),
        ProfileResolution::Resolved { .. }
    ));
    for index in 0..2 {
        for effort in ["unknown", "default", " unknown ", " default "] {
            let mut observations = settings();
            observations.roles[index].effort = Some(effort.into());
            assert!(
                matches!(
                    resolve(&observations, scope(), &inputs),
                    ProfileResolution::Unsupported { role: Some(role), .. }
                        if role == observations.roles[index].role
                ),
                "unconfirmed effort {effort:?} accepted"
            );
        }
    }
}

#[test]
fn minimal_review_requires_a_supported_provider_with_independent_review() {
    let inputs = sources();
    let mut observations = settings();
    observations.capabilities[1].independent_review_conversation = false;
    assert!(matches!(
        resolve(&observations, scope(), &inputs),
        ProfileResolution::Unsupported {
            role: Some(Role::Review),
            ..
        }
    ));

    observations.capabilities[1].independent_review_conversation = true;
    observations.capabilities[1].provider = "unregistered-review-provider".into();
    observations.roles[1].provider = observations.capabilities[1].provider.clone();
    assert!(matches!(
        resolve(&observations, scope(), &inputs),
        ProfileResolution::Unsupported {
            role: Some(Role::Review),
            ..
        }
    ));
}

fn sources() -> Sources {
    REQUIRED_RULE_SOURCES
        .iter()
        .map(|id| ((*id).into(), format!("rule:{id}\n").into_bytes()))
        .collect()
}

fn scope() -> MinimalPipelineScope {
    MinimalPipelineScope::minimal(
        7438,
        "fixed-test-host".into(),
        [
            "i7438-r8-scope-1118".into(),
            "i7438-minimal-approve-1118".into(),
        ],
    )
}

fn settings() -> AdkSettingsObservation {
    AdkSettingsObservation {
        roles: [
            (Role::Implementation, "codex", "work", "xhigh"),
            (Role::Review, "claude", "review", "high"),
        ]
        .into_iter()
        .map(|(role, provider, agent, effort)| RoleSettingObservation {
            role,
            agent_id: agent.into(),
            provider: provider.into(),
            model: ObservedModel::Concrete {
                model: format!("observed-{agent}"),
            },
            effort: Some(effort.into()),
            account_ref: None,
            source: "session-observation".into(),
        })
        .collect(),
        capabilities: ["codex", "claude"]
            .into_iter()
            .map(|provider| ProviderCapability {
                provider: provider.into(),
                independent_review_conversation: true,
                server_owned_external_effects: true,
            })
            .collect(),
        tool_policy_digest: "server-owned-tools".into(),
    }
}

fn spec() -> VerificationSpec {
    VerificationSpec {
        version: "adk-v1".into(),
        repository: Repository::Adk,
        checks: vec![],
        environment: vec![],
        command_policy: CommandPolicy {
            nextest_profile: "ci".into(),
            no_tests_fail: true,
            workers: 1,
        },
    }
}

fn resolve(
    settings: &AdkSettingsObservation,
    scope: MinimalPipelineScope,
    sources: &[(String, Vec<u8>)],
) -> ProfileResolution {
    let inputs: Vec<_> = sources
        .iter()
        .map(|(identity, bytes)| PipelineSource { identity, bytes })
        .collect();
    resolve_minimal_adk_profile(settings, &spec(), scope, &inputs)
}

fn resolved(result: ProfileResolution) -> ResolvedAdkProfile {
    match result {
        ProfileResolution::Resolved { profile } => profile,
        other => panic!("expected resolved: {other:?}"),
    }
}

fn requirements() -> RequirementsSnapshot {
    RequirementsSnapshot::observe(IssueObservation {
        repository: Repository::Adk,
        repository_identity: "itismyfield/AgentDesk".into(),
        issue_number: 7438,
        issue_url: "https://github.com/itismyfield/AgentDesk/issues/7438".into(),
        observed_at: now(),
        issue_updated_at: Some(now()),
        body: "requirements".into(),
        acceptance: vec![],
    })
    .unwrap()
}

fn pin(profile: &ResolvedAdkProfile) -> ExecutionPin {
    ExecutionPin::pin(
        prepared().definition.hashes()["a"].clone(),
        &requirements(),
        profile.hash().unwrap(),
        spec().hash().unwrap(),
    )
    .unwrap()
}

fn assert_drift(before: &ResolvedAdkProfile, after: &ResolvedAdkProfile) {
    let stored = pin(before);
    let bytes = serde_json::to_vec(&stored).unwrap();
    assert_ne!(before.hash().unwrap(), after.hash().unwrap());
    assert_eq!(
        stored.revalidate(
            &stored.hashes,
            &requirements(),
            &after.hash().unwrap(),
            &spec().hash().unwrap()
        ),
        Err(PinError::Drift("profile".into()))
    );
    assert_eq!(serde_json::to_vec(&stored).unwrap(), bytes);
}

#[test]
fn source_scope_and_role_changes_drift_the_existing_pin() {
    let inputs = sources();
    let profile = resolved(resolve(&settings(), scope(), &inputs));
    let mut reordered = inputs.clone();
    reordered.reverse();
    let same = resolved(resolve(&settings(), scope(), &reordered));
    assert_eq!(profile.hash().unwrap(), same.hash().unwrap());
    let stored = pin(&profile);
    stored
        .revalidate(
            &stored.hashes,
            &requirements(),
            &same.hash().unwrap(),
            &spec().hash().unwrap(),
        )
        .unwrap();
    for i in 0..inputs.len() {
        let mut changed = inputs.clone();
        changed[i].1.extend_from_slice(b" changed");
        assert_drift(&profile, &resolved(resolve(&settings(), scope(), &changed)));
    }
    for i in 0..2 {
        let mut changed = scope();
        changed.decision_refs[i].push_str("-renewed");
        assert_drift(&profile, &resolved(resolve(&settings(), changed, &inputs)));
    }
    let mut other_host = scope();
    other_host.host = "next-fixed-host".into();
    assert_drift(
        &profile,
        &resolved(resolve(&settings(), other_host, &inputs)),
    );
    let mut other_issue = scope();
    other_issue.issue_number += 1;
    assert_drift(
        &profile,
        &resolved(resolve(&settings(), other_issue, &inputs)),
    );
    // Keep legacy roles fixed to exercise the snapshot's own role binding.
    let mut other_role = profile.clone();
    other_role.pipeline_rules.as_mut().unwrap().roles[0]
        .model
        .push_str("-changed");
    assert_drift(&profile, &other_role);
    let mut observations = settings();
    observations.roles[1].effort = Some("xhigh".into());
    assert_drift(
        &profile,
        &resolved(resolve(&observations, scope(), &inputs)),
    );
}
