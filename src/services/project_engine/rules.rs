use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{DecisionConclusion, Engine, agent, decision::asker};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::pipelines::{Change, proposals, save_locked};
use crate::db::projects::{
    self, Project, ProjectError, conflict, evals, events, invalid, pipelines,
};
use crate::domain::pipeline::{Catalog, digest};
use crate::services::routines::provider_choice::{AgentProviderChannels, ProviderRouteError};

pub async fn check(
    pool: &PgPool,
    ws: &WorkspaceConfig,
    resources: &BTreeMap<String, u32>,
    src: &Value,
) -> Result<(), ProjectError> {
    let def = pipelines::parse(src)?;
    let screens = ws
        .landing_rules
        .as_ref()
        .map_or(def.screen_check.is_none(), |rules| {
            def.screen_landing_rules(rules)
        });
    if !screens {
        return Err(invalid(
            "screen_gate_missing",
            "착지 도구에 지정된 화면 확인 단계 연결이 필요해요.",
        ));
    }
    let agents = crate::db::agents::load_all_agent_channel_bindings_pg(pool).await?;
    let agents = agents.into_iter().map(|(id, by)| (id, by.into()));
    let agents: BTreeMap<String, AgentProviderChannels> = agents.collect();
    let mut threads = BTreeMap::new();
    for by in def.candidates() {
        let Some(who) = &by.agent else { continue };
        let found = match agents.get(who) {
            Some(channels) => agent::registered_parent(channels, who, Some(&by.provider))
                .map(|_| ())
                .map_err(|error| refusal(&error)),
            None => Err("등록한 에이전트가 아니에요".to_owned()),
        };
        threads.insert((who.clone(), by.provider.clone()), found);
    }
    let tools = ws.regular_tools();
    let issues = def.check(&Catalog {
        tools: &tools,
        threads: &threads,
        resources,
    });
    let ok = issues.is_empty().then_some(());
    ok.ok_or_else(|| pipelines::refused(issues))
}

fn refusal(error: &anyhow::Error) -> String {
    use ProviderRouteError as Route;
    match error.downcast_ref() {
        Some(Route::NotConfigured(_) | Route::MissingProviderChannel(_)) => {
            "이 AI의 채널이 없어요".to_owned()
        }
        Some(Route::UnknownProvider(_)) => "쓸 수 없는 AI예요".to_owned(),
        _ => error.to_string(),
    }
}

#[derive(serde::Deserialize)]
struct DraftReply {
    definition: Option<Value>,
    missing: Option<Vec<String>>,
}

fn draft_definition(text: &str) -> Result<Value, ProjectError> {
    let unread = || invalid("draft_invalid", "단계 정의를 읽지 못했어요.");
    let reply: DraftReply = serde_json::from_str(text).map_err(|_| unread())?;
    if let Some(def) = reply.definition.filter(Value::is_object) {
        return Ok(def);
    }
    let named = |names: &Vec<String>| {
        (1..=12).contains(&names.len())
            && names
                .iter()
                .all(|n| !n.trim().is_empty() && n.chars().count() <= 100)
    };
    let names = reply.missing.filter(named).ok_or_else(unread)?;
    Err(invalid(
        "draft_missing",
        format!("등록이 필요해요: {}", names.join(", ")),
    ))
}

