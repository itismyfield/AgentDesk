use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::{Mutex, Notify, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{WHY_LIMIT, cloud, end, mark, submit, work};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::Control;
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{
    Executor, Kind, Outcome, Run, Stage, State, TOOL_CALLED_AT, TOOL_INTENT,
};
use crate::runtime_layout::remove_file_if_present;
use crate::services::cluster::{machine_resources::strained, node_registry::list_worker_nodes};
use crate::services::process::{GroupStop, capture_group_output, configure_child_process_group};
use crate::utils::format::safe_suffix;

const CALL_LIMIT: Duration = Duration::from_secs(10 * 60);
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
pub(super) const TOOL_MISSING: &str = "tool_missing";
const RECALLED: &str = "recalled";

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
    run.excused() && run.evidence["cancel"] != true
}

fn dispatched(run: &Run) -> bool {
    run.evidence[TOOL_INTENT] == true || run.started_at.is_some() || run.handle.is_some()
}

fn unknown_effect(run: &Run) -> bool {
    run.evidence[TOOL_INTENT] == true && run.started_at.is_none() && run.handle.is_none()
}

fn lost() -> Value {
    json!({
        "status": "needs_decision", "started": false,
        "question": "도구에 실행을 맡긴 뒤 결과를 받지 못했어요. \
            정말로 실행됐는지 확인하고 고르세요.",
        "options": [
            {"key": "retry", "label": "다시 실행", "detail": "실행된 흔적이 없는 것을 확인했어요. 다시 실행해요."},
            {"key": "stop", "label": "중단", "detail": "이 일감을 여기서 멈춰요."},
        ],
    })
}

fn broken(why: impl Into<String>) -> (Outcome, String) {
    (Outcome::Errored, why.into())
}

fn overdue() -> (Outcome, String) {
    broken("10분 안에 답하지 않았습니다.")
}

fn read_answer(path: &Path) -> Result<Value, String> {
    let mut said = Vec::new();
    let file = File::open(path);
    let read = file.and_then(|file| file.take(OUTPUT_LIMIT as u64).read_to_end(&mut said));
    read.map_err(|error| format!("도구의 답을 못 읽음: {error}"))?;
    let answer: Result<Value, _> = serde_json::from_slice(&said);
    let answer = answer.map_err(|error| format!("도구의 답을 못 읽음: {error}"))?;
    let results = answer.get("results").filter(|results| results.is_object());
    let results = results.ok_or("도구의 답에 results가 없습니다.")?;
    Ok(results.clone())
}

fn run_tool(child: Child, path: &Path, stopped: impl Fn() -> bool) -> Answer {
    let output = capture_group_output(child, CALL_LIMIT, 0, stopped);
    let output = output.map_err(|error| broken(error.to_string()))?;
    match output.stop {
        GroupStop::Cancelled => Err((Outcome::Cancelled, "중단했습니다.".to_owned())),
        GroupStop::TimedOut => Err(overdue()),
        GroupStop::Exited if !output.status.success() => {
            Err(broken(format!("도구가 {}로 끝났습니다.", output.status)))
        }
        GroupStop::Exited => read_answer(path).map_err(broken),
    }
}

fn left_answer(path: &Path, run: &Run) -> Option<Result<Answer, String>> {
    let called = run.evidence[TOOL_CALLED_AT].as_str()?;
    let called: DateTime<Utc> = called.parse().ok()?;
    Some(read_answer(path).map(|results| {
        let wrote = std::fs::metadata(path).and_then(|by| by.modified());
        let took = wrote
            .ok()
            .and_then(|at| at.duration_since(called.into()).ok());
        match took.is_some_and(|took| took > CALL_LIMIT) {
            true => Err(overdue()),
            false => Ok(results),
        }
    }))
}

pub(super) fn pause_restricted(run: &Run, workspace: Option<&WorkspaceConfig>) -> bool {
    let safe = |tool: &str| workspace.is_some_and(|by| by.pause_safe_tools.contains(tool));
    run.executor.tool().is_some_and(|tool| !safe(tool))
}

