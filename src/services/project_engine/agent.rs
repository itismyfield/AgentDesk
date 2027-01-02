use anyhow::{Context, Error as AnyError, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{ChannelProfiles, Engine, end, mark, work};
use crate::config::Config;
use crate::db::dispatched_sessions::hosted_execution::thread_unoccupied;
use crate::db::projects::Control;
use crate::db::projects::runs::{self, Open};
use crate::db::turns;
use crate::domain::pipeline::{
    Candidate, Executor, Kind, Outcome, Run, Stage, State, WaitReason as W,
};
use crate::services::agy_acp::{MISSING_ADAPTER, NODE_REQUIRED, RESTRICTED_TOOLS, login_required};
use crate::services::git::{ProjectRepo, project_repo, worktree_resolver::usable_place};
use crate::services::org_schema::{project_account, project_setup_failure};
use crate::services::platform::lasting_node_name;
use crate::services::provider_usage::snapshots::project_reset;
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineInputClaim, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartRequest, forward_receipt,
};
use crate::services::routines::provider_choice::{
    AgentProviderChannels, ProviderChoice, channel_snowflake,
};
use crate::services::session_host::thread_host;
use crate::services::tui_o::{
    channel_policy::Adoption, cutover, ownership::execution, writer::host,
};
use crate::services::turn_orchestrator::HeadlessTurnStartError;

pub const THREADS: &str = "threads";
const START_MINUTES: i64 = 10;
const NO_SEAT: &str = "배정할 컴퓨터에서 이 스레드를 실행할 수 없다";
const THREAD_BUSY: &str = "다른 실행이 이 스레드를 사용하고 있습니다.";
const WRONG_THREAD: &str = "스레드의 담당 컴퓨터나 작업 공간이 배정과 다릅니다.";
const CHECK_OWNER: &str = "스레드의 실행 권한을 확인하지 못했습니다.";

fn origin(run: &Run) -> String {
    match run.evidence["turn"].as_u64().unwrap_or_default() {
        0 => format!("project-run:{}", run.id),
        turn => format!("project-run:{}:{turn}", run.id),
    }
}

pub fn project_input(inputs: &[String]) -> Option<(uuid::Uuid, &str)> {
    let [input] = inputs else { return None };
    let id = input.strip_prefix("project-run:")?.split(':').next()?;
    Some((id.parse().ok()?, input))
}

fn lane_pending<'a>(e: &'a Value, consumed: &[String]) -> Vec<&'a str> {
    e["lane_inputs"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| !consumed.contains(id))
        .filter_map(|(_, text)| text.as_str())
        .collect()
}

pub(super) fn thread_of(run: &Run) -> Option<u64> {
    run.evidence["thread_id"].as_str()?.parse().ok()
}

fn matching_thread<'a>(open: &'a Open, run: &'a Run, by: &Candidate) -> Option<&'a Run> {
    if thread_of(run).is_some() {
        return Some(run);
    }
    if open.case.spec.input.get("lane").is_some() {
        return None;
    }
    let mine = |old: &&Run| {
        let watched = (old.kind == Kind::Triage) == (run.kind == Kind::Triage);
        let same = old.agent().is_some_and(|other| {
            other.subject() == by.subject() && other.model == by.model && other.effort == by.effort
        });
        old.beside(run)
            && watched
            && same
            && old.node_id.as_deref().unwrap_or(THREADS)
                == run.node_id.as_deref().unwrap_or(THREADS)
    };
    open.case
        .runs
        .iter()
        .rev()
        .filter(mine)
        .find(|old| thread_of(old).is_some())
}

pub async fn local_receipt(pool: &PgPool, run: &Run, bot: &dyn RoutineBotHttpPort) -> Result<bool> {
    let provider = &run.agent().context("project agent")?.provider;
    let thread = thread_of(run).context("project thread")?;
    bot.previous_input(pool, provider, thread, &origin(run))
        .await
}

pub(super) fn postponed(run: &Run) -> bool {
    run.check_after.is_some()
        && run.evidence["turn_id"].is_null()
        && run.evidence["recheck_at"].is_string()
}

pub(super) fn overdue(open: &Open, run: &Run) -> bool {
    open.admits(run)
        && run.state == State::Started
        && run.evidence["cancel"] != true
        && (!run.evidence["turn_id"].is_null() || postponed(run))
        && run
            .check_after
            .is_some_and(|at| open.case.now >= at + Duration::minutes(5))
}

pub async fn parent_of<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    agent: &str,
    by: Option<&str>,
) -> Result<(String, u64)> {
    let channels = AgentProviderChannels::load(pool, agent).await?;
    registered_parent(&channels, agent, by)
}

#[derive(Clone, PartialEq)]
pub struct OwnerRoute(pub String, pub u64, pub Option<u64>);

impl OwnerRoute {
    pub fn target(&self) -> u64 {
        self.2.unwrap_or(self.1)
    }

    pub fn recipient(&self, who: &str) -> Value {
        json!([who, self.0, self.target()])
    }
}

pub async fn owner_route<'e>(
    db: impl sqlx::PgExecutor<'e>,
    who: &str,
    project: Option<&crate::db::projects::Project>,
    second: Option<&str>,
) -> Result<OwnerRoute> {
    let selected = project
        .filter(|_| second.is_none())
        .and_then(|p| Some((p.owner_channel_id.as_deref()?, p.owner_parent_id.as_deref())));
    let Some((id, parent)) = selected else {
        let (provider, channel) = parent_of(db, who, second).await?;
        return Ok(OwnerRoute(provider, channel, None));
    };
    let channel = channel_snowflake(parent.unwrap_or(id)).context("담당 채널이 없어요")?;
    let thread = parent
        .map(|_| channel_snowflake(id).context("담당 스레드가 없어요"))
        .transpose()?;
    let channels = AgentProviderChannels::load(db, who).await?;
    let (provider, _) = channels
        .registered_parent(channel, None)
        .context("담당의 채널이 아니에요")?;
    Ok(OwnerRoute(provider.as_str().to_owned(), channel, thread))
}

