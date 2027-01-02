use std::collections::BTreeMap;
use std::ops::ControlFlow::{self, Break, Continue};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sqlx::{PgPool, PgTransaction};
use uuid::Uuid;

use super::{Ask, AskError, images, recommendation, requester, runtime, store_on};
use crate::config::Config;
use crate::db::projects::runs::{self, Open};
use crate::db::projects::{self, ProjectError, conflict, events, invalid};
use crate::domain::decision_options::AskOption;
use crate::domain::pipeline::{Draft, Kind, OutputKind, Run, Work, digest};
use crate::services::chat::local_api;
use crate::services::project_engine::{
    DecisionClose, DecisionConclusion,
    agent::owner_route,
    decision::{asker, review_options, worker_question},
    rules::{answer_goals, check_group, prepare},
};

fn draft<'a>(open: &'a Open, run: &Run, key: &str) -> Option<&'a Draft> {
    let ask = run.input.ask.as_ref()?;
    let (made, name) = match ask.accepts.get(key) {
        Some((id, name)) => (vec![*id], &**name),
        None => {
            let seen = run.input.refs.iter().map(|by| by.run_id);
            (seen.collect(), key.strip_prefix("pick-")?)
        }
    };
    let made = open.case.runs.iter().filter(|by| made.contains(&by.id));
    let mut drafts = made.flat_map(|by| by.outputs.iter().flatten());
    drafts.find(|draft| draft.name == name)
}

#[derive(PartialEq)]
enum Preview {
    Option(String, String),
    Output(String, Option<String>),
}

type Check = (u64, Ask, Vec<Preview>);

fn chosen_images(open: &Open, run: &Run, files: &mut Vec<Preview>) {
    let Some(stage) = open
        .case
        .definition
        .stage(&run.stage_id)
        .filter(|_| run.kind == Kind::Work)
    else {
        return;
    };
    let (Work::Decision { decision }, Some(judged)) = (&stage.run, stage.judges()) else {
        return;
    };
    let Some(names) = &decision.images else {
        return;
    };
    let source = run
        .input
        .refs
        .iter()
        .find(|r| r.stage == judged && r.key == run.instance_key)
        .and_then(|r| {
            open.case
                .runs
                .iter()
                .find(|by| by.id == r.run_id && by.at(judged, &run.instance_key))
        });
    for name in names {
        let before = files.len();
        if let Some(source) = source {
            for draft in source
                .outputs
                .iter()
                .flatten()
                .filter(|d| run.input.candidates.contains(&d.name))
            {
                if let Some(by) = draft.outputs.get(name)
                    && by.kind == OutputKind::File
                    && run
                        .input
                        .refs
                        .iter()
                        .any(|r| r.run_id == source.id && r.output == *name && r.hash == by.hash)
                {
                    files.push(Preview::Output(name.clone(), Some(by.hash.clone())));
                }
            }
        }
        if files.len() == before {
            files.push(Preview::Output(name.clone(), None));
        }
    }
}

pub async fn submit(
    pool: &PgPool,
    config: &Config,
    id: Uuid,
    actor: &str,
    token: Option<&str>,
    report: &Value,
    owner: &str,
) -> Result<Value, ProjectError> {
    let auth = (actor, token, owner);
    let mut ready = None;
    loop {
        let (channel, mut ask, files) =
            match Box::pin(submit_once(pool, config, id, auth, report, ready)).await? {
                Break(reply) => return Ok(reply),
                Continue(check) => check,
            };
        let scores = super::review(pool, &ask, channel).await.map_err(refused)?;
        (ask.images, ask.image_notice) = previews(id, &files).await?;
        ready = Some(((channel, ask, files), scores));
    }
}

