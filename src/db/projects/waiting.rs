use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::board::DONE;
use super::error::Result;
use super::events::{Place, record};
use super::{conflict, fresh, invalid, lock, missing};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    Human,
    After { at: DateTime<Utc> },
    ItemReleased { uid: Uuid },
    Deployment { run_id: Uuid },
    Decision { request_id: Uuid, option: String },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub reason: String,
    pub text: String,
    pub condition: Option<Condition>,
}

type HeldRow = (
    Uuid,
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<Json<Condition>>,
);

async fn validate(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
) -> Result<()> {
    let valid: bool = match condition {
        Condition::After { .. } | Condition::Human => true,
        Condition::ItemReleased { uid: other } => {
            sqlx::query_scalar("WITH RECURSIVE needs(uid) AS (
                SELECT $2::uuid UNION
                SELECT edges.dependency FROM needs n JOIN (
                    SELECT item_uid, depends_on_uid AS dependency FROM project_item_deps WHERE project_id=$1
                    UNION ALL
                    SELECT uid, (hold_condition->>'uid')::uuid FROM project_items
                    WHERE project_id=$1 AND hold_condition->>'kind'='item_released'
                ) edges ON edges.item_uid=n.uid
            ) SELECT EXISTS (SELECT 1 FROM project_items WHERE project_id=$1 AND uid=$2 AND eval IS NULL)
               AND NOT EXISTS (SELECT 1 FROM needs WHERE uid=$3)")
                .bind(project).bind(other).bind(uid).fetch_one(conn).await?
        }
        Condition::Deployment { run_id } => {
            sqlx::query_scalar("SELECT EXISTS (
                SELECT 1 FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
                WHERE i.project_id=$1 AND i.uid<>$2 AND r.id=$3
                  AND r.kind='work' AND r.executor->>'type'='tool'
                  AND r.executor->>'tool'='deploy_release')")
                .bind(project).bind(uid).bind(run_id).fetch_one(conn).await?
        }
        Condition::Decision { request_id, option } => {
            sqlx::query_scalar("SELECT EXISTS (
                SELECT 1 FROM decision_requests d JOIN stage_runs r ON r.id=d.stage_run_id
                JOIN project_items i ON i.uid=r.item_uid JOIN decision_options o USING (request_id)
                WHERE i.project_id=$1 AND i.uid<>$2 AND d.request_id=$3 AND o.option_key=$4)")
                .bind(project).bind(uid).bind(request_id).bind(option).fetch_one(conn).await?
        }
    };
    if !valid {
        return Err(invalid(
            "waiting_condition_invalid",
            "같은 프로젝트의 풀릴 조건을 다시 확인하세요.",
        ));
    }
    Ok(())
}

pub(super) async fn release(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
    actor: &str,
) -> Result<bool> {
    let ready: bool = match condition {
        Condition::Human => false,
        Condition::After { at } => {
            sqlx::query_scalar("SELECT clock_timestamp() >= $1").bind(at).fetch_one(&mut *conn).await?
        }
        Condition::ItemReleased { uid: other } => {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM project_items WHERE project_id=$1 AND uid=$2 AND released_at IS NOT NULL AND status <> 'cancelled')")
                .bind(project).bind(other).fetch_one(&mut *conn).await?
        }
        Condition::Deployment { run_id } => {
            sqlx::query_scalar("SELECT EXISTS (
                SELECT 1 FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
                WHERE i.project_id=$1 AND r.id=$2 AND r.state='settled' AND r.kind='work'
                  AND r.executor->>'type'='tool' AND r.executor->>'tool'='deploy_release'
                  AND r.outcome='passed' AND r.accepted_by IS NOT NULL AND r.revoked_at IS NULL)")
                .bind(project).bind(run_id).fetch_one(&mut *conn).await?
        }
        Condition::Decision { request_id, option } => {
            sqlx::query_scalar("SELECT EXISTS (
                SELECT 1 FROM decision_input_events e JOIN decision_options o
                ON o.request_id=e.request_id AND o.ordinal=ANY(e.option_ordinals)
                JOIN decision_requests d ON d.request_id=e.request_id
                JOIN stage_runs r ON r.id=d.stage_run_id JOIN project_items i ON i.uid=r.item_uid
                WHERE i.project_id=$1 AND r.state='settled' AND r.outcome IN ('granted','passed')
                  AND e.request_id=$2 AND e.kind='selection' AND o.option_key=$3)")
                .bind(project).bind(request_id).bind(option).fetch_one(&mut *conn).await?
        }
    };
    if !ready {
        return Ok(false);
    }
    sqlx::query("UPDATE project_items SET hold_reason=NULL, hold_text=NULL, hold_condition=NULL, revision=revision+1 WHERE uid=$1")
        .bind(uid).execute(&mut *conn).await?;
    let at = Place {
        project,
        item: Some(uid),
        run: None,
    };
    record(
        conn,
        at,
        "item_waiting",
        actor,
        json!({"condition": condition, "to": null}),
    )
    .await?;
    Ok(true)
}

