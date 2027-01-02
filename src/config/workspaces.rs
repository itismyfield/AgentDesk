use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::ensure;
use serde::{Deserialize, Serialize};

use crate::domain::pipeline::Tool;
pub use crate::domain::pipeline::{CloudConfig, WorkspaceConfig};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectsConfig {
    pub max_agent_runs: u32,
    pub pick_order_command: Vec<String>,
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

impl Default for ProjectsConfig {
    fn default() -> Self {
        Self {
            max_agent_runs: 8,
            pick_order_command: Vec::new(),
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

pub fn ops(workspaces: &BTreeMap<String, WorkspaceConfig>) -> Option<(&String, &WorkspaceConfig)> {
    workspaces.iter().find(|(_, space)| space.ops_alerts)
}

pub(super) fn validate(
    projects: &ProjectsConfig,
    workspaces: &BTreeMap<String, WorkspaceConfig>,
) -> anyhow::Result<()> {
    ensure!(
        workspaces.values().filter(|space| space.ops_alerts).count() <= 1,
        "ops_alerts can be enabled in only one workspace"
    );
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
    let mut cloud_names = BTreeSet::new();
    for (id, workspace) in workspaces {
        for (field, value) in [
            ("name", &workspace.name),
            ("decision_agent", &workspace.decision_agent),
            ("tools_dir", &workspace.tools_dir),
        ] {
            let empty = value.trim().is_empty();
            ensure!(!empty, "workspaces.{id}.{field} must not be empty");
        }
        for (node, dir) in &workspace.worktree_dirs {
            let at = format!("workspaces.{id}.worktree_dirs.{node}");
            ensure!(!node.trim().is_empty(), "{at} must name a computer");
            ensure!(
                Path::new(dir).is_absolute(),
                "{at} must be an absolute path"
            );
        }
        ensure!(
            workspace
                .nodes
                .iter()
                .all(|node| !node.trim().starts_with("cloud:")),
            "workspaces.{id}.nodes: cloud: is reserved for cloud locations"
        );
        let plain = |name: &str| {
            (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        };
        let repo = |name: &str| {
            let part = |p: &str| {
                !matches!(p, "" | "." | "..")
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            };
            name.split_once('/')
                .is_some_and(|(owner, project)| part(owner) && part(project))
        };
        for (name, cloud) in &workspace.clouds {
            let at = format!("workspaces.{id}.clouds.{name}");
            ensure!(
                plain(name) && cloud_names.insert(name),
                "{at}: cloud name must be unique and plain"
            );
            ensure!(
                crate::domain::provider::ProviderKind::from_str(&cloud.provider)
                    .is_some_and(|p| p.is_supported() && p.as_str() == cloud.provider),
                "{at}.provider must be a registered provider"
            );
            ensure!(
                cloud.seats > 0 && cloud.seats <= i32::MAX as u32,
                "{at}.seats takes 1 or more"
            );
            ensure!(
                !cloud.repos.is_empty() && cloud.repos.iter().all(|name| repo(name)),
                "{at}.repos needs exact owner/repo names"
            );
            ensure!(
                !cloud.stages.is_empty() && cloud.stages.iter().all(|name| plain(name)),
                "{at}.stages needs explicit stage IDs"
            );
            let cloud_tool = workspace.tools.get(&cloud.tool);
            ensure!(
                cloud_tool.is_some_and(|tool| {
                    tool.resource.is_none()
                        && tool.paid.is_none()
                        && tool.batch_max.is_none()
                        && tool.batch_wait_s == 0
                        && tool.params.is_empty()
                }),
                "{at}.tool must be a registered dedicated cloud adapter"
            );
            ensure!(
                !workspace.pause_safe_tools.contains(&cloud.tool)
                    && !workspace
                        .landing_rules
                        .as_ref()
                        .is_some_and(|r| r.verifier == cloud.tool || r.tools.contains(&cloud.tool)),
                "{at}.tool must not be a normal project tool"
            );
        }
        for name in &workspace.pause_safe_tools {
            ensure!(
                workspace.regular_tool(name).is_some(),
                "workspaces.{id}.pause_safe_tools: {name} must be a registered normal tool"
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
            let verifier = workspace.regular_tool(&rules.verifier);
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
                    workspace.regular_tool(name).is_some()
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
