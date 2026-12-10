use super::{Check, CheckGroup};
use crate::services::operator_connectors as connectors;
use serde_json::json;

pub(super) fn build_optional_connector_checks() -> Vec<Check> {
    connectors::optional_connector_statuses()
        .into_iter()
        .map(optional_connector_check)
        .collect()
}

pub(super) fn optional_connector_check(status: connectors::OptionalConnectorStatus) -> Check {
    let (id, name) = optional_connector_check_identity(status.id);
    let evidence = json!({
        "connector": status.id,
        "state": status.state.as_str(),
        "source": status.source.as_deref(),
        "reason": status.reason,
        "optional": status.optional,
        "env_var": status.env_var,
        "capabilities": &status.capabilities,
        "setup_actions": &status.setup_actions,
    });
    let check = match status.state {
        connectors::OptionalConnectorState::Ready
        | connectors::OptionalConnectorState::Skipped
        | connectors::OptionalConnectorState::MissingConfig => {
            Check::ok(id, CheckGroup::OptionalConnectors, name, status.detail.clone())
        }
        connectors::OptionalConnectorState::MissingPath
        | connectors::OptionalConnectorState::MissingProvider
        | connectors::OptionalConnectorState::InvalidConfig => Check::warn(
            id,
            CheckGroup::OptionalConnectors,
            name,
            status.detail.clone(),
            format!(
                "{} is not ready (state={}). Core runtime can continue, but connector-backed routines stay disabled until setup is fixed.",
                status.env_var,
                status.state.as_str()
            ),
        )
        .with_expected_actual("optional connector ready or not configured", status.state.as_str())
        .with_next_steps(status.setup_actions.clone()),
    };

    let check = if let Some(source) = &status.source {
        check.with_path(source.clone())
    } else {
        check
    };
    check.with_evidence(evidence)
}

fn optional_connector_check_identity(id: &str) -> (&'static str, &'static str) {
    match id {
        "obsidian_agent_prompts" => ("optional_obsidian_agents", "Obsidian agent prompts"),
        "obsidian_skill_root" => ("optional_obsidian_skill_root", "Obsidian skill root"),
        _ => ("optional_connector", "Optional connector"),
    }
}