pub async fn draft(
    pool: &PgPool,
    bots: &dyn crate::services::routines::discord_port::RoutineBotHttpPort,
    who: &str,
    workspace: &str,
    base: Option<(&str, i64)>,
    data: Value,
) -> Result<Value, ProjectError> {
    use crate::db::turns::find_agent_input_receipt;
    use crate::services::{agents::input_result, routines::discord_port::RoutineInputClaim};
    use std::time::Duration;
    const PROMPT: &str = include_str!("../../../prompts/project-stage-draft.md");
    let failed = || conflict("draft_agent_failed", "담당의 답을 확인하지 못했어요.");
    let project = match base {
        Some((id, _)) => Some(projects::find(&mut *pool.acquire().await?, id).await?),
        None => None,
    };
    let route = agent::owner_route(pool, who, project.as_ref(), None)
        .await
        .map_err(|_| failed())?;
    let origin = format!("project-draft:{}", Uuid::new_v4());
    let live = std::sync::Arc::new(());
    let guard = (
        std::sync::Arc::downgrade(&live),
        pool.clone(),
        who.to_owned(),
        route.clone(),
        workspace.to_owned(),
        base.map(|(id, n)| (id.to_owned(), n)),
    );
    let claim = RoutineInputClaim::new(move || {
        let (live, pool, who, route, ws, base) = guard.clone();
        Box::pin(async move {
            let config = crate::config::snapshot().context("workspace unavailable")?;
            let Some(space) = config.workspaces.get(&ws) else {
                return Ok(false);
            };
            let project = if let Some((id, n)) = base {
                let p = projects::find(&mut *pool.acquire().await?, &id).await?;
                if p.pipeline_revision != n || p.workspace_id != ws || asker(&config, &p) != who {
                    return Ok(false);
                }
                Some(p)
            } else {
                if space.decision_agent != who {
                    return Ok(false);
                }
                None
            };
            Ok(live.upgrade().is_some()
                && agent::owner_route(&pool, &who, project.as_ref(), None).await? == route
                && crate::db::global_stop::current(&pool).await?.is_none())
        })
    });
    let prompt = format!("{PROMPT}\n{data}");
    let target = (route.0.as_str(), route.1);
    let run = async {
        claim.check().await.map_err(|_| failed())?;
        let thread = ("단계 초안", route.2, true);
        let opened =
            super::decision::review_turn(bots, target, thread, claim, origin.clone(), prompt);
        let channels = [opened.await.map_err(|_| failed())?.to_string()];
        loop {
            let receipt = find_agent_input_receipt(pool, &origin, who, &channels).await;
            if let Some(row) = receipt.map_err(|_| failed())? {
                if row.channel_id != channels[0]
                    || row.provider.as_ref() != Some(&route.0)
                    || row.consumed_origin_ids.as_slice() != std::slice::from_ref(&origin)
                    || row.terminal_outcome != "completed"
                {
                    return Err(failed());
                }
                let details = input_result::terminal_details(pool, &row, who)
                    .await
                    .map_err(|_| failed())?;
                if !input_result::awaits_record(&row, &details) {
                    let text = details
                        .answer
                        .filter(|a| details.status == "success" && a.text.len() <= 128 * 1024)
                        .ok_or_else(failed)?
                        .text;
                    return draft_definition(&text);
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(90), run)
        .await
        .map_err(|_| conflict("draft_timeout", "담당 응답 시간이 지났어요."))?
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
            let automatic = std::mem::replace(&mut answer["automatic"], json!([]));
            let posted = answer["request"].as_str().map(str::parse).transpose()?;
            let proposed = &answer["proposals"];
            let deferred = automatic[0].is_object();
            let selected = !answer["chosen"].is_null();
            let stale = answer["revision"] != rev;
            let (kind, edits) = match posted {
                Some(_) if stale || !deferred => ("rule_selected", proposed),
                None if !stale && deferred && proposed[0].is_object() => {
                    ("rule_proposed", &automatic)
                }
                _ => ("rule_answer", &automatic),
            };
            if stale {
                answer["error"] = json!("pipeline_revision_conflict");
            } else if edits[0].is_object() {
                let p = &mut project;
                let (ready, left) = prepare(pool, &mut tx, config, p, edits, Some(&answer)).await?;
                anyhow::ensure!(left.is_empty(), "unapproved changes");
                for (_, def, why) in ready {
                    save(&mut tx, p, config, &def, Change::Reviewed(&actor), &why).await?;
                }
                answer["revision"] = json!(p.pipeline_revision);
            }
            events::record(&mut tx, project.at(), kind, &actor, answer).await?;
            if let Some(id) = posted.filter(|_| !deferred) {
                let conclusion = match (selected, stale) {
                    (true, true) => DecisionConclusion::Result(
                        "단계 정의가 이미 바뀌어 선택한 안을 적용하지 않았어요.",
                    ),
                    (true, false) if project.pipeline_revision != rev => {
                        DecisionConclusion::Result("선택한 안을 새 단계 정의로 저장했어요.")
                    }
                    (true, false) => DecisionConclusion::Result("기존 단계 정의를 유지했어요."),
                    (false, true) => DecisionConclusion::Unanswered(
                        "그사이 단계 정의가 바뀌어 이전 설명 수정안은 더 묻지 않습니다.",
                    ),
                    (false, false) => DecisionConclusion::Unanswered(
                        "지난 실행과 설명 수정안을 비교하지 못해 현재 판을 유지합니다.",
                    ),
                };
                return (self.close_decision)(tx, id, conclusion).await;
            }
            return Ok(tx.commit().await?);
        }
        if let Some((trial, count, failed)) = pipelines::trial(&mut tx, &project.id, rev).await? {
            let target = &trial["target"];
            let stage = target["stage"].as_str().context("failed stage")?;
            let criterion = target["criterion"].as_str().unwrap_or("단계 실패");
            let reason = trial["reason"].as_str().context("trial reason")?;
            let why = format!("{stage} · {criterion} · {reason}");
            if failed {
                let note = json!({"revision":rev, "trial":trial["trial"], "target":target,
                    "reason":format!("구현 설명 시험 중 재발로 폐기 · {why}")});
                events::record(&mut tx, project.at(), "rule_declined", "server", note).await?;
            } else if count >= pipelines::TRIAL_ITEMS {
                let mut def = pipelines::get(&mut tx, &project.id, rev).await?.definition;
                let stages = def["stages"].as_array_mut().context("stages")?;
                let stage = stages
                    .iter_mut()
                    .find(|s| s["id"] == trial["stage"])
                    .context("stage")?;
                stage["run"]["brief"] = trial["brief"].clone();
                let ws = config
                    .workspaces
                    .get(&project.workspace_id)
                    .context("workspace")?;
                check(pool, ws, &config.projects.resources, &def).await?;
                let why = format!("구현 설명 시험 {count}건 재발 없음 · {why}");
                save(&mut tx, &mut project, config, &def, Change::Promotion, &why).await?;
                for mut open in events::pending_rules(&mut tx, &project.id, true).await? {
                    if open["revision"] != rev {
                        continue;
                    }
                    let kind = if open["request"].is_string() || open["proposals"] == json!([]) {
                        "rule_answer"
                    } else {
                        "rule_proposed"
                    };
                    open["revision"] = json!(project.pipeline_revision);
                    let actor = open["actor"].as_str().context("actor")?.to_owned();
                    events::record(&mut tx, project.at(), kind, &actor, open).await?;
                }
            }
            return Ok(tx.commit().await?);
        }
        let who = asker(config, &project);
        let route = agent::owner_route(&mut *tx, who, Some(&project), None).await?;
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
{{"rule_review":"{project_id}","proposals":[{{"path":"/stages/1/run/brief","value":"새 설명","reason":"이유"}}]}}
고칠 게 없으면 빈 배열을 내고 조용히 끝내세요. 일감마다 달라지는 완료 기준(sentence)을 제외하고 같은 실패가 두 번 이상이면 커밋을 내는 구현 단계의 설명 수정안 하나에 "group":0처럼 해당 groups의 번호 하나(0부터)를 숫자로 넣으세요. 새 일감 {}건에 시험해 그 실패가 다시 없을 때만 저장합니다.
나머지는 과거 실행으로 개선이 확인된 제안만 자동 저장합니다. 판정 설명은 안마다 최대 8건을 한 번씩 비교합니다. 점검당 최대 32회, 유료 단계 실행 0회, 비용 상한 $0입니다.
rule_approval_required가 오면 context.proposals의 각 key와 유지용 context.keep을 한 번씩 써서 decision을 제출하세요. 경로나 원문을 붙이지 말고 달라지는 점을 설명하세요. 사용자가 고른 안만 서버가 반영합니다.
{review}
{definition}"#,
            pipelines::TRIAL_ITEMS
        );
        review["review"] = json!(id);
        review["recipient"] = route.recipient(who);
        review["token"] = json!(digest(&token));
        let origin = format!("project-rule:{id}");
        let turn = (id, who, token);
        let start = Box::pin(self.review(
            &route,
            turn,
            origin,
            (&title, route.2),
            (task, super::decision::Review::Escalate),
            (&project, None),
        ));
        review["thread"] = json!(start.await?.to_string());
        events::record(&mut tx, project.at(), "rule_review", who, review).await?;
        tx.commit().await?;
        Ok(())
    }
}

