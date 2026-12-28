use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::error::Result;
use super::events::{Place, record};
use super::{
    Project, invalid,
    items::{self, Item},
};
use crate::domain::pipeline::{AutomaticWait, Case, Condition, Hold, ItemStatus, Outcome, Run};

enum Progress {
    Pending,
    Satisfied,
    Impossible(String),
}

async fn progress(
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
        Condition::After { at, earlier, .. } => {
            if let Some(event) = earlier
                && matches!(Box::pin(progress(conn,project,uid,event)).await?, Progress::Satisfied) {
                return Ok(Progress::Satisfied);
            }
            sqlx::query_scalar("SELECT CASE WHEN clock_timestamp() >= $1 THEN 'ready' ELSE 'pending' END")
                .bind(at).fetch_optional(&mut *conn).await?
        }
        Condition::ItemReleased { uid: other, .. } => {
            sqlx::query_scalar("WITH RECURSIVE needs(uid) AS (
                SELECT $2::uuid UNION
                SELECT edges.dependency FROM needs n JOIN (
                    SELECT item_uid, depends_on_uid AS dependency FROM project_item_deps WHERE project_id=$1
                    UNION ALL
                    SELECT uid, (hold_condition->>'uid')::uuid FROM project_items
                    WHERE project_id=$1 AND hold_condition->>'kind'='item_released'
                ) edges ON edges.item_uid=n.uid
            ) SELECT CASE WHEN status='cancelled' THEN '기다리던 일감이 취소됐어요: ' || title
                          WHEN released_at IS NOT NULL THEN 'ready'
                          WHEN status='failed' THEN '기다리던 일감이 실패했어요: ' || title ELSE 'pending' END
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
            automatic,
            why,
            earlier,
            ..
        } => {
            if !matches!(
                automatic,
                Some(AutomaticWait::Quota | AutomaticWait::Scheduled | AutomaticWait::UserTime)
            ) || why
                .as_deref()
                .is_none_or(|why| !(1..=300).contains(&why.trim().chars().count()))
            {
                return Err(invalid(
                    "schedule_reason_required",
                    "한도 초기화, 지정 시각에만 가능한 일, 사용자 지정 시각만 가능합니다. 이벤트나 앞 작업으로 대신할 수 없는 이유를 why에 적으세요.",
                ));
            }
            if let Some(why) = why
                && person_wait(conn, why).await?
            {
                return Err(invalid(
                    "waiting_decision_required",
                    "사람의 답변은 게시된 결정 글에 연결하세요.",
                ));
            }
            if let Some(event) = earlier {
                if !matches!(
                    **event,
                    Condition::Deployment { .. } | Condition::ItemReleased { .. }
                ) {
                    return Err(invalid(
                        "waiting_condition_invalid",
                        "더 일찍 풀릴 배포나 앞 작업을 적으세요.",
                    ));
                }
                Box::pin(validate(conn, project, uid, event, text)).await?;
            }
        }
        Condition::ItemReleased {
            required_result, ..
        } if required_result
            .as_deref()
            .is_none_or(|r| r.trim().is_empty()) =>
        {
            return Err(invalid(
                "dependency_result_required",
                "기다리는 결과를 required_result에 적으세요.",
            ));
        }
        _ => {}
    }
    Ok(())
}

async fn dependency(conn: &mut PgConnection, item: &Item, blocked: bool) -> Result<Value> {
    let held = matches!(item.hold_condition, Some(Condition::ItemReleased { .. })) && !blocked;
    if !held && (!blocked || item.hold_condition.is_some()) {
        return Ok(Value::Null);
    }
    let review: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('since', coalesce(e.seq,0), 'condition', i.hold_condition,
           'results',coalesce(e.payload->'changes', e.payload)->'required_results',
           'needs', (SELECT jsonb_object_agg(d.id,d.status) FROM project_items d WHERE d.released_at IS NULL
              AND CASE WHEN $2 THEN d.uid=(i.hold_condition->>'uid')::uuid AND d.project_id=i.project_id
                 ELSE d.uid IN (SELECT depends_on_uid FROM project_item_deps WHERE item_uid=i.uid) END))
         FROM project_items i LEFT JOIN LATERAL (
           SELECT seq, payload FROM project_events WHERE item_uid=i.uid AND
             CASE WHEN $2 THEN kind='item_waiting' ELSE kind='item_created'
                OR kind='item_changed' AND payload->'changes' ? 'depends_on' END
           ORDER BY seq DESC LIMIT 1) e ON true WHERE i.uid=$1",
    )
    .bind(item.uid)
    .bind(held)
    .fetch_one(conn)
    .await?;
    Ok(review)
}

fn failed(review: &Value) -> bool {
    review["needs"]
        .as_object()
        .is_some_and(|needs| needs.values().any(|s| s == "failed" || s == "cancelled"))
}

pub(super) async fn release_hold(
    conn: &mut PgConnection,
    item: &mut Item,
    case: &mut Case,
    ask: bool,
    actor: &str,
) -> Result<()> {
    let Some(condition) = &item.hold_condition else {
        return Ok(());
    };
    match progress(conn, &item.project_id, item.uid, condition).await? {
        Progress::Pending => return Ok(()),
        Progress::Satisfied => {}
        Progress::Impossible(why) => {
            let stopped = |r: &Run| r.ended(Outcome::Stopped) && r.revoked_at.is_none();
            if !ask || case.runs.iter().any(stopped) {
                return Ok(());
            }
            if matches!(condition, Condition::ItemReleased { .. }) {
                let current = dependency(conn, item, false).await?;
                let seen = |r: &Run| r.evidence["hold_review"]["since"] == current["since"];
                if case.runs.iter().any(seen) {
                    return Ok(());
                }
            }
            let question = question(conn, item.uid, &why).await?;
            let mut next = case.clone();
            if next.review_wait(question, Value::Null).is_err() {
                return Ok(());
            }
            *case = next;
        }
    }
    release(conn, &item.project_id, item.uid, condition, actor).await?;
    item.hold_condition = None;
    item.revision += 1;
    Ok(())
}

