use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{ACTOR, end, excused, lane, work};
use crate::config::Config;
use crate::db::projects::runs::{self, Open, TOOL_HASH};
use crate::domain::pipeline::{Executor, Outcome, Run, State, digest};
use crate::error::{AppError, AppResult};
use crate::services::process::{GroupStop, capture_group_output, configure_child_process_group};
use crate::utils::format::{safe_prefix, safe_suffix};

const CALL_LIMIT: Duration = Duration::from_secs(10 * 60);
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const WHY_LIMIT: usize = 1024;

pub struct Runner {
    pub pool: PgPool,
    pub node: String,
    pub dir: PathBuf,
    pub api: String,
    pub cancelled: Mutex<BTreeSet<Uuid>>,
}

type Answer = Result<Value, (Outcome, String)>;

fn run_tool(mut command: Command, input: &Value, stopped: impl Fn() -> bool) -> Answer {
    let broken = |why: String| (Outcome::Errored, why);
    let mut child = command.spawn().map_err(|error| broken(error.to_string()))?;
    let (mut stdin, input) = (child.stdin.take(), input.to_string());
    let output = std::thread::scope(|scope| {
        scope.spawn(move || stdin.as_mut().map(|to| to.write_all(input.as_bytes())));
        capture_group_output(child, CALL_LIMIT, OUTPUT_LIMIT, stopped)
    });
    let output = output.map_err(|error| broken(error.to_string()))?;
    match output.stop {
        GroupStop::Cancelled => return Err((Outcome::Cancelled, "중단했습니다.".to_owned())),
        GroupStop::TimedOut => return Err(broken("10분 안에 답하지 않았습니다.".to_owned())),
        GroupStop::Exited if !output.status.success() => {
            return Err(broken(format!("도구가 {}로 끝났습니다.", output.status)));
        }
        GroupStop::Exited => {}
    }
    let answer: Result<Value, _> = serde_json::from_slice(&output.stdout.bytes);
    let answer = answer.map_err(|error| broken(format!("도구의 답을 못 읽음: {error}")))?;
    let results = answer.get("results").filter(|results| results.is_object());
    let results = results.ok_or_else(|| broken("도구의 답에 results가 없습니다.".to_owned()))?;
    Ok(results.clone())
}

impl Runner {
    pub async fn round(
        self: &Arc<Self>,
        config: &Arc<Config>,
    ) -> AppResult<(Option<DateTime<Utc>>, Vec<JoinHandle<()>>)> {
        let mut calls = Vec::new();
        let mut called = BTreeSet::new();
        let mut cancelled = BTreeSet::new();
        for (run, workspace) in runs::callable(&self.pool, &self.node).await? {
            let cancel = run.evidence["cancel"] == true;
            if cancel {
                cancelled.insert(run.id);
            }
            let nodes = config.workspaces.get(&workspace).map(|by| &by.nodes);
            let here = nodes.is_some_and(|nodes| nodes.is_empty() || nodes.contains(&self.node));
            let ours = run.node_id.is_some();
            let lock = run.batch_id.unwrap_or(run.id);
            if !(ours || here) || excused(&run) && !cancel || !called.insert(lock) {
                continue;
            }
            let taken = match ours && run.check_after.is_none() {
                true => vec![run],
                false => self.take(config, &run).await,
            };
            let Some(lead) = taken.into_iter().next() else {
                continue;
            };
            called.insert(lead.batch_id.unwrap_or(lead.id));
            let (runner, config) = (self.clone(), config.clone());
            calls.push(tokio::spawn(async move {
                if let Err(error) = runner.call(&config, &workspace, &lead).await {
                    tracing::warn!(run = %lead.id, %error, "project tool not called");
                }
            }));
        }
        *self
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = cancelled;
        let next = sqlx::query_scalar(
            "SELECT MIN(check_after) FROM stage_runs WHERE node_id = $1 AND state <> 'settled'",
        );
        Ok((next.bind(&self.node).fetch_one(&self.pool).await?, calls))
    }

    async fn take(&self, config: &Config, run: &Run) -> Vec<Run> {
        let (workspaces, seats) = (&config.workspaces, &config.projects.resources);
        let taken = runs::consume(&self.pool, workspaces, seats, run.id, &self.node).await;
        taken.unwrap_or_else(|error| {
            tracing::debug!(run = %run.id, %error, "project run not taken");
            Vec::new()
        })
    }

