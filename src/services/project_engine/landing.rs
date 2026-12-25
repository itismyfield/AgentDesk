use std::collections::BTreeSet;

use serde_json::Value;

use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{Executor, Kind, Outcome, Owner, Run, State};

pub(super) fn may_call(config: &Config, workspace: &str, node: &str, run: &Run) -> bool {
    if !config.projects.paused_build_nodes.contains(node) {
        return true;
    }
    if run.state != State::Reserved && run.agent().is_some() && run.evidence["cancel"] == true {
        return true;
    }
    config.workspaces.get(workspace).is_some_and(|by| {
        run.executor
            .tool()
            .is_some_and(|name| by.pause_safe_tools.contains(name))
    })
}

pub(super) fn verify(by: &WorkspaceConfig, open: &Open, run: &Run) -> Result<(), &'static str> {
    let Some(rules) = &by.landing_rules else {
        return Ok(());
    };
    if !run
        .executor
        .tool()
        .is_some_and(|name| rules.tools.contains(name))
    {
        return Ok(());
    }
    let listed = open
        .case
        .spec
        .input
        .get("landing_metrics")
        .and_then(Value::as_array)
        .ok_or("landing_metrics_required")?;
    let metrics: BTreeSet<_> = listed
        .iter()
        .map(|value| value.as_str().filter(|name| !name.trim().is_empty()))
        .collect::<Option<_>>()
        .ok_or("landing_metrics_invalid")?;
    if metrics.len() != listed.len() {
        return Err("landing_metrics_invalid");
    }
    if metrics.is_empty() {
        return Ok(());
    }
    let (stage, output) = rules.input.split_once('.').ok_or("landing_input_invalid")?;
    let refs: Vec<_> = run
        .input
        .refs
        .iter()
        .filter(|reference| reference.stage == stage && reference.output == output)
        .collect();
    if refs.is_empty() {
        return Err("landing_measurement_target_missing");
    }
    let proof = open
        .case
        .runs
        .iter()
        .filter(|proof| {
            proof.item_uid == run.item_uid
                && proof.pipeline_revision_id == run.pipeline_revision_id
                && proof.owner == Owner::Server
                && matches!(&proof.executor, Executor::Tool(call) if call.tool == rules.verifier)
                && refs
                    .iter()
                    .all(|reference| proof.input.refs.contains(*reference))
        })
        .max_by_key(|proof| (proof.reserved_at, proof.attempt, proof.id))
        .ok_or("landing_measurement_missing")?;
    if proof.kind != Kind::Work
        || proof.state != State::Settled
        || proof.outcome != Some(Outcome::Passed)
        || proof.input.candidates.len() != 1
        || proof.revoked_at.is_some()
        || runs::registered(by, proof).is_none()
        || !open
            .case
            .definition
            .stage(&proof.stage_id)
            .is_some_and(|stage| stage.judges().is_some())
    {
        return Err("landing_verifier_not_passed");
    }
    let report = proof
        .verdict
        .as_ref()
        .ok_or("landing_measurement_missing")?;
    if report.passing != proof.input.candidates {
        return Err("landing_verifier_not_passed");
    }
    validate_measurements(&report.report["measures"], &metrics)
}

fn validate_measurements(measures: &Value, metrics: &BTreeSet<&str>) -> Result<(), &'static str> {
    if measures["production_scale"] != true
        || !measures["workload_size"]
            .as_u64()
            .is_some_and(|size| size > 0)
    {
        return Err("landing_production_scale_missing");
    }
    let pairs = measures["before_after"]
        .as_object()
        .ok_or("landing_numbers_missing")?;
    for name in metrics {
        let pair = pairs.get(*name).ok_or("landing_numbers_missing")?;
        for field in ["before", "after"] {
            if !pair[field].as_f64().is_some_and(f64::is_finite) {
                return Err("landing_numbers_missing");
            }
        }
    }
    Ok(())
}
