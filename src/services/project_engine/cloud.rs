mod adapter;
mod git;

use super::{ACTOR, submit, work};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::Control;
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{Outcome, Run, StopMode, TOOL_INTENT};
use anyhow::Result;
use chrono::Duration;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

pub(super) use adapter::Adapter;

pub(super) fn adapters(config: &Config, node: &str) -> BTreeMap<(String, String), Adapter> {
    let mut found = BTreeMap::new();
    for (workspace, space) in &config.workspaces {
        for name in space.clouds.keys() {
            if let Some(driver) = Adapter::here(space, name, node) {
                found.insert((workspace.clone(), name.clone()), driver);
            }
        }
    }
    found
}

pub(super) async fn claim(
    pool: &PgPool,
    physical: &str,
    config: &Arc<Config>,
    workspace: &str,
    row: &Run,
    driver: Adapter,
) -> Result<Option<BoxFuture<'static, ()>>> {
    let Some(node) = &row.node_id else {
        return Ok(None);
    };
    let until = Instant::now() + std::time::Duration::from_secs(15 * 60);
    let taken = runs::consume_cloud(
        pool,
        &config.workspaces,
        &config.projects.resources,
        row.id,
        node,
    )
    .await;
    let rows = match taken {
        Ok(rows) => rows,
        Err(error)
            if error.context.get("reason").and_then(Value::as_str) == Some("run_not_ready") =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let Some(claim) = rows.into_iter().next() else {
        return Ok(None);
    };
    let (pool, physical, config, workspace) = (
        pool.clone(),
        physical.to_owned(),
        config.clone(),
        workspace.to_owned(),
    );
    Ok(Some(Box::pin(async move {
        let job = Job {
            pool: &pool,
            physical: &physical,
            config: &config,
            workspace: &workspace,
            claim: &claim,
            driver,
            until,
        };
        if job.run().await.is_err() {
            tracing::warn!(run = %claim.id, "cloud state update interrupted; recover after lease");
        }
    })))
}

struct Job<'a> {
    pool: &'a PgPool,
    physical: &'a str,
    config: &'a Config,
    workspace: &'a str,
    claim: &'a Run,
    driver: Adapter,
    until: Instant,
}

fn dispatch(run: &Run) -> bool {
    run.evidence[TOOL_INTENT] == true || run.handle.is_some() || run.started_at.is_some()
}

fn permitted(space: &WorkspaceConfig, open: &Open, run: &Run) -> Option<Value> {
    let by = space.clouds.get(run.cloud()?)?;
    let stage = open.case.definition.stage(&run.stage_id)?;
    work::cloud_request(open, stage, run.agent()?, by, Some(run))
}

fn reference(run: &Run) -> Value {
    json!({"run_id":run.id, "repo":run.evidence["cloud_repo"], "branch":git::branch(run), "handle":run.handle})
}

fn cancelled(open: &Open, run: &Run) -> bool {
    let finishing = open.project.control == Control::Stopping
        && open.project.stop_mode == Some(StopMode::Finish);
    run.evidence["cancel"] == true
        || open.item.over()
        || !(open.admits(run) || finishing && dispatch(run))
}

