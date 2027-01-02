use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::error::Result;
use super::events::record;
use super::hold::{Progress, issue_progress, write_hold};
use super::{
    invalid,
    items::{self, Item},
};
use crate::domain::pipeline::{AutomaticWait, Case, Condition, ItemStatus, Outcome, Run};

pub(super) async fn join_device(
    conn: &mut PgConnection,
    item: &Item,
    run: &mut Run,
    history: &[Run],
) -> Result<()> {
    if run.kind != crate::domain::pipeline::Kind::Ask || run.evidence["hold_review"].is_object() {
        return Ok(());
    }
    let Some(ask) = &run.input.ask else {
        return Ok(());
    };
    let source = history.iter().rev().find(|by| {
        by.beside(run)
            && by.ended(Outcome::NeedsDecision)
            && by.input_digest == run.input_digest
            && by.input.ask == run.input.ask
    });
    let Some(source) = source else {
        return Ok(());
    };
    let resource = source
        .resource
        .as_deref()
        .or_else(|| item.spec.input["resource"].as_str())
        .filter(|name| !name.trim().is_empty());
    let text = ask.question.to_lowercase().replace(' ', "");
    let device = [
        "기기",
        "장치",
        "아이패드",
        "아이폰",
        "화면",
        "device",
        "ipad",
        "iphone",
    ]
    .iter()
    .any(|s| text.contains(*s))
        || resource.is_some_and(|id| text.contains(&id.to_lowercase()));
    let unlock = ["잠금", "잠겨", "unlock"].iter().any(|s| text.contains(*s));
    let marked = source.evidence["owner_device"] == true || text.contains("owner_device");
    if !(marked || device && unlock) {
        return Ok(());
    }
    let group = resource
        .map(|id| format!("resource:{id}"))
        .unwrap_or_else(|| format!("project:{}", item.project_id));
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('device_wait:' || $1))")
        .bind(&group)
        .execute(&mut *conn)
        .await?;
    let lead: Option<Uuid> = sqlx::query_scalar(
        "SELECT r.id FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
         JOIN projects p ON p.id=i.project_id
         WHERE r.state <> 'settled' AND r.revoked_at IS NULL AND r.item_uid <> $1
           AND p.control='running' AND p.control_epoch=r.control_epoch
           AND r.evidence->>'device_group'=$2 ORDER BY r.reserved_at,r.id LIMIT 1",
    )
    .bind(item.uid)
    .bind(&group)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(lead) = lead {
        run.evidence["device_lead"] = json!(lead);
        return Ok(());
    }
    let held: Option<Value> = sqlx::query_scalar(
        "SELECT hold_condition FROM project_items
         WHERE project_id=$1 AND uid <> $2 AND eval IS NULL AND status NOT IN ('done','cancelled','failed')
           AND (hold_condition->>'kind'='owner_device' OR
                hold_condition->>'kind'='decision' AND hold_condition->>'owner_device'='true')
           AND (input->>'resource' IS NULL OR input->>'resource'=$3) ORDER BY uid LIMIT 1"
    ).bind(&item.project_id).bind(item.uid).bind(resource).fetch_optional(conn).await?;
    if let Some(condition) = held {
        run.evidence["device_hold"] = condition;
    } else {
        run.evidence["device_group"] = json!(group);
    }
    Ok(())
}

