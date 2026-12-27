use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::ensure;
use serde::{Deserialize, Serialize};

use crate::domain::pipeline::{Tool, digest};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectsConfig {
    pub max_agent_runs: u32,
    pub paused_providers: Vec<String>,
    pub paused_build_nodes: BTreeSet<String>,
    pub resources: BTreeMap<String, u32>,
    pub judge_eval: JudgeEval,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct JudgeEval {
    pub min_samples: u32,
    pub min_agreement: f64,
    pub max_false_pass: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub name: String,
    pub decision_agent: String,
    pub tools_dir: String,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub tools: BTreeMap<String, Tool>,
    #[serde(default)]
    pub pause_safe_tools: BTreeSet<String>,
    pub landing_rules: Option<LandingRules>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LandingRules {
    pub tools: BTreeSet<String>,
    pub verifier: String,
    pub input: String,
}

impl Default for ProjectsConfig {
    fn default() -> Self {
        Self {
            max_agent_runs: 8,
            paused_providers: Vec::new(),
            paused_build_nodes: BTreeSet::new(),
            resources: BTreeMap::new(),
            judge_eval: JudgeEval::default(),
        }
    }
}

impl Default for JudgeEval {
    fn default() -> Self {
        Self {
            min_samples: 15,
            min_agreement: 0.8,
            max_false_pass: 0.2,
        }
    }
}

impl WorkspaceConfig {
    pub fn tool_hash(&self, name: &str) -> Option<String> {
        let mut tool = serde_json::to_value(self.tools.get(name)?).ok()?;
        tool.as_object_mut()?.remove("params");
        Some(digest(&(&self.tools_dir, tool)))
    }

    pub fn executable(&self, tool: &Tool) -> Option<PathBuf> {
        let program = Path::new(tool.argv.first()?);
        let plain = |part| matches!(part, Component::Normal(_));
        let inside = program.components().next().is_some() && program.components().all(plain);
        let dir = crate::utils::format::expand_tilde_string(&self.tools_dir);
        inside.then(|| Path::new(&dir).join(program))
    }
}

pub fn ordered(workspaces: &BTreeMap<String, WorkspaceConfig>) -> Vec<(&String, &WorkspaceConfig)> {
    let mut listed: Vec<_> = workspaces.iter().collect();
    listed.sort_by_key(|(id, by)| (&by.name, *id));
    listed
}

pub(super) fn validate(
    projects: &ProjectsConfig,
    workspaces: &BTreeMap<String, WorkspaceConfig>,
) -> anyhow::Result<()> {
    let eval = &projects.judge_eval;
    for (field, share) in [
        ("min_agreement", eval.min_agreement),
        ("max_false_pass", eval.max_false_pass),
    ] {
        let fits = (0.0..=1.0).contains(&share);
        ensure!(fits, "projects.judge_eval.{field} takes 0 to 1");
    }
    for (name, seats) in &projects.resources {
        ensure!(*seats > 0, "projects.resources.{name} takes 1 or more");
    }
    for (id, workspace) in workspaces {
        for (field, value) in [
            ("name", &workspace.name),
            ("decision_agent", &workspace.decision_agent),
            ("tools_dir", &workspace.tools_dir),
        ] {
            let empty = value.trim().is_empty();
            ensure!(!empty, "workspaces.{id}.{field} must not be empty");
        }
        for name in &workspace.pause_safe_tools {
            ensure!(
                workspace.tools.contains_key(name),
                "workspaces.{id}.pause_safe_tools: {name} must be a registered tool"
            );
        }
        if let Some(rules) = &workspace.landing_rules {
            let at = format!("workspaces.{id}.landing_rules");
            ensure!(!rules.tools.is_empty(), "{at}.tools must not be empty");
            ensure!(
                rules
                    .input
                    .split_once('.')
                    .is_some_and(|(stage, output)| !stage.is_empty()
                        && !output.is_empty()
                        && !output.contains('.')),
                "{at}.input must be stage.output"
            );
            let verifier = workspace.tools.get(&rules.verifier);
            ensure!(
                verifier.is_some_and(|tool| {
                    let needed = ["production_scale", "workload_size", "before_after"];
                    let listed = |name: &str| tool.measures.iter().any(|by| by == name);
                    needed.into_iter().all(listed)
                }),
                "{at}.verifier must declare production_scale, workload_size and before_after"
            );
            for name in &rules.tools {
                ensure!(
                    workspace.tools.contains_key(name)
                        && name != &rules.verifier
                        && !workspace.pause_safe_tools.contains(name),
                    "{at}.tools: {name} must be a registered landing tool, distinct from the verifier and not pause-safe"
                );
            }
        }
        for (name, tool) in &workspace.tools {
            let at = format!("workspaces.{id}.tools.{name}");
            let inside = workspace.executable(tool).is_some();
            ensure!(inside, "{at}.argv must start with a file under tools_dir");
            if let Some(resource) = &tool.resource {
                let known = projects.resources.contains_key(resource);
                ensure!(
                    known,
                    "{at}.resource {resource} is not in projects.resources"
                );
            }
            let price = tool.paid.as_ref().map_or(1.0, |price| price.usd);
            ensure!(
                price.is_finite() && price > 0.0,
                "{at}.paid.usd must be above 0"
            );
            ensure!(tool.batch_max != Some(0), "{at}.batch_max takes 1 or more");
        }
    }
    Ok(())
}