impl Job<'_> {
    async fn snapshot(&self) -> Result<Option<(Open, Run)>> {
        let open = runs::look(self.pool, &self.config.workspaces, self.claim.id).await?;
        let run = open
            .case
            .runs
            .iter()
            .find(|r| r.holds_cloud_lease(self.claim, open.case.now))
            .cloned();
        Ok(run.map(|run| (open, run)))
    }

    async fn change(&self, edit: impl FnOnce(&mut Run)) -> Result<bool> {
        let apply = |open: &mut Open| {
            let now = open.case.now;
            let Some(run) = open
                .case
                .runs
                .iter_mut()
                .find(|r| r.holds_cloud_lease(self.claim, now))
            else {
                return Ok(false);
            };
            edit(run);
            Ok(true)
        };
        Ok(runs::change(
            self.pool,
            &self.config.workspaces,
            self.claim.item_uid,
            false,
            ACTOR,
            apply,
        )
        .await?
        .0)
    }

    async fn finish(&self, outcome: Outcome, why: &str) -> Result<()> {
        let act = |open: &mut Open| {
            if let Some(run) = open
                .case
                .runs
                .iter()
                .find(|r| r.holds_cloud_lease(self.claim, open.case.now))
            {
                if outcome == Outcome::Cancelled || run.evidence["cancel"] != true {
                    open.case.end(self.claim.id, outcome, why)?;
                }
            }
            Ok(())
        };
        runs::change(
            self.pool,
            &self.config.workspaces,
            self.claim.item_uid,
            false,
            ACTOR,
            act,
        )
        .await?;
        Ok(())
    }

    async fn fallback(&self) -> Result<()> {
        self.change(|run| {
            run.release_cloud_before_start("클라우드에 보낼 수 없어 다른 곳을 골라요.");
        })
        .await?;
        Ok(())
    }

    fn on_this_node(&self) -> bool {
        let live = crate::config::snapshot();
        live.as_deref()
            .unwrap_or(self.config)
            .workspaces
            .get(self.workspace)
            .is_some_and(|space| {
                space.nodes.is_empty() || space.nodes.iter().any(|node| node == self.physical)
            })
    }

    fn same_driver(&self) -> bool {
        let latest = crate::config::snapshot();
        let cfg = latest.as_deref().unwrap_or(self.config);
        self.claim
            .cloud()
            .and_then(|name| cfg.workspaces.get(self.workspace)?.cloud_tool_hash(name))
            .as_deref()
            == Some(self.driver.hash.as_str())
    }

    fn margin(&self, seconds: i64) -> bool {
        self.until
            .saturating_duration_since(Instant::now())
            .as_secs()
            > seconds as u64
    }

    async fn writable(&self) -> Result<bool> {
        Ok(self.on_this_node()
            && self.same_driver()
            && runs::cloud_writable(self.pool, &self.config.workspaces, self.claim).await?)
    }

    async fn wait(&self, handle: Option<Value>, started: bool) -> Result<()> {
        let apply = |open: &mut Open| {
            let Some(run) = open
                .case
                .runs
                .iter()
                .find(|r| r.holds_cloud_lease(self.claim, open.case.now))
            else {
                return Ok(());
            };
            let mut status = json!({"status":"pending","started":started,"check_after_s":if run.evidence["cancel"] == true { 1 } else { 60 }});
            if let Some(handle) = handle {
                status["handle"] = handle;
            }
            open.case.settle(self.claim.id, &status)?;
            Ok(())
        };
        runs::change(
            self.pool,
            &self.config.workspaces,
            self.claim.item_uid,
            false,
            ACTOR,
            apply,
        )
        .await?;
        Ok(())
    }

    async fn stop(&self, run: &Run, timeout: bool) -> Result<()> {
        if !self.on_this_node() || !self.margin(135) {
            return Ok(());
        }
        let stopped = !dispatch(run)
            || self
                .driver
                .call("stop", run.id, reference(run), self.until)
                .await
                .is_ok_and(|answer| answer["stopped"] == true);
        let why = match (timeout, stopped) {
            (true, true) => "클라우드 실행 마감을 넘겨 중단했어요.",
            (true, false) => "클라우드 실행 마감을 넘겼어요. 세션은 아직 돌 수 있어요.",
            (false, true) => "클라우드 실행을 중단했어요.",
            (false, false) => "중단을 요청했어요. 세션은 아직 돌 수 있어요.",
        };
        self.finish(
            if timeout {
                Outcome::Errored
            } else {
                Outcome::Cancelled
            },
            why,
        )
        .await
    }

    async fn starting(&self, open: &Open, run: &Run) -> Result<()> {
        let request = |open: &Open, run: &Run| {
            let space = self.config.workspaces.get(self.workspace)?;
            if open.project.workspace_id != self.workspace {
                return None;
            }
            permitted(space, open, run)
        };
        let Some(task) = request(open, run) else {
            return self.fallback().await;
        };
        if !self.same_driver() {
            return self.fallback().await;
        }
        if !self.writable().await? || !self.margin(335) {
            return Ok(());
        }
        let base = if let Some(base) = run.evidence["cloud_base"].as_str() {
            base.to_owned()
        } else {
            let Ok(base) = git::base(self.config, open, run).await else {
                return self.fallback().await;
            };
            if !self
                .change(|run| {
                    run.evidence["cloud_base"] = json!(base);
                    run.evidence["cloud_repo"] = json!(open.item.repo);
                    run.evidence["cloud_item"] = json!(work::item_branch(&open.item));
                })
                .await?
            {
                return Ok(());
            }
            base
        };
        let Some((opening, current)) = self.snapshot().await? else {
            return Ok(());
        };
        if request(&opening, &current).as_ref() != Some(&task)
            || current.evidence["cloud_repo"] != json!(opening.item.repo)
            || current.evidence["cloud_item"] != json!(work::item_branch(&opening.item))
        {
            return self.fallback().await;
        }
        if !self.writable().await? || !self.margin(235) {
            return Ok(());
        }
        if git::prepare(self.config, &opening, &current, &base)
            .await
            .is_err()
        {
            return self.fallback().await;
        }
        if !self.same_driver() || !self.on_this_node() || !self.margin(135) {
            return Ok(());
        }
        let allow = |open: &Open, run: &Run| {
            request(open, run).as_ref() == Some(&task)
                && run.evidence["cloud_item"] == json!(work::item_branch(&open.item))
        };
        if !runs::begin_cloud(
            self.pool,
            &self.config.workspaces,
            self.claim,
            &base,
            &self.driver.hash,
            allow,
        )
        .await?
        {
            let Some((latest, row)) = self.snapshot().await? else {
                return Ok(());
            };
            if !dispatch(&row) {
                if cancelled(&latest, &row)
                    || crate::db::global_stop::current(self.pool).await?.is_some()
                {
                    return self.stop(&row, false).await;
                }
                if row.deadline_at.is_none_or(|at| at <= latest.case.now) {
                    return self.stop(&row, true).await;
                }
                return self.fallback().await;
            }
            return Ok(());
        }
        let start = json!({"run_id":run.id, "repo":task["repo"], "base":base, "branch":git::branch(run),
            "model":task["model"], "effort":task["effort"], "marker": format!("ADK_CLOUD_RESULT {} <json>",run.id), "task":task});
        let response = self.driver.call("start", run.id, start, self.until).await;
        match response {
            Ok(answer) if answer["status"] == "failed" => {
                self.finish(Outcome::Errored, &adapter::why(&answer)).await
            }
            Ok(answer) if adapter::handle(&answer).is_some() => {
                self.wait(adapter::handle(&answer), true).await
            }
            _ => self.wait(None, false).await,
        }
    }

    async fn commit(&self, open: &Open, run: &Run, base: &str, answer: &Value) -> Result<()> {
        if !self.writable().await? || !self.margin(300) {
            return Ok(());
        }
        let (commit, report) = match git::receive(self.config, open, run, base, answer).await {
            Ok(accepted) => accepted,
            Err(error) => return self.finish(Outcome::Errored, &safe_git(&error)).await,
        };
        let receipt = json!({"commit":commit, "report":report});
        let previous = &run.evidence["cloud_result"];
        if !previous.is_null() && *previous != receipt {
            return self
                .finish(
                    Outcome::Errored,
                    "이미 확인한 클라우드 결과와 달라서 받지 않았어요.",
                )
                .await;
        }
        if !self
            .change(|run| {
                if run.evidence["cancel"] != true && run.evidence["cloud_result"].is_null() {
                    run.evidence["cloud_result"] = receipt;
                }
            })
            .await?
        {
            return Ok(());
        }
        if !self.writable().await? || !self.margin(150) {
            return Ok(());
        }
        let Some((open, run)) = self.snapshot().await? else {
            return Ok(());
        };
        if !self.destination(&open, &run) || !self.writable().await? {
            return Ok(());
        }
        if let Err(error) = git::publish(self.config, &open, &run, base, &commit, self.until).await
        {
            match git::published(self.config, &open, &run, &commit).await {
                Ok(true) => (),
                Ok(false) => return self.finish(Outcome::Errored, &safe_git(&error)).await,
                Err(_) => return Ok(()),
            }
        }
        self.accept(&report).await
    }

    async fn accept(&self, report: &Value) -> Result<()> {
        if self.writable().await?
            && submit(self.pool, self.config, self.claim, report)
                .await?
                .is_some()
            && self.writable().await?
        {
            self.finish(
                Outcome::Errored,
                "검증한 결과를 이 실행에 적용할 수 없어요.",
            )
            .await?;
        }
        Ok(())
    }

    fn destination(&self, open: &Open, run: &Run) -> bool {
        open.project.workspace_id == self.workspace
            && !open.project.private
            && run.evidence["cloud_repo"] == json!(open.item.repo)
            && run.evidence["cloud_item"] == json!(work::item_branch(&open.item))
            && run.evidence["cloud_issue"] == json!(open.item.issue_number)
            && run.evidence["cloud_item_id"] == json!(open.item.id)
            && run.evidence["cloud_project"] == json!(open.project.id)
    }

    async fn checking(&self, open: &Open, run: &Run) -> Result<()> {
        if !self.on_this_node() || !self.margin(145) {
            return Ok(());
        }
        if !self.destination(open, run) {
            return self.stop(run, false).await;
        }
        let receipt = &run.evidence["cloud_result"];
        if let (Some(commit), Some(report)) = (receipt["commit"].as_str(), receipt.get("report")) {
            match git::published(self.config, open, run, commit).await {
                Ok(true) => return self.accept(report).await,
                Ok(false) => (),
                Err(_)
                    if run
                        .deadline_at
                        .is_some_and(|at| open.case.now >= at + Duration::minutes(30)) =>
                {
                    return self
                        .finish(
                            Outcome::Errored,
                            "결과를 올렸는지 일감 브랜치에서 확인할 수 없어요.",
                        )
                        .await;
                }
                Err(_) => return self.wait(None, run.started_at.is_some()).await,
            }
        }
        let response = self
            .driver
            .call("check", run.id, reference(run), self.until)
            .await;
        let Some((fresh, current)) = self.snapshot().await? else {
            return Ok(());
        };
        if cancelled(&fresh, &current)
            || crate::db::global_stop::current(self.pool).await?.is_some()
        {
            return self.stop(&current, false).await;
        }
        let timeout = current.deadline_at.is_none_or(|at| at <= fresh.case.now);
        if let Ok(answer) = response {
            if answer.get("branch").is_some() || answer.get("diff").is_some() {
                let Some(base) = current.evidence["cloud_base"].as_str() else {
                    return self
                        .finish(Outcome::Errored, "클라우드 시작 커밋을 확인할 수 없어요.")
                        .await;
                };
                if self.destination(&fresh, &current) {
                    return self.commit(&fresh, &current, base, &answer).await;
                }
                return self.stop(&current, false).await;
            }
            if answer["status"] == "failed" {
                return self.finish(Outcome::Errored, &adapter::why(&answer)).await;
            }
            let handle = adapter::handle(&answer);
            if !timeout
                && (answer["status"] == "pending" || handle.is_some())
                && (current.handle.is_some() || handle.is_some())
            {
                return self.wait(handle, true).await;
            }
        }
        if timeout {
            return self.stop(&current, true).await;
        }
        if current.handle.is_some() {
            return self.wait(None, true).await;
        }
        self.finish(
            Outcome::Errored,
            "시작한 세션을 실행 번호로 찾지 못했어요. 세션은 아직 돌 수 있어요.",
        )
        .await
    }

    async fn run(&self) -> Result<()> {
        let Some((open, run)) = self.snapshot().await? else {
            return Ok(());
        };
        if dispatch(&run)
            && (run.evidence["cloud_driver"].as_str() != Some(self.driver.hash.as_str())
                || !self.same_driver())
        {
            let kind = if cancelled(&open, &run) {
                Outcome::Cancelled
            } else {
                Outcome::Errored
            };
            return self
                .finish(
                    kind,
                    "도구 설정이 바뀌어 예전 세션을 확인할 수 없어요. 세션은 아직 돌 수 있어요.",
                )
                .await;
        }
        if cancelled(&open, &run)
            || dispatch(&run) && !runs::cloud_allowed(&open, &self.config.workspaces, &run)
            || crate::db::global_stop::current(self.pool).await?.is_some()
        {
            return self.stop(&run, false).await;
        }
        if dispatch(&run) {
            return self.checking(&open, &run).await;
        }
        if run.deadline_at.is_none_or(|at| at <= open.case.now) {
            return self.stop(&run, true).await;
        }
        self.starting(&open, &run).await
    }
}

fn safe_git(error: &anyhow::Error) -> String {
    let text = error.to_string();
    if work::public_cloud_text(&text)
        && text.chars().any(|ch| ('가'..='힣').contains(&ch))
        && !text.chars().any(char::is_control)
    {
        crate::utils::format::safe_prefix(&text, 400).to_owned()
    } else {
        "결과 커밋을 확인하거나 일감 브랜치에 올리지 못했어요.".to_owned()
    }
}