pub fn registered_parent(
    channels: &AgentProviderChannels,
    agent: &str,
    by: Option<&str>,
) -> Result<(String, u64)> {
    let choice = ProviderChoice {
        provider: by.map(str::to_owned),
        ..ProviderChoice::default()
    };
    let route = channels.route(agent, &choice)?;
    let parent = channel_snowflake(&route.channel).context("담당 채널이 없어요")?;
    let (owner, _) = channels
        .registered_parent(parent, Some(&route.provider))
        .context("담당 채널이 없어요")?;
    anyhow::ensure!(owner == route.provider, "이 AI의 채널이 아니에요");
    Ok((owner.as_str().to_owned(), parent))
}

fn channel_limit(
    read: ChannelProfiles,
    parent: u64,
    provider: &str,
    danger: u64,
    now: i64,
) -> Option<i64> {
    use crate::services::provider_usage::auth_profiles::profile_reset;
    let configured = read(parent.try_into().ok()?);
    let Some((_, profiles)) = configured.filter(|(kind, _)| kind.as_str() == provider) else {
        return profile_reset(provider, "default", danger, now);
    };
    let reset = |id: &String| profile_reset(provider, id, danger, now);
    profiles.iter().map(reset).min().flatten()
}

pub(super) fn worktree_dir(open: &Open, node: &str) -> Option<String> {
    let node = lasting_node_name(node);
    let kept = open.case.runs.iter().rev().find_map(|run| {
        let evidence = &run.evidence;
        evidence["cwd"].as_str()?;
        match evidence["cwd_node"].as_str() {
            None => Some(None),
            Some(at) => (at == node).then(|| evidence["worktree_dir"].as_str()),
        }
    });
    let chosen = || open.workspace()?.worktree_dirs.get(&node);
    match kept {
        Some(dir) => dir.map(str::to_owned),
        None => chosen().cloned(),
    }
}

async fn workspace(
    open: &Open,
    run: &Run,
    stage: &Stage,
    repo: ProjectRepo,
    place: Option<String>,
) -> Result<(String, Option<String>)> {
    use crate::services::git::worktree_resolver::project_tree;
    let lane = open.case.spec.input.get("lane");
    let writes = lane.map_or_else(|| stage.commits(), |l| l["role"] != "review");
    let branch = writes.then(|| work::item_branch(&open.item));
    let name = format!("project-{}", run.item_uid);
    let (name, base) = match (stage.judges(), lane) {
        (Some(target), _) => {
            let base = run.review_commit(target).context("review commit")?;
            (format!("{name}-review-{}", stage.id), Some(base))
        }
        (None, Some(lane)) => (name, lane["head"].as_str()),
        (None, None) => (name, work::base(&open.case, run)),
    };
    let base = base.map(str::to_owned);
    let source = if base.is_some() {
        "기준 커밋"
    } else {
        "main"
    };
    let (path, conflict) = tokio::task::spawn_blocking(move || {
        let place = place.as_deref().map(std::path::Path::new);
        project_tree(repo, &name, branch.as_deref(), base.as_deref(), place)
    })
    .await??;
    let notice = conflict.map(|by| {
        format!(
            "이 가지는 {source}({})과 아래 파일에서 충돌합니다. 먼저 그 커밋을 합치고 충돌을 풀어 커밋한 뒤 맡은 일을 이어 가세요.\n{}",
            by.revision,
            by.files.join("\n")
        )
    });
    Ok((path, notice))
}

async fn opened(
    target: &RoutineInputTarget,
    parent: u64,
    known: Option<u64>,
    name: &str,
    lane: bool,
) -> Result<u64> {
    if let Some(known) = known {
        if (target.set_archived)(known, false).await? {
            return Ok(known);
        }
        anyhow::ensure!(!lane, "레인 스레드를 다시 열 수 없습니다.");
    }
    target.open_thread(parent, name).await
}

