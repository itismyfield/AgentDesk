use crate::services::routines::trigger::{CHECK_OUTPUT_LIMIT, checked_output};
use anyhow::{Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, process::Command};

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Target {
    Run {
        repo: String,
        run_id: u64,
    },
    Workflow {
        repo: String,
        workflow: String,
        branch: Option<String>,
        #[serde(default)]
        failures_only: bool,
    },
}

fn plain(value: &str) -> bool {
    !value.trim().is_empty() && !value.starts_with('-') && !value.chars().any(char::is_control)
}

fn target(input: &Value, once: bool) -> Result<Target> {
    let target: Target = serde_json::from_value(input.clone())?;
    let repo = match &target {
        Target::Run { repo, run_id } if once && *run_id > 0 => repo,
        Target::Workflow {
            repo,
            workflow,
            branch,
            ..
        } if !once && plain(workflow) => {
            ensure!(branch.as_deref().is_none_or(plain), "invalid branch");
            repo
        }
        _ => bail!("watch-build needs run_id for one_shot or workflow for a repeating watch"),
    };
    let mut parts = repo.split('/');
    ensure!(
        parts.clone().count() == 2
            && parts.all(|part| part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))),
        "invalid repository"
    );
    Ok(target)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    database_id: u64,
    attempt: u64,
    status: String,
    conclusion: Option<String>,
    #[serde(skip)]
    ignored: bool,
}

async fn window(
    repo: &str,
    workflow: &str,
    branch: Option<&str>,
    failures_only: bool,
) -> Result<Vec<Run>> {
    let mut cmd = Command::new("gh");
    cmd.args([
        "run",
        "list",
        "--repo",
        repo,
        "--workflow",
        workflow,
        "--json",
        "databaseId,attempt,status,conclusion",
        "--limit",
        "50",
    ]);
    if let Some(branch) = branch {
        cmd.args(["--branch", branch]);
    }
    let output = checked_output(cmd, 32 * 1024, "gh run list failed").await?;
    let mut runs: Vec<Run> = serde_json::from_slice(&output)?;
    ensure!(
        runs.len() <= 50
            && runs.iter().all(|r| r.database_id > 0
                && r.attempt > 0
                && !r.status.is_empty()
                && (r.status != "completed"
                    || r.conclusion.as_deref().is_some_and(|c| !c.is_empty()))),
        "invalid workflow window"
    );
    for run in &mut runs {
        run.ignored = failures_only
            && !matches!(
                run.conclusion.as_deref(),
                Some("failure" | "timed_out" | "startup_failure")
            );
    }
    runs.sort_unstable_by_key(|r| (r.database_id, r.attempt));
    Ok(runs)
}

pub(super) fn progress(runs: &[Run], previous: Option<&Value>) -> Result<(Value, Option<usize>)> {
    let first = runs.first().map_or(0, |r| r.database_id);
    let (floor, seen) = match previous {
        Some(p) => (
            p["floor"]
                .as_u64()
                .ok_or_else(|| anyhow!("missing workflow floor"))?
                .max(first),
            serde_json::from_value::<BTreeSet<String>>(p["seen"].clone())?,
        ),
        None => (first, BTreeSet::new()),
    };
    let mut kept = BTreeSet::new();
    let mut next = None;
    for (i, r) in runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.database_id >= floor)
    {
        let key = format!("{}:{}", r.database_id, r.attempt);
        if seen.contains(&key)
            || (r.status == "completed" && (previous.is_none() || next.is_none() || r.ignored))
        {
            if previous.is_some() && !r.ignored && !seen.contains(&key) {
                next = Some(i);
            }
            kept.insert(key);
        }
    }
    Ok((json!({"floor":floor,"seen":kept}), next))
}

pub(super) async fn baseline(input: &Value, once: bool) -> Result<Option<Value>> {
    match target(input, once)? {
        Target::Workflow {
            repo,
            workflow,
            branch,
            failures_only,
        } => {
            let runs = window(&repo, &workflow, branch.as_deref(), failures_only).await?;
            let (p, _) = progress(&runs, None)?;
            Ok(Some(json!({"workflow":p, "seq":0})))
        }
        Target::Run { .. } => Ok(None),
    }
}

pub(super) async fn evaluate(
    input: &Value,
    previous: &Value,
    once: bool,
) -> Result<(Option<String>, Option<Value>)> {
    match target(input, once)? {
        Target::Workflow {
            repo,
            workflow,
            branch,
            failures_only,
        } => {
            let runs = window(&repo, &workflow, branch.as_deref(), failures_only).await?;
            let saved = &previous["workflow"];
            let (p, next) = progress(&runs, Some(saved))?;
            let detail = next.map(|i| {
                let r = &runs[i];
                format!(
                    "Build {repo} run {} attempt {} completed: {}",
                    r.database_id,
                    r.attempt,
                    r.conclusion.as_deref().unwrap_or_default()
                )
            });
            Ok((detail, (&p != saved).then(|| json!({"workflow":p}))))
        }
        Target::Run { repo, run_id } => {
            let mut cmd = Command::new("gh");
            cmd.args([
                "run",
                "view",
                &run_id.to_string(),
                "--repo",
                &repo,
                "--json",
                "status,conclusion",
            ]);
            let out = checked_output(cmd, CHECK_OUTPUT_LIMIT, "gh run view failed").await?;
            let run: Value = serde_json::from_slice(&out)?;
            let detail = match run["status"].as_str() {
                Some("completed") => {
                    let conclusion = run["conclusion"]
                        .as_str()
                        .ok_or_else(|| anyhow!("missing conclusion"))?;
                    Some(format!("Build {repo} run {run_id} completed: {conclusion}"))
                }
                Some(_) => None,
                None => bail!("missing status"),
            };
            Ok((detail, None))
        }
    }
}