type Save = (Value, Value, String);

async fn save(
    tx: &mut PgConnection,
    p: &mut Project,
    config: &Config,
    def: &Value,
    change: Change<'_>,
    why: &str,
) -> Result<()> {
    let at = (p.pipeline_revision, false);
    save_locked(tx, p, at, &def.into(), change, why, &config.workspaces).await?;
    Ok(())
}

pub fn check_group(changes: &Value, groups: &Value) -> Result<(), ProjectError> {
    let known = groups.as_array().map_or(0, Vec::len);
    let wrong = |edit: &Value| {
        let group = &edit["group"];
        !group.is_null() && !(0..known).any(|index| *group == index)
    };
    if changes.as_array().is_some_and(|all| all.iter().any(wrong)) {
        let rule = r#"group에는 groups의 번호 하나만 0부터 숫자로 적으세요. 예: "group":0"#;
        return Err(invalid("invalid_group", rule));
    }
    Ok(())
}

pub async fn prepare(
    pool: &PgPool,
    tx: &mut PgConnection,
    config: &Config,
    p: &Project,
    changes: &Value,
    answer: Option<&Value>,
) -> Result<(Vec<Save>, Vec<Value>), ProjectError> {
    let missing = || projects::missing("workspace", &p.workspace_id);
    let ws = config.workspaces.get(&p.workspace_id).ok_or_else(missing)?;
    let bad = || invalid("invalid_proposals", "수정안과 이유를 최대 4개까지 내세요.");
    let mut base = pipelines::get(tx, &p.id, p.pipeline_revision).await?;
    let mut edits = proposals(tx, &base, changes).await?;
    if changes.as_array().map(Vec::len) != Some(edits.len()) {
        return Err(bad());
    }
    let improved = |counts: &Option<Vec<i64>>| match counts.as_deref() {
        Some([n, 0] | [n, 0, _]) if *n > 0 => Some(*n),
        _ => None,
    };
    edits.sort_by_key(|(_, _, counts)| improved(counts).is_none());
    let (mut ready, mut left) = (Vec::new(), Vec::new());
    let mut offered = answer.and_then(|a| a["groups"].as_array());
    for (mut edit, mut def, proof) in edits {
        if !ready.is_empty() {
            let mut revised = proposals(tx, &base, &json!([edit])).await?;
            (edit, def, _) = revised.pop().ok_or_else(bad)?;
        }
        if def == base.definition {
            continue;
        }
        let mut uses = base.uses().iter();
        if let Some(by) = uses.find(|by| base.altered(by, &def).is_some()) {
            let reason = format!(
                "묶음 ‘{}’의 단계라 원본 프로젝트에서 고쳐야 해요 · {}",
                by.name,
                edit["reason"].as_str().ok_or_else(bad)?
            );
            let note =
                json!({"revision":p.pipeline_revision,"reason":reason,"edit":edit,"origin":by});
            events::record(tx, p.at(), "rule_declined", "server", note).await?;
            continue;
        }
        check(pool, ws, &config.projects.resources, &def).await?;
        let parsed = pipelines::parse(&def)?;
        p.check_goals(&config.workspaces, &parsed)?;
        let brief = edit["brief"] == true;
        if brief && answer.is_none() {
            let batch = evals::replay(tx, &config.workspaces, p, &base, &edit).await?;
            edit["batch"] = json!(batch);
            ready.push((edit, def, String::new()));
            continue;
        }
        let samples = proof.as_ref().and_then(|counts| counts.get(2));
        let prefix = samples.map_or_else(String::new, |n| format!("{n}건 비교 · "));
        let summary = |n, lost| format!("{prefix}잘못된 통과 {n}건 차단, 정상 통과 손실 {lost}건");
        let result = match improved(&proof) {
            Some(n) if brief || ready.is_empty() => summary(n, 0),
            _ if brief => {
                if ready.is_empty()
                    && proof.is_none()
                    && parsed
                        .stage(edit["stage"].as_str().ok_or_else(bad)?)
                        .is_some_and(|s| s.commits())
                    && let Some(groups) = offered
                    && let Some(target) = trial_target(groups, &edit["group"])
                    && pipelines::active_trial(tx, &p.id, p.pipeline_revision)
                        .await?
                        .is_none()
                {
                    let trial = json!({"revision":p.pipeline_revision,"trial":Uuid::new_v4(),
                        "stage":edit["stage"],"brief":edit["value"],"reason":edit["reason"],"target":target});
                    events::record(tx, p.at(), "rule_trial", "server", trial).await?;
                    offered = None;
                    continue;
                }
                let result = match proof.as_deref() {
                    Some([n, lost, _]) => format!("개선 없음 · {}", summary(*n, *lost)),
                    _ => "비교하지 못함".to_owned(),
                };
                let reason = format!("{result} · {}", edit["reason"].as_str().ok_or_else(bad)?);
                let note = json!({"revision":p.pipeline_revision,"reason":reason,"edit":edit});
                events::record(tx, p.at(), "rule_declined", "server", note).await?;
                continue;
            }
            _ if answer.is_some_and(|a| !a["chosen"].is_null()) => "사용자 선택".to_owned(),
            _ => {
                edit["key"] = json!(Uuid::new_v4());
                left.push(edit);
                continue;
            }
        };
        let why = format!("{result} · {}", edit["reason"].as_str().ok_or_else(bad)?);
        base.definition = def.clone();
        ready.push((edit, def, why));
    }
    Ok((ready, left))
}

