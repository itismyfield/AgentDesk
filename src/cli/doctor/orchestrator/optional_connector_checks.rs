use super::{Check, CheckGroup, CheckTemplate};
use crate::services::onboarding::dependencies::{
    OnboardingProgram, ProgramState, install_hint, optional_statuses,
};
use crate::services::operator_connectors as connectors;
use serde_json::json;

pub(super) fn build_optional_connector_checks() -> Vec<Check> {
    let mut checks: Vec<_> = connectors::optional_connector_statuses()
        .into_iter()
        .map(optional_connector_check)
        .collect();
    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        let programs = runtime.block_on(optional_statuses());
        checks.extend(programs.into_iter().map(program_check));
    }
    checks
}

pub(super) fn program_check(row: OnboardingProgram) -> Check {
    let template = CheckTemplate::new(row.id, CheckGroup::OptionalConnectors, row.name)
        .with_evidence(json!({"program": row.id, "state": row.state, "optional": !row.required}));
    let state = match row.state {
        ProgramState::Ready => return template.ok(row.note),
        ProgramState::Missing => "없음",
        ProgramState::LoginRequired => "로그인 필요",
        ProgramState::Unavailable => "쓸 수 없음",
    };
    template
        .warn(format!("{state}: {}", row.note), row.manual)
        .with_next_steps(vec![install_hint(row.install).to_owned()])
}

pub(super) fn optional_connector_check(status: connectors::OptionalConnectorStatus) -> Check {
    let (id, name) = optional_connector_check_identity(status.id);
    let mut tmpl =
        CheckTemplate::new(id, CheckGroup::OptionalConnectors, name).with_evidence(json!({
            "connector": status.id,
            "state": status.state.as_str(),
            "source": status.source.as_deref(),
            "reason": status.reason,
            "optional": status.optional,
            "env_var": status.env_var,
            "capabilities": &status.capabilities,
            "setup_actions": &status.setup_actions,
        }));
    if let Some(source) = &status.source {
        tmpl = tmpl.with_path(source.clone());
    }
    match status.state {
        connectors::OptionalConnectorState::Ready
        | connectors::OptionalConnectorState::Skipped
        | connectors::OptionalConnectorState::MissingConfig => tmpl.ok(status.detail),
        connectors::OptionalConnectorState::MissingPath
        | connectors::OptionalConnectorState::MissingProvider
        | connectors::OptionalConnectorState::InvalidConfig => tmpl
            .warn(
                status.detail,
                format!(
                    "{} is not ready (state={}). Core runtime can continue, but connector-backed routines stay disabled until setup is fixed.",
                    status.env_var,
                    status.state.as_str()
                ),
            )
            .with_expected_actual(
                "optional connector ready or not configured",
                status.state.as_str(),
            )
            .with_next_steps(status.setup_actions),
    }
}

fn optional_connector_check_identity(id: &str) -> (&'static str, &'static str) {
    match id {
        "obsidian_agent_prompts" => ("optional_obsidian_agents", "Obsidian agent prompts"),
        "obsidian_skill_root" => ("optional_obsidian_skill_root", "Obsidian skill root"),
        _ => ("optional_connector", "Optional connector"),
    }
}
