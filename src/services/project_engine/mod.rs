pub mod agent;
mod cloud;
pub mod decision;
pub mod planner;
pub mod retention;
pub mod rules;
pub(crate) mod tell;
pub mod tool;
mod triage;
pub mod work;

use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::config::Config;
use crate::db::projects::Cause;
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{Outcome, Run};
use crate::domain::provider::ProviderKind;
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::utils::format::safe_prefix;

pub(crate) const ACTOR: &str = "project-engine";
const IDLE_MINUTES: i64 = 10;
const WHY_LIMIT: usize = 1024;

pub type DecisionClose = futures::future::BoxFuture<'static, Result<()>>;

pub type PostGoal =
    for<'a> fn(
        &'a PgPool,
        &'a Config,
        sqlx::PgTransaction<'static>,
        &'a crate::db::projects::Project,
        Value,
    )
        -> futures::future::BoxFuture<'a, Result<(), crate::db::projects::ProjectError>>;

pub enum DecisionConclusion {
    Result(&'static str),
    Unanswered(&'static str),
    Hold(String, u64, crate::domain::pipeline::Ask),
}

pub type ChannelProfiles = fn(std::num::NonZeroU64) -> Option<(ProviderKind, Vec<String>)>;

#[derive(Clone)]
pub struct AgentPorts {
    pub end_turn: fn(u64) -> futures::future::BoxFuture<'static, Result<bool, String>>,
    pub close_session:
        for<'a> fn(&'a str, &'a str) -> futures::future::BoxFuture<'a, Result<Value, String>>,
    pub channel_profiles: ChannelProfiles,
    pub latest_record: fn(&str, &str) -> Option<i64>,
}

#[derive(Clone)]
pub struct Engine {
    pub agent_ports: AgentPorts,
    pub post_goal: PostGoal,
    pub close_decision:
        fn(sqlx::PgTransaction<'static>, uuid::Uuid, DecisionConclusion) -> DecisionClose,
    pub pool: PgPool,
    pub node: String,
    pub bots: Option<Arc<dyn RoutineBotHttpPort>>,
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
    settle(pool, config, run, outcome, why).await?;
    Ok(())
}

async fn settle(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    outcome: Outcome,
    why: &str,
) -> Result<bool> {
    let change = |open: &mut Open| Ok(open.case.end(run.id, outcome, why)?);
    let (changed, _) =
        runs::change(pool, &config.workspaces, run.item_uid, false, ACTOR, change).await?;
    Ok(changed)
}

async fn cancel(pool: &PgPool, config: &Config, run: &Run) -> Result<()> {
    mark(pool, config, run, |run, _| {
        run.evidence["cancel"] = json!(true);
        run.evidence["say"] = json!("중단합니다. 하던 일을 멈추세요.");
        if run.cloud().is_none() {
            run.check_after = None;
        }
    })
    .await
}

async fn submit(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    report: &Value,
) -> Result<Option<String>> {
    let source = runs::Submission::Engine(run);
    use crate::services::git::worktree_resolver::{clean_review, missing_files};
    let missing = |repo, paths| missing_files(config, repo, paths);
    let checks = (clean_review, missing);
    let ws = &config.workspaces;
    match runs::submit(pool, ws, run.id, source, report, ACTOR, checks).await {
        Ok(_) => Ok(None),
        Err(error) if error.cause == Cause::Database || error.context["reason"] == "lane_turn" => {
            Err(error.into())
        }
        Err(error) => {
            let code = error.context.get("reason").and_then(Value::as_str);
            let why = format!("{}: {error}", code.unwrap_or("refused"));
            Ok(Some(safe_prefix(&why, WHY_LIMIT).to_owned()))
        }
    }
}
