use anyhow::Result;
use chrono::Duration;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{end, mark, submit, work};
use crate::config::Config;
use crate::db::projects::runs::Open;
use crate::domain::pipeline::{Case, Outcome, OutputKind, Run, State, Work};

const UNREACHED_S: i64 = 60;

fn commit(run: &Run) -> Option<&str> {
    let drafts = run.outputs.iter().flatten();
    let mut made = drafts.flat_map(|draft| draft.outputs.values());
    made.find(|by| by.kind == OutputKind::Commit)
        .map(|by| &*by.hash)
}

fn base<'a>(case: &'a Case, run: &'a Run) -> Option<&'a str> {
    let given = |id| case.runs.iter().find(|by| by.id == id).and_then(commit);
    let own = work::past(case, run).rev().find_map(commit);
    own.or_else(|| run.input.refs.iter().find_map(|by| given(by.run_id)))
}

pub(super) async fn input(pool: &PgPool, open: &Open, run: &Run) -> Result<Value> {
    let (case, item, by) = (&open.case, &open.item, run.agent());
    let accounts: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'running', (SELECT jsonb_object_agg(account, legs) FROM (
                 SELECT handle->>'account' AS account, COUNT(*) AS legs FROM stage_runs
                 WHERE resource_held AND id <> $1 AND handle->>'account' IS NOT NULL
                 GROUP BY 1) q),
             'blocked', (SELECT jsonb_object_agg(account, until) FROM (
                 SELECT b.key AS account, MAX(b.value) AS until FROM stage_runs,
                     jsonb_each_text(CASE jsonb_typeof(handle->'blocked')
                         WHEN 'object' THEN handle->'blocked' ELSE '{}' END) b
                 WHERE reserved_at > NOW() - INTERVAL '8 days' GROUP BY 1) q))",
    )
    .bind(run.id)
    .fetch_one(pool)
    .await?;
    let mode = match &run.evidence["say"] {
        _ if run.evidence["cancel"] == true => "cancel",
        Value::Null => "run",
        _ => "ask",
    };
    let stage = case.definition.stage(&run.stage_id);
    let brief = stage.and_then(|stage| match &stage.run {
        Work::Agent { brief, .. } => Some(brief),
        _ => None,
    });
    let tail = &item.uid.simple().to_string()[..8];
    Ok(json!({
        "tool": by.map(|by| &by.lane), "with": {}, "mode": mode, "say": run.evidence["say"],
        "accounts": accounts,
        "assignment": {
            "provider": by.map(|by| &by.provider), "model": by.map(|by| &by.model),
            "effort": by.map(|by| &by.effort), "brief": brief, "repo": item.repo,
            "base": base(case, run), "branch": format!("project/{}-{tail}", item.id),
        },
    }))
}

pub(super) async fn settle(
    pool: &PgPool,
    config: &Config,
    open: &Open,
    run: &Run,
    report: Option<&Value>,
) -> Result<()> {
    let Some(report) = report else {
        return mark(pool, config, run, |run, now| {
            run.state = State::Unknown;
            run.check_after = Some(now + Duration::seconds(UNREACHED_S));
        })
        .await;
    };
    let (cancel, asked) = (
        run.evidence["cancel"] == true,
        run.evidence["asked"] == true,
    );
    let status = report["status"].as_str().unwrap_or_default();
    let idle = report["started"] == false || !matches!(status, "pending" | "ok");
    if cancel && idle {
        return end(pool, config, run, Outcome::Cancelled, "중단했습니다.").await;
    }
    let heard = work::feedback(&open.case, run).len();
    let (told, said) = (run.evidence["told"].as_u64(), &run.evidence["say"]);
    let say = |say: &str, asked: bool| {
        let say = say.to_owned();
        mark(pool, config, run, move |run, _| {
            run.evidence["say"] = json!(say);
            run.evidence["asked"] = json!(asked);
            run.evidence["told"] = json!(heard);
        })
    };
    let late = told.is_some_and(|told| told < heard as u64);
    if late && !cancel && status != "pending" {
        return say("늦게 도착한 이유가 더 있습니다. 함께 고치세요.", asked).await;
    }
    if told.is_none() || !said.is_null() {
        mark(pool, config, run, |run, _| {
            if run.evidence["say"] == *said {
                run.evidence["say"] = Value::Null;
            }
            run.evidence["told"] = json!(told.unwrap_or(heard as u64));
        })
        .await?;
    }
    match submit(pool, config, run, report).await? {
        None => Ok(()),
        Some(why) if cancel => end(pool, config, run, Outcome::Cancelled, &why).await,
        Some(why) if asked => end(pool, config, run, Outcome::Errored, &why).await,
        Some(why) => say(&why, true).await,
    }
}