pub async fn follow_device(
    pool: &sqlx::PgPool,
    spaces: &super::Workspaces,
    item: &Item,
    run: &Run,
    actor: &str,
) -> Result<()> {
    let mut choice = None;
    let mut outcome = Outcome::Stopped;
    if let Some(id) = run.evidence["device_lead"].as_str() {
        let id = id
            .parse()
            .map_err(|_| invalid("device_wait", "기기 대상을 확인하세요."))?;
        let lead = super::runs::get(pool, id).await?;
        if lead.open() && lead.revoked_at.is_none() {
            return Ok(());
        }
        if lead.ended(Outcome::Granted) && lead.revoked_at.is_none() {
            choice = lead.verdict.and_then(|v| v.choice);
        } else if !lead.ended(Outcome::Stopped) {
            outcome = Outcome::Errored;
        }
    } else {
        let condition = serde_json::from_value(run.evidence["device_hold"].clone())
            .map_err(|_| invalid("device_wait", "기기 조건을 확인하세요."))?;
        let mut conn = pool.acquire().await?;
        match progress(&mut conn, &item.project_id, item.uid, &condition).await? {
            Progress::Pending => return Ok(()),
            Progress::Satisfied => choice = Some("go".to_owned()),
            Progress::Impossible(_) => {}
        }
    }
    let options = run.input.ask.iter().flat_map(|ask| &ask.options);
    let keys = options.map(|by| by.key.as_ref().unwrap_or(&by.label).as_str());
    let resume = |key: &str| {
        matches!(
            key,
            "go" | "unlock"
                | "unlocked"
                | "continue"
                | "resume"
                | "retry"
                | "ready"
                | "yes"
                | "풀었어요"
                | "계속"
        )
    };
    let answer = choice.as_deref().and_then(|key| {
        keys.clone()
            .find(|k| *k == key)
            .or_else(|| keys.clone().find(|k| resume(key) && resume(k)))
    });
    super::runs::change(pool, spaces, item.uid, true, actor, |fresh| {
        if fresh.admits(run) && fresh.case.runs.contains(run) {
            if let Some(key) = answer {
                fresh
                    .case
                    .choose(run.id, key, Some("같은 기기에 대한 답을 반영했어요."))?;
            } else {
                fresh
                    .case
                    .end(run.id, outcome, "기기 잠금 해제를 확인하지 못했어요.")?;
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

async fn progress(
    conn: &mut PgConnection,
    project: &str,
    uid: Uuid,
    condition: &Condition,
) -> Result<Progress> {
    let result: Option<String> = match condition {
        Condition::IssueClosed { repo, issue_number } => return issue_progress(conn, repo, *issue_number).await,
        Condition::OwnerDevice {} => {
            let ready = crate::db::user_sessions::owner_device_connected(conn).await?;
            return Ok(if ready { Progress::Satisfied } else { Progress::Pending });
        }
        Condition::After { pending: Some(true), .. } => return Ok(Progress::Pending),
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
    Ok(Progress::from_status(result))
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
    let human = || {
        invalid(
            "waiting_decision_required",
            "게시된 결정 글의 request_id와 option을 넣으세요.",
        )
    };
    match condition {
        Condition::Decision {
            request_id, option, ..
        } => {
            let posted: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                SELECT 1 FROM decision_publication_status p JOIN decision_requests d USING(request_id)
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
                return Err(human());
            }
        }
        Condition::OwnerDevice {} => return Err(human()),
        Condition::After {
            automatic,
            why,
            earlier,
            ..
        } => {
            let why = why.as_deref().unwrap_or_default().trim();
            if person_wait(conn, text).await? || person_wait(conn, why).await? {
                return Err(human());
            }
            use AutomaticWait::{Quota, Scheduled, UserTime};
            let allowed = matches!(automatic, Some(Quota | Scheduled | UserTime));
            if !allowed || !(1..=300).contains(&why.chars().count()) {
                let reason = "한도 초기화, 지정 시각에만 가능한 일, 사용자 지정 시각만 가능합니다. 이벤트나 앞 작업으로 대신할 수 없는 이유를 why에 적으세요.";
                return Err(invalid("schedule_reason_required", reason));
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

async fn dependency(
    conn: &mut PgConnection,
    item: &Item,
    case: &Case,
    blocked: bool,
) -> Result<Value> {
    let split = item.hold_condition.is_none() && case.split().is_some();
    let held = match &item.hold_condition {
        Some(Condition::After { pending, .. }) if *pending == Some(true) => true,
        Some(Condition::ItemReleased { .. }) if !blocked => true,
        None if blocked => false,
        _ => return Ok(Value::Null),
    };
    let review: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('since', coalesce(e.seq,0), 'hold', CASE WHEN $2 THEN e.payload->'to' END) ||
         CASE WHEN i.hold_condition->>'kind'='after' THEN jsonb_build_object('summary',
            concat_ws(' · ', to_char((i.hold_condition->>'at')::timestamptz AT TIME ZONE 'Asia/Seoul',
                'YYYY-MM-DD HH24:MI \"KST\"'), i.hold_text, i.hold_condition->>'why'))
         ELSE (
           SELECT jsonb_build_object('needs',jsonb_object_agg(d.id,d.status),
             'results',coalesce(e.payload->'changes',e.payload)->'required_results',
             'summary',string_agg(concat_ws(' · ', d.title, CASE WHEN $2
               THEN concat_ws(' · ', i.hold_text, i.hold_condition->>'required_result')
               ELSE coalesce(e.payload->'changes',e.payload)->'required_results'->>d.id END,
               CASE d.status WHEN 'failed' THEN '실패' WHEN 'cancelled' THEN '취소' END), ', ' ORDER BY d.id))
             || CASE WHEN $3 THEN jsonb_build_object('split', string_agg('‘' || d.title || '’ ' ||
               CASE d.status WHEN 'failed' THEN '실패' ELSE '취소' END, ', ' ORDER BY d.id)) ELSE '{}' END
           FROM project_items d WHERE (d.released_at IS NULL OR $3 AND d.id = ANY($4))
             AND d.status IN ('failed','cancelled')
             AND CASE WHEN $2 THEN d.uid=(i.hold_condition->>'uid')::uuid AND d.project_id=i.project_id
               ELSE d.uid IN (SELECT depends_on_uid FROM project_item_deps WHERE item_uid=i.uid)
                 AND NOT EXISTS (SELECT 1 FROM project_item_deps mine
                   JOIN project_item_deps its USING (item_uid) JOIN stage_runs r USING (item_uid)
                   JOIN project_items p ON p.uid=r.item_uid
                   WHERE mine.depends_on_uid=i.uid AND its.depends_on_uid=d.uid
                     AND p.status NOT IN ('done','cancelled')
                     AND r.evidence->'split' ?& ARRAY[i.id,d.id]) END
           HAVING count(*) > 0) END
         FROM project_items i LEFT JOIN LATERAL (
           SELECT seq, payload FROM project_events WHERE item_uid=i.uid AND
             CASE WHEN $2 THEN kind='item_waiting' ELSE kind='item_created'
                OR kind='item_changed' AND payload->'changes' ? 'depends_on' END
           ORDER BY seq DESC LIMIT 1) e ON true WHERE i.uid=$1",
    )
    .bind(item.uid)
    .bind(held)
    .bind(split)
    .bind(Vec::from_iter(case.children()))
    .fetch_one(conn)
    .await?;
    Ok(review.unwrap_or_default())
}

pub(super) async fn release_hold(
    conn: &mut PgConnection,
    item: &mut Item,
    case: &mut Case,
    ask: bool,
    actor: &str,
) -> Result<bool> {
    let Some(condition) = &item.hold_condition else {
        return Ok(false);
    };
    match progress(conn, &item.project_id, item.uid, condition).await? {
        Progress::Pending => return Ok(false),
        Progress::Satisfied => {}
        Progress::Impossible(why) => {
            let stopped = |r: &Run| r.ended(Outcome::Stopped) && r.revoked_at.is_none();
            if !ask || case.runs.iter().any(stopped) {
                return Ok(true);
            }
            if !dependency(conn, item, case, false).await?.is_null() {
                return Ok(false);
            }
            let why: String = why.chars().take(240).collect();
            let question = format!("{}\n{why}", item.hold_text.as_deref().unwrap_or_default());
            if case.review_wait(question, Value::Null).is_err() {
                return Ok(true);
            }
        }
    }
    write_hold(
        conn,
        item.at(),
        json!({"condition":condition,"to":null}),
        actor,
    )
    .await?;
    item.hold_condition = None;
    item.revision += 1;
    Ok(false)
}

fn same_review(old: &Value, current: &Value) -> bool {
    old["since"] == current["since"] && old["needs"] == current["needs"]
}

pub(super) async fn current_review(
    conn: &mut PgConnection,
    item: &Item,
    case: &mut Case,
    blocked: bool,
) -> Result<Value> {
    let review = dependency(conn, item, case, blocked).await?;
    let stale = |run: &&Run| {
        let old = &run.evidence["hold_review"];
        run.open() && old.is_object() && !same_review(old, &review)
    };
    if let Some(run) = case.runs.iter().find(stale) {
        case.end(run.id, Outcome::Superseded, "앞 작업 상태가 바뀌었습니다.")?;
    }
    Ok(review)
}

pub(super) async fn reconsider(
    conn: &mut PgConnection,
    item: &Item,
    case: &mut Case,
    blocked: bool,
) -> Result<()> {
    let review = current_review(conn, item, case, blocked).await?;
    let asked = |run: &&Run| same_review(&run.evidence["hold_review"], &review);
    if review.is_null()
        || case.runs.iter().any(Run::open)
        || case
            .runs
            .iter()
            .rev()
            .find(asked)
            .is_some_and(|run| !case.review_due(run))
        || !matches!(
            item.status,
            ItemStatus::Ready | ItemStatus::Running | ItemStatus::Waiting
        )
    {
        return Ok(());
    }
    let needs = review["summary"].as_str().unwrap_or_default();
    let question = match review["split"].as_str() {
        Some(lost) => {
            let lost: String = lost.chars().take(600).collect();
            format!(
                "‘{}’에서 나눈 일감이 멈췄어요: {lost}. 그 일감을 다시 열면 이어 가요. 다시 나누기를 고르면 남은 완료 기준을 새 일감으로 나눠요.",
                item.title
            )
        }
        None => format!("{needs} — 이 대기를 풀고 진행할까요?"),
    };
    Ok(case.review_wait(question, review)?)
}

pub(super) async fn apply(
    conn: &mut PgConnection,
    item: &mut Item,
    (needs, blocked): (&mut Vec<String>, &mut bool),
    run: Run,
    actor: &str,
) -> Result<()> {
    let review = &run.evidence["hold_review"];
    let keep = run.chose("wait");
    let (id, uid) = (&item.project_id, item.uid);
    if keep
        && let Some(Condition::After {
            pending, earlier, ..
        }) = &mut item.hold_condition
    {
        *pending = None;
        if let Some(event) = earlier.as_deref()
            && matches!(
                progress(conn, id, uid, event).await?,
                Progress::Impossible(_)
            )
        {
            *earlier = None;
        }
        let mut hold = review["hold"].clone();
        hold["condition"] = json!(item.hold_condition);
        let change = json!({"from":review["hold"],"to":hold,"review":run.id});
        write_hold(conn, item.at(), change, actor).await?;
        item.revision += 1;
    } else if !keep {
        if let Some(condition) = item.hold_condition.take() {
            let change = json!({"condition":condition,"to":null,"removed":review["needs"],"review":run.id,"blocked":*blocked});
            write_hold(conn, item.at(), change, actor).await?;
        } else {
            needs.retain(|id| review["needs"].get(id).is_none());
            items::depend(conn, item, true, needs).await?;
            let left = "SELECT EXISTS (SELECT 1 FROM project_item_deps JOIN project_items d
                ON d.uid = depends_on_uid WHERE item_uid = $1 AND d.released_at IS NULL)";
            let left = sqlx::query_scalar(left).bind(uid);
            *blocked = left.fetch_one(&mut *conn).await?;
            let changes = json!({"depends_on":needs,"required_results":review["results"]});
            let change = json!({"changes":changes,"removed":review["needs"],"review":run.id,"blocked":*blocked});
            record(conn, item.at(), "item_changed", actor, change).await?;
            if *blocked {
                item.status_reason = Some(json!({"blocked_by":needs}));
            } else if item.status == ItemStatus::Waiting {
                item.status = ItemStatus::Ready;
            }
        }
        item.revision += 1;
    }
    Ok(())
}

pub const TURN_WAIT_STATE: &str = concat!(
    "SELECT EXISTS (SELECT FROM (",
    super::phases::open_choice!("s.active_turn_nonce=$4 AND s.channel_id=$1 AND s.provider=$2"),
    ") choice WHERE card->>'provider'=$2 AND card#>>'{prompt,nonblocking}' IS DISTINCT FROM 'true'
     UNION ALL
     SELECT FROM decision_requests d WHERE d.closed_at IS NULL
       AND (d.expires_at IS NULL OR d.expires_at>now())
       AND NOT EXISTS (SELECT FROM decision_input_events e WHERE e.request_id=d.request_id AND e.kind='selection')
       AND (EXISTS (SELECT FROM stage_runs r WHERE r.id=d.stage_run_id AND r.evidence->>'turn_id'=$3
               AND r.state<>'settled' AND r.revoked_at IS NULL)
         OR EXISTS (SELECT FROM routine_runs rr WHERE rr.decision_request_id=d.request_id
               AND rr.turn_id=$3 AND rr.status='paused'))),
     EXISTS (SELECT FROM sessions WHERE channel_id=$1 AND provider=$2 AND active_turn_nonce=$4
             AND instance_id=$5 AND closed_at IS NULL AND status IN ('turn_active','working'))"
);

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
