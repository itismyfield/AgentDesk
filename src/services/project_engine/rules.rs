use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{Engine, agent, decision::asker};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::{
    self, Project, ProjectError, conflict, evals, events, invalid, pipelines,
};
use crate::domain::pipeline::{Catalog, digest};
use crate::services::routines::discord_port::RoutineInputClaim;

pub async fn check(pool: &PgPool, ws: &WorkspaceConfig, src: &Value) -> Result<(), ProjectError> {
    let def = pipelines::parse(src)?;
    let mut threads = std::collections::BTreeSet::new();
    for by in def.roles.values().flatten() {
        let provider = &by.provider;
        if let Some(who) = &by.agent
            && agent::parent_of(pool, who, Some(provider)).await.is_ok()
        {
            threads.insert((who.clone(), provider.clone()));
        }
    }
    let (tools, threads) = (&ws.tools, &threads);
    let issues = def.check(&Catalog { tools, threads });
    let ok = issues.is_empty().then_some(());
    ok.ok_or_else(|| pipelines::refused(issues))
}

impl Engine {
    pub(super) async fn rules(
        &self,
        config: &Config,
        project: &Project,
        admit: impl FnOnce(&str) -> bool,
    ) -> Result<()> {
        let pool = &self.pool;
        let mut tx = pool.begin().await?;
        let project = projects::lock(&mut tx, &project.id).await?;
        if !project.live() {
            return Ok(());
        }
        let who = asker(config, &project);
        let route = agent::parent_of(&mut *tx, who, None).await?;
        let rev = project.pipeline_revision;
        if let Some(mut answer) = events::pending_rules(&mut tx, &project.id, false)
            .await?
            .pop()
        {
            let actor = answer["actor"].as_str().context("actor")?.to_owned();
            if answer["revision"] == rev {
                apply(pool, &mut tx, config, &mut project.clone(), &actor, &answer).await?;
            } else {
                answer["error"] = json!("pipeline_revision_conflict");
            }
            events::record(&mut tx, project.at(), "rule_selected", &actor, answer).await?;
            tx.commit().await?;
            return Ok(());
        }
        let fresh = evals::review(&mut tx, &project).await?;
        let Some(mut review) = fresh.filter(|_| admit(&route.0)) else {
            return Ok(());
        };
        let definition = pipelines::get(&mut tx, &project.id, rev).await?.definition;
        let title = format!("{} 단계 점검", project.name);
        let (id, token) = (Uuid::new_v4(), Uuid::new_v4());
        let project_id = &project.id;
        let task = format!(
            r#"단계 정의를 점검하세요. 모든 제출에 "rule_review":"{project_id}"를 넣으세요. 독립 수정안은 최대 4개, 한 곳씩 교체하고 삭제는 null로 적으세요.
{{"rule_review":"{project_id}","proposals":[{{"path":"/stages/1/run/brief","value":"새 설명","reason":"까닭"}}]}}
고칠 게 없으면 빈 배열을 내고 조용히 끝내세요. 설명만 고치거나 과거 실행으로 개선이 확인되면 바로 저장됩니다.
rule_approval_required가 오면 남은 proposals 순서대로 선택지를 쓰고 마지막에 유지 선택지를 넣어 decision을 제출하세요. 경로나 원문을 붙이지 말고 달라지는 점을 설명하세요. 사용자가 고른 안만 서버가 반영합니다.
{review}
{definition}"#
        );
        review["review"] = json!(id);
        review["route"] = json!(route);
        review["token"] = json!(digest(&token));
        events::record(&mut tx, project.at(), "rule_review", who, review).await?;
        let claim = (pool.clone(), project.clone(), route.clone(), who.to_owned());
        let admission = RoutineInputClaim::new(move || {
            let (pool, p, route, who) = claim.clone();
            Box::pin(async move {
                let config = crate::config::snapshot().context("config")?;
                let fresh = projects::find(&mut *pool.acquire().await?, &p.id).await?;
                Ok(p == fresh
                    && asker(&config, &fresh) == who
                    && agent::parent_of(&pool, &who, None).await? == route
                    && crate::db::global_stop::current(&pool).await?.is_none())
            })
        });
        let origin = format!("project-rule:{id}");
        self.review(&route, (id, who, token), origin, &title, task, admission)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub async fn apply(
    pool: &PgPool,
    tx: &mut PgConnection,
    config: &Config,
    p: &mut Project,
    actor: &str,
    review: &Value,
) -> Result<Vec<Value>, ProjectError> {
    if review["revision"] != p.pipeline_revision {
        return Err(conflict(
            "pipeline_revision_conflict",
            "단계 정의가 바뀌었습니다.",
        ));
    }
    let ws = config
        .workspaces
        .get(&p.workspace_id)
        .ok_or_else(|| projects::missing("workspace", &p.workspace_id))?;
    let proposals = &review["proposals"];
    let bad = || {
        invalid(
            "invalid_proposals",
            "한 곳씩 고치는 수정안과 이유를 최대 4개까지 내세요.",
        )
    };
    let mut base = pipelines::get(tx, &p.id, p.pipeline_revision).await?;
    let mut edits = pipelines::proposals(tx, &base, proposals).await?;
    if proposals.as_array().map(Vec::len) != Some(edits.len()) {
        return Err(bad());
    }
    if let Some(index) = review["chosen"].as_u64() {
        edits = edits.into_iter().nth(index as usize).into_iter().collect();
    }
    edits.sort_by_key(|(_, _, proof)| proof.is_none());
    let mut left = Vec::new();
    for (mut edit, mut def, proof) in edits {
        if base.revision != p.pipeline_revision {
            base = pipelines::get(tx, &p.id, p.pipeline_revision).await?;
        }
        if review["revision"] != base.revision {
            (edit, def, _) = pipelines::proposals(tx, &base, &json!([edit]))
                .await?
                .pop()
                .ok_or_else(bad)?;
        }
        if def == base.definition {
            continue;
        }
        check(pool, ws, &def).await?;
        let result = match proof {
            _ if review["chosen"].is_number() => "사용자 선택".to_owned(),
            Some(n) if review["revision"] == base.revision => {
                format!("잘못된 통과 {n}건 차단, 정상 통과 손실 0건")
            }
            _ if edit["brief"] == true => "설명 수정".to_owned(),
            _ => {
                left.push(edit);
                continue;
            }
        };
        let why = format!(
            "{result} · {} → {} — {}",
            edit["before"], edit["value"], edit["reason"]
        );
        pipelines::save_locked(
            tx,
            p.clone(),
            (base.revision, false),
            &def,
            actor,
            &why,
            true,
        )
        .await?;
        p.pipeline_revision += 1;
    }
    Ok(left)
}
