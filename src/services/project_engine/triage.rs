use std::collections::BTreeSet;

use anyhow::Result;
use chrono::Duration;
use serde_json::json;

use super::{Engine, end, mark, threaded};
use crate::config::Config;
use crate::db::projects::runs::{Open, TOOL_HASH};
use crate::domain::pipeline::{Executor, Kind, Outcome, Plan, Run, State};

const IDLE_MINUTES: i64 = 10;
const POSTS_BEFORE_ALERT: usize = 3;

impl Engine {
    pub(super) async fn watch(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        offline: &BTreeSet<String>,
        full: bool,
    ) -> Result<bool> {
        let now = open.case.now;
        if !threaded(run) && self.retag(config, open, run).await? {
            return Ok(true);
        }
        let waited = now > run.reserved_at + Duration::minutes(IDLE_MINUTES);
        let limit = run
            .resource
            .as_ref()
            .and_then(|name| config.projects.resources.get(name));
        if run.state == State::Reserved {
            let queued = full && threaded(run) || !self.free(run, limit).await?;
            let idle = waited && !queued;
            if idle != (run.evidence["idle"] == true) {
                mark(&self.pool, config, run, |run, _| {
                    run.evidence["idle"] = json!(idle)
                })
                .await?;
            }
            return Ok(false);
        }
        let lost = run
            .node_id
            .as_ref()
            .is_some_and(|node| offline.contains(node));
        if lost && run.state != State::Unknown {
            mark(&self.pool, config, run, |run, _| run.state = State::Unknown).await?;
            return Ok(true);
        }
        if run.flagged() || run.deadline_at.is_none_or(|at| now <= at) {
            return Ok(false);
        }
        let stage = open.case.definition.stage(&run.stage_id);
        let minutes = stage.and_then(|stage| stage.timeout_min).unwrap_or(1);
        let why = format!("정한 시간 {minutes}분을 넘겼습니다.");
        if run.kind == Kind::Triage {
            end(&self.pool, config, run, Outcome::Errored, &why).await?;
            return Ok(true);
        }
        mark(&self.pool, config, run, |run, now| {
            run.evidence["exception"] = json!(why);
            run.deadline_at = Some(now + Duration::minutes(minutes.into()));
        })
        .await?;
        Ok(true)
    }

    async fn retag(&self, config: &Config, open: &Open, run: &Run) -> Result<bool> {
        let name = match &run.executor {
            Executor::Tool(call) => Some(&call.tool),
            _ => run.agent().and_then(|by| by.lane.as_ref()),
        };
        let workspace = config.workspaces.get(&open.project.workspace_id);
        let tag = workspace
            .zip(name)
            .and_then(|(by, name)| by.tool_hash(name));
        let Some(tag) = tag.filter(|tag| run.evidence[TOOL_HASH] != json!(tag)) else {
            return Ok(false);
        };
        if run.state == State::Reserved {
            let why = "도구 등록이 바뀌어 다시 예약합니다.";
            end(&self.pool, config, run, Outcome::NotStarted, why).await?;
        } else {
            mark(&self.pool, config, run, |run, _| {
                run.evidence[TOOL_HASH] = json!(tag)
            })
            .await?;
        }
        Ok(true)
    }

    async fn free(&self, run: &Run, limit: Option<&u32>) -> Result<bool> {
        let Some(limit) = limit else {
            return Ok(true);
        };
        let held: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT COALESCE(batch_id, id)) FROM stage_runs
             WHERE resource = $1 AND resource_held",
        )
        .bind(&run.resource)
        .fetch_one(&self.pool)
        .await?;
        Ok(held < i64::from(*limit))
    }

    pub(super) async fn doubt(&self, config: &Config, open: &Open, plan: &Plan) {
        for waiting in &plan.waiting {
            let mut past = open.case.runs.iter().rev();
            let mut past = past
                .by_ref()
                .filter(|run| run.at(&waiting.stage, &waiting.key));
            let unposted =
                |run: &&Run| run.executor == Executor::Decision && run.ended(Outcome::Errored);
            let posts = past.by_ref().take_while(unposted).count();
            let (about, text) = match waiting.reason {
                "stuck" => ("stuck", "끝나지 않은 일감에 남은 일이 없습니다."),
                "retry_after" if posts >= POSTS_BEFORE_ALERT => {
                    ("unposted", "결정 글을 올리지 못하고 있습니다.")
                }
                _ => continue,
            };
            self.alert(config, open, about, text).await;
        }
    }
}
