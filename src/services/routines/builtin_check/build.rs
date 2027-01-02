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
    number: u64,
    head_sha: String,
}

async fn window(repo: &str, workflow: &str, branch: Option<&str>) -> Result<Vec<Run>> {
    let mut cmd = Command::new("gh");
    cmd.args([
        "run",
        "list",
        "--repo",
        repo,
        "--workflow",
        workflow,
        "--json",
        "databaseId,attempt,status,conclusion,number,headSha",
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
    runs.sort_unstable_by_key(|r| (r.database_id, r.attempt));
    Ok(runs)
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    name: String,
    conclusion: String,
}

impl Run {
    async fn required_failure(&self, repo: &str) -> Result<Option<String>> {
        let mut cmd = Command::new("gh");
        cmd.args([
            "run",
            "view",
            &self.database_id.to_string(),
            "--repo",
            repo,
            "--attempt",
            &self.attempt.to_string(),
            "--json",
            "jobs",
            "--jq",
            "{jobs: [.jobs[] | {name, conclusion}]}",
        ]);
        let output = checked_output(cmd, 64 * 1024, "gh run view failed").await?;
        let Jobs { jobs } = serde_json::from_slice(&output)?;
        if !jobs
            .iter()
            .any(|job| job.name == "CI required" && job.conclusion == "failure")
        {
            return Ok(None);
        }
        let names = jobs
            .into_iter()
            .filter(|job| job.conclusion == "cancelled")
            .map(|job| job.name)
            .collect::<Vec<_>>();
        let mut detail = String::from(" · CI required failed");
        if !names.is_empty() {
            detail.push_str(" · cancelled: ");
            detail.push_str(&names.join(", "));
        }
        Ok(Some(detail))
    }

    async fn detail(&self, repo: &str, failures_only: bool) -> Result<Option<String>> {
        let conclusion = self.conclusion.as_deref().unwrap_or_default();
        let mut detail = format!(
            "Build {repo} run {} attempt {} completed: {conclusion}",
            self.database_id, self.attempt
        );
        if failures_only {
            let extra = match conclusion {
                "failure" | "timed_out" | "startup_failure" => String::new(),
                "cancelled" => {
                    let Some(extra) = self.required_failure(repo).await? else {
                        return Ok(None);
                    };
                    extra
                }
                _ => return Ok(None),
            };
            detail.push_str(&format!(" (#{} {:.7}){extra}", self.number, self.head_sha));
        }
        Ok(Some(detail))
    }
}

pub(super) async fn progress(
    runs: &[Run],
    previous: Option<&Value>,
    repo: &str,
    failures_only: bool,
) -> Result<(Value, Option<String>)> {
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
    for r in runs.iter().filter(|r| r.database_id >= floor) {
        let key = format!("{}:{}", r.database_id, r.attempt);
        if seen.contains(&key) {
            kept.insert(key);
            continue;
        }
        if r.status != "completed" {
            continue;
        }
        if previous.is_some() {
            if next.is_some() {
                continue;
            }
            match r.detail(repo, failures_only).await {
                Ok(detail) => next = detail,
                Err(_) => continue,
            }
        }
        kept.insert(key);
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
            let runs = window(&repo, &workflow, branch.as_deref()).await?;
            let (p, _) = progress(&runs, None, &repo, failures_only).await?;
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
            let runs = window(&repo, &workflow, branch.as_deref()).await?;
            let saved = &previous["workflow"];
            let (p, detail) = progress(&runs, Some(saved), &repo, failures_only).await?;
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