async fn submit_once(
    pool: &PgPool,
    config: &Config,
    id: Uuid,
    (actor, token, owner): (&str, Option<&str>, &str),
    report: &Value,
    ready: Option<(Check, recommendation::Scores)>,
) -> Result<ControlFlow<Value, Check>, ProjectError> {
    let denied = || conflict("token_mismatch", "이 점검을 맡은 쪽만 제출할 수 있습니다.");
    if crate::db::global_stop::current(pool).await?.is_some() {
        return Err(denied());
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT 1 FROM agents WHERE id=$1 FOR SHARE")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let goal = report["goal_review"].as_str();
    let review_project = goal.or_else(|| report["rule_review"].as_str());
    let pending = if let Some(project) = review_project {
        let p = projects::lock(&mut tx, project).await?;
        let rows = events::pending_reviews(&mut tx, project, true, goal.is_some()).await?;
        let row = rows
            .into_iter()
            .find(|r| r["review"] == id.to_string())
            .ok_or_else(denied)?;
        Some((p, row))
    } else {
        None
    };
    let valid = |p: &projects::Project, r: &Value, recipient: Value| {
        (p.live() || goal.is_some() && p.status == crate::domain::pipeline::ProjectStatus::Active)
            && asker(config, p) == actor
            && r["recipient"] == recipient
            && r["token"] == digest(&token)
    };
    let spec = &report["decision"];
    let mut created = None;
    if let Some((p, mut review)) = pending {
        let second = review["recipient"][1]
            .as_str()
            .filter(|_| goal.is_some() && review["goals"][0]["step"] == "second");
        let route = owner_route(&mut *tx, actor, Some(&p), second)
            .await
            .map_err(|_| denied())?;
        let channel = route.1;
        if !valid(&p, &review, route.recipient(actor)) || review["proposals"] == json!([]) {
            return Err(denied());
        }
        if goal.is_some() {
            let states = p.goal_states(&mut tx).await?;
            if !answer_goals(&mut tx, &p, &review, &states, Some(report)).await? {
                return Err(denied());
            }
            tx.commit().await?;
            return Ok(Break(json!({"accepted":true})));
        }
        if review["revision"] != p.pipeline_revision {
            let code = "pipeline_revision_conflict";
            return Err(conflict(code, "단계 정의가 바뀌었습니다."));
        }
        let mut kind = "rule_answer";
        if let Some(left) = review["proposals"].as_array() {
            if spec.is_null() {
                return Err(approval(&review));
            }
            let changes = left.iter().filter_map(|edit| edit["key"].as_str());
            let keys = changes
                .chain(["keep"])
                .map(|key| (key, (None, false)))
                .collect();
            let ask = ask_for_run(actor, id, spec, keys, owner, false)?;
            let check = (channel, ask, vec![]);
            let Some(ready) = ready else {
                tx.rollback().await?;
                return Ok(Continue(check));
            };
            let (request, saved) = save(&mut tx, check, owner, ready).await?;
            created = saved;
            if review["request"].is_string() {
                return Ok(Break(json!({"accepted":true,"request_id":request})));
            }
            review["request"] = json!(request);
        } else if ready.is_some() {
            return Err(denied());
        } else {
            check_group(&report["proposals"], &review["groups"])?;
            let (ready, left) =
                prepare(pool, &mut tx, config, &p, &report["proposals"], None).await?;
            review["automatic"] = ready.into_iter().map(|(edit, _, _)| edit).collect();
            if !left.is_empty() {
                kind = "rule_proposed";
            }
            review["proposals"] = Value::Array(left);
        }
        events::record(&mut tx, p.at(), kind, actor, review.clone()).await?;
        finish(pool, tx, created).await?;
        if kind == "rule_proposed" {
            return Err(approval(&review));
        }
        let request = &review["request"];
        return Ok(Break(
            json!({"accepted":true,"revision":p.pipeline_revision,"request_id":request}),
        ));
    }
    let uid = runs::get(pool, id).await?.item_uid;
    let hold = report.get("hold_choice");
    let mut open = runs::open(&mut tx, uid, hold.is_some(), &config.workspaces).await?;
    let active = |r: &Run| r.id == id && r.open();
    let index = open.case.runs.iter().position(active).ok_or_else(denied)?;
    let run = &open.case.runs[index];
    let review = &run.evidence["limit_review"];
    let route = owner_route(&mut *tx, actor, Some(&open.project), None)
        .await
        .map_err(|_| denied())?;
    let channel = route.1;
    if !open.admits(run) || !valid(&open.project, review, route.recipient(actor)) {
        return Err(denied());
    }
    let (retry, owner_only) = review_options(&open, run);
    let short = worker_question(run) && owner_only.is_none();
    if hold.is_some() || report.get("choice").is_some() {
        let reason = report["reason"]
            .as_str()
            .filter(|why| !why.trim().is_empty());
        let pending = review["escalation"].is_null();
        let choice = if short && hold.is_none() && pending && report["forward"] != true {
            report["choice"].as_str().ok_or_else(denied)?
        } else if let Some(hold) = hold {
            if !run.evidence["hold_review"].is_object() || !pending {
                return Err(denied());
            }
            let choice = hold.as_str().unwrap_or_default();
            let asked = run.input.ask.iter().flat_map(|ask| &ask.options);
            let allowed: Vec<_> = asked
                .filter(|option| !option.ends_item)
                .filter_map(|option| option.key.as_deref())
                .collect();
            if reason.is_none() || !allowed.contains(&choice) {
                let why = format!("{} 중 하나와 이유를 적으세요.", allowed.join(", "));
                return Err(invalid("hold_choice_invalid", why));
            }
            choice
        } else {
            if report["choice"] != "retry" || !retry || reason.is_none() || !pending {
                let why = "재시도는 허용된 일감마다 이유를 적어 한 번만 가능합니다.";
                return Err(invalid("retry_refused", why));
            }
            "retry"
        };
        let choose = |fresh: &mut Open| Ok(fresh.case.choose(id, choice, reason)?);
        let (accepted, _) = runs::change_open(&mut tx, &mut open, actor, choose).await?;
        tx.commit().await?;
        return Ok(Break(json!({"accepted":accepted})));
    }
    if let Some(scope) = owner_only {
        let (reason, why) = scope.refusal();
        return Err(conflict(reason, why));
    }
    let ask = run.input.ask.as_ref().ok_or_else(denied)?;
    let (mut keys, mut images) = (BTreeMap::new(), Vec::new());
    for option in &ask.options {
        let key = option.key.as_ref().unwrap_or(&option.label);
        keys.insert(
            key.as_str(),
            (option.recommendation_percent, option.ends_item),
        );
        let Some(draft) = draft(&open, run, key).filter(|_| images.len() < images::COUNT) else {
            continue;
        };
        let whole = draft.outputs.values().next().map(|by| &by.hash);
        if let Some(hash) = draft.preview.as_ref().or(whole) {
            images.push(Preview::Option(key.clone(), hash.clone()));
        }
    }
    chosen_images(&open, run, &mut images);
    let ask = if report["forward"] == true {
        if !short || !requester::well_formed(owner) || !spec.is_null() {
            return Err(denied());
        }
        Ask {
            agent_id: actor.to_owned(),
            record_only: true,
            request_ref: id.to_string(),
            title: open.item.title.chars().take(100).collect(),
            context: ask.question.clone(),
            options: ask.options.clone(),
            stage_run_id: Some(id),
            images: images::empty(),
            ..Default::default()
        }
    } else {
        ask_for_run(actor, id, spec, keys, owner, true)?
    };
    let check = (channel, ask, images);
    let Some(ready) = ready else {
        tx.rollback().await?;
        return Ok(Continue(check));
    };
    let (request, created) = save(&mut tx, check, owner, ready).await?;
    let posted = |fresh: &mut Open| {
        fresh.case.runs[index].evidence["limit_review"]["escalation"] = json!(request);
        Ok(())
    };
    runs::change_open(&mut tx, &mut open, actor, posted).await?;
    finish(pool, tx, created).await?;
    Ok(Break(json!({"accepted":true,"request_id":request})))
}

async fn finish(
    pool: &PgPool,
    tx: PgTransaction<'_>,
    created: Option<(Uuid, recommendation::Scores)>,
) -> Result<(), ProjectError> {
    tx.commit().await?;
    if let Some((id, scores)) = created {
        recommendation::fill(pool, id, scores).await;
        runtime::wake();
    }
    Ok(())
}

fn approval(review: &Value) -> ProjectError {
    conflict(
        "rule_approval_required",
        "각 수정안의 key와 유지용 keep을 한 번씩 적어 decision을 제출하세요.",
    )
    .with_context("proposals", &review["proposals"])
    .with_context("keep", "keep")
}

fn ask_for_run(
    agent: &str,
    id: Uuid,
    spec: &Value,
    mut keys: BTreeMap<&str, (Option<i16>, bool)>,
    owner: &str,
    stage: bool,
) -> Result<Ask, ProjectError> {
    let field = |value: &Value, name: &str| {
        value[name]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| invalid("decision_spec_missing", format!("{name} 칸을 채우세요.")))
    };
    let title = field(spec, "title")?;
    if title.chars().count() > 100 {
        return Err(invalid("decision_title", "제목을 100자 이내로 줄이세요."));
    }
    let context = spec["context"].as_str().unwrap_or_default().to_owned();
    let mut rest = context.as_str();
    for name in ["what", "state", "why_now", "recommend"] {
        let mismatch = || invalid("decision_context", format!("{name} 칸과 본문이 다릅니다."));
        let text = field(spec, name)?;
        let tail = rest.strip_prefix(&text).ok_or_else(mismatch)?;
        rest = match name {
            "recommend" => tail.is_empty().then_some(tail),
            _ => tail.strip_prefix('\n'),
        }
        .ok_or_else(mismatch)?;
    }
    let missing = || invalid("decision_options", "선택지를 빠짐없이 적으세요.");
    let given = spec["options"].as_array().filter(|a| a.len() == keys.len());
    let mut options = Vec::new();
    for row in given.ok_or_else(missing)? {
        let key = field(row, "key")?;
        let unknown = || invalid("decision_key", "받은 key를 한 번씩만 쓰세요.");
        let (recommendation_percent, ends_item) = keys.remove(key.as_str()).ok_or_else(unknown)?;
        options.push(AskOption {
            label: field(row, "label")?,
            detail: field(row, "effect")?,
            key: Some(key),
            recommendation_percent,
            recommended: false,
            ends_item,
        });
    }
    if !requester::well_formed(owner) {
        return Err(invalid("decision_owner", "소유 권한이 없습니다."));
    }
    Ok(Ask {
        agent_id: agent.to_owned(),
        record_only: true,
        request_ref: id.to_string(),
        title,
        context,
        images: images::empty(),
        options,
        stage_run_id: stage.then_some(id),
        ..Default::default()
    })
}