fn trial_target(groups: &[Value], index: &Value) -> Option<Value> {
    let mut repeated = groups.iter().enumerate().filter(|(i, g)| {
        (index.is_null() || index == *i) && g["kind"] == "failed" && g["runs"][1].is_object()
    });
    let (_, group) = repeated.next()?;
    if !group["sentence"].is_null() || repeated.next().is_some() {
        return None;
    }
    let mut target = group.clone();
    target.as_object_mut()?.remove("runs");
    Some(target)
}

impl Engine {
    pub(super) async fn goals(
        &self,
        config: &Config,
        project: &Project,
        admit: impl FnOnce(&str) -> bool,
    ) -> Result<()> {
        use crate::db::decisions::discussion::{Ending, end_if_decided};
        use crate::services::routines::provider_choice::AgentProviderChannels;
        let mut tx = self.pool.begin().await?;
        let p = projects::lock(&mut tx, &project.id).await?;
        if !p.live() {
            return Ok(());
        }
        let states = p.goal_states(&mut tx).await?;
        for mut post in events::goal_posts(&mut tx, &p.id).await? {
            let request = post["request"].as_str().context("request")?.parse()?;
            let Some(ending) = end_if_decided(&mut tx, request).await? else {
                continue;
            };
            let current = states.contains(&post);
            let mut actor = String::from("server");
            let mut result = None;
            if let Ending::Chosen { key, .. } = ending {
                actor=sqlx::query_scalar("SELECT actor_user_id FROM decision_input_events WHERE request_id=$1 AND kind='selection'")
                    .bind(request).fetch_one(&mut *tx).await?;
                result = Some(if !current {
                    "목표나 단계 정의가 이미 바뀌어 적용하지 않았어요."
                } else if key.as_deref() == Some("keep") {
                    post["phase"] = json!("add");
                    post["cancelled"] = Value::Null;
                    post["note"] = Value::Null;
                    "목표를 유지하고 담당자에게 새 일감을 요청합니다."
                } else {
                    let answer = if post["again"].is_object() {
                        &post["again"]
                    } else {
                        &post["first"]
                    };
                    let value = match key.as_deref() {
                        Some("change") if answer["value"].is_number() => &answer["value"],
                        Some("remove") => &Value::Null,
                        _ => anyhow::bail!("unknown goal option"),
                    };
                    p.choose_goal(&mut tx, &actor, &post["id"], value).await?;
                    if value.is_null() {
                        "선택한 목표를 뺐어요."
                    } else {
                        "선택한 숫자로 목표를 바꿨어요."
                    }
                });
            } else {
                post["phase"] = json!("closed");
            }
            if !current {
                post = json!({"request":request});
            }
            events::record(&mut tx, p.at(), "goal_selected", &actor, post).await?;
            if let Some(body) = result {
                return (self.close_decision)(tx, request, DecisionConclusion::Result(body)).await;
            }
            return Ok(tx.commit().await?);
        }
        if states.is_empty() {
            return Ok(());
        }
        for review in events::pending_reviews(&mut tx, &p.id, false, true).await? {
            if answer_goals(&mut tx, &p, &review, &states, None).await? {
                return Ok(tx.commit().await?);
            }
        }
        if self.bots.is_some() && states.iter().any(|r| r["phase"] == "review") {
            let unsent:Vec<Value>=sqlx::query_scalar(
                "SELECT e.payload FROM project_events e WHERE e.project_id=$1 AND e.kind='goal_review'
                 AND e.payload->'pipeline'=to_jsonb($2::bigint)
                 AND NOT EXISTS (SELECT 1 FROM project_events s WHERE s.project_id=$1
                   AND s.kind IN ('goal_sent','goal_answer') AND s.payload->'review'=e.payload->'review')
                 ORDER BY e.seq")
                .bind(&p.id).bind(p.pipeline_revision).fetch_all(&mut *tx).await?;
            for mut review in unsent {
                let goals = review["goals"].as_array_mut().context("goals")?;
                goals.retain(|row| states.contains(row));
                if goals.is_empty() {
                    continue;
                }
                if !admit(review["recipient"][1].as_str().context("provider")?) {
                    return Ok(());
                }
                return self.send_goals(config, tx, &p, review).await;
            }
        }
        let done: Option<(i64, String)> = sqlx::query_as(super::planner::FINISHED)
            .bind(&p.id)
            .fetch_optional(&mut *tx)
            .await?;
        let exhausted = done.is_some()
            || states.iter().any(|row| row["phase"] == "more")
                && sqlx::query_scalar::<_, bool>(
                    "SELECT NOT EXISTS (SELECT 1 FROM project_items WHERE project_id=$1
                 AND eval IS NULL AND status NOT IN ('done','cancelled'))",
                )
                .bind(&p.id)
                .fetch_one(&mut *tx)
                .await?;
        let mut waiting = Vec::new();
        let mut measuring = false;
        for mut row in states {
            let phase = row["phase"].as_str().context("goal phase")?;
            let next = done.as_ref().filter(|(seq, _)| row["done"] != *seq);
            let unreviewed = phase == "owner" && row["done"] != 0;
            if unreviewed && done.is_none() {
                continue;
            }
            if phase == "new"
                || next.is_some()
                    && (unreviewed || matches!(phase, "ok" | "more" | "closed" | "met"))
            {
                let (seq, title) = if phase == "new" {
                    (0, "")
                } else {
                    let (seq, title) = next.context("completion")?;
                    (*seq, title.as_str())
                };
                let sample = json!({"id":row["id"],"goal":row["goal"],"epoch":row["epoch"],"pipeline":p.pipeline_revision,
                    "done":seq,"title":title,"previous":row["measured"].as_f64().or_else(||row["previous"].as_f64()),"more":row["more"],"phase":"measuring"});
                evals::measure(&mut tx, &config.workspaces, &p, sample).await?;
                measuring = true;
                continue;
            }
            if phase == "measuring" {
                measuring = true;
                continue;
            }
            if phase == "more" && exhausted {
                row["cancelled"] = json!("추가한 일감이 끝나지 않고 취소되거나 옮겨졌어요.");
                if row["request"].is_string() {
                    row["phase"] = json!("closed");
                } else {
                    row["phase"] = json!("ask");
                    row["note"] = row["cancelled"].clone();
                    row["reference"] = json!(Uuid::new_v4());
                }
                events::record(&mut tx, p.at(), "goal_wait", "server", row).await?;
                return Ok(tx.commit().await?);
            }
            match phase {
                "ask" => return Ok((self.post_goal)(&self.pool, config, tx, &p, row).await?),
                "review" | "user" | "ok" | "more" | "closed" | "met" => continue,
                _ => waiting.push(row),
            }
        }
        if measuring || waiting.is_empty() || self.bots.is_none() {
            return Ok(tx.commit().await?);
        }
        let step = waiting[0]["phase"]
            .as_str()
            .context("goal step")?
            .to_owned();
        let start = waiting[0]["done"] == 0;
        let provider = waiting[0]["provider"].clone();
        waiting.retain(|r| {
            r["phase"] == step
                && (r["done"] == 0) == start
                && (step != "second" || r["provider"] == provider)
        });
        let who = asker(config, &p);
        let route = if step == "second" {
            let channels = AgentProviderChannels::load(&mut *tx, who).await?;
            let other = channels
                .owner_providers()
                .into_iter()
                .find(|by| provider != by.as_str());
            let Some(other) = other else {
                for row in &mut waiting {
                    row["phase"] = json!("ask");
                    row["reference"] = json!(Uuid::new_v4());
                    row["note"] = json!("다른 회사의 채널이 없어 추가 확인을 받지 못했어요.");
                }
                events::record(&mut tx, p.at(), "goal_wait", who, json!({"goals":waiting})).await?;
                return Ok(tx.commit().await?);
            };
            agent::owner_route(&mut *tx, who, Some(&p), Some(other.as_str())).await?
        } else {
            agent::owner_route(&mut *tx, who, Some(&p), None).await?
        };
        if !admit(&route.0) {
            if waiting.iter().any(|r| r["waiting"].is_null()) {
                for row in &mut waiting {
                    row["waiting"] = json!("제공자 한도가 풀리거나 실행 자리가 나기를 기다려요.");
                }
                events::record(&mut tx, p.at(), "goal_wait", who, json!({"goals":waiting})).await?;
            }
            return Ok(tx.commit().await?);
        }
        let id = Uuid::new_v4();
        let title = format!("{} 목표 점검", p.name);
        let bots = self.bots.as_ref().context("담당 봇 연결 실패")?;
        let target = bots.input_target(&route.0, route.1, true).await?;
        let thread = match route.2 {
            Some(thread) => thread,
            None => target.open_thread(route.1, &title).await?,
        };
        for row in &mut waiting {
            row["waiting"] = Value::Null;
            row["step"] = json!(step);
            row["phase"] = json!("review");
            if step == "owner" {
                row["thread"] = json!(thread.to_string());
                row["channel"] = json!(route.1);
                row["provider"] = json!(route.0);
            }
        }
        let review = json!({"pipeline":p.pipeline_revision,"review":id,"goals":waiting,
            "recipient":route.recipient(who),"thread":thread.to_string()});
        events::record(&mut tx, p.at(), "goal_review", who, review).await?;
        Ok(tx.commit().await?)
    }

