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
use tokio::sync::{Mutex, Notify, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{WHY_LIMIT, end, excused, lane, submit, work};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::Control;
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{
    Definition, Executor, Kind, Outcome, Owner, Run, State, TOOL_INTENT,
};
use crate::services::process::{GroupStop, capture_group_output, configure_child_process_group};
use crate::utils::format::safe_suffix;

const CALL_LIMIT: Duration = Duration::from_secs(10 * 60);
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

pub struct Runner {
    pub pool: PgPool,
    pub node: String,
    pub dir: PathBuf,
    pub api: String,
    pub cancelled: watch::Sender<BTreeSet<Uuid>>,
    pub called: Notify,
    pub launching: Mutex<()>,
}

type Answer = Result<Value, (Outcome, String)>;

fn halted(run: &Run) -> bool {
    excused(run) && run.evidence["cancel"] != true
}

fn dispatched(run: &Run) -> bool {
    run.evidence[TOOL_INTENT] == true || run.started_at.is_some() || run.handle.is_some()
}

fn unknown_effect(run: &Run) -> bool {
    run.agent().is_none()
        && run.evidence[TOOL_INTENT] == true
        && run.started_at.is_none()
        && run.handle.is_none()
}

fn lost() -> Value {
    json!({
        "status": "needs_decision", "started": false,
        "question": "외부 도구에 실행을 요청한 뒤 결과를 받지 못했습니다. \
            실제로 실행됐는지 확인한 뒤 고르세요.",
        "options": [
            {"key": "retry", "label": "다시 실행", "detail": "외부에 남은 효과가 없음을 확인했습니다."},
            {"key": "stop", "label": "중단", "detail": "이 일감을 여기서 멈춥니다."},
        ],
    })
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

pub(super) fn pause_restricted(
    run: &Run,
    definition: Option<&Definition>,
    workspace: Option<&WorkspaceConfig>,
) -> bool {
    match &run.executor {
        Executor::Agent(_) => definition.is_none_or(|by| run.builds(by)),
        Executor::Tool(call) => {
            !workspace.is_some_and(|by| by.pause_safe_tools.contains(&call.tool))
        }
        Executor::Decision => false,
    }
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
        let slept = runs::suspended_ms();
        for (mut run, workspace) in runs::callable(&self.pool, &self.node).await? {
            if run.node_id.as_ref() == Some(&self.node) && run.deadline_at.is_some() {
                super::account_sleep(&self.pool, config, &mut run, slept).await?;
            }
            if run.evidence["cancel"] == true {
                cancelled.insert(run.id);
            }
            let nodes = config.workspaces.get(&workspace).map(|by| &by.nodes);
            let here = nodes.is_some_and(|nodes| nodes.is_empty() || nodes.contains(&self.node));
            let ours = run.node_id.is_some();
            let deferred = run.check_after.is_some() && run.started_at.is_none();
            let begins = !ours || deferred && run.evidence["cancel"] != true;
            let lock = run.batch_id.unwrap_or(run.id);
            if stopped
                || !(ours || here)
                || halted(&run)
                || begins && self.rests(config, &workspace, &run).await?
                || !called.insert(lock)
            {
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

    async fn rests(&self, config: &Config, workspace: &str, run: &Run) -> Result<bool> {
        if !config.projects.paused_build_nodes.contains(&self.node) {
            return Ok(false);
        }
        let definition = if run.agent().is_some() {
            let (definition, _) = runs::home(&self.pool, run).await?;
            Definition::parse(&definition).ok()
        } else {
            None
        };
        Ok(pause_restricted(
            run,
            definition.as_ref(),
            config.workspaces.get(workspace),
        ))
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
                || (run.state == State::Started || run.started_at.is_some()) && run.resource_held
        });
        let mut runs = opened.iter().map(|(_, run)| run);
        let answer = if !whole && runs.all(|run| run.evidence["cancel"] == true) {
            Err((Outcome::Cancelled, "중단했습니다.".to_owned()))
        } else {
            let input = self.input(&opened).await?;
            let by = config.workspaces.get(workspace);
            let unstarted = |(_, run): &&(Open, Run)| {
                run.evidence[TOOL_INTENT] != true && run.started_at.is_none()
            };
            let mut fresh = opened.iter().filter(unstarted);
            let denied =
                by.and_then(|by| fresh.find_map(|(open, run)| verify_landing(by, open, run).err()));
            match denied.map_or_else(
                || command(config, workspace, &opened[0].1, log.try_clone()?),
                |why| Err(anyhow::anyhow!(why)),
            ) {
                Ok(command) => {
                    let launched = self.launch(config, &opened, command, input, whole, &log);
                    let Some(answer) = launched.await? else {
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
        log: &File,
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
        let turn = self.launching.lock().await;
        let mut intent = self.pool.acquire().await?;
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
        sqlx::query("SELECT uid FROM project_items WHERE uid = ANY($1) ORDER BY uid FOR UPDATE")
            .bind(&items)
            .execute(&mut *tx)
            .await?;
        let rows: Vec<(Uuid, String, bool, bool, Value)> = sqlx::query_as(
            "SELECT r.id, p.id, p.control = 'running' AND p.control_epoch = r.control_epoch
                AND i.status <> 'cancelled', COALESCE(p.stop_mode = 'immediate', false), r.evidence
             FROM stage_runs r JOIN project_items i ON r.item_uid = i.uid
             JOIN projects p ON i.project_id = p.id
             WHERE r.id = ANY($1) AND r.node_id = $2 AND r.state <> 'settled'
               AND r.check_after IS NULL ORDER BY r.id",
        )
        .bind(&ids)
        .bind(&self.node)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() != opened.len() {
            return Ok(None);
        }
        let mut unstarted = Vec::new();
        let mut uncertain = Vec::new();
        let mut stale = false;
        let mut uncancelled = false;
        for ((open, run), (id, project, live, immediate, evidence)) in opened.iter().zip(rows) {
            if run.id != id || open.project.id != project {
                return Ok(None);
            }
            if !live && !dispatched(run) {
                unstarted.push(run);
            } else if !live && unknown_effect(run) {
                uncertain.push(run);
            } else {
                stale |= run.evidence != evidence || live != open.admits(run);
                uncancelled |= immediate && evidence["cancel"] != true;
            }
        }
        if stale || !unstarted.is_empty() || !uncertain.is_empty() {
            tx.rollback().await?;
            drop(intent);
            for run in unstarted {
                let why = "도구 시작 전에 중단했습니다.";
                end(&self.pool, config, run, Outcome::Cancelled, why).await?;
            }
            for run in uncertain {
                if let Some(refused) = submit(&self.pool, config, run, &lost()).await? {
                    bail!("{refused}");
                }
            }
            log.unlock()?;
            self.called.notify_one();
            return Ok(None);
        }
        if uncancelled {
            return Ok(None);
        }
        sqlx::query(
            "UPDATE stage_runs SET evidence = evidence || jsonb_build_object($2::text, true)
             WHERE id = ANY($1) AND evidence->$2 IS DISTINCT FROM 'true'",
        )
        .bind(&ids)
        .bind(TOOL_INTENT)
        .execute(&mut *intent)
        .await?;
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Ok(Some(Err((Outcome::Errored, error.to_string())))),
        };
        drop((tx, intent, turn));
        let cancelled = self.cancelled.subscribe();
        let task = tokio::task::spawn_blocking(move || {
            let stopped = || !whole && ids.iter().all(|id| cancelled.borrow().contains(id));
            run_tool(child, stopped)
        });
        Ok(Some(task.await?))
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
            if let Some(metrics) = open.case.spec.input.get("landing_metrics") {
                entry["item"]["landing_metrics"] = metrics.clone();
            }
            entry["resume"] = json!(!run.evidence[TOOL_INTENT].is_null() || dispatched(run));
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
        .envs(
            crate::utils::home_path::env_first_login_identity()
                .into_iter()
                .flatten(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log));
    configure_child_process_group(&mut command);
    Ok(command)
}

fn verify_landing(by: &WorkspaceConfig, open: &Open, run: &Run) -> Result<(), &'static str> {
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
    let declared = open.case.spec.input.get("landing_metrics");
    let Some(declared) = declared.filter(|declared| !declared.is_null()) else {
        return Ok(());
    };
    let listed = declared.as_array().ok_or("landing_metrics_invalid")?;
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
