use std::collections::BTreeSet;

use anyhow::Result;
use chrono::Duration;
use serde_json::json;

use super::{Engine, end, mark};
use crate::config::Config;
use crate::db::projects::runs::{self, Open, TOOL_HASH};
use crate::db::projects::session_seat::keep_stage_place;
use crate::domain::pipeline::{Kind, NODE_STRAINED, Outcome, Run, State, TOOL_INTENT};

pub(super) struct Held {
    pub full: bool,
    pub resting: bool,
    pub strained: bool,
}

impl Engine {
    pub(super) async fn watch_cloud(&self, config: &Config, open: &Open, run: &Run) -> Result<()> {
        let overdue = |run: &Run, now| {
            run.deadline_at
                .is_some_and(|at| now >= at + Duration::minutes(30))
                && !run.cloud_leased(now)
        };
        let reserved_cancelled =
            |run: &Run| run.state == State::Reserved && run.evidence["cancel"] == true;
        let abandoned = |run: &Run, now| {
            let since = run.evidence["cloud_assigned_at"]
                .as_str()
                .and_then(|at| at.parse::<chrono::DateTime<chrono::Utc>>().ok())
                .unwrap_or(run.reserved_at);
            run.state == State::Consumed
                && run.handle.is_none()
                && run.started_at.is_none()
                && run.evidence[TOOL_INTENT] != true
                && !run.cloud_leased(now)
                && now >= since + Duration::minutes(super::IDLE_MINUTES)
        };
        if !reserved_cancelled(run)
            && !overdue(run, open.case.now)
            && !abandoned(run, open.case.now)
        {
            return Ok(());
        }
        runs::change(
            &self.pool,
            &config.workspaces,
            run.item_uid,
            false,
            super::ACTOR,
            |latest| {
                let now = latest.case.now;
                let Some(current) = latest.case.runs.iter_mut().find(|current| {
                    current.id == run.id
                        && current.open()
                        && current.node_id == run.node_id
                        && current.cloud().is_some()
                }) else {
                    return Ok(());
                };
                let cancelled = current.evidence["cancel"] == true;
                if abandoned(current, now)
                    && !cancelled
                    && latest.project.control == crate::db::projects::Control::Running
                    && !latest.item.over()
                {
                    current.release_cloud_before_start(
                        "클라우드 실행을 시작할 컴퓨터가 없어 다시 배정합니다.",
                    );
                    return Ok(());
                }
                let (outcome, why) =
                    if reserved_cancelled(current) || abandoned(current, now) && cancelled {
                        (Outcome::Cancelled, "시작하기 전에 중단했습니다.")
                    } else if overdue(current, now) {
                        let outcome = if cancelled {
                            Outcome::Cancelled
                        } else {
                            Outcome::Errored
                        };
                        (
                            outcome,
                            "클라우드 실행을 확인할 수 없어요. 세션은 아직 돌 수 있어요.",
                        )
                    } else {
                        return Ok(());
                    };
                latest.case.end(run.id, outcome, why)?;
                Ok(())
            },
        )
        .await?;
        Ok(())
    }

    pub(super) async fn watch(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        offline: &BTreeSet<String>,
        held: &Held,
    ) -> Result<bool> {
        let now = open.case.now;
        let (resting, strained) = (held.resting, held.strained);
        let full = held.full || strained;
        if run.agent().is_none() && self.retag(config, run).await? {
            return Ok(true);
        }
        if run.state == State::Reserved {
            let was_strained = run.evidence[NODE_STRAINED] == true;
            let was_resting = run.evidence["paused_build"] == true;
            let since = run.evidence["unpaused_at"]
                .as_str()
                .and_then(|at| at.parse().ok())
                .unwrap_or(run.reserved_at);
            let waited = !was_resting && now > since + Duration::minutes(super::IDLE_MINUTES);
            let waiting = if run.resource_held
                || runs::free(&self.pool, &config.projects.resources, run.into()).await?
            {
                None
            } else {
                run.resource.as_deref()
            };
            let was_waiting = run.waiting_resource();
            let idle =
                waiting.is_none() && !resting && waited && (run.evidence["idle"] == true || !full);
            if waiting != was_waiting
                || idle != (run.evidence["idle"] == true)
                || resting != was_resting
                || strained != was_strained
            {
                mark(&self.pool, config, run, |run, now| {
                    if run.state != State::Reserved {
                        return;
                    }
                    run.evidence["idle"] = json!(idle);
                    run.evidence["paused_build"] = json!(resting);
                    run.evidence[NODE_STRAINED] = json!(strained);
                    if let Some(name) = waiting {
                        run.evidence["waiting_resource"] = json!(name);
                        if run.agent().is_some() {
                            run.node_id = None;
                        }
                    } else if let Some(fields) = run.evidence.as_object_mut() {
                        fields.remove("waiting_resource");
                    }
                    if was_resting && !resting {
                        run.evidence["unpaused_at"] = json!(now);
                    }
                })
                .await?;
            }
            if waiting.is_some() && !resting && !full {
                keep_stage_place(&self.pool, run.id).await?;
            }
            return Ok(
                (waiting.is_some() || was_waiting.is_some()) && run.evidence["cancel"] != true
            );
        }
        let lost = run
            .node_id
            .as_ref()
            .is_some_and(|node| offline.contains(node));
        if lost {
            if run.state != State::Unknown {
                mark(&self.pool, config, run, |run, _| run.state = State::Unknown).await?;
            }
            return Ok(true);
        }
        let paused = run
            .node_id
            .as_deref()
            .is_some_and(|node| config.projects.paused_build_nodes.contains(node))
            && super::tool::pause_restricted(run, open.workspace());
        if run.state == State::Consumed
            && run.agent().is_none()
            && run.started_at.is_none()
            && !run.resource_held
            && run.resource.is_some()
            && run.check_after.is_some_and(|at| at <= now)
            && open.project.control == crate::db::projects::Control::Running
            && run.control_epoch == open.project.control_epoch
            && run.evidence["cancel"] != true
            && !full
            && !paused
            && !runs::free(&self.pool, &config.projects.resources, run.into()).await?
        {
            keep_stage_place(&self.pool, run.id).await?;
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
        } else {
            mark(&self.pool, config, run, |run, _| {
                run.evidence[TOOL_HASH] = json!(tag)
            })
            .await?;
        }
        Ok(true)
    }
}