    async fn send_goals(
        &self,
        config: &Config,
        mut tx: sqlx::PgTransaction<'static>,
        p: &Project,
        review: Value,
    ) -> Result<()> {
        let who = asker(config, p);
        let second = review["goals"][0]["step"] == "second";
        let provider = review["recipient"][1].as_str().filter(|_| second);
        let route = agent::owner_route(&mut *tx, who, Some(p), provider).await?;
        anyhow::ensure!(
            review["recipient"] == route.recipient(who),
            "goal route changed"
        );
        let id: Uuid = review["review"].as_str().context("review")?.parse()?;
        let thread = review["thread"].as_str().context("thread")?.parse()?;
        let step = review["goals"][0]["step"]
            .as_str()
            .context("goal step")?
            .to_owned();
        let start = review["goals"][0]["done"] == 0;
        let instruction = match step.as_str() {
            "second" => {
                "다른 회사의 모델로서 첫 판단을 독립적으로 확인하세요. agree 또는 disagree와 근거를 내세요."
            }
            "add" => {
                "사용자가 목표를 그대로 두고 더 하기로 했어요. 새 일감을 넣고 more와 근거를 내세요."
            }
            "again" => {
                "앞선 의견과 거절 이유가 있으면 읽고, 근거와 제안을 명확하게 다시 적어 마지막으로 판단하세요."
            }
            _ if start => "시작 점검입니다. 아직 잰 값이 없으면 현실성과 목표 사이 모순만 보세요.",
            _ => {
                "마지막 일감이 끝나도 목표를 충족하지 못했어요. 측정과 이전 결과를 비교해 다음 행동을 정하세요."
            }
        };
        let choices = if step == "second" || step == "add" {
            ""
        } else if start {
            "ok, more, unrealistic, conflict, impossible"
        } else {
            "more, unrealistic, conflict, impossible"
        };
        let project_id = &p.id;
        let add = if step == "second" {
            String::new()
        } else {
            format!(
                r#"
more를 고르려면 이번 점검을 시작한 뒤 agentdesk api --agent {who} POST /api/projects/{project_id}/items 로 새 일감을 먼저 넣으세요. id와 title 외에 우선순위(priority)와 완료 기준(acceptance)이 모두 필요합니다. 예를 들어 {{"id":"next","title":"다음 작업","priority":"1","acceptance":[{{"id":"done","text":"결과를 확인한다"}}]}}에서 일감에 맞게 값을 바꾸세요. 응답의 일감이 draft이면 빠진 값을 보완하세요. more가 2이면 다시 고를 수 없습니다."#
            )
        };
        let task = format!(
            r#"{instruction} {choices}
아래 점검 대상마다 한 번씩, 한 파일에 모두 제출하세요. reason에 근거를 쓰고 바꿀 숫자가 있을 때만 value에 쓰세요.{add}
{{"goal_review":"{project_id}","goals":[{{"id":"목표 이름","choice":"판단","reason":"근거","value":10}}]}}
프로젝트의 전체 목표 {}
점검 대상 {}"#,
            json!(p.goals),
            json!(review["goals"])
        );
        let token = Uuid::new_v4();
        let origin = format!("project-goal:{id}");
        Box::pin(self.review(
            &route,
            (id, who, token),
            origin,
            ("", Some(thread)),
            (task, super::decision::Review::Goal(second)),
            (p, None),
        ))
        .await?;
        events::record(
            &mut tx,
            p.at(),
            "goal_sent",
            who,
            json!({"review":id,"token":digest(&token)}),
        )
        .await?;
        Ok(tx.commit().await?)
    }
}

