use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use super::error::Result;
use super::events::{Place, record};
use super::invalid;
use crate::domain::pipeline::Condition;

pub(super) enum Progress {
    Pending,
    Satisfied,
    Impossible(String),
}

pub(super) async fn progress(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
) -> Result<Progress> {
    let result: Option<String> = match condition {
        Condition::OwnerDevice {} => {
            let ready = crate::db::user_sessions::owner_device_connected(conn).await?;
            return Ok(if ready { Progress::Satisfied } else { Progress::Pending });
        }
        Condition::After { at, .. } => {
            sqlx::query_scalar("SELECT CASE WHEN clock_timestamp() >= $1 THEN 'ready' ELSE 'pending' END")
                .bind(at).fetch_optional(&mut *conn).await?
        }
        Condition::ItemReleased { uid: other } => {
            sqlx::query_scalar("WITH RECURSIVE needs(uid) AS (
                SELECT $2::uuid UNION
                SELECT edges.dependency FROM needs n JOIN (
                    SELECT item_uid, depends_on_uid AS dependency FROM project_item_deps WHERE project_id=$1
                    UNION ALL
                    SELECT uid, (hold_condition->>'uid')::uuid FROM project_items
                    WHERE project_id=$1 AND hold_condition->>'kind'='item_released'
                ) edges ON edges.item_uid=n.uid
            ) SELECT CASE WHEN status='cancelled' THEN '기다리던 일감이 취소됐어요: ' || title
                          WHEN released_at IS NOT NULL THEN 'ready' ELSE 'pending' END
                FROM project_items WHERE project_id=$1 AND uid=$2 AND eval IS NULL
                  AND NOT EXISTS (SELECT 1 FROM needs WHERE uid=$3)")
                .bind(project).bind(other).bind(uid).fetch_optional(&mut *conn).await?
        }
        Condition::Deployment { run_id } => {
            sqlx::query_scalar("SELECT CASE
                  WHEN r.revoked_at IS NOT NULL THEN '기다리던 배포가 취소됐어요: ' || i.title
                  WHEN r.state <> 'settled' THEN 'pending'
                  WHEN r.outcome <> 'passed' THEN '기다리던 배포가 끝나지 못했어요: ' || i.title
                  WHEN r.accepted_by IS NOT NULL THEN 'ready' ELSE 'pending' END
                FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
                WHERE i.project_id=$1 AND i.uid<>$2 AND r.id=$3
                  AND r.kind='work' AND r.executor->>'type'='tool'
                  AND r.executor->>'tool'='deploy_release'")
                .bind(project).bind(uid).bind(run_id).fetch_optional(&mut *conn).await?
        }
        Condition::Decision { request_id, option, .. } => {
            sqlx::query_scalar("SELECT CASE
                  WHEN r.revoked_at IS NOT NULL THEN '기다리던 결정이 취소됐어요: ' || d.title
                  WHEN r.state='settled' AND r.outcome IN ('granted','passed','failed','stopped')
                      AND r.verdict->>'choice'=o.option_key AND e.event_id IS NOT NULL AND o.ordinal=ANY(e.option_ordinals) THEN 'ready'
                  WHEN r.state='settled' AND r.verdict->>'choice'=o.option_key
                      THEN '선택 기록을 확인할 수 없어요: ' || d.title
                  WHEN r.state='settled' AND r.verdict->>'choice' IS NULL
                      THEN '기다리던 결정이 고르지 않은 채 끝났어요: ' || d.title
                  WHEN r.state='settled' OR NOT (o.ordinal=ANY(e.option_ordinals))
                      THEN '기다리던 결정이 다른 선택으로 끝났어요: ' || d.title
                  WHEN e.event_id IS NULL AND d.closed_at IS NOT NULL
                      THEN '기다리던 결정이 고르지 않은 채 닫혔어요: ' || d.title
                  ELSE 'pending' END
                FROM decision_requests d JOIN stage_runs r ON r.id=d.stage_run_id
                JOIN project_items i ON i.uid=r.item_uid JOIN decision_options o USING (request_id)
                LEFT JOIN decision_input_events e ON e.request_id=d.request_id AND e.kind='selection'
                  AND e.requester_agent_id=d.requester_agent_id AND e.logical_channel_id=d.target_channel_id
                WHERE i.project_id=$1 AND i.uid<>$2 AND d.request_id=$3 AND o.option_key=$4")
                .bind(project).bind(uid).bind(request_id).bind(option).fetch_optional(&mut *conn).await?
        }
    };
    if let Condition::Decision {
        after,
        owner_device,
        ..
    } = condition
        && result.as_deref() == Some("ready")
    {
        if let Some(at) = after {
            let ready: bool = sqlx::query_scalar("SELECT clock_timestamp() >= $1")
                .bind(at)
                .fetch_one(&mut *conn)
                .await?;
            if !ready {
                return Ok(Progress::Pending);
            }
        }
        if *owner_device == Some(true)
            && !crate::db::user_sessions::owner_device_connected(conn).await?
        {
            return Ok(Progress::Pending);
        }
    }
    Ok(match result.as_deref() {
        Some("ready") => Progress::Satisfied,
        Some("pending") => Progress::Pending,
        _ => Progress::Impossible(
            result.unwrap_or_else(|| "기다리던 조건을 더는 확인할 수 없어요.".to_owned()),
        ),
    })
}

pub(super) async fn validate(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
    text: &str,
) -> Result<()> {
    if matches!(
        progress(conn, project, uid, condition).await?,
        Progress::Impossible(_)
    ) {
        return Err(invalid(
            "waiting_condition_invalid",
            "같은 프로젝트의 풀릴 조건을 다시 확인하세요.",
        ));
    }
    match condition {
        Condition::Decision {
            request_id, option, ..
        } => {
            let posted: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                SELECT 1 FROM decision_publications p JOIN decision_requests d USING(request_id)
                JOIN stage_runs r ON r.id=d.stage_run_id JOIN project_items i ON i.uid=r.item_uid
                JOIN decision_options o USING(request_id)
                WHERE i.project_id=$2 AND i.uid<>$3 AND d.request_id=$1 AND o.option_key=$4
                AND p.state='disabled' AND d.forum_deleted_at IS NULL AND i.eval IS NULL
                AND p.forum_thread_id ~ '^[1-9][0-9]*$' AND p.forum_message_id ~ '^[1-9][0-9]*$'
                AND (d.expires_at IS NULL OR d.expires_at > NOW() OR EXISTS (
                    SELECT 1 FROM decision_input_events e WHERE e.request_id=d.request_id AND e.kind='selection')))",
            )
            .bind(request_id)
            .bind(project)
            .bind(uid)
            .bind(option)
            .fetch_one(&mut *conn)
            .await?;
            if !posted {
                return Err(invalid(
                    "waiting_decision_required",
                    "게시된 결정 글의 request_id와 option을 넣으세요.",
                ));
            }
        }
        Condition::After { .. } | Condition::OwnerDevice {}
            if matches!(condition, Condition::OwnerDevice {})
                || person_wait(conn, text).await? =>
        {
            return Err(invalid(
                "waiting_decision_required",
                "게시된 decision의 request_id와 option을 넣고 시각과 기기 조건은 after, owner_device로 더하세요.",
            ));
        }
        Condition::After {
            automatic: None, ..
        } => {
            let automatic: bool = sqlx::query_scalar(
                "SELECT $1::text ~* '^(재시도|다시 *해 *보기|한도 *(풀림|해제|초기화)|retry|quota reset)( *대기)?$'"
            ).bind(text).fetch_one(conn).await?;
            if !automatic {
                return Err(invalid(
                    "waiting_decision_required",
                    "사람을 기다리면 decision의 request_id와 option, after를 넣으세요. 자동 대기는 automatic(retry, quota, scheduled)을 넣으세요.",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) async fn has_open_choice(conn: &mut PgConnection, run: Uuid) -> Result<bool> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM stage_runs r WHERE r.id=$1 AND r.state <> 'settled'
         AND r.revoked_at IS NULL AND EXISTS (",
        super::phases::open_choice!(),
        "))"
    ))
    .bind(run)
    .fetch_one(conn)
    .await?)
}

pub(super) async fn person_wait(conn: &mut PgConnection, text: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT $1::text ~* ",
        super::phases::person_wait_pattern!()
    ))
    .bind(text)
    .fetch_one(conn)
    .await?)
}

pub(super) async fn question(conn: &mut PgConnection, uid: Uuid, why: &str) -> Result<String> {
    let text: Option<String> =
        sqlx::query_scalar("SELECT hold_text FROM project_items WHERE uid=$1")
            .bind(uid)
            .fetch_one(conn)
            .await?;
    let why: String = why.chars().take(240).collect();
    Ok(format!("{}\n{why}", text.unwrap_or_default()))
}

pub(super) async fn release(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
    actor: &str,
) -> Result<()> {
    sqlx::query("UPDATE project_items SET hold_reason=NULL, hold_text=NULL, hold_condition=NULL, stage_entered_at=NOW(), revision=revision+1 WHERE uid=$1")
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
    Ok(())
}