async fn claim_thread(
    pool: &PgPool,
    run: &Run,
    node: &str,
    (agent, provider): (&str, &str),
    (thread, parent): (u64, u64),
) -> Result<Option<i64>> {
    use crate::services::cluster::intake_router_hook::owner_record::{
        AcquireOutcome, OwnerIdentity, acquire_owner_in_tx, custody,
    };
    let boot = cutover::boot_snapshot().context(NO_SEAT)?;
    anyhow::ensure!(
        boot.configured_id() == Some(node) && !boot.configured_binding(thread),
        NO_SEAT
    );
    let id = OwnerIdentity::new(provider, &thread.to_string());
    let mut tx = pool.begin().await.context(CHECK_OWNER)?;
    sqlx::query(
        "SELECT r.id FROM projects p JOIN project_items i ON i.project_id=p.id
         JOIN stage_runs r ON r.item_uid=i.uid
         WHERE r.id=$1 AND r.node_id=$2 AND r.control_epoch=$3 AND p.control_epoch=$3
           AND p.control='running' AND r.state IN ('consumed','started')
           AND r.evidence->>'thread_id'=$4 AND r.evidence ? 'parent' AND r.evidence->'cancel' IS DISTINCT FROM 'true'
           AND r.evidence->'released' IS DISTINCT FROM 'true'
           AND r.evidence->>'turn_id' IS NULL AND r.evidence->>'turn' IS NOT DISTINCT FROM $5
         FOR SHARE OF p,i FOR UPDATE OF r",
    )
    .bind(run.id)
    .bind(node)
    .bind(run.control_epoch)
    .bind(id.raw_channel_id())
    .bind(run.evidence["turn"].as_u64().map(|turn| turn.to_string()))
    .fetch_optional(&mut *tx)
    .await.context(CHECK_OWNER)?
    .context("단계의 배정이나 실행 상태가 바뀌었습니다.")?;
    custody::lock(&mut tx, &id).await.context(CHECK_OWNER)?;
    let session = runs::thread_session(&mut *tx, (thread, parent), (agent, provider))
        .await
        .context(WRONG_THREAD)?;
    anyhow::ensure!(session.is_some_and(|s| s.node_id == node), WRONG_THREAD);
    crate::db::dispatched_sessions::hosted_execution::external::lock_thread_claim(
        &mut tx,
        id.raw_channel_id(),
    )
    .await
    .context(CHECK_OWNER)?;
    let previous = sqlx::query_as::<_, (i64, Option<uuid::Uuid>, bool)>(
        "SELECT o.generation, o.project_run_id, project_thread_has_input(o)
             OR EXISTS (SELECT FROM intake_outbox d WHERE d.provider=o.provider
                        AND d.channel_id=o.raw_channel_id AND d.routing_state='held')
         FROM intake_session_owners o JOIN stage_runs r ON r.id=COALESCE(o.project_run_id,o.project_handoff_id)
         WHERE o.provider=$1 AND o.raw_channel_id=$2 AND o.owner_instance_id=$3
           AND o.status='active' AND o.routing_cleanup IS NULL
           AND r.item_uid=$4 AND r.node_id=$3 AND r.evidence->>'thread_id'=$2
           AND r.evidence->>'parent'=$5 AND r.executor->>'provider'=$1 AND r.executor->>'agent'=$6
         FOR UPDATE OF o",
    )
    .bind(provider).bind(id.raw_channel_id()).bind(node).bind(run.item_uid).bind(parent.to_string()).bind(agent)
    .fetch_optional(&mut *tx).await.context(CHECK_OWNER)?;
    if let Some((generation, owner, waiting)) = previous
        && owner != Some(run.id)
    {
        if owner.is_some()
            || waiting
            || !thread_unoccupied(&mut *tx, thread, provider, Some(agent))
                .await
                .context(CHECK_OWNER)?
        {
            return Ok(None);
        }
        sqlx::query("UPDATE intake_session_owners SET status='released',updated_at=now()
            WHERE provider=$1 AND raw_channel_id=$2 AND generation=$3 AND project_handoff_id IS NOT NULL")
            .bind(provider).bind(id.raw_channel_id()).bind(generation)
            .execute(&mut *tx).await.context(CHECK_OWNER)?;
    }
    let acquired = match acquire_owner_in_tx(&mut tx, &id, node)
        .await
        .context(CHECK_OWNER)?
    {
        AcquireOutcome::AcquiredLocal { generation } => Some(generation),
        AcquireOutcome::Blocked { reason } if reason == "external_owned" => {
            anyhow::bail!("외부 세션이 이 스레드를 사용하고 있습니다.")
        }
        AcquireOutcome::Blocked { .. } => None,
    };
    let generation = sqlx::query_scalar::<_, i64>(
        "UPDATE intake_session_owners SET project_run_id=$1, project_origin_id=$6
         WHERE provider=$2 AND raw_channel_id=$3 AND owner_instance_id=$4 AND status='active'
           AND routing_cleanup IS NULL AND (generation=$5 OR project_run_id=$1)
           AND NOT EXISTS (SELECT FROM intake_session_owners WHERE raw_channel_id=$3
                           AND provider<>$2 AND status='active')
         RETURNING generation",
    )
    .bind(run.id)
    .bind(provider)
    .bind(id.raw_channel_id())
    .bind(node)
    .bind(acquired)
    .bind(origin(run))
    .fetch_optional(&mut *tx)
    .await
    .context(CHECK_OWNER)?
    .context(THREAD_BUSY)?;
    tx.commit().await.context(CHECK_OWNER)?;
    let _refresh = boot.lock_execution_refresh(thread).await;
    let permit = execution::read_observation(pool, provider, thread, node)
        .await
        .map_err(|e| AnyError::msg(e.reason))
        .context(CHECK_OWNER)?
        .filter(|p| p.project_run == Some(run.id) && p.generation == generation)
        .context(CHECK_OWNER)?;
    boot.observe_for(provider, thread, Ok(Some(permit)));
    Ok(Some(generation))
}

async fn account_reset(
    pool: &PgPool,
    by: Option<&Candidate>,
    (routed, makes): (bool, bool),
    danger: Option<u64>,
    (read, parent): (ChannelProfiles, Option<u64>),
    (project, pinned): (bool, bool),
    account: &mut Option<String>,
) -> Result<Option<(DateTime<Utc>, W)>> {
    let Some(by) = by else { return Ok(None) };
    let (agent, provider) = by.subject();
    let until = |at| DateTime::from_timestamp(at, 0).context("quota reset");
    if project {
        match project_account(provider, account.as_deref(), makes, danger).await {
            Err((at, reason)) => return Ok(Some((until(at)?, reason))),
            Ok(Some(id)) => {
                if pinned && account.as_ref().is_some_and(|held| held != &id) {
                    return Ok(Some((Utc::now(), W::ProviderLogin)));
                }
                *account = Some(id);
                return Ok(None);
            }
            Ok(None) => {}
        }
    }
    let now = Utc::now().timestamp();
    let channel = if routed {
        let parent = match parent {
            Some(id) => id,
            None => parent_of(pool, agent, Some(provider)).await?.1,
        };
        let limit = danger.context("provider pressure unavailable")?;
        channel_limit(read, parent, provider, limit, now)
    } else {
        None
    };
    project_reset(provider, routed, makes, danger, now)
        .max(channel)
        .map(|at| until(at).map(|at| (at, W::ProviderLimited)))
        .transpose()
}

async fn withdraw_input(
    pool: &PgPool,
    run: &Run,
    until: DateTime<Utc>,
    reason: W,
    unsent: bool,
) -> Result<()> {
    let config = crate::config::snapshot().context("프로젝트 설정 없음")?;
    let withdraw = |latest: &mut Open| {
        let pending = |r: &Run| {
            r.id == run.id
                && r.control_epoch == run.control_epoch
                && r.open()
                && if unsent {
                    thread_of(run) == thread_of(r)
                } else {
                    r.evidence["turn_id"].is_null()
                }
                && r.evidence["turn"].as_u64() == run.evidence["turn"].as_u64()
                && (r.started_at.is_some() || r.evidence["released"] != true)
                && latest.admits(r)
        };
        if let Some(index) = latest.case.runs.iter().position(pending) {
            let current = &mut latest.case.runs[index];
            if unsent && current.evidence["turn"].as_u64().unwrap_or_default() == 0 {
                current.started_at = None;
                current.deadline_at = None;
            }
            let current = current.clone();
            latest.case.withdraw(&current, until, reason);
        }
        Ok(())
    };
    runs::change(
        pool,
        &config.workspaces,
        run.item_uid,
        false,
        super::ACTOR,
        withdraw,
    )
    .await?;
    Ok(())
}

pub async fn setup_failed(
    pool: &PgPool,
    (id, input): (uuid::Uuid, &str),
    provider: &str,
    thread: u64,
    why: &str,
) -> Result<bool> {
    let config = crate::config::snapshot().context("프로젝트 설정 없음")?;
    let open = runs::look(pool, &config.workspaces, id).await?;
    let Some(run) = open.case.runs.iter().find(|r| {
        r.id == id
            && thread_of(r) == Some(thread)
            && origin(r) == input
            && r.agent().is_some_and(|by| by.provider == provider)
    }) else {
        return Ok(false);
    };
    if run.open() && open.admits(run) {
        let makes = run.kind == Kind::Work
            && run.evidence["turn"].as_u64().unwrap_or_default() == 0
            && open
                .case
                .definition
                .stage(&run.stage_id)
                .is_some_and(|s| s.judges().is_none());
        let held = run.evidence["project_profile"].as_str();
        let danger = crate::services::provider_usage::policy::effective_danger_pct_pg(pool).await;
        let login = login_required(why)
            || why.contains("invalid_grant")
            || why.contains(W::ProviderLogin.label());
        let (at, reason) = project_setup_failure(provider, held, makes, danger, login).await;
        let until = DateTime::from_timestamp(at, 0).context("project retry")?;
        withdraw_input(pool, run, until, reason, true).await?;
    }
    Ok(true)
}

fn allowed(
    engine: &Engine,
    open: &Open,
    run: &Run,
    parent: u64,
    danger: Option<u64>,
    account: Option<String>,
    ownership: Option<(u64, i64)>,
) -> RoutineInputClaim {
    let def = &open.case.definition;
    let work = def.stage(&run.stage_id).filter(|_| run.kind == Kind::Work);
    let makes = run.started_at.is_none() && work.is_some_and(|s| s.judges().is_none());
    let input = origin(run);
    let routed = work.is_some_and(|s| def.code_stage(s));
    let project = account.is_some();
    let by = run
        .agent()
        .filter(|_| run.started_at.is_none() || project)
        .cloned();
    let engine_profiles = engine.agent_ports.channel_profiles;
    let (pool, run) = (engine.pool.clone(), std::sync::Arc::new(run.clone()));
    RoutineInputClaim::new(move || {
        let live = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM stage_runs r JOIN project_items i ON i.uid = r.item_uid
             JOIN projects p ON p.id = i.project_id
             WHERE r.id = $1 AND r.state <> 'settled' AND p.control = 'running'
               AND r.control_epoch = $2 AND p.control_epoch = $2
               AND (r.evidence->>'recheck_at' IS NULL OR r.check_after IS NULL)
               AND (r.started_at IS NOT NULL OR r.evidence->'released' IS DISTINCT FROM 'true')
               AND ($3::bigint IS NULL OR EXISTS (SELECT FROM intake_session_owners o
                    WHERE o.project_run_id=r.id AND o.status='active' AND o.generation=$3
                    AND o.owner_instance_id=r.node_id AND o.raw_channel_id=$4 AND o.routing_cleanup IS NULL
                    AND o.project_origin_id=$5)))",
        );
        let (pool, by, mut account) = (pool.clone(), by.clone(), account.clone());
        let (input, run) = (input.clone(), run.clone());
        Box::pin(async move {
            let reset = account_reset(
                &pool,
                by.as_ref(),
                (routed, makes),
                danger,
                (engine_profiles, Some(parent)),
                (project, true),
                &mut account,
            )
            .await?;
            if !live
                .bind(run.id)
                .bind(run.control_epoch)
                .bind(ownership.map(|(_, generation)| generation))
                .bind(ownership.map(|(thread, _)| thread.to_string()))
                .bind(input)
                .fetch_one(&pool)
                .await?
            {
                return Ok(false);
            }
            let Some((until, reason)) = reset else {
                return Ok(true);
            };
            withdraw_input(&pool, &run, until, reason, false).await?;
            Ok(false)
        })
    })
}

