mod agent;
mod decision;
mod landing;
mod lane;
pub mod planner;
pub mod retention;
pub mod tool;
mod triage;
pub mod work;

use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;
use crate::db::projects::Cause;
use crate::db::projects::runs::{self, Open};
use crate::domain::decision_options::AskOption;
use crate::domain::pipeline::{Executor, Outcome, Owner, Run, State};
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::utils::format::safe_prefix;

const ACTOR: &str = "project-engine";
const WHY_LIMIT: usize = 1024;

pub struct Engine {
    pub pool: PgPool,
    pub bots: Option<Arc<dyn RoutineBotHttpPort>>,
    pub post: PostDecision,
}

pub struct Question {
    pub run_id: Uuid,
    pub agent_id: String,
    pub channel_id: u64,
    pub title: String,
    pub context: String,
    pub options: Vec<AskOption>,
    pub images: Vec<(String, Vec<u8>)>,
}

pub type PostDecision =
    Box<dyn Fn(Question) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

fn excused(run: &Run) -> bool {
    let report = run
        .verdict
        .as_ref()
        .map(|verdict| &verdict.report["status"]);
    run.flagged() && report.is_some_and(|status| status == "exception")
}

fn working(run: &Run) -> bool {
    let called = run.check_after.is_none() || run.resource_held && run.agent().is_some();
    let ours = run.owner == Owner::Server && run.executor != Executor::Decision;
    ours && run.open() && run.state != State::Unknown && called && !excused(run)
}

fn threaded(run: &Run) -> bool {
    run.agent().is_some_and(|by| by.lane.is_none())
}

async fn mark(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    edit: impl FnOnce(&mut Run, DateTime<Utc>),
) -> Result<()> {
    let change = |open: &mut Open| {
        let now = open.case.now;
        let mut runs = open.case.runs.iter_mut();
        if let Some(run) = runs.find(|by| by.id == run.id && by.open()) {
            edit(run, now);
        }
        Ok(())
    };
    runs::change(pool, &config.workspaces, run.item_uid, false, ACTOR, change).await?;
    Ok(())
}

async fn end(pool: &PgPool, config: &Config, run: &Run, outcome: Outcome, why: &str) -> Result<()> {
    let change = |open: &mut Open| Ok(open.case.end(run.id, outcome, why)?);
    runs::change(pool, &config.workspaces, run.item_uid, false, ACTOR, change).await?;
    Ok(())
}

async fn cancel(pool: &PgPool, config: &Config, run: &Run) -> Result<()> {
    mark(pool, config, run, |run, _| {
        run.evidence["cancel"] = json!(true);
        run.evidence["say"] = json!("중단합니다. 하던 일을 멈추세요.");
        run.check_after = None;
    })
    .await
}

async fn submit(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    report: &Value,
) -> Result<Option<String>> {
    let token = run.evidence["token"].as_str();
    match runs::submit(pool, &config.workspaces, run.id, token, report, ACTOR).await {
        Ok(_) => Ok(None),
        Err(error) if error.cause == Cause::Database => Err(error.into()),
        Err(error) => {
            let code = error.context.get("reason").and_then(Value::as_str);
            let why = format!("{}: {error}", code.unwrap_or("refused"));
            Ok(Some(safe_prefix(&why, WHY_LIMIT).to_owned()))
        }
    }
}
