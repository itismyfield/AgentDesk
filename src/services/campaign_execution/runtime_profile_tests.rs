use super::*;

pub(in crate::services::campaign_execution) fn witness(role: Role, host: &HostGate) -> RoleWitness {
    let (marker, provider, model, effort) = match role {
        Role::Implementation => (RuntimeMarker::Codex, "codex", "gpt-99.4-sol", "xhigh"),
        Role::Review => (
            RuntimeMarker::WebGpt,
            "webgpt",
            "observed-review-model",
            "pro",
        ),
    };
    RoleWitness {
        marker,
        setting: RoleSettingObservation {
            role,
            agent_id: format!("{provider}-observer"),
            provider: provider.into(),
            model: ObservedModel::Concrete {
                model: model.into(),
            },
            effort: Some(effort.into()),
            account_ref: None,
            source: "direct observer".into(),
        },
        capability: ProviderCapability {
            provider: provider.into(),
            independent_review_conversation: true,
            server_owned_external_effects: true,
        },
        session: SessionIdentity {
            gate: host.clone(),
            session: format!("{provider}-session"),
            incarnation: "live-process".into(),
        },
        authenticated: true,
        fallback_enabled: false,
        tool_policy_digest: "tool-policy".into(),
    }
}

impl<F: Fn(Role) -> Observation<RoleWitness> + Send + Sync> RoleObserver for F {
    fn observe(&self, role: Role) -> Observation<RoleWitness> {
        self(role)
    }
}

pub(in crate::services::campaign_execution) fn rule_files(root: &Path) {
    for source in REQUIRED_RULE_SOURCES {
        let path = root.join(source);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
}
