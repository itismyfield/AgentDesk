use super::*;
use crate::domain::campaign::model::Repository;
use crate::domain::campaign::verification_run::CommandPolicy;
use crate::services::campaign_execution::adk_profile::{
    ObservedModel, ProviderCapability, RoleSettingObservation,
};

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
            (Role::Review, "webgpt", "review", "pro"),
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
        capabilities: ["codex", "webgpt", "claude"]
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
