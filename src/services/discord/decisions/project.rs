use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::{Ask, AskError, followup, images, recommendation, requester, runtime, store_on};
use crate::config::Config;
use crate::db::projects::runs::{self, Open};
use crate::db::projects::{self, ProjectError, conflict, events, invalid};
use crate::domain::decision_options::AskOption;
use crate::domain::pipeline::{Artifact, Draft, Run, digest};
use crate::services::discord::internal_api;
use crate::services::project_engine::{
    agent::parent_of,
    decision::{asker, can_retry},
    rules::apply,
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

pub(crate) async fn submit(
    pool: &PgPool,
    config: &Config,
    id: Uuid,
    actor: &str,
    token: Option<&str>,
    report: &Value,
    owner: &str,
) -> Result<Value, ProjectError> {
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
    let scope = (actor, route.1, owner);
    let mut created = None;
    if let Some(project) = report["rule_review"].as_str() {
        let mut p = projects::lock(&mut tx, project).await?;
        let pending = events::pending_rules(&mut tx, project, true).await?;
        let ours = |r: &&Value| r["review"] == id.to_string() && valid(&p, r);
        let mut review = pending.iter().find(ours).ok_or_else(denied)?.clone();
        let mut kind = "rule_answer";
        if let Some(left) = review["proposals"].as_array() {
            if review["revision"] != p.pipeline_revision {
                return Err(conflict(
                    "pipeline_revision_conflict",
                    "정의가 바뀌었습니다.",
                ));
            }
            if spec.is_null() {
                return Err(approval(&review));
            }
            let mut keys: Vec<_> = (1..=left.len()).map(|i| format!("change-{i}")).collect();
            keys.push("keep".to_owned());
            let (request, ask) = ask_for_run(&mut tx, scope, id, spec, keys, None).await?;
            created = ask;
            if review["request"].is_string() {
                return Ok(json!({"accepted":true,"request_id":request}));
            }
            review["request"] = json!(request);
        } else {
            review["proposals"] = report["proposals"].clone();
            let left = apply(pool, &mut tx, config, &mut p, actor, &review).await?;
            if !left.is_empty() {
                kind = "rule_proposed";
                review["revision"] = json!(p.pipeline_revision);
                review["proposals"] = json!(left);
            }
        }
        events::record(&mut tx, p.at(), kind, actor, review.clone()).await?;
        finish(pool, tx, created).await?;
        if kind == "rule_proposed" {
            return Err(approval(&review));
        }
        return Ok(
            json!({"accepted":true,"revision":p.pipeline_revision,"request_id":review["request"]}),
        );
    }
    let uid = runs::get(pool, id).await?.item_uid;
    let mut open = runs::open(&mut tx, uid, false, &config.workspaces).await?;
    let runs = &open.case.runs;
    let index = runs
        .iter()
        .position(|r| r.id == id && r.open())
        .ok_or_else(denied)?;
    let run = &runs[index];
    let review = &run.evidence["limit_review"];
    if !open.admits(run) || !valid(&open.project, review) {
        return Err(denied());
    }
    if report["choice"] == "retry" {
        let reason = report["reason"]
            .as_str()
            .filter(|why| !why.trim().is_empty());
        if !can_retry(&open, run) || reason.is_none() || !review["escalation"].is_null() {
            return Err(invalid(
                "retry_refused",
                "재시도는 허용된 일감마다 이유를 적어 한 번만 가능합니다.",
            ));
        }
        let retry = |fresh: &mut Open| Ok(fresh.case.choose(id, "retry", reason)?);
        runs::change_open(&mut tx, &mut open, actor, retry).await?;
        tx.commit().await?;
        return Ok(json!({"accepted":true}));
    }
    let ask = run.input.ask.as_ref().ok_or_else(denied)?;
    let keys = ask
        .options
        .iter()
        .map(|o| o.key.clone().unwrap_or_else(|| o.label.clone()))
        .collect();
    let mut images = Vec::new();
    for key in ask.options.iter().filter_map(|option| option.key.as_ref()) {
        let Some(draft) = draft(&open, run, key).filter(|_| images.len() < IMAGES) else {
            continue;
        };
        let whole = draft.outputs.values().next().map(|by: &Artifact| &by.hash);
        if let Some(hash) = draft.preview.as_ref().or(whole) {
            match internal_api::artifact(hash, IMAGE_BYTES).await {
                Ok(bytes) => images.push((key.clone(), bytes)),
                Err(error) => tracing::warn!(run = %run.id, hash, %error, "preview left out"),
            }
        }
    }

    let (request, created) = ask_for_run(&mut tx, scope, id, spec, keys, Some(images)).await?;
    let posted = |fresh: &mut Open| {
        fresh.case.runs[index].evidence["limit_review"]["escalation"] = json!(request);
        Ok(())
    };
    runs::change_open(&mut tx, &mut open, actor, posted).await?;
    finish(pool, tx, created).await?;
    Ok(json!({"accepted":true,"request_id":request}))
}

async fn finish(
    pool: &PgPool,
    tx: Transaction<'_, Postgres>,
    created: Option<(Uuid, Ask)>,
) -> Result<(), ProjectError> {
    tx.commit().await?;
    if let Some((id, ask)) = created {
        recommendation::fill(pool, id, (&ask.title, &ask.context), &ask.options).await;
        runtime::wake();
    }
    Ok(())
}

fn approval(review: &Value) -> ProjectError {
    conflict(
        "rule_approval_required",
        "남은 수정안과 유지 선택지를 decision으로 제출하세요.",
    )
    .with_context("proposals", &review["proposals"])
}

async fn ask_for_run(
    tx: &mut Transaction<'_, Postgres>,
    (agent, channel, owner): (&str, u64, &str),
    id: Uuid,
    spec: &Value,
    keys: Vec<String>,
    pictures: Option<Vec<(String, Vec<u8>)>>,
) -> Result<(Uuid, Option<(Uuid, Ask)>), ProjectError> {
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
        let part = field(spec, name)?;
        let tail = rest.strip_prefix(&part);
        let next = if name == "recommend" {
            tail.filter(|s| s.is_empty())
        } else {
            tail.and_then(|s| s.strip_prefix('\n'))
        };
        rest = next
            .ok_or_else(|| invalid("decision_context", format!("{name} 칸과 본문이 다릅니다.")))?;
    }
    let given = &spec["options"];
    if given.as_array().map(Vec::len) != Some(keys.len()) {
        return Err(invalid(
            "decision_options",
            "모든 선택지에 label과 effect를 적으세요.",
        ));
    }
    let mut options = Vec::new();
    for (i, key) in keys.into_iter().enumerate() {
        let row = &given[i];
        if !row["key"].is_null() && row["key"] != key {
            return Err(invalid("decision_key", "선택지 key가 다릅니다."));
        }
        options.push(AskOption {
            label: field(row, "label")?,
            detail: field(row, "effect")?,
            key: Some(key),
            recommendation_percent: None,
            recommended: false,
        });
    }
    if !requester::well_formed(owner) {
        return Err(invalid("decision_owner", "소유 권한이 없습니다."));
    }
    let stage_run_id = pictures.as_ref().map(|_| id);
    let images = tokio::task::spawn_blocking(move || {
        let pictures = pictures.unwrap_or_default();
        let read = |by: &&(String, Vec<u8>)| images::image_format(&by.1).is_some();
        pictures.iter().filter(read).map(|(key, bytes)| {
            json!({"file": STANDARD.encode(bytes), "place": format!("option:{key}")})
        }).collect()
    });
    let ask = Ask {
        agent_id: agent.to_owned(),
        record_only: true,
        request_ref: id.to_string(),
        title,
        context,
        images: images.await.map_err(|e| invalid("image", e.to_string()))?,
        options,
        stage_run_id,
        ..Default::default()
    };
    let (request, created, _) = store_on(tx, &ask, (channel, channel), owner)
        .await
        .map_err(|e| match e {
            AskError::Invalid(code) => invalid(
                code,
                "칸과 선택지를 확인하고 전체 글을 1,400자 안으로 줄이세요.",
            ),
            AskError::Conflict => conflict("decision_conflict", "이미 제출한 물음입니다."),
            AskError::Storage(e) => e.into(),
        })?;
    Ok((request, created.then_some((request, ask))))
}