async fn previews(id: Uuid, files: &[Preview]) -> Result<(Value, String), ProjectError> {
    let (mut pictures, mut missing) = (Vec::new(), Vec::new());
    for file in files {
        let (name, hash) = match file {
            Preview::Option(key, hash) => (key, Some(hash)),
            Preview::Output(name, hash) => (name, hash.as_ref()),
        };
        let picture = match hash {
            _ if pictures.len() >= images::COUNT => Err("네 장을 넘음"),
            None => Err("파일 없음"),
            Some(hash) => match local_api::artifact(hash, images::LIMIT).await {
                Ok(bytes) => tokio::task::spawn_blocking(move || {
                    images::preview_format(&bytes).map(|_| STANDARD.encode(bytes))
                })
                .await
                .map_err(|e| invalid("image", e.to_string()))?,
                Err(error) => {
                    tracing::warn!(run = %id, hash, %error, "preview left out");
                    Err(match error {
                        local_api::ArtifactReadError::Missing => "파일 없음",
                        local_api::ArtifactReadError::TooLarge => "너무 큼",
                        local_api::ArtifactReadError::Unavailable(_) => "읽지 못함",
                    })
                }
            },
        };
        match (file, picture) {
            (Preview::Option(..), Ok(file)) => {
                pictures.push(json!({"file":file,"place":format!("option:{name}")}))
            }
            (Preview::Output(..), Ok(file)) => pictures.push(json!({"file":file,"caption":name})),
            (Preview::Output(..), Err(reason)) => missing.push((name.clone(), reason)),
            (Preview::Option(..), Err(_)) => (),
        }
    }
    Ok((Value::Array(pictures), images::missing_line(&missing)))
}

