use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::Result;
use super::runs::{
    Open, Seats, change_open, free, hold_resource_line, holds_token, item_of, one, open,
};
use super::{Workspaces, conflict, invalid, missing};
use crate::domain::pipeline::{NODE_STRAINED, Run, State};

const WAIT_SECONDS: i64 = 30;
const SESSION_RESOURCE: &str = "session_resource";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SeatAction {
    Acquire,
    Release,
}

pub struct SeatRequest<'a> {
    pub run: Uuid,
    pub token: &'a str,
    pub resource: &'a str,
    pub action: SeatAction,
    pub node_strained: bool,
}

pub enum SeatTarget {
    Held,
    Node(Option<String>),
}

fn already_held(run: &Run, name: &str) -> Result<bool> {
    if !run.open()
        || run.agent().is_none()
        || run.state == State::Reserved
        || run.evidence["cancel"] == true
    {
        let rule = "진행 중인 세션만 자원을 얻을 수 있습니다.";
        return Err(conflict("run_not_ready", rule));
    }
    if run.resource_held {
        if run.resource.as_deref() == Some(name) {
            return Ok(true);
        }
        let rule = "이미 다른 자원을 차지했습니다. 먼저 놓고 얻으세요.";
        return Err(conflict("resource_occupied", rule).with_context("resource", &run.resource));
    }
    Ok(false)
}

pub async fn target(
    pool: &PgPool,
    id: Uuid,
    token: &str,
    name: &str,
    thread_alias: &str,
) -> Result<SeatTarget> {
    let mut conn = pool.acquire().await?;
    let run = one(&mut conn, id).await?;
    holds_token(&run, Some(token))?;
    if already_held(&run, name)? {
        return Ok(SeatTarget::Held);
    }
    if run.node_id.as_deref() != Some(thread_alias) {
        return Ok(SeatTarget::Node(run.node_id));
    }
    let (Some(thread), Some(agent), Some(start)) = (
        run.evidence["thread_id"].as_str(),
        run.agent(),
        run.started_at,
    ) else {
        return Ok(SeatTarget::Node(None));
    };
    let mut hosts = sqlx::query_scalar::<_, String>(
        "SELECT instance_id FROM sessions
         WHERE thread_channel_id = $1 AND agent_id = $2 AND provider = $3
           AND last_heartbeat >= $4 AND instance_id IS NOT NULL
           AND status IN ('turn_active', 'working') AND active_turn_nonce IS NOT NULL AND closed_at IS NULL
           AND NOT EXISTS (SELECT FROM stage_runs r WHERE r.id <> $5
               AND r.state IN ('consumed', 'started', 'unknown')
               AND r.evidence->>'thread_id' = $1 AND r.executor->>'agent' = $2
               AND r.executor->>'provider' = $3)
         LIMIT 2",
    )
    .bind(thread)
    .bind(&agent.agent)
    .bind(&agent.provider)
    .bind(start)
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let host = if hosts.len() == 1 { hosts.pop() } else { None };
    Ok(SeatTarget::Node(host))
}

pub async fn session_seat(
    pool: &PgPool,
    workspaces: &Workspaces,
    seats: &Seats,
    request: SeatRequest<'_>,
    actor: &str,
) -> Result<bool> {
    let uid = item_of(pool, request.run).await?;
    let mut tx = pool.begin().await?;
    let mut open = open(&mut tx, uid, false, workspaces).await?;
    let run = open.case.runs.iter().find(|run| run.id == request.run);
    let run = run.cloned().ok_or_else(|| missing("run", request.run))?;
    holds_token(&run, Some(request.token))?;
    let held = match request.action {
        SeatAction::Acquire => acquire(&mut tx, &mut open, seats, run, &request, actor).await?,
        SeatAction::Release => release(&mut tx, &mut open, run, request.resource, actor).await?,
    };
    tx.commit().await?;
    Ok(held)
}