pub async fn hold(
    pool: &PgPool,
    (project, item): (&str, &str),
    expected: i64,
    mut wanted: Option<Hold>,
    actor: &str,
) -> Result<()> {
    if let Some(hold) = &mut wanted {
        hold.text = hold.text.trim().to_owned();
        if !["blocked", "failed"].contains(&&*hold.reason) {
            let rule = "blocked나 failed만 적습니다. approval은 열린 결정에서 나옵니다.";
            return Err(invalid("waiting_reason_invalid", rule));
        }
        if !(1..=300).contains(&hold.text.chars().count()) {
            return Err(invalid("waiting_text_length", "이유는 1~300자로 적으세요."));
        }
        if hold.condition.is_none() {
            return Err(invalid(
                "waiting_condition_required",
                "사람에게 풀리는 조건을 확인하세요.",
            )
            .with_context("next", "needs_decision"));
        }
    }
    let mut tx = pool.begin().await?;
    lock(&mut tx, project).await?;
    let row: Option<HeldRow> = sqlx::query_as(
        "SELECT uid, revision, board_stage, hold_reason, hold_text, hold_condition FROM project_items
         WHERE project_id = $1 AND id = $2 AND eval IS NULL FOR UPDATE",
    )
    .bind(project)
    .bind(item)
    .fetch_optional(&mut *tx)
    .await?;
    let (uid, revision, stage, reason, text, condition) =
        row.ok_or_else(|| missing("item", item))?;
    let held = reason.zip(text).map(|(reason, text)| Hold {
        reason,
        text,
        condition: condition.map(|by| by.0),
    });
    if held == wanted {
        return Ok(());
    }
    if stage == DONE {
        return Err(conflict("item_finished", "끝난 일감에는 적지 않습니다."));
    }
    fresh("item", expected, revision)?;
    if let Some(condition) = wanted.as_ref().and_then(|hold| hold.condition.as_ref()) {
        validate(&mut tx, project, uid, condition).await?;
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM stage_runs WHERE item_uid=$1 AND state <> 'settled')",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        if running {
            return Err(conflict(
                "item_running",
                "이미 시작한 실행은 먼저 끝내거나 기존 중단 절차를 따르세요.",
            ));
        }
    }
    let change = json!({"from": held, "to": wanted});
    let condition = wanted
        .as_ref()
        .and_then(|hold| hold.condition.as_ref())
        .map(Json);
    let (reason, text) = wanted
        .as_ref()
        .map(|hold| (&hold.reason, &hold.text))
        .unzip();
    sqlx::query(
        "UPDATE project_items SET hold_reason = $2, hold_text = $3, hold_condition=$4,
           revision = revision + 1 WHERE uid = $1",
    )
    .bind(uid)
    .bind(reason)
    .bind(text)
    .bind(condition)
    .execute(&mut *tx)
    .await?;
    let at = Place {
        project,
        item: Some(uid),
        run: None,
    };
    record(&mut tx, at, "item_waiting", actor, change).await?;
    Ok(tx.commit().await?)
}
