use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Seek;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{WHY_LIMIT, end, excused, lane, submit, work};
use crate::config::Config;
use crate::db::projects::Control;
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{Executor, Outcome, Run, State};
use crate::services::process::{GroupStop, capture_group_output, configure_child_process_group};
use crate::utils::format::safe_suffix;

const CALL_LIMIT: Duration = Duration::from_secs(10 * 60);
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const INTENT: &str = "tool_intent";

pub struct Runner {
    pub pool: PgPool,
    pub node: String,
    pub dir: PathBuf,
    pub api: String,
    pub cancelled: watch::Sender<BTreeSet<Uuid>>,
    pub called: Notify,
}

type Answer = Result<Value, (Outcome, String)>;

fn halted(run: &Run) -> bool {
    excused(run) && (run.evidence["cancel"] != true || unknown_effect(run))
}

fn dispatched(run: &Run) -> bool {
    run.evidence[INTENT] == true || run.started_at.is_some() || run.handle.is_some()
}

fn unknown_effect(run: &Run) -> bool {
    run.agent().is_none()
        && run.evidence[INTENT] == true
        && run.started_at.is_none()
        && run.handle.is_none()
}

fn run_tool(child: Child, stopped: impl Fn() -> bool) -> Answer {
    let broken = |why: String| (Outcome::Errored, why);
    let output = capture_group_output(child, CALL_LIMIT, OUTPUT_LIMIT, stopped);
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
    ) -> Result<(Option<DateTime<Utc>>, Vec<JoinHandle<()>>)> {
        let mut calls = Vec::new();
        let mut called = BTreeSet::new();
        let mut cancelled = BTreeSet::new();
        let stopped = crate::db::global_stop::current(&self.pool).await?.is_some();
        for (run, workspace) in runs::callable(&self.pool, &self.node).await? {
            if run.evidence["cancel"] == true {
                cancelled.insert(run.id);
            }
            let nodes = config.workspaces.get(&workspace).map(|by| &by.nodes);
            let here = nodes.is_some_and(|nodes| nodes.is_empty() || nodes.contains(&self.node));
            let ours = run.node_id.is_some();
            let lock = run.batch_id.unwrap_or(run.id);
            if stopped || !(ours || here) || halted(&run) || !called.insert(lock) {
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
        self.cancelled.send_replace(cancelled);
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

    async fn call(self: Arc<Self>, config: &Config, workspace: &str, lead: &Run) -> Result<()> {
        let name = lead.batch_id.unwrap_or(lead.id);
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{name}.log"));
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
            let mut runs = open.case.runs.iter();
            let run = runs.find(|run| run.id == *id && !halted(run)).cloned();
            opened.extend(run.map(|run| (open, run)));
        }
        if opened.is_empty() {
            return Ok(());
        }
        log.set_len(0)?;
        let whole = opened.iter().any(|(open, run)| {
            open.project.control != Control::Running && unknown_effect(run)
                || run.agent().is_some()
                || run.external_action()
                || run.state == State::Started && run.resource_held
        });
        let mut runs = opened.iter().map(|(_, run)| run);
        let answer = if !whole && runs.all(|run| run.evidence["cancel"] == true) {
            Err((Outcome::Cancelled, "중단했습니다.".to_owned()))
        } else {
            let input = self.input(&opened).await?;
            match command(config, workspace, &opened[0].1, log.try_clone()?) {
                Ok(command) => {
                    let Some(answer) = self.launch(config, &opened, command, input, whole).await?
                    else {
                        return Ok(());
                    };
                    answer
                }
                Err(error) => Err((Outcome::Errored, error.to_string())),
            }
        };
        let said = std::fs::read(&path).unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let said = safe_suffix(said.trim(), WHY_LIMIT);
        let mut stored = Ok(());
        for (open, run) in &opened {
            let report = match &answer {
                Ok(results) => Ok(results.get(run.id.to_string())),
                Err((outcome, why)) => Err((*outcome, format!("{why} {said}"))),
            };
            stored = stored.and(self.settle(config, open, run, report).await);
        }
        log.unlock()?;
        stored?;
        self.called.notify_one();
        Ok(())
    }

    async fn launch(
        &self,
        config: &Config,
        opened: &[(Open, Run)],
        mut command: Command,
        input: Value,
        whole: bool,
    ) -> Result<Option<Answer>> {
        let mut request = tempfile::tempfile()?;
        serde_json::to_writer(&mut request, &input)?;
        request.rewind()?;
        command.stdin(request);
        let projects: Vec<_> = opened
            .iter()
            .map(|(open, _)| open.project.id.as_str())
            .collect();
        let items: Vec<_> = opened.iter().map(|(_, run)| run.item_uid).collect();
        let ids: Vec<_> = opened.iter().map(|(_, run)| run.id).collect();
        for prepared in [false, true] {
            let mut tx = self.pool.begin().await?;
            sqlx::query("LOCK TABLE global_stop IN SHARE MODE")
                .execute(&mut *tx)
                .await?;
            let stopped: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM global_stop)")
                .fetch_one(&mut *tx)
                .await?;
            if stopped {
                return Ok(None);
            }
            sqlx::query("SELECT id FROM projects WHERE id = ANY($1) ORDER BY id FOR SHARE")
                .bind(&projects)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "SELECT uid FROM project_items WHERE uid = ANY($1) ORDER BY uid FOR UPDATE",
            )
            .bind(&items)
            .execute(&mut *tx)
            .await?;
            let rows: Vec<(Uuid, String, bool, bool, Value)> = sqlx::query_as(
            "SELECT r.id, p.id, p.control = 'running' AND p.control_epoch = r.control_epoch
                AND i.status <> 'cancelled', COALESCE(p.stop_mode = 'immediate', false), r.evidence
             FROM stage_runs r JOIN project_items i ON r.item_uid = i.uid JOIN projects p ON i.project_id = p.id
             WHERE r.id = ANY($1) AND r.node_id = $2 AND r.state <> 'settled' AND r.check_after IS NULL
             ORDER BY r.id",
        ).bind(&ids).bind(&self.node).fetch_all(&mut *tx).await?;
            if rows.len() != opened.len() {
                return Ok(None);
            }
            let mut unstarted = Vec::new();
            let mut uncertain = Vec::new();
            let mut cancelling = false;
            for ((open, run), (id, project, live, immediate, evidence)) in opened.iter().zip(rows) {
                let mut expected = run.evidence.clone();
                if prepared {
                    expected[INTENT] = json!(true);
                }
                if run.id != id || open.project.id != project || expected != evidence {
                    return Ok(None);
                }
                if !live && !dispatched(run) {
                    unstarted.push(run);
                } else if !live && unknown_effect(run) {
                    uncertain.push(run);
                } else if immediate && evidence["cancel"] != true {
                    cancelling = true;
                }
            }
            if !unstarted.is_empty() || !uncertain.is_empty() {
                tx.rollback().await?;
                for run in unstarted {
                    end(
                        &self.pool,
                        config,
                        run,
                        Outcome::Cancelled,
                        "도구 시작 전에 중단했습니다.",
                    )
                    .await?;
                }
                for run in uncertain {
                    let report = json!({"status":"exception","started":false,"reason":"외부 도구의 실행 요청은 남았지만 결과를 확인할 식별자가 없습니다. 다시 시작하지 않고 확인을 기다립니다."});
                    if let Some(refused) = submit(&self.pool, config, run, &report).await? {
                        bail!("{refused}");
                    }
                }
                self.called.notify_one();
                return Ok(None);
            }
            if cancelling {
                return Ok(None);
            }
            if !prepared {
                sqlx::query(
            "UPDATE stage_runs SET evidence = evidence || jsonb_build_object($2::text, true)
                     WHERE id = ANY($1) AND NOT evidence ? $2",
        )
        .bind(&ids)
        .bind(INTENT)
        .execute(&mut *tx)
        .await?;
                tx.commit().await?;
                continue;
            }
            let child = match command.spawn() {
                Ok(child) => child,
                Err(error) => return Ok(Some(Err((Outcome::Errored, error.to_string())))),
            };
            let cancelled = self.cancelled.subscribe();
            let task = tokio::task::spawn_blocking(move || {
                let stopped = || !whole && ids.iter().all(|id| cancelled.borrow().contains(id));
                run_tool(child, stopped)
            });
            drop(tx);
            return Ok(Some(task.await?));
        }
        Ok(None)
    }

    async fn input(&self, opened: &[(Open, Run)]) -> Result<Value> {
        let mut entries = Vec::new();
        for (open, run) in opened {
            let mut entry = match run.agent() {
                Some(_) => work::brief(open, run, &self.api),
                None => work::entry(open, run, &self.api),
            };
            let siblings: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM project_items WHERE uid <> $1 AND LOWER(repo) = LOWER($2)
                 AND eval IS NULL AND issue_number = $3 AND status NOT IN ('done', 'cancelled')",
            )
            .bind(open.item.uid)
            .bind(&open.item.repo)
            .bind(open.item.issue_number)
            .fetch_one(&self.pool)
            .await?;
            entry["item"]["open_siblings"] = json!(siblings);
            entry["resume"] = json!(dispatched(run));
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

    async fn settle(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        report: Result<Option<&Value>, (Outcome, String)>,
    ) -> Result<()> {
        let why = match report {
            Err(_) if run.agent().is_some() => {
                return lane::settle(&self.pool, config, open, run, None).await;
            }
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

fn command(config: &Config, workspace: &str, run: &Run, log: File) -> Result<Command> {
    let program = config.workspaces.get(workspace).and_then(|by| {
        let tool = runs::registered(by, run)?;
        Some((by.executable(tool)?, &tool.argv[1..]))
    });
    let Some((program, args)) = program else {
        let name = run.executor.tool();
        bail!("{name:?} is not registered as reserved");
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .envs(std::env::var_os("HOME").map(|home| ("HOME", home)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log));
    configure_child_process_group(&mut command);
    Ok(command)
}