pub async fn node_strained(pool: &PgPool, config: &Config, node: &str) -> Result<bool> {
    let nodes = list_worker_nodes(pool, config.cluster.lease_ttl_secs)
        .await
        .map_err(anyhow::Error::msg)?;
    let matching = |worker: &&Value| worker["instance_id"] == node && worker["status"] == "online";
    Ok(nodes.iter().find(matching).is_some_and(strained))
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
        let callable = runs::callable(&self.pool, &self.node).await?;
        let adapters = cloud::adapters(config, &self.node);
        for (run, workspace) in callable {
            if let Some(name) = run.cloud() {
                if let Some(driver) = adapters.get(&(workspace.clone(), name.to_owned()))
                    && (!stopped || run.state != State::Reserved)
                    && let Some(task) = cloud::claim(
                        &self.pool,
                        &self.node,
                        config,
                        &workspace,
                        &run,
                        driver.clone(),
                    )
                    .await?
                {
                    let runner = self.clone();
                    calls.push(tokio::spawn(async move {
                        task.await;
                        runner.called.notify_one();
                    }));
                }
                continue;
            }
            if run.evidence["cancel"] == true {
                cancelled.insert(run.id);
            }
            let ours = run.node_id.is_some();
            let space = config.workspaces.get(&workspace);
            let file = space
                .filter(|by| by.nodes.is_empty() || by.nodes.contains(&self.node))
                .and_then(|by| by.executable(runs::registered(by, &run)?));
            let here = file
                .as_ref()
                .is_some_and(|path| which::which_in(path, None::<&str>, ".").is_ok());
            let deferred = run.check_after.is_some() && run.started_at.is_none();
            let begins = !ours || deferred && run.evidence["cancel"] != true;
            let lock = run.batch_id.unwrap_or(run.id);
            let rests = begins && self.rests(config, &workspace, &run);
            if !ours && !stopped {
                let missing = file.filter(|_| !here && !rests);
                if let Err(error) = self.note_missing(config, &run, missing).await {
                    tracing::warn!(run = %run.id, %error, "missing project tool not noted");
                }
            }
            if stopped || !(ours || here) || halted(&run) || rests || !called.insert(lock) {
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
        let mut ids: Vec<_> = adapters
            .keys()
            .map(|(_, name)| format!("cloud:{name}"))
            .collect();
        ids.push(self.node.clone());
        let next = sqlx::query_scalar(
            "SELECT MIN(check_after) FROM stage_runs WHERE node_id = ANY($1) AND state <> 'settled' AND (node_id = $2 OR check_after > clock_timestamp())",
        );
        Ok((
            next.bind(&ids)
                .bind(&self.node)
                .fetch_one(&self.pool)
                .await?,
            calls,
        ))
    }

    async fn note_missing(&self, config: &Config, run: &Run, file: Option<PathBuf>) -> Result<()> {
        let why = file.zip(run.executor.tool()).map(|(file, tool)| {
            let file = file.file_name().unwrap_or_default().display();
            format!("실행할 {tool} 도구 파일({file})이 {}에 없어요", self.node)
        });
        let why = json!(why);
        if run.evidence[TOOL_MISSING][&self.node] == why {
            return Ok(());
        }
        mark(&self.pool, config, run, |run, _| {
            if run.node_id.is_none() {
                run.evidence[TOOL_MISSING][&self.node] = why;
            }
        })
        .await
    }

    fn rests(&self, config: &Config, workspace: &str, run: &Run) -> bool {
        config.projects.paused_build_nodes.contains(&self.node)
            && pause_restricted(run, config.workspaces.get(workspace))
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
        let answered = path.with_extension("out");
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
        let whole = opened.iter().any(|(open, run)| {
            open.project.control != Control::Running && unknown_effect(run)
                || run.external_action()
                || (run.state == State::Started || run.started_at.is_some()) && run.resource_held
        });
        let mut runs = opened.iter().map(|(_, run)| run);
        let cancelled = !whole && runs.all(|run| run.evidence["cancel"] == true);
        let left = opened
            .iter()
            .filter(|_| !cancelled)
            .find_map(|(_, run)| Some((run.clone(), left_answer(&answered, run)?)));
        let mut recalled = None;
        let left = match left {
            Some((by, Ok(answer))) => {
                let same = |run: &Run| run.evidence[TOOL_CALLED_AT] == by.evidence[TOOL_CALLED_AT];
                opened.retain(|(_, run)| same(run));
                Some(answer)
            }
            lost => {
                log.set_len(0)?;
                recalled = lost.and_then(|(_, left)| left.err());
                None
            }
        };
        let answer = if let Some(answer) = left {
            answer
        } else if cancelled {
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
                    let record = (&log, answered.as_path(), recalled);
                    let launched = self.launch(config, &opened, command, input, whole, record);
                    let Some(answer) = launched.await? else {
                        return Ok(());
                    };
                    answer
                }
                Err(error) => Err((Outcome::Errored, error.to_string())),
            }
        };
        if answer.is_err() {
            remove_file_if_present(&answered)?;
        }
        let said = std::fs::read(&path).unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let said = safe_suffix(said.trim(), WHY_LIMIT);
        let mut stored = Ok(());
        for (_, run) in &opened {
            let report = match &answer {
                Ok(results) => Ok(results.get(run.id.to_string())),
                Err((outcome, why)) => Err((*outcome, format!("{why} {said}"))),
            };
            stored = stored.and(self.settle(config, run, report).await);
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
        (mut log, answered, recalled): (&File, &Path, Option<String>),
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
                AND i.status <> 'cancelled'
                AND NOT (i.status = 'done' AND COALESCE(i.status_reason ? 'closed', false)),
                COALESCE(p.stop_mode = 'immediate', false), r.evidence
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
        for (open, run) in opened {
            let Some(by) = config.workspaces.get(&open.project.workspace_id) else {
                continue;
            };
            let Some(rules) = run.executor.landing_rules(by) else {
                continue;
            };
            if !dispatched(run)
                && (rules.screen_check || open.case.definition.screen_check.is_some())
            {
                let current = runs::open(&mut tx, run.item_uid, false, &config.workspaces).await?;
                let fresh = current.case.runs.iter().find(|old| old.id == run.id);
                if fresh.is_none_or(|old| old != run || verify_landing(by, &current, old).is_err())
                {
                    return Ok(None);
                }
            }
        }
        remove_file_if_present(answered)?;
        let output = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(answered)?;
        command.stdout(output);
        let called = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
        let mut evidence = json!({TOOL_INTENT: true, TOOL_CALLED_AT: called});
        if let Some(why) = recalled {
            tracing::warn!(runs = ?ids, %why, "project tool left no whole answer");
            writeln!(log, "앞선 호출의 답을 이어받지 못해 다시 부릅니다: {why}")?;
            evidence[RECALLED] = json!(why);
        }
        sqlx::query("UPDATE stage_runs SET evidence = evidence || $2 WHERE id = ANY($1)")
            .bind(&ids)
            .bind(evidence)
            .execute(&mut *intent)
            .await?;
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Ok(Some(Err((Outcome::Errored, error.to_string())))),
        };
        drop((tx, intent, turn));
        let cancelled = self.cancelled.subscribe();
        let answered = answered.to_owned();
        let task = tokio::task::spawn_blocking(move || {
            let stopped = || !whole && ids.iter().all(|id| cancelled.borrow().contains(id));
            run_tool(child, &answered, stopped)
        });
        Ok(Some(task.await?))
    }

    async fn input(&self, opened: &[(Open, Run)]) -> Result<Value> {
        let mut entries = Vec::new();
        for (open, run) in opened {
            let mut entry = work::entry(open, run, &self.api);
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
        let Executor::Tool(call) = &opened[0].1.executor else {
            bail!("only a tool is called");
        };
        Ok(json!({"tool": call.tool, "with": call.with, "runs": entries}))
    }

    async fn settle(
        &self,
        config: &Config,
        run: &Run,
        report: Result<Option<&Value>, (Outcome, String)>,
    ) -> Result<()> {
        let why = match report {
            Err((outcome, why)) => return end(&self.pool, config, run, outcome, &why).await,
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
        .stderr(Stdio::from(log));
    configure_child_process_group(&mut command);
    Ok(command)
}

fn verify_landing(by: &WorkspaceConfig, open: &Open, run: &Run) -> Result<(), String> {
    let Some(rules) = run.executor.landing_rules(by) else {
        return Ok(());
    };
    if rules.screen_check || open.case.definition.screen_check.is_some() {
        if open.case.definition.screen_check.is_none() {
            return Err("screen_gate_missing".to_owned());
        }
        let repo = open.item.repo.as_deref().ok_or("screen_gate_missing")?;
        let proofs = open
            .case
            .screen_gate_proofs(run, rules, repo)
            .ok_or("screen_gate_not_passed")?;
        for id in proofs {
            let proof = open
                .case
                .runs
                .iter()
                .find(|proof| proof.id == id)
                .ok_or("screen_gate_not_passed")?;
            if proof.node_id.is_none()
                || proof.executor.tool().map(String::as_str) != Some(rules.verifier.as_str())
                || runs::registered(by, proof).is_none()
            {
                return Err("screen_gate_not_passed".to_owned());
            }
        }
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
        return Err("landing_metrics_invalid".to_owned());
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
        return Err("landing_measurement_target_missing".to_owned());
    }
    let target = |id: &str| open.case.definition.stage(id).and_then(Stage::judges);
    let proof = open
        .case
        .runs
        .iter()
        .filter(|proof| {
            proof.item_uid == run.item_uid
                && proof.pipeline_revision_id == run.pipeline_revision_id
                && proof.node_id.is_some()
                && matches!(&proof.executor, Executor::Tool(call) if call.tool == rules.verifier)
                && target(&proof.stage_id) == Some(stage)
                && refs
                    .iter()
                    .all(|reference| proof.input.refs.contains(*reference))
        })
        .max_by_key(|proof| (proof.reserved_at, proof.attempt, proof.id))
        .ok_or("landing_measurement_missing")?;
    if proof.kind != Kind::Work
        || proof.open()
        || !proof.ended(Outcome::Passed)
        || proof.input.candidates.len() != 1
        || proof.revoked_at.is_some()
        || runs::registered(by, proof).is_none()
    {
        return Err("landing_verifier_not_passed".to_owned());
    }
    let report = proof
        .verdict
        .as_ref()
        .ok_or("landing_measurement_missing")?;
    if report.passing != proof.input.candidates {
        return Err("landing_verifier_not_passed".to_owned());
    }
    validate_measurements(&report.report["measures"], &metrics)
}

fn validate_measurements(measures: &Value, metrics: &BTreeSet<&str>) -> Result<(), String> {
    if measures["production_scale"] != true
        || !measures["workload_size"]
            .as_u64()
            .is_some_and(|size| size > 0)
    {
        return Err("landing_production_scale_missing".to_owned());
    }
    for name in metrics {
        let pair = &measures["before_after"][*name];
        for field in ["before", "after"] {
            if !pair[field].as_f64().is_some_and(f64::is_finite) {
                return Err(format!("landing_numbers_missing: {name}.{field}"));
            }
        }
    }
    Ok(())
}