    async fn call(self: Arc<Self>, config: &Config, workspace: &str, lead: &Run) -> AppResult<()> {
        let name = lead.batch_id.unwrap_or(lead.id);
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{name}.log"));
        let resumed = path.exists();
        let log = OpenOptions::new().create(true).append(true).open(&path)?;
        if log.try_lock().is_err() {
            return Ok(());
        }
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM stage_runs WHERE (id = $1 OR batch_id = $1) AND node_id = $2
             AND state <> 'settled' AND check_after IS NULL ORDER BY id",
        )
        .bind(name)
        .bind(&self.node)
        .fetch_all(&self.pool)
        .await?;
        let mut opened = Vec::new();
        for id in &ids {
            let open = runs::look(&self.pool, &config.workspaces, *id).await?;
            let run = open.case.runs.iter().find(|run| run.id == *id).cloned();
            opened.extend(run.map(|run| (open, run)));
        }
        if opened.is_empty() {
            return Ok(());
        }
        log.set_len(0)?;
        let input = self.input(&opened, resumed).await?;
        let command = command(config, workspace, &opened[0].1, log.try_clone()?)?;
        let runner = self.clone();
        let whole = opened.iter().any(|(_, run)| {
            run.agent().is_some() || run.state == State::Started && run.resource_held
        });
        let answer = tokio::task::spawn_blocking(move || {
            run_tool(command, &input, || !whole && runner.stopped(&ids))
        });
        let answer = answer
            .await
            .map_err(|error| AppError::internal(error.to_string()))?;
        log.unlock()?;
        for (open, run) in &opened {
            let report = match &answer {
                Ok(results) => Ok(results.get(run.id.to_string())),
                Err((outcome, why)) => {
                    let said = String::from_utf8_lossy(&std::fs::read(&path)?).into_owned();
                    Err((
                        *outcome,
                        format!("{why} {}", safe_suffix(said.trim(), WHY_LIMIT)),
                    ))
                }
            };
            self.settle(config, open, run, report).await?;
        }
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM stage_runs WHERE (id = $1 OR batch_id = $1) AND state <> 'settled'",
        )
        .bind(name)
        .fetch_one(&self.pool)
        .await?;
        if left == 0 {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

    async fn input(&self, opened: &[(Open, Run)], resumed: bool) -> AppResult<Value> {
        let mut entries = Vec::new();
        for (open, run) in opened {
            let mut entry = match run.agent() {
                Some(_) => work::brief(open, run, &self.api),
                None => work::entry(open, run, &self.api),
            };
            let siblings: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM project_items WHERE uid <> $1 AND repo = $2 AND eval IS NULL
                 AND issue_number = $3 AND status NOT IN ('done', 'cancelled')",
            )
            .bind(open.item.uid)
            .bind(&open.item.repo)
            .bind(open.item.issue_number)
            .fetch_one(&self.pool)
            .await?;
            entry["item"]["open_siblings"] = json!(siblings);
            entry["resume"] = json!(resumed);
            entries.push(entry);
        }
        let (open, run) = &opened[0];
        let mut input = match &run.executor {
            Executor::Tool(call) => json!({"tool": call.tool, "with": call.with}),
            _ => lane::input(&self.pool, open, run).await?,
        };
        input["runs"] = Value::Array(entries);
        Ok(input)
    }

    fn stopped(&self, ids: &[Uuid]) -> bool {
        let cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        ids.iter().all(|id| cancelled.contains(id))
    }

    async fn settle(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        report: Result<Option<&Value>, (Outcome, String)>,
    ) -> AppResult<()> {
        let why = match report {
            Err((outcome, why)) => return end(&self.pool, config, run, outcome, &why).await,
            Ok(report) if run.agent().is_some() => {
                return lane::settle(&self.pool, config, open, run, report).await;
            }
            Ok(None) => "도구가 이 실행의 결과를 내지 않았습니다.".to_owned(),
            Ok(Some(report)) => match submit(&self.pool, config, run, report).await? {
                None => return Ok(()),
                Some(refused) => refused,
            },
        };
        end(&self.pool, config, run, Outcome::Errored, &why).await
    }
}

fn command(config: &Config, workspace: &str, run: &Run, log: File) -> AppResult<Command> {
    let name = match &run.executor {
        Executor::Tool(call) => Some(&call.tool),
        _ => run.agent().and_then(|by| by.lane.as_ref()),
    };
    let workspace = config.workspaces.get(workspace);
    let tool = workspace
        .zip(name)
        .and_then(|(workspace, name)| workspace.tools.get(name));
    let tool = tool.filter(|tool| run.evidence[TOOL_HASH] == json!(digest(tool)));
    let program = workspace
        .zip(tool)
        .and_then(|(workspace, tool)| workspace.executable(tool));
    let (Some(program), Some(tool)) = (program, tool) else {
        return Err(AppError::internal(format!(
            "{name:?} is not registered as reserved"
        )));
    };
    let mut command = Command::new(program);
    command
        .args(&tool.argv[1..])
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .envs(std::env::var_os("HOME").map(|home| ("HOME", home)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log));
    configure_child_process_group(&mut command);
    Ok(command)
}

pub(super) async fn submit(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    report: &Value,
) -> AppResult<Option<String>> {
    let token = run.evidence["token"].as_str();
    match runs::submit(pool, &config.workspaces, run.id, token, report, ACTOR).await {
        Ok(_) => Ok(None),
        Err(error) if error.status().is_client_error() => {
            let code = error.context().get("reason").and_then(Value::as_str);
            let why = format!("{}: {error}", code.unwrap_or("refused"));
            Ok(Some(safe_prefix(&why, WHY_LIMIT).to_owned()))
        }
        Err(error) => Err(error),
    }
}
