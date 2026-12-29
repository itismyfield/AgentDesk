use std::collections::BTreeMap;
use std::ops::ControlFlow::{self, Break, Continue};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sqlx::{PgPool, PgTransaction};
use uuid::Uuid;

use super::{Ask, AskError, followup, images, recommendation, requester, runtime, store_on};
use crate::config::Config;
use crate::db::projects::runs::{self, Open};
use crate::db::projects::{self, ProjectError, conflict, events, invalid};
use crate::domain::decision_options::AskOption;
use crate::domain::pipeline::{Artifact, Draft, Run, digest};
use crate::services::discord::internal_api;
use crate::services::project_engine::{
    DecisionClose, DecisionConclusion,
    agent::parent_of,
    decision::{asker, review_options},
    rules::prepare,
};

const IMAGES: usize = 4;
const IMAGE_BYTES: usize = 2 << 20;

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

type Previews = Vec<(String, String)>;
type Check = (u64, Ask, Previews);

pub async fn submit(
    pool: &PgPool,
    config: &Config,
    id: Uuid,
    actor: &str,
    token: Option<&str>,
    report: &Value,
    owner: &str,
) -> Result<Value, ProjectError> {
    let mut ready = None;
    loop {
        let auth = (actor, token, owner);
        match submit_once(pool, config, id, auth, report, ready).await? {
            Break(reply) => return Ok(reply),
            Continue((channel, mut ask, files)) => {
                let scores = super::review(pool, &ask, channel).await.map_err(refused)?;
                let mut images = Vec::new();
                for (key, hash) in &files {
                    match internal_api::artifact(hash, IMAGE_BYTES).await {
                        Ok(bytes) => images.push((key.clone(), bytes)),
                        Err(error) => tracing::warn!(run = %id, hash, %error, "preview left out"),
                    }
                }
                ask.images = previews(images).await?;
                ready = Some(((channel, ask, files), scores));
            }
        }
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
    let route = parent_of(&mut *tx, actor, None)
        .await
        .map_err(|_| denied())?;
    let recipient = json!([actor, route.0, route.1]);
    let valid = |p: &projects::Project, r: &Value| {
        p.live()
            && asker(config, p) == actor
            && r["recipient"] == recipient
            && r["token"] == digest(&token)
    };
    let spec = &report["decision"];
    let channel = route.1;
    let mut created = None;
    if let Some(project) = report["rule_review"].as_str() {
        let p = projects::lock(&mut tx, project).await?;
        let pending = events::pending_rules(&mut tx, project, true).await?;
        let ours = |r: &Value| {
            r["review"] == id.to_string() && r["proposals"] != json!([]) && valid(&p, r)
        };
        let mut review = pending.into_iter().find(ours).ok_or_else(denied)?;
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
            let keys = changes.chain(["keep"]).map(|key| (key, None)).collect();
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
    let whole = report.get("hold_choice").is_some();
    let mut open = runs::open(&mut tx, uid, whole, &config.workspaces).await?;
    let active = |r: &Run| r.id == id && r.open();
    let index = open.case.runs.iter().position(active).ok_or_else(denied)?;
    let run = &open.case.runs[index];
    let review = &run.evidence["limit_review"];
    if !open.admits(run) || !valid(&open.project, review) {
        return Err(denied());
    }
    let (retry, escalate) = review_options(&open, run);
    if let Some(choice) = report.get("hold_choice") {
        if !run.evidence["hold_review"].is_object() || !review["escalation"].is_null() {
            return Err(denied());
        }
        let reason = report["reason"]
            .as_str()
            .filter(|why| !why.trim().is_empty());
        let choice = choice.as_str().unwrap_or_default();
        if reason.is_none() || !matches!(choice, "wait" | "go") {
            return Err(invalid(
                "hold_choice_invalid",
                "wait 또는 go와 이유를 적으세요.",
            ));
        }
        let approve = |fresh: &mut Open| Ok(fresh.case.choose(id, choice, reason)?);
        runs::change_open(&mut tx, &mut open, actor, approve).await?;
        tx.commit().await?;
        return Ok(Break(json!({"accepted":true})));
    }
    if report["choice"] == "retry" {
        let reason = report["reason"]
            .as_str()
            .filter(|why| !why.trim().is_empty());
        if !retry || reason.is_none() || !review["escalation"].is_null() {
            let why = "재시도는 허용된 일감마다 이유를 적어 한 번만 가능합니다.";
            return Err(invalid("retry_refused", why));
        }
        let retry = |fresh: &mut Open| Ok(fresh.case.choose(id, "retry", reason)?);
        runs::change_open(&mut tx, &mut open, actor, retry).await?;
        tx.commit().await?;
        return Ok(Break(json!({"accepted":true})));
    }
    if !escalate {
        return Err(conflict(
            "implementation_pending",
            "구현 커밋이 나오기 전에는 담당 에이전트만 판단합니다.",
        ));
    }
    let ask = run.input.ask.as_ref().ok_or_else(denied)?;
    let (mut keys, mut images) = (BTreeMap::new(), Vec::new());
    for option in &ask.options {
        let key = option.key.as_ref().unwrap_or(&option.label);
        keys.insert(key.as_str(), option.recommendation_percent);
        let Some(draft) = draft(&open, run, key).filter(|_| images.len() < IMAGES) else {
            continue;
        };
        let whole = draft.outputs.values().next().map(|by: &Artifact| &by.hash);
        if let Some(hash) = draft.preview.as_ref().or(whole) {
            images.push((key.clone(), hash.clone()));
        }
    }
    let ask = ask_for_run(actor, id, spec, keys, owner, true)?;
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
    mut keys: BTreeMap<&str, Option<i16>>,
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
        let recommendation_percent = keys.remove(key.as_str()).ok_or_else(unknown)?;
        options.push(AskOption {
            label: field(row, "label")?,
            detail: field(row, "effect")?,
            key: Some(key),
            recommendation_percent,
            recommended: false,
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

async fn previews(pictures: Vec<(String, Vec<u8>)>) -> Result<Value, ProjectError> {
    tokio::task::spawn_blocking(move || {
        let read = |by: &&(String, Vec<u8>)| images::image_format(&by.1).is_some();
        pictures.iter().filter(read).map(|(key, bytes)| {
            json!({"file": STANDARD.encode(bytes), "place": format!("option:{key}")})
        }).collect()
    })
    .await
    .map_err(|e| invalid("image", e.to_string()))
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
        use crate::db::decisions::discussion;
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
                if discussion::end_if_decided(&mut tx, id).await?.is_some() {
                    return Ok(());
                }
                followup::close_locked(tx, id, why, true).await
            }
            DecisionConclusion::Result(body) => {
                let published = sqlx::query(
                    "SELECT 1 FROM decision_requests r JOIN decision_publications p USING(request_id)
                     WHERE r.request_id=$1 AND r.record_only AND r.closed_at IS NULL
                       AND r.forum_deleted_at IS NULL AND p.state='disabled' FOR UPDATE OF r",
                )
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
                if published.is_none() || !discussion::result_ready(&mut tx, id).await? {
                    return Ok(tx.commit().await?);
                }
                followup::result_locked(tx, id, body).await
            }
        };
        closed.map(drop).map_err(|e| anyhow::anyhow!("{e:?}"))
    })
}