async fn save(
    tx: &mut PgTransaction<'_>,
    (channel, current, files): Check,
    owner: &str,
    ((checked, ask, previews), scores): (Check, recommendation::Scores),
) -> Result<(Uuid, Option<(Uuid, recommendation::Scores)>), ProjectError> {
    if channel != checked || files != previews || current.options != ask.options {
        return Err(conflict(
            "decision_changed",
            "검토 대상이 바뀌었습니다. 다시 제출하세요.",
        ));
    }
    let (request, created, _) = store_on(tx, &ask, (channel, channel), owner)
        .await
        .map_err(refused)?;
    Ok((request, created.then_some((request, scores))))
}

fn refused(error: AskError) -> ProjectError {
    match error {
        AskError::Unclear(code, message) => invalid(code, message),
        AskError::Invalid(code) => invalid(
            code,
            "칸과 선택지를 확인하고 전체 글을 1,400자 안으로 줄이세요.",
        ),
        AskError::Conflict => conflict("decision_conflict", "이미 제출한 물음입니다."),
        AskError::Storage(e) => e.into(),
    }
}

pub fn conclude(
    mut tx: PgTransaction<'static>,
    id: Uuid,
    conclusion: DecisionConclusion,
) -> DecisionClose {
    Box::pin(async move {
        use crate::db::decisions::discussion::{self, Ending};
        let closed = match conclusion {
            DecisionConclusion::Hold(agent_id, channel, question) => {
                let ask = Ask {
                    agent_id,
                    request_ref: id.to_string(),
                    stage_run_id: Some(id),
                    record_only: true,
                    title: "담당자가 답하지 않은 대기를 풀까요?".into(),
                    context: question.question.chars().take(500).collect(),
                    images: images::empty(),
                    options: question.options,
                    ..Default::default()
                };
                store_on(&mut tx, &ask, (channel, channel), &digest(&Uuid::new_v4()))
                    .await
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                tx.commit().await?;
                runtime::wake();
                return Ok(());
            }
            DecisionConclusion::Unanswered(why) => {
                match discussion::end_if_decided(&mut tx, id).await? {
                    Some(Ending::Chosen { .. }) => return Ok(tx.rollback().await?),
                    Some(Ending::PostFailed | Ending::Expired | Ending::Closed) => {
                        return Ok(tx.commit().await?);
                    }
                    None => settlement::close_locked(tx, id, why, true).await,
                }
            }
            DecisionConclusion::Result(body) => {
                let published = sqlx::query(
                    "SELECT 1 FROM decision_requests r JOIN decision_publication_status p USING(request_id)
                     WHERE r.request_id=$1 AND r.record_only AND r.closed_at IS NULL
                       AND r.forum_deleted_at IS NULL AND p.state='disabled' FOR UPDATE OF r",
                )
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
                if published.is_none() || !discussion::result_ready(&mut tx, id).await? {
                    return Ok(tx.commit().await?);
                }
                settlement::result_locked(tx, id, body).await
            }
        };
        closed.map(drop).map_err(|e| anyhow::anyhow!("{e:?}"))
    })
}