async fn acquire(
    conn: &mut PgConnection,
    open: &mut Open,
    seats: &Seats,
    mut run: Run,
    request: &SeatRequest<'_>,
    actor: &str,
) -> Result<bool> {
    let name = request.resource;
    if already_held(&run, name)? {
        return Ok(true);
    }
    if !seats.contains_key(name) {
        return Err(invalid("resource_unknown", "등록되지 않은 자원입니다."));
    }
    hold_resource_line(conn, name).await?;
    let now = open.case.now;
    let waiting = run.session_waits(now) && run.evidence["waiting_resource"] == name;
    let since: Option<DateTime<Utc>> =
        serde_json::from_value(run.evidence["waiting_since"].clone()).unwrap_or_default();
    let since = since.filter(|_| waiting).unwrap_or(now);
    let available = if request.node_strained {
        false
    } else {
        let ahead = earlier_sessions(conn, name, run.id, since).await?;
        run.resource = Some(name.to_owned());
        free(&mut *conn, seats, &run, ahead).await?
    };
    if available {
        edit(conn, open, run.id, actor, |run| {
            run.leave_session_line();
            run.resource = Some(name.to_owned());
            run.resource_held = true;
            run.evidence[SESSION_RESOURCE] = json!(name);
        })
        .await?;
        return Ok(true);
    }
    let until = now + Duration::seconds(WAIT_SECONDS);
    if waiting && (run.evidence[NODE_STRAINED] == true) == request.node_strained {
        sqlx::query(
            "UPDATE stage_runs SET evidence = jsonb_set(evidence, '{waiting_until}', $2) WHERE id = $1",
        )
        .bind(run.id)
        .bind(json!(until))
        .execute(conn)
        .await?;
    } else {
        edit(conn, open, run.id, actor, |run| {
            run.evidence["waiting_resource"] = json!(name);
            run.evidence["waiting_since"] = json!(since);
            run.evidence["waiting_until"] = json!(until);
            if request.node_strained {
                run.evidence[NODE_STRAINED] = json!(true);
            } else if let Some(fields) = run.evidence.as_object_mut() {
                fields.remove(NODE_STRAINED);
            }
        })
        .await?;
    }
    Ok(false)
}

async fn release(
    conn: &mut PgConnection,
    open: &mut Open,
    run: Run,
    name: &str,
    actor: &str,
) -> Result<bool> {
    let held = run.resource_held && run.resource.as_deref() == Some(name);
    let taken = held && run.evidence[SESSION_RESOURCE] == name;
    let waiting =
        run.evidence["waiting_until"].is_string() && run.evidence["waiting_resource"] == name;
    if run.open() && (taken || waiting) {
        edit(conn, open, run.id, actor, |run| {
            run.leave_session_line();
            if taken {
                run.resource = None;
                run.resource_held = false;
                run.evidence[SESSION_RESOURCE] = Value::Null;
            }
        })
        .await?;
    }
    Ok(held && !taken)
}

async fn edit(
    conn: &mut PgConnection,
    open: &mut Open,
    id: Uuid,
    actor: &str,
    act: impl FnOnce(&mut Run),
) -> Result<()> {
    change_open(conn, open, actor, |open| {
        if let Some(run) = open.case.runs.iter_mut().find(|run| run.id == id) {
            act(run);
        }
        Ok(())
    })
    .await?;
    Ok(())
}

async fn earlier_sessions(
    conn: &mut PgConnection,
    name: &str,
    id: Uuid,
    since: DateTime<Utc>,
) -> Result<i64> {
    let count = sqlx::query_scalar(
        "SELECT COUNT(*) FROM stage_runs
         WHERE state IN ('consumed', 'started', 'unknown') AND NOT resource_held
           AND evidence->>'waiting_resource' = $1
           AND (evidence->>'waiting_until')::TIMESTAMPTZ > clock_timestamp()
           AND evidence->'cancel' IS DISTINCT FROM 'true'::JSONB
           AND evidence->'node_strained' IS DISTINCT FROM 'true'::JSONB
           AND ((evidence->>'waiting_since')::TIMESTAMPTZ, id) < ($3, $2)",
    );
    let count = count.bind(name).bind(id).bind(since);
    Ok(count.fetch_one(conn).await?)
}