pub(crate) async fn close_brief(pool: &PgPool, config: &Config) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let old: Option<(Uuid, String, String, Value)> = sqlx::query_as(
        "SELECT q.request_id,a.project_id,a.actor,a.payload FROM project_events a
         JOIN decision_requests q ON q.request_id=(a.payload->>'request')::uuid AND q.request_ref=a.payload->>'review'
         WHERE a.kind='rule_answer' AND q.record_only AND q.closed_at IS NULL AND q.forum_deleted_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM decision_input_events e WHERE e.request_id=q.request_id AND e.kind='selection')
           AND a.payload->'proposals'->0->>'path' ~ '^/stages/[0-9]+/run/brief$'
           AND jsonb_array_length(a.payload->'proposals')=1 FOR UPDATE OF q")
        .fetch_optional(&mut *tx).await?;
    if let Some((id, project, actor, review)) = old {
        let chosen = sqlx::query(
            "SELECT 1 FROM decision_input_events WHERE request_id=$1 AND kind='selection'",
        );
        if chosen.bind(id).fetch_optional(&mut *tx).await?.is_none() {
            let mut p = projects::lock(&mut tx, &project).await?;
            let why = if review["revision"] != p.pipeline_revision {
                "그사이 단계 정의가 바뀌어 이전 설명 수정안은 더 묻지 않습니다."
            } else {
                let left = apply(pool, &mut tx, config, &mut p, &actor, &review).await?;
                anyhow::ensure!(left.is_empty(), "unapproved changes");
                "더 묻지 않습니다. 설명 글만 고치는 제안이라 묻지 않고 반영합니다."
            };
            followup::close_locked(tx, id, why, true)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
    }
    Ok(())
}