pub mod settlement {
    use super::{Uuid, runtime};
    use crate::services::message_outbox::{
        OutboxMessage,
        enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx as enqueue_on_tx,
        routine_incident::DECISION_FOLLOWUP,
    };
    use sha2::{Digest, Sha256};
    use sqlx::{Postgres, Transaction};

    #[derive(Debug)]
    pub enum Refused {
        NotOwner,
        Conflict(&'static str),
        Invalid(&'static str),
        Storage(String),
    }

    impl<E: std::error::Error> From<E> for Refused {
        fn from(error: E) -> Self {
            Self::Storage(error.to_string())
        }
    }

    pub fn digest(body: &str) -> String {
        hex::encode(Sha256::digest(body.as_bytes()))
    }

    pub async fn queue(
        tx: &mut Transaction<'_, Postgres>,
        request: Uuid,
        (kind, key): (&str, &str),
        body: &str,
        reference: Option<&str>,
    ) -> Result<bool, Refused> {
        let held: Option<String> = sqlx::query_scalar(
            "SELECT body_sha256 FROM decision_followups
         WHERE request_id = $1 AND kind = $2 AND idempotency_key = $3",
        )
        .bind(request)
        .bind(kind)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(held) = held {
            return match held == digest(body) {
                true => Ok(false),
                false => Err(Refused::Conflict("idempotency_conflict")),
            };
        }
        let places: Vec<String> = sqlx::query_scalar(
            "SELECT slot.place FROM decision_publication_status s
             JOIN decision_requests r USING (request_id)
             CROSS JOIN LATERAL (VALUES ('forum',s.forum_state), ('dm',s.dm_state)) slot(place,state)
             WHERE s.request_id=$1 AND slot.state NOT IN ('deleted','post_failed')
               AND (r.scope <> 'both' OR EXISTS (
                    SELECT FROM decision_publications p WHERE p.request_id=r.request_id AND p.place=slot.place))
               AND ($2='reply' OR ($2='notice' AND slot.place='forum' AND slot.state='disabled')
                    OR ($2='conclusion' AND slot.place=s.preferred))
             ORDER BY slot.place",
        )
        .bind(request)
        .bind(kind)
        .fetch_all(&mut **tx)
        .await?;
        if places.is_empty() {
            return Ok(false);
        }
        for place in places {
            let id = Uuid::new_v4();
            let message = OutboxMessage {
                target: &format!("decision:{request}"),
                content: body,
                bot: "provider",
                source: DECISION_FOLLOWUP,
                reason_code: Some(DECISION_FOLLOWUP),
                session_key: Some(&id.to_string()),
            };
            let outbox_id = enqueue_on_tx(tx, message).await?;
            sqlx::query(
                "INSERT INTO decision_followups (followup_id, request_id, kind, idempotency_key,
             body_sha256, reference_message_id, outbox_id, place)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(id)
            .bind(request)
            .bind(kind)
            .bind(key)
            .bind(digest(body))
            .bind(reference)
            .bind(outbox_id)
            .bind(place)
            .execute(&mut **tx)
            .await?;
        }
        Ok(true)
    }

    pub const RESULT: (&str, &str) = ("conclusion", "result");
    pub fn result_line(body: &str) -> String {
        format!("이렇게 처리했어요: {body}")
    }

    pub async fn result_locked(
        mut tx: Transaction<'_, Postgres>,
        id: Uuid,
        body: &str,
    ) -> Result<bool, Refused> {
        queue(&mut tx, id, RESULT, &result_line(body), None).await?;
        mark_closed(&mut tx, id, body).await?;
        finish(tx, id).await
    }

    pub async fn close_locked(
        mut tx: Transaction<'_, Postgres>,
        id: Uuid,
        conclusion: &str,
        posted: bool,
    ) -> Result<bool, Refused> {
        mark_closed(&mut tx, id, conclusion).await?;
        sqlx::query(
            "WITH ended AS (
             UPDATE decision_delivery_attempts a
             SET state = 'closing', detail = 'request_closed', updated_at = NOW()
             FROM decision_input_events e
             WHERE e.event_id = a.event_id AND e.request_id = $1
               AND a.state IN ('not_started', 'resolving', 'normal_wait', 'normalizing')
             RETURNING a.event_id
         )
         UPDATE decision_input_events e SET pending_text = NULL
         FROM ended WHERE e.event_id = ended.event_id",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if posted {
            let body = format!("결론: {conclusion}");
            queue(&mut tx, id, ("conclusion", "close"), &body, None).await?;
        }
        finish(tx, id).await
    }