pub(super) async fn reconsider(
    conn: &mut PgConnection,
    item: &Item,
    case: &mut Case,
    blocked: bool,
    seat: bool,
) -> Result<()> {
    let mut review = dependency(conn, item, blocked).await?;
    let mut escalate = false;
    let since = &review["since"];
    for run in &case.runs {
        let previous = &run.evidence["hold_review"];
        if run.open() && previous["schedule"].is_object() {
            let condition = serde_json::from_value(previous["schedule"]["condition"].clone())
                .map_err(|e| invalid("waiting_condition_invalid", e.to_string()))?;
            let status = progress(conn, &item.project_id, item.uid, &condition).await?;
            if matches!(status, Progress::Satisfied) {
                case.end(run.id, Outcome::Superseded, "이미 풀린 시각 대기입니다.")?;
            }
            return Ok(());
        }
        let asked = &previous["since"];
        if !asked.is_null() && asked == since {
            if run.chose("wait") && failed(&review) {
                escalate = true;
                continue;
            }
            return Ok(());
        }
        if run.open() && !asked.is_null() {
            case.end(run.id, Outcome::Superseded, "앞 작업 대기가 풀렸습니다.")?;
            break;
        }
    }
    let failed = failed(&review);
    if review.is_null()
        || !seat && !failed
        || case.runs.iter().any(Run::open)
        || !matches!(
            item.status,
            ItemStatus::Ready | ItemStatus::Running | ItemStatus::Waiting
        )
    {
        return Ok(());
    }
    let question =
        format!("앞 작업 결과가 꼭 필요한가요? 진행을 고르면 이 대기를 풉니다. {review}");
    review["escalate"] = json!(escalate);
    Ok(case.review_wait(question, review)?)
}

pub(super) async fn apply(
    conn: &mut PgConnection,
    project: &Project,
    item: &mut Item,
    (needs, blocked): (&mut Vec<String>, &mut bool),
    run: Run,
    actor: &str,
) -> Result<()> {
    let review = &run.evidence["hold_review"];
    let keep = run.chose("wait");
    let (id, uid) = (&item.project_id, item.uid);
    if !review["schedule"].is_null() {
        if keep {
            let expected = review["revision"].as_i64().unwrap_or_default();
            super::fresh("item", expected, item.revision)?;
            let hold: Hold = serde_json::from_value(review["schedule"].clone())
                .map_err(|e| invalid("invalid_body", e.to_string()))?;
            if let Some(condition) = &hold.condition {
                validate(conn, id, uid, condition, &hold.text).await?;
            }
            item.hold_condition.clone_from(&hold.condition);
            item.revision += 1;
            write_hold(conn, id, uid, json!({"from":null,"to":hold}), actor).await?;
        }
    } else if keep {
        let current = dependency(conn, item, *blocked).await?;
        if failed(&current) {
            return Err(invalid(
                "waiting_condition_invalid",
                "앞 작업이 실패하거나 취소되었습니다. 대기를 풀거나 사용자에게 물으세요.",
            ));
        }
    } else if dependency(conn, item, *blocked).await?["since"] == review["since"] {
        if let Some(condition) = item.hold_condition.take() {
            release(conn, &item.project_id, uid, &condition, actor).await?;
        } else {
            project
                .edit_at(conn, item.pipeline_revision_id.is_some())
                .await?;
            needs.retain(|id| review["needs"].get(id).is_none());
            items::depend(conn, item, true, needs).await?;
            *blocked = false;
            if item.status == ItemStatus::Waiting {
                item.status = ItemStatus::Ready;
            }
        }
        item.revision += 1;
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

async fn question(conn: &mut PgConnection, uid: Uuid, why: &str) -> Result<String> {
    let text: Option<String> =
        sqlx::query_scalar("SELECT hold_text FROM project_items WHERE uid=$1")
            .bind(uid)
            .fetch_one(conn)
            .await?;
    let why: String = why.chars().take(240).collect();
    Ok(format!("{}\n{why}", text.unwrap_or_default()))
}

async fn release(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
    actor: &str,
) -> Result<()> {
    let change = json!({"condition":condition,"to":null});
    write_hold(conn, project, uid, change, actor).await
}

pub(super) async fn write_hold(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    change: Value,
    actor: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE project_items SET hold_reason = $2::jsonb->>'reason', hold_text = $2->>'text', hold_condition=$2->'condition',
           stage_entered_at = CASE WHEN (hold_reason,hold_condition) IS DISTINCT FROM ($2->>'reason',$2->'condition')
               THEN NOW() ELSE stage_entered_at END,
           revision = revision + 1 WHERE uid = $1",
    )
    .bind(uid)
    .bind(&change["to"])
    .execute(&mut *conn)
    .await?;
    let at = Place {
        project,
        item: Some(uid),
        run: None,
    };
    record(conn, at, "item_waiting", actor, change).await
}