pub async fn answer_goals(
    tx: &mut sqlx::PgConnection,
    p: &projects::Project,
    review: &Value,
    states: &[Value],
    report: Option<&Value>,
) -> Result<bool, ProjectError> {
    let bad = || {
        invalid(
            "goal_answer_invalid",
            "목표마다 판단 하나와 근거를 적고, 새 목표 숫자는 숫자로 쓰세요.",
        )
    };
    let actor = review["recipient"][0].as_str().ok_or_else(bad)?.to_owned();
    let rows = review["goals"].as_array().ok_or_else(bad)?;
    let given = report
        .map(|v| {
            v["goals"]
                .as_array()
                .filter(|a| {
                    a.iter().enumerate().all(|(i, answer)| {
                        rows.iter().any(|r| r["id"] == answer["id"])
                            && !a[..i].iter().any(|r| r["id"] == answer["id"])
                    })
                })
                .ok_or_else(bad)
        })
        .transpose()?;
    let mut answers = Vec::new();
    for mut row in rows.iter().filter(|row| states.contains(row)).cloned() {
        let mut next = "ask";
        if let Some(given) = given {
            let entry = given
                .iter()
                .find(|a| a["id"] == row["id"])
                .ok_or_else(bad)?;
            let choice = entry["choice"].as_str().ok_or_else(bad)?;
            let reason = entry["reason"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(bad)?;
            if entry.get("value").is_some_and(|v| !v.is_number()) {
                return Err(bad());
            }
            let step = row["step"].as_str().ok_or_else(bad)?;
            let opinion = json!({"choice":choice,"reason":reason,"value":entry["value"]});
            match (step, choice) {
                ("second", "agree" | "disagree") => {
                    if choice == "disagree" {
                        next = "again";
                    }
                    row["other"] = opinion;
                }
                ("owner" | "again", "ok") if row["done"] == 0 => next = "ok",
                ("owner" | "again" | "add", "more") => {
                    if step != "add" && row["more"].as_u64().unwrap_or(0) >= 2 {
                        return Err(invalid(
                            "goal_more_limit",
                            "두 번 더 해도 나아지지 않았어요. 다른 판단과 근거를 적으세요.",
                        ));
                    }
                    let added: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM project_events e JOIN project_items i ON i.uid=e.item_uid
                         WHERE e.project_id=$1 AND i.project_id=$1 AND i.eval IS NULL
                         AND i.status NOT IN ('draft','cancelled')
                         AND e.kind='item_created' AND e.seq>(SELECT seq FROM project_events
                            WHERE project_id=$1 AND kind='goal_review' AND payload->>'review'=$2))")
                        .bind(&p.id).bind(review["review"].as_str()).fetch_one(&mut *tx).await?;
                    if !added {
                        return Err(invalid(
                            "goal_item_required",
                            "점검을 시작한 뒤 새 일감을 넣고 우선순위와 완료 기준을 모두 적어 주세요. 초안이나 취소된 일감은 제외합니다.",
                        ));
                    }
                    if step != "add" {
                        row["more"] = json!(row["more"].as_u64().unwrap_or(0) + 1);
                    }
                    row["cancelled"] = Value::Null;
                    row["note"] = Value::Null;
                    row["first"] = json!({"choice":choice,"reason":reason});
                    row["other"] = Value::Null;
                    row["again"] = Value::Null;
                    next = "more";
                }
                ("owner" | "again", "unrealistic" | "conflict" | "impossible") => {
                    if step == "owner" {
                        next = "second";
                        row["first"] = opinion;
                    } else {
                        row["again"] = opinion;
                    }
                }
                _ => return Err(bad()),
            }
        } else {
            row["note"] = json!("점검이 답 없이 끝나 판단을 받지 못했어요.");
            if row["step"] == "add" {
                next = "closed";
            }
        }
        if next == "ask" {
            row["reference"] = json!(Uuid::new_v4());
        }
        row["phase"] = json!(next);
        answers.push(row);
    }
    if answers.is_empty() {
        return Ok(false);
    }
    let answer = json!({"review":review["review"],"goals":answers});
    events::record(tx, p.at(), "goal_answer", &actor, answer).await?;
    Ok(true)
}