impl Engine {
    pub(super) async fn stalled(&self, config: &Config, run: &Run, why: &str) -> Result<()> {
        if run.evidence["recheck_block"] != why {
            mark(&self.pool, config, run, |current, _| {
                if current == run {
                    current.evidence["recheck_block"] = json!(why);
                }
            })
            .await?;
        }
        Ok(())
    }

    async fn recheck_block(&self, run: &Run, by: &Candidate) -> Result<Option<&'static str>> {
        let Some(thread) = thread_of(run) else {
            return Ok(Some("스레드를 찾을 수 없어요"));
        };
        let node = run.node_id.as_deref().unwrap_or(THREADS);
        let held = if node != THREADS && node != self.node {
            let path = format!("/api/project-runs/{}/receipt", run.id);
            forward_receipt(&self.pool, node, &path).await?
        } else if let Some(bot) = self.bots.as_deref() {
            local_receipt(&self.pool, run, bot).await?
        } else {
            return Ok(Some("실행 봇이 준비되지 않았어요"));
        };
        if held {
            return Ok(Some("이전 입력이 아직 처리 중이에요"));
        }
        let idle = thread_unoccupied(&self.pool, thread, &by.provider, by.agent.as_deref()).await?;
        Ok((!idle).then_some("세션이 아직 작업 중이에요"))
    }

    async fn tend_lane(&self, config: &Config, open: &Open, run: &Run) -> Result<()> {
        use crate::services::agents::input_result::{awaits_record, terminal_details};
        use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
        let by = run.agent().context("lane agent")?;
        let mut e = run.evidence.clone();
        let cmd = e["lane_command"].take();
        let pause = cmd["lane"] == "pause";
        let thread = thread_of(run).context("lane thread")?;
        let turn = run.evidence["turn_id"].as_str().context("lane turn")?;
        let message = crate::domain::human_input::SYNTHETIC_KEY_BASE
            + cmd["seq"].as_u64().unwrap_or_default();
        if !cmd.is_null() {
            e["lane_seq"] = cmd["seq"].clone();
            e["paused"] = json!(pause);
            if !pause {
                e["lane_inputs"][turns::discord_turn_id(thread, message)] = cmd["text"].clone();
            }
        }
        if let Some(r) = self.over(run, by).await? {
            anyhow::ensure!(
                r.turn_id == turn
                    && r.channel_id == thread.to_string()
                    && r.provider.as_deref() == Some(by.provider.as_str()),
                "레인 턴이 다릅니다."
            );
            let mut pending = lane_pending(&e, &r.consumed_origin_ids);
            let mut resume = false;
            if !pause && (e["lane_inputs"].is_null() || r.terminal_outcome == "failed") {
                let agent = by.agent.as_deref().context("lane agent")?;
                let details = terminal_details(&self.pool, &r, agent)
                    .await
                    .map_err(AnyError::msg)?;
                if awaits_record(&r, &details) {
                    return Ok(());
                }
                if details.permission_timeout {
                    if e["lane_permission_resumed"] == true {
                        return end(
                            &self.pool,
                            config,
                            run,
                            Outcome::Errored,
                            "권한 요청에 두 번째로 답이 없어 레인을 멈췄습니다.",
                        )
                        .await;
                    }
                    pending.insert(
                        0,
                        concat!(
                            "답이 없어 거절됐다. 거절된 일은 하지 않고, ",
                            "다른 방법이나 다른 도구로 돌려서도 하지 않는다. ",
                            "남은 지시를 이어 하고, 못 한 것을 결과에 적는다"
                        ),
                    );
                    resume = true;
                } else if e["lane_inputs"].is_null() {
                    let why = if let Some(answer) = details.answer {
                        let stage = open.case.definition.stage(&run.stage_id).context("stage")?;
                        let name = stage.single_data_output().context("lane output")?;
                        let first = answer.text.lines().next().unwrap_or_default();
                        let marker = super::safe_prefix(first, super::WHY_LIMIT);
                        let report = json!({"status":"ok","outputs":{(name):marker},"measures":{"lane_output":answer.text}});
                        let Some(why) = super::submit(&self.pool, config, run, &report).await?
                        else {
                            return Ok(());
                        };
                        why
                    } else {
                        "레인의 최종 답변이 없습니다.".into()
                    };
                    return end(&self.pool, config, run, Outcome::Errored, &why).await;
                }
            }
            if !pending.is_empty() && !pause {
                e["say"] = json!(pending.join("\n"));
                if resume {
                    e["lane_permission_resumed"] = json!(true);
                }
                e["turn"] = json!(e["turn"].as_u64().unwrap_or_default() + 1);
                e["turn_id"] = Value::Null;
            }
            if !pause {
                e["lane_inputs"] = Value::Null;
            }
            e["lane_ok"] = json!(true);
        } else if !cmd.is_null()
            && let Some(seat) = active(thread).filter(|s| s.lane_turn(turn))
        {
            if pause {
                (self.agent_ports.end_turn)(thread)
                    .await
                    .map_err(AnyError::msg)?;
                return Ok(());
            }
            let parent = e["parent"].as_str().context("lane parent")?.parse()?;
            let bots = self.bots.as_deref().context("lane bot")?;
            let target = bots.input_target(&by.provider, parent, true).await?;
            let text = cmd["text"].as_str().context("lane text")?.to_owned();
            let steer = target.steer.context("lane input")?;
            if steer(thread, seat, message, text).await == SteeringOffer::Held {
                return Ok(());
            }
            e["lane_ok"] = Value::Null;
        } else {
            return Ok(());
        }
        mark(&self.pool, config, run, |next, _| {
            if next == run {
                next.evidence = e;
            }
        })
        .await
    }

    pub(super) async fn tend_thread(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        by: &Candidate,
        (slots, danger, strained): (&mut usize, Option<u64>, bool),
    ) -> Result<()> {
        let evidence = &run.evidence;
        if evidence["cancel"] == true {
            return self.hush(config, run, by).await;
        }
        if evidence["lane_role"].is_string() && !evidence["turn_id"].is_null() {
            if evidence["paused"] == true && evidence["lane_command"].is_null() {
                return Ok(());
            }
            return self.tend_lane(config, open, run).await;
        }
        if run.excused()
            || run.waiting_resource().is_some()
            || (run.state == State::Reserved && (*slots == 0 || strained))
        {
            return Ok(());
        }
        let running = open.project.control == Control::Running;
        let pending = evidence["turn_id"].is_null();
        let due = run.check_after.is_none_or(|at| at <= open.case.now);
        let retry = postponed(run);
        if retry && (!due || !open.admits(run)) {
            return Ok(());
        }
        let mut ended = retry || !pending && due && self.over(run, by).await?.is_some();
        if overdue(open, run) {
            if *slots == 0 {
                return self.stalled(config, run, "실행할 자리가 없어요").await;
            }
            if !ended && let Some(why) = self.recheck_block(run, by).await? {
                return self.stalled(config, run, why).await;
            }
            ended = true;
        }
        let def = &open.case.definition;
        let stage = def.stage(&run.stage_id).filter(|_| run.kind == Kind::Work);
        let code = stage.is_some_and(|s| def.code_stage(s));
        let mut account = None;
        if running && (pending || ended) {
            let previous = matching_thread(open, run, by)
                .filter(|r| r.provider_wait() != Some(W::ProviderLogin));
            let held = previous.and_then(|r| r.evidence["project_profile"].as_str());
            let makes = run.started_at.is_none() && stage.is_some_and(|s| s.judges().is_none());
            let remote = run
                .node_id
                .as_deref()
                .is_some_and(|node| node != THREADS && node != self.node);
            account = held.map(str::to_owned);
            let project = !remote && (previous.is_none() || held.is_some());
            let ordinary = held.is_none() && (run.started_at.is_none() || code && ended);
            if (project || ordinary)
                && let Some((until, reason)) = account_reset(
                    &self.pool,
                    Some(by),
                    (code, makes),
                    danger,
                    (self.agent_ports.channel_profiles, None),
                    (project, thread_of(run).is_some()),
                    &mut account,
                )
                .await?
            {
                let withdraw = |latest: &mut Open| {
                    latest.case.withdraw(run, until, reason);
                    Ok(())
                };
                let ws = &config.workspaces;
                runs::change(&self.pool, ws, run.item_uid, false, super::ACTOR, withdraw).await?;
                return Ok(());
            }
        }
        if pending && !retry {
            let dropped = !running || evidence["released"] == true && run.started_at.is_none();
            if dropped && !evidence["error"].is_null() {
                let why = "턴을 시작하기 전에 조건이 바뀌었습니다.";
                return end(&self.pool, config, run, Outcome::Cancelled, why).await;
            }
            return match self
                .speak(config, open, run, by, (slots, danger), account)
                .await
            {
                Err(error) => self.refused(config, run, error).await,
                spoken => spoken,
            };
        }
        let told = work::feedback(&open.case, run).len();
        let late = running && told > evidence["told"].as_u64().unwrap_or_default() as usize;
        let (say, asked) = if late {
            ("늦게 도착한 이유가 더 있습니다. 함께 고치세요.", false)
        } else if !ended {
            return Ok(());
        } else if run.check_after.is_some() {
            (
                "다시 확인할 시각입니다. 이어서 확인하고 결과를 내세요.",
                false,
            )
        } else if evidence["asked"] == true || !running {
            let why = "결과를 내지 않고 끝났습니다.";
            return end(&self.pool, config, run, Outcome::Errored, why).await;
        } else {
            ("결과를 받지 못했습니다. 지금 결과를 내세요.", true)
        };
        let fresh = !run.occupies_item_seat();
        if fresh && *slots == 0 {
            return Ok(());
        }
        if fresh && strained {
            return self.stalled(config, run, W::NodeStrained.label()).await;
        }
        *slots -= usize::from(fresh);
        mark(&self.pool, config, run, |next, _| {
            if next != run {
                return;
            }
            if let Some(at) = run.check_after.filter(|_| retry || !late) {
                next.evidence["recheck_at"] = json!(at);
            }
            if let Some(fields) = next.evidence.as_object_mut() {
                fields.remove("recheck_block");
            }
            if !retry {
                next.evidence["turn"] = json!(evidence["turn"].as_u64().unwrap_or_default() + 1);
            }
            next.evidence["turn_id"] = Value::Null;
            next.evidence["say"] = json!(say);
            next.evidence["asked"] = json!(asked);
            next.check_after = None;
        })
        .await
    }

    async fn over(&self, run: &Run, by: &Candidate) -> Result<Option<turns::OriginReceipt>> {
        let agent = by.agent.as_deref().unwrap_or_default();
        let threads: Vec<_> = thread_of(run).iter().map(u64::to_string).collect();
        let receipt = turns::find_origin_receipt(&self.pool, &origin(run), agent, &threads).await;
        let now = runs::get(&self.pool, run.id).await?;
        Ok(receipt?.filter(|_| now.check_after == run.check_after && now.verdict == run.verdict))
    }

    async fn hush(&self, config: &Config, run: &Run, by: &Candidate) -> Result<()> {
        if let Some(bots) = &self.bots {
            bots.drop_ended_runs(&self.pool).await;
        }
        if let Some(thread) = thread_of(run)
            && self.over(run, by).await?.is_none()
        {
            let accepted = if run.evidence["turn_id"].is_null() {
                let bot = self
                    .bots
                    .as_deref()
                    .context("실행 봇이 준비되지 않았어요")?;
                local_receipt(&self.pool, run, bot).await?
            } else {
                true
            };
            if accepted && (self.agent_ports.end_turn)(thread).await != Ok(false) {
                return Ok(());
            }
            if let Some(bot) = self.bots.as_deref() {
                bot.withdraw_input(thread, origin(run)).await?;
            }
        }
        end(&self.pool, config, run, Outcome::Cancelled, "중단했습니다.").await
    }

    async fn speak(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        by: &Candidate,
        (slots, danger): (&mut usize, Option<u64>),
        account: Option<String>,
    ) -> Result<()> {
        let Some(agent) = by.agent.as_deref() else {
            return Ok(());
        };
        if run.state == State::Reserved
            && let Some(node) = run.node_id.as_ref()
        {
            anyhow::ensure!(
                open.workspace().is_some_and(|w| w.nodes.contains(node)),
                "실행 노드의 작업 공간 설정이 배정과 다릅니다."
            );
        }
        let bots = self
            .bots
            .as_ref()
            .context("실행 노드의 봇이 준비되지 않았습니다.")?;
        let (provider, parent) = parent_of(&self.pool, agent, Some(&by.provider)).await?;
        let home = cutover::intake_route::configured_home(&provider, parent);
        let remote = run.node_id.as_ref() == Some(&self.node)
            && self.node != THREADS
            && config.cluster.enabled
            && home.as_ref().is_some_and(|(_, home, _)| home != &self.node);
        if remote {
            anyhow::ensure!(
                execution::project_binding(config, agent, &provider, parent)
                    && home.is_some_and(|(policy, _, _)| policy == parent)
                    && cutover::with_boot_channels(
                        |b| b.and_then(|b| b.configured_id()) == Some(self.node.as_str())
                    )
                    && thread_host::project_seat(parent, &self.node),
                NO_SEAT
            );
        }
        let target = bots.input_target(&provider, parent, true).await?;
        let def = &open.case.definition;
        let lane = open.case.spec.input.get("lane");
        let stage = def
            .stage(&run.stage_id)
            .filter(|s| lane.is_some() || def.code_stage(s));
        if let Some(lane) = lane {
            anyhow::ensure!(
                run.kind == Kind::Work
                    && lane["provider"] == by.provider
                    && lane["model"].as_str() == by.model.as_deref()
                    && lane["effort"].as_str() == by.effort.as_deref()
                    && def.stages.len() == 1
                    && stage.and_then(Stage::single_data_output).is_some(),
                "레인에는 지정된 제공자·모델과 데이터 산출물 하나를 내는 단일 단계가 필요합니다."
            );
        }
        let stage = stage.filter(|_| run.kind == Kind::Work && thread_of(run).is_none());
        let tree = if let Some(stage) = stage {
            let id = open.item.repo.clone().context("project repository")?;
            let repo = project_repo(config, id).await;
            let why = repo.as_ref().err();
            if run.evidence["error"].as_str() != why.map(String::as_str)
                && (why.is_some() || run.evidence["error_at"].is_null())
            {
                mark(&self.pool, config, run, |run, _| {
                    run.evidence["error"] = json!(why);
                    run.evidence["error_at"] = Value::Null;
                    if why.is_none() && run.state == State::Reserved {
                        run.node_id = None;
                    }
                })
                .await?;
                if let Some(error) = why {
                    tracing::warn!(run = %run.id, %error, "project run not advanced");
                } else if run.node_id.is_some() && run.state == State::Reserved {
                    return Ok(());
                }
            }
            let Ok(repo) = repo else { return Ok(()) };
            let place = match run.evidence.get("worktree_dir") {
                Some(dir) => dir.as_str().map(str::to_owned),
                None => worktree_dir(open, &self.node),
            };
            let missing = match place.clone() {
                Some(dir) => {
                    tokio::task::spawn_blocking(move || {
                        usable_place(std::path::Path::new(&dir)).err()
                    })
                    .await?
                }
                None => None,
            };
            let waited = run.evidence["worktree_dir_missing"].is_string();
            if missing != run.evidence["worktree_dir_missing"].as_str() {
                mark(&self.pool, config, run, |run, _| {
                    run.evidence["worktree_dir_missing"] = json!(missing);
                    if missing.is_none() && run.state == State::Reserved {
                        run.node_id = None;
                    }
                })
                .await?;
            }
            if let Some(why) = missing {
                tracing::warn!(run = %run.id, why, "project work folder unavailable");
                return Ok(());
            }
            if waited && run.node_id.is_some() && run.state == State::Reserved {
                return Ok(());
            }
            Some((stage, repo, place))
        } else {
            None
        };
        let mut run = run.clone();
        if run.state == State::Reserved {
            let node = run.node_id.as_deref().unwrap_or(THREADS);
            let taken = runs::consume_expected(
                &self.pool,
                &config.workspaces,
                &config.projects.resources,
                run.id,
                node,
                Some(&run.node_id),
            )
            .await?;
            let Some(taken) = taken.into_iter().next() else {
                return Ok(());
            };
            *slots -= 1;
            run = taken;
        }
        let conflict = match tree {
            Some((stage, repo, place)) => {
                let (cwd, conflict) = workspace(open, &run, stage, repo, place.clone()).await?;
                if run.evidence["cwd"] != cwd.as_str() {
                    mark(&self.pool, config, &run, |run, _| {
                        run.evidence["cwd"] = json!(cwd);
                        run.evidence["cwd_node"] = json!(lasting_node_name(&self.node));
                        run.evidence["worktree_dir"] = json!(place);
                    })
                    .await?;
                }
                conflict
            }
            None => run.evidence["merge_conflict"].as_str().map(str::to_owned),
        };
        let known = matching_thread(open, &run, by)
            .filter(|r| {
                r.evidence["project_profile"]
                    .as_str()
                    .is_none_or(|id| Some(id) == account.as_deref())
            })
            .and_then(thread_of);
        let name = work::title(open, &run);
        anyhow::ensure!(
            lane.is_none() || known == thread_of(&run),
            "레인 계정이 변경되었습니다."
        );
        let thread = opened(&target, parent, known, &name, lane.is_some()).await?;
        let told = work::feedback(&open.case, &run).len();
        if thread_of(&run) != Some(thread)
            || account.is_some() && run.evidence["project_profile"].is_null()
        {
            mark(&self.pool, config, &run, |run, _| {
                if let Some(id) = &account {
                    run.evidence["project_profile"] = json!(id);
                }
                run.evidence["thread_id"] = json!(thread.to_string());
                run.evidence["parent"] = json!(parent.to_string());
                if let Some(lane) = lane {
                    run.evidence["lane_role"] = lane["role"].clone();
                }
                if let Some(notice) = &conflict {
                    run.evidence["merge_conflict"] = json!(notice);
                }
            })
            .await?;
        }
        let generation = if remote {
            if thread == parent
                || target.read_parent(thread).await != Ok(Some(parent))
                || cutover::writer_policy_channel(thread) != parent
            {
                let why = "이 스레드가 배정된 부모 채널에 속하는지 확인하지 못했습니다.";
                return end(&self.pool, config, &run, Outcome::Errored, why).await;
            }
            let Some(generation) = claim_thread(
                &self.pool,
                &run,
                &self.node,
                (agent, &provider),
                (thread, parent),
            )
            .await?
            else {
                let why = "이 스레드의 이전 답변이나 대기 중인 입력이 끝나기를 기다리고 있어요";
                if run.evidence["recheck_block"] != why || !run.evidence["error_at"].is_null() {
                    mark(&self.pool, config, &run, |r, _| {
                        r.evidence["recheck_block"] = json!(why);
                        r.evidence["error"] = Value::Null;
                        r.evidence["error_at"] = Value::Null;
                    })
                    .await?;
                }
                return Ok(());
            };
            if let Some(why) = host::process_readiness().project_start_failure(thread, run.id) {
                return end(&self.pool, config, &run, Outcome::Errored, why).await;
            }
            if cutover::with_boot_channels(|boot| boot?.child(thread)?.ok())
                .is_some_and(|child| child.candidate.peek() == Adoption::Released)
            {
                let why = "스레드의 첫 답변 게시 기록을 만들지 못해 단계를 종료했습니다.";
                return end(&self.pool, config, &run, Outcome::Errored, why).await;
            }
            Some(generation)
        } else {
            None
        };
        if let Err(why) = bots.official_ready(&provider, parent, thread).await
            && matches!(
                why.as_str(),
                MISSING_ADAPTER | NODE_REQUIRED | RESTRICTED_TOOLS
            )
        {
            let review = |open: &mut Open| Ok(open.case.end_for_review(run.id, &why)?);
            let (changed, _) = runs::change(
                &self.pool,
                &config.workspaces,
                run.item_uid,
                false,
                super::ACTOR,
                review,
            )
            .await?;
            if changed {
                let notice = RoutineNotice::Detection(format!("담당에게 확인을 요청해요. {why}"));
                if let Err(error) = target.post_notice(thread, notice).await {
                    tracing::warn!(%error, "project stop notice failed");
                }
            }
            return Ok(());
        }
        let mut prompt = work::prompt(open, &run, agent);
        if run.evidence["say"].is_null()
            && let Some(notice) = conflict
        {
            prompt = format!("{prompt}\n\n{notice}");
        }
        let request = RoutineTurnStartRequest {
            interrupt_policy: run.evidence["recheck_at"]
                .as_str()
                .map(|_| crate::domain::agent_handoff::InterruptPolicy::NextTurn),
            admission: allowed(
                self,
                open,
                &run,
                parent,
                danger,
                account,
                generation.map(|g| (thread, g)),
            ),
            provider,
            parent_channel_id: parent,
            channel_id: thread,
            prompt,
            origin_id: origin(&run),
        };
        let turn = match bots.start_agent_turn(&target, request).await {
            Ok(turn) => turn,
            Err(error) => {
                let Some(HeadlessTurnStartError::SetupFailed(message)) = error.downcast_ref()
                else {
                    return Err(error);
                };
                if !setup_failed(
                    &self.pool,
                    (run.id, &origin(&run)),
                    &by.provider,
                    thread,
                    message,
                )
                .await?
                {
                    return Err(error);
                }
                return Ok(());
            }
        };
        mark(&self.pool, config, &run, |run, now| {
            run.evidence["turn_id"] = json!(turn.turn_id);
            run.evidence["called_at"] = json!(now);
            run.evidence["told"] = json!(told);
            run.evidence["error"] = Value::Null;
            run.evidence["error_at"] = Value::Null;
            if let Some(fields) = run.evidence.as_object_mut() {
                fields.remove("recheck_at");
                fields.remove("recheck_block");
            }
            run.state = State::Started;
            if run.started_at.is_none() && run.node_id.as_deref() != Some(THREADS) {
                let minutes = def.stage(&run.stage_id).and_then(|stage| stage.timeout_min);
                run.deadline_at = minutes.map(|n| now + Duration::minutes(n.into()));
            }
            run.started_at = run.started_at.or(Some(now));
        })
        .await
    }

    pub(super) async fn refused(&self, config: &Config, run: &Run, error: AnyError) -> Result<()> {
        if run.node_id.is_some() && runs::get(&self.pool, run.id).await?.node_id != run.node_id {
            return Err(error);
        }
        let since = run.evidence["error_at"].as_str();
        let since = since.and_then(|at| at.parse::<DateTime<Utc>>().ok());
        let why = error.to_string();
        if since.is_some_and(|since| Utc::now() > since + Duration::minutes(START_MINUTES)) {
            return end(&self.pool, config, run, Outcome::Errored, &why).await;
        }
        mark(&self.pool, config, run, |run, now| {
            if postponed(run) {
                return;
            }
            if run.state != State::Reserved
                || run.node_id.is_some()
                || run.executor == Executor::Decision
            {
                run.evidence["error"] = json!(why);
                run.evidence["recheck_block"] = Value::Null;
                if run.evidence["error_at"].is_null() {
                    run.evidence["error_at"] = json!(now);
                }
            }
        })
        .await?;
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_replays_only_unconsumed_commands_in_sequence() {
        let id = |n: u64| {
            turns::discord_turn_id(5000, crate::domain::human_input::SYNTHETIC_KEY_BASE + n)
        };
        let inputs = json!({"lane_inputs":{(id(1)):"first",(id(2)):"second",(id(3)):"third"}});
        assert_eq!(lane_pending(&inputs, &[id(2)]), ["first", "third"]);
        assert!(lane_pending(&inputs, &[id(1), id(2), id(3)]).is_empty());
        assert!(lane_pending(&json!({}), &[]).is_empty());
    }
}