    async fn mark_closed(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        conclusion: &str,
    ) -> Result<(), Refused> {
        sqlx::query(
        "UPDATE decision_requests SET closed_at = NOW(), uploads = '{}', conclusion = $2 WHERE request_id = $1",
    )
    .bind(id)
    .bind(conclusion)
    .execute(&mut **tx)
    .await?;
        Ok(())
    }

    async fn finish(mut tx: Transaction<'_, Postgres>, id: Uuid) -> Result<bool, Refused> {
        sqlx::query(
            "UPDATE decision_publications SET moderated_at = NULL, moderation_tried_at = NULL
         WHERE request_id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        runtime::wake();
        Ok(true)
    }
}

fn goal_question(actor: &str, owner: &str, row: &Value) -> Result<Check, ProjectError> {
    let goal = &row["goal"];
    let first = &row["first"];
    let final_answer = if row["again"].is_object() {
        &row["again"]
    } else {
        first
    };
    let target = final_answer["value"]
        .as_f64()
        .filter(|v| Some(*v) != goal["value"].as_f64());
    let copula = |v: f64| match v.to_string().as_bytes().last() {
        Some(b'0' | b'1' | b'3' | b'6' | b'7' | b'8') => "이에요",
        _ => "예요",
    };
    let state = match row["measured"].as_f64() {
        _ if row["error"].is_string() => "도구가 값을 재지 못했어요.".to_owned(),
        Some(v) => format!("잰 값은 {v}{}.", copula(v)),
        None => "아직 잰 값이 없어요.".to_owned(),
    };
    let goal_field = |key: &str| goal[key].as_str().unwrap_or_default();
    let what = format!(
        "{:.180} ({} {})",
        goal_field("text"),
        goal_field("op"),
        goal["value"]
    );
    let check = if row["other"]["choice"] == "agree" {
        "다른 회사도 동의했어요. "
    } else {
        "다른 회사의 반대 의견이에요. "
    };
    let reasons = [
        ("담당자의 판단이에요. ", &first["reason"]),
        (check, &row["other"]["reason"]),
        ("담당자가 다시 검토했어요. ", &row["again"]["reason"]),
        ("", &row["note"]),
    ];
    let why = reasons
        .into_iter()
        .filter_map(|(label, v)| Some(format!("{label}{:.140}", v.as_str()?.trim())))
        .collect::<Vec<_>>()
        .join(" / ");
    let mut choices = Vec::new();
    if let Some(v) = target {
        choices.push(json!({"key":"change","label":format!("목표를 {v}로 바꾸기"),"effect":"새 목표로 다시 확인해요."}));
    }
    choices.push(json!({"key":"remove","label":"이 목표 빼기","effect":"이 목표를 빼고 나머지 조건을 만족하면 끝내요."}));
    choices.push(json!({"key":"keep","label":"목표를 그대로 두고 더 하기","effect":"담당자에게 새 일감을 넣어 달라고 해요."}));
    let recommend = match target {
        Some(v) => format!(
            "담당자가 제안한 목표는 {v}{}. 이 숫자로 바꿀지 골라 주세요.",
            copula(v)
        ),
        None => "목표를 유지하려면 더 하기를 골라 주세요.".to_owned(),
    };
    let keys = choices
        .iter()
        .filter_map(|o| Some((o["key"].as_str()?, (None, false))))
        .collect();
    let spec = json!({"title":format!("{} 목표를 어떻게 할까요?",what.chars().take(60).collect::<String>()),
        "what":what,"state":state,"why_now":why,"recommend":recommend,"context":format!("{what}\n{state}\n{why}\n{recommend}"),"options":choices});
    let missing = || invalid("goal_review_missing", "목표 점검 기록이 없어요.");
    let id = row["reference"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(missing)?;
    let channel = row["channel"].as_u64().ok_or_else(missing)?;
    Ok((
        channel,
        ask_for_run(actor, id, &spec, keys, owner, false)?,
        vec![],
    ))
}

pub const POST_GOAL: crate::services::project_engine::PostGoal =
    |pool, config, tx, project, row| Box::pin(post_goal(pool, config, tx, project, row));

async fn post_goal(
    pool: &PgPool,
    config: &Config,
    mut tx: PgTransaction<'static>,
    p: &projects::Project,
    mut row: Value,
) -> Result<(), ProjectError> {
    let actor = asker(config, p);
    let owner = digest(&Uuid::new_v4());
    tx.rollback().await?;
    let reviewed = async {
        let check = goal_question(actor, &owner, &row)?;
        let scores = super::review(pool, &check.1, check.0)
            .await
            .map_err(refused)?;
        Ok::<_, ProjectError>((check, scores))
    }
    .await;
    if crate::db::global_stop::current(pool).await?.is_some() {
        return Ok(());
    }
    tx = pool.begin().await?;
    let locked = projects::lock(&mut tx, &p.id).await?;
    if !locked.live() || !locked.goal_states(&mut tx).await?.contains(&row) {
        return Ok(());
    }
    let ready = match reviewed {
        Ok(ready) => ready,
        Err(error) if error.cause == projects::Cause::Invalid => {
            row["phase"] = json!(if row["refusal"].is_null() {
                "again"
            } else {
                "closed"
            });
            row["refusal"] = json!(format!("결정 글을 올리지 못했어요. {}", error.message));
            events::record(&mut tx, locked.at(), "goal_wait", "server", row).await?;
            return Ok(tx.commit().await?);
        }
        Err(error) => return Err(error),
    };
    let current = goal_question(asker(config, &locked), &owner, &row)?;
    let (request, created) = save(&mut tx, current, &owner, ready).await?;
    row["refusal"] = Value::Null;
    row["request"] = json!(request);
    row["phase"] = json!("user");
    events::record(&mut tx, p.at(), "goal_asked", actor, row).await?;
    finish(pool, tx, created).await
}
