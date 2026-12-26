use std::collections::BTreeSet;

use anyhow::Result;
use chrono::Duration;
use serde_json::json;

use super::{Engine, end, mark, threaded};
use crate::config::Config;
use crate::db::projects::runs::{self, Open, TOOL_HASH};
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
        resting: bool,
    ) -> Result<bool> {
        let now = open.case.now;
        if !threaded(run) && self.retag(config, run).await? {
            return Ok(true);
        }
        if run.state == State::Reserved {
            let was_resting = run.evidence["paused_build"] == true;
            let since = run.evidence["unpaused_at"]
                .as_str()
                .and_then(|at| at.parse().ok())
                .unwrap_or(run.reserved_at);
            let waited = !was_resting && now > since + Duration::minutes(IDLE_MINUTES);
            let idle = !resting
                && waited
                && !full
                && runs::free(&self.pool, &config.projects.resources, run).await?;
            if idle != (run.evidence["idle"] == true) || resting != was_resting {
                mark(&self.pool, config, run, |run, now| {
                    if run.state != State::Reserved {
                        return;
                    }
                    run.evidence["idle"] = json!(idle);
                    run.evidence["paused_build"] = json!(resting);
                    if was_resting && !resting {
                        run.evidence["unpaused_at"] = json!(now);
                    }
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

    async fn retag(&self, config: &Config, run: &Run) -> Result<bool> {
        let (_, workspace) = runs::home(&self.pool, run).await?;
        let by = config.workspaces.get(&workspace);
        let tag = by.and_then(|by| runs::tag(by, run));
        let Some(tag) = tag.filter(|tag| run.evidence[TOOL_HASH] != json!(tag)) else {
            return Ok(false);
        };
        if run.state == State::Reserved {
            let why = "도구 등록이 바뀌어 다시 예약합니다.";
            end(&self.pool, config, run, Outcome::NotStarted, why).await?;
        } else if run.agent().is_some_and(|by| by.lane.is_some()) {
            if run.state == State::Unknown {
                return Ok(false);
            }
            mark(&self.pool, config, run, |run, _| run.state = State::Unknown).await?;
        } else {
            mark(&self.pool, config, run, |run, _| {
                run.evidence[TOOL_HASH] = json!(tag)
            })
            .await?;
        }
        Ok(true)
    }

    pub(super) async fn doubt(&self, config: &Config, open: &Open, plan: &Plan) {
        for waiting in &plan.waiting {
            let past = open.case.runs.iter().rev();
            let past = past.filter(|run| run.at(&waiting.stage, &waiting.key));
            let unposted = |run: &&Run| {
                run.executor == Executor::Decision
                    && run.ended(Outcome::Errored)
                    && !super::decision::owner_review(run)
            };
            let posts = past.take_while(unposted).count();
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
