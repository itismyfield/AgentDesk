use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::Result;
use super::runs::{
    InLine, Open, Seats, change_open, free, hold_resource_line, holds_token, item_of, one, open,
};
use super::{ProjectError, Workspaces, conflict, invalid, missing};
use crate::domain::pipeline::{NODE_STRAINED, Run, State};

const WAIT_SECONDS: i64 = 30;
const STAGE_WAIT_SECONDS: i32 = 90;
const SESSION_RESOURCE: &str = "session_resource";

macro_rules! seat_holders {
    ($resource:literal) => {
        concat!(
            "(SELECT string_agg(h.who, ', ' ORDER BY h.who) FROM (
                 SELECT DISTINCT '일감 ‘' || i.title || '’' AS who
                 FROM stage_runs held JOIN project_items i ON i.uid = held.item_uid
                 WHERE held.resource_held AND held.resource = ",
            $resource,
            " UNION ALL SELECT '에이전트 ‘' || (s.resource_seat->>'agent') || '’ 세션' FROM sessions s
                 WHERE s.resource_seat->'held' = 'true' AND s.resource_seat->>'resource' = ",
            $resource,
            ") h)"
        )
    };
}
pub(super) use seat_holders;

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
    let (Some(thread), Some(agent)) = (run.evidence["thread_id"].as_str(), run.agent()) else {
        return Ok(SeatTarget::Node(None));
    };
    let host = sqlx::query_scalar::<_, String>(
        "SELECT instance_id FROM sessions
         WHERE thread_channel_id = $1 AND agent_id = $2 AND provider = $3
           AND instance_id IS NOT NULL AND closed_at IS NULL
         ORDER BY last_heartbeat DESC NULLS LAST, id DESC LIMIT 1",
    )
    .bind(thread)
    .bind(&agent.agent)
    .bind(&agent.provider)
    .fetch_optional(&mut *conn)
    .await?;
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
    run: Run,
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
    let place = InLine {
        resource: Some(name),
        since,
        who: run.id.to_string(),
    };
    if !request.node_strained && free(&mut *conn, seats, place).await? {
        edit(conn, open, run.id, actor, |run| {
            run.leave_session_line();
            run.resource = Some(name.to_owned());
            run.resource_held = true;
            run.evidence["called_at"] = json!(now);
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

pub async fn keep_stage_place(pool: &PgPool, run: Uuid) -> Result<()> {
    sqlx::query(
        "UPDATE stage_runs SET evidence = jsonb_set(evidence, '{waiting_until}',
             to_jsonb(clock_timestamp() + make_interval(secs => $2)))
         WHERE id = $1 AND NOT resource_held
           AND (state = 'reserved'
                OR state = 'consumed' AND started_at IS NULL AND check_after <= clock_timestamp()
                   AND NOT (evidence ? 'waiting_resource'))",
    )
    .bind(run)
    .bind(STAGE_WAIT_SECONDS)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn holders(pool: &PgPool, resource: &str) -> Result<Option<String>> {
    let names = sqlx::query_scalar(concat!("SELECT ", seat_holders!("$1")));
    Ok(names.bind(resource).fetch_one(pool).await?)
}

pub struct LiveSession {
    id: i64,
    pub key: String,
    pub channel: String,
    pub node: Option<String>,
}

pub async fn live_session(pool: &PgPool, execution: &str) -> Result<LiveSession> {
    let found: Option<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, session_key, channel_id, instance_id FROM sessions
         WHERE identity_kind = 'discord_channel' AND closed_at IS NULL
           AND hosted_execution->>'execution_nonce' = $1
           AND hosted_execution->>'state' IN ('pending', 'bound')",
    )
    .bind(execution)
    .fetch_optional(pool)
    .await?;
    let (id, key, channel, node) = found.ok_or_else(ended)?;
    Ok(LiveSession {
        id,
        key,
        channel,
        node,
    })
}

fn ended() -> ProjectError {
    let rule = "살아 있는 에이전트 세션 안에서만 자원을 얻고 놓을 수 있습니다.";
    conflict("session_not_live", rule)
}

pub struct AgentSeatRequest<'a> {
    pub session: &'a LiveSession,
    pub execution: &'a str,
    pub agent: &'a str,
    pub resource: &'a str,
    pub action: SeatAction,
    pub node_strained: bool,
}

pub async fn agent_seat(
    pool: &PgPool,
    seats: &Seats,
    request: AgentSeatRequest<'_>,
) -> Result<bool> {
    let (name, id) = (request.resource, request.session.id);
    let mut tx = pool.begin().await?;
    hold_resource_line(&mut tx, name).await?;
    let row: Option<(Option<Value>, bool, DateTime<Utc>)> = sqlx::query_as(
        "SELECT resource_seat, COALESCE(status IN ('turn_active', 'working', 'awaiting_bg'), false),
                clock_timestamp()
         FROM sessions WHERE id = $1 AND closed_at IS NULL
           AND hosted_execution->>'execution_nonce' = $2
           AND hosted_execution->>'state' IN ('pending', 'bound') FOR UPDATE",
    )
    .bind(id)
    .bind(request.execution)
    .fetch_optional(&mut *tx)
    .await?;
    let (seat, working, now) = row.ok_or_else(ended)?;
    let mut seat = seat.unwrap_or_default();
    let (same, held) = (seat["resource"] == name, seat["held"] == true);
    let next = match request.action {
        SeatAction::Release if !same => return Ok(false),
        SeatAction::Release => None,
        SeatAction::Acquire if held && !same => {
            let rule = "이미 다른 자원을 차지했습니다. 먼저 놓고 얻으세요.";
            let refused = conflict("resource_occupied", rule);
            return Err(refused.with_context("resource", &seat["resource"]));
        }
        SeatAction::Acquire if held => {
            if !working {
                seat["rested_at"] = json!(now);
            }
            Some(seat)
        }
        SeatAction::Acquire => {
            if !seats.contains_key(name) {
                return Err(invalid("resource_unknown", "등록되지 않은 자원입니다."));
            }
            let at = |field: &str| serde_json::from_value::<DateTime<Utc>>(seat[field].clone());
            let waiting = same && at("until").is_ok_and(|until| until > now);
            let since = at("since").ok().filter(|_| waiting).unwrap_or(now);
            let place = InLine {
                resource: Some(name),
                since,
                who: id.to_string(),
            };
            let (agent, strained) = (request.agent, request.node_strained);
            Some(if !strained && free(&mut *tx, seats, place).await? {
                let mut seat = json!({"resource": name, "agent": agent, "held": true});
                if !working {
                    seat["rested_at"] = json!(now);
                }
                seat
            } else {
                let until = now + Duration::seconds(WAIT_SECONDS);
                json!({"resource": name, "agent": agent, "held": false, "since": since,
                    "until": until, NODE_STRAINED: strained})
            })
        }
    };
    let held = next.as_ref().is_some_and(|seat| seat["held"] == true);
    sqlx::query("UPDATE sessions SET resource_seat = $2 WHERE id = $1")
        .bind(id)
        .bind(next)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(held)
}
