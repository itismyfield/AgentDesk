use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{Engine, agent, decision::asker};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::{self, Project, ProjectError, evals, events, invalid, pipelines};
use crate::domain::pipeline::{Catalog, digest};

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
        let mut project = projects::lock(&mut tx, &project.id).await?;
        if !project.live() {
            return Ok(());
        }
        let rev = project.pipeline_revision;
        let mut pending = events::pending_rules(&mut tx, &project.id, false).await?;
        if let Some(mut answer) = pending.pop() {
            let actor = answer["actor"].as_str().context("actor")?.to_owned();
            let posted = answer["request"].is_string();
            let kind = if posted {
                "rule_selected"
            } else {
                "rule_answer"
            };
            let chosen = |edit: &&Value| edit["key"].is_string() && edit["key"] == answer["chosen"];
            let proposals = answer["proposals"].as_array();
            if answer["revision"] != rev {
                answer["error"] = json!("pipeline_revision_conflict");
            } else if let Some(edit) = proposals.and_then(|v| v.iter().find(chosen)) {
                answer["proposals"] = json!([edit]);
                apply(pool, &mut tx, config, &mut project, &actor, &answer).await?;
            }
            events::record(&mut tx, project.at(), kind, &actor, answer).await?;
            tx.commit().await?;
            return Ok(());
        }
        let who = asker(config, &project);
        let route = agent::parent_of(&mut *tx, who, None).await?;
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
rule_approval_required가 오면 context.proposals의 각 key와 유지용 context.keep을 한 번씩 써서 decision을 제출하세요. 경로나 원문을 붙이지 말고 달라지는 점을 설명하세요. 사용자가 고른 안만 서버가 반영합니다.
{review}
{definition}"#
        );
        review["review"] = json!(id);
        review["recipient"] = json!([who, route.0, route.1]);
        review["token"] = json!(digest(&token));
        let origin = format!("project-rule:{id}");
        let turn = (id, who, token);
        let start = self.review(&route, turn, origin, &title, task, (&project, None));
        review["thread"] = json!(start.await?.to_string());
        events::record(&mut tx, project.at(), "rule_review", who, review).await?;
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
    let ws = config
        .workspaces
        .get(&p.workspace_id)
        .ok_or_else(|| projects::missing("workspace", &p.workspace_id))?;
    let proposals = &review["proposals"];
    let bad = || invalid("invalid_proposals", "수정안과 이유를 최대 4개까지 내세요.");
    let mut base = pipelines::get(tx, &p.id, p.pipeline_revision).await?;
    let mut edits = pipelines::proposals(tx, &base, proposals).await?;
    if proposals.as_array().map(Vec::len) != Some(edits.len()) {
        return Err(bad());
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
            _ if review["chosen"].is_string() => "사용자 선택".to_owned(),
            Some(n) if review["revision"] == base.revision => {
                format!("잘못된 통과 {n}건 차단, 정상 통과 손실 0건")
            }
            _ if edit["brief"] == true => "설명 수정".to_owned(),
            _ => {
                edit["key"] = json!(Uuid::new_v4());
                left.push(edit);
                continue;
            }
        };
        let why = format!(
            "{result} · {} → {} — {}",
            edit["before"], edit["value"], edit["reason"]
        );
        let at = (base.revision, false);
        pipelines::save_locked(tx, p, at, &def, actor, &why, true).await?;
    }
    Ok(left)
}
