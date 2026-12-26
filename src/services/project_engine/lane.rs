use anyhow::Result;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{ACTOR, WHY_LIMIT, work};
use crate::config::Config;
use crate::db::projects::runs::{self, Open};
use crate::domain::pipeline::{Case, Outcome, OutputKind, Run, State, Work};
use crate::utils::format::safe_prefix;

const UNREACHED_S: i64 = 60;

pub(super) fn commit(run: &Run) -> Option<&str> {
    let drafts = run.outputs.iter().flatten();
    let mut made = drafts.flat_map(|draft| draft.outputs.values());
    made.find(|by| by.kind == OutputKind::Commit)
        .map(|by| &*by.hash)
}

pub(super) fn base<'a>(case: &'a Case, run: &'a Run) -> Option<&'a str> {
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
                 AND executor->>'provider' = $2
                 GROUP BY 1) q),
             'blocked', (SELECT jsonb_object_agg(account, until) FROM (
                 SELECT b.key AS account, MAX(b.value) AS until FROM stage_runs,
                     jsonb_each_text(CASE jsonb_typeof(handle->'blocked')
                         WHEN 'object' THEN handle->'blocked' ELSE '{}' END) b
                 WHERE (settled_at IS NULL OR settled_at > NOW() - INTERVAL '8 days')
                 AND executor->>'provider' = $2 GROUP BY 1) q))",
    )
    .bind(run.id)
    .bind(by.map(|by| &by.provider))
    .fetch_one(pool)
    .await?;
    let mode = match &run.evidence["say"] {
        _ if run.evidence["cancel"] == true => "cancel",
        _ if !open.admits(run) => "finish",
        Value::Null => "run",
        _ => "ask",
    };
    let stage = case.definition.stage(&run.stage_id);
    let brief = stage.and_then(|stage| match &stage.run {
        Work::Agent { brief, .. } => Some(brief),
        _ => None,
    });
    let previous = work::past(case, run)
        .rev()
        .filter(|old| old.kind == run.kind && old.agent() == by)
        .filter(|old| !old.voided() || old.ended(Outcome::NotStarted))
        .filter(|old| !old.ended(Outcome::Errored))
        .find(|old| {
            old.handle
                .as_ref()
                .is_some_and(|handle| handle["session"].is_string())
        });
    Ok(json!({
        "tool": by.map(|by| &by.lane), "with": {}, "mode": mode, "say": run.evidence["say"],
        "ask_id": run.evidence["ask_id"],
        "accounts": accounts,
        "assignment": {
            "provider": by.map(|by| &by.provider), "model": by.map(|by| &by.model),
            "effort": by.map(|by| &by.effort), "brief": brief, "repo": item.repo,
            "base": base(case, run), "branch": work::item_branch(item),
            "previous_handle": previous.and_then(|old| old.handle.as_ref()),
            "previous_run_id": previous.map(|old| old.id),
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
    runs::change(
        pool,
        &config.workspaces,
        run.item_uid,
        false,
        ACTOR,
        |latest| {
            let mut runs = latest.case.runs.iter();
            let Some(index) = runs.position(|by| by.id == run.id && by.open()) else {
                return Ok(());
            };
            let running = latest.admits(&latest.case.runs[index]);
            let case = &mut latest.case;
            let heard = work::feedback(case, &case.runs[index]).len();
            let now = case.now;
            let current = &mut case.runs[index];
            if current.node_id != run.node_id || current.evidence["token"] != run.evidence["token"]
            {
                return Ok(());
            }
            let cancel = current.evidence["cancel"] == true;
            let unheard = current.evidence["say"] != run.evidence["say"];
            let unknown = |current: &mut Run| {
                current.state = State::Unknown;
                current.check_after = (!unheard).then(|| now + Duration::seconds(UNREACHED_S));
            };
            let Some(report) = report.filter(|report| report.is_object()) else {
                unknown(current);
                return Ok(());
            };
            let status = report["status"].as_str().unwrap_or_default();
            let reason = report["reason"].as_str().unwrap_or("레인 실행 오류");
            let told = current.evidence["told"]
                .as_u64()
                .unwrap_or_else(|| work::feedback(&open.case, run).len() as u64);
            let asked = current.evidence["asked"] == true;
            let ack = !current.evidence["ask_id"].is_null()
                && report["ask_id"] == current.evidence["ask_id"];
            let say_pending = !current.evidence["say"].is_null();
            if !keep_handle(current, report) {
                unknown(current);
                return Ok(());
            }
            if current
                .handle
                .as_ref()
                .is_some_and(|handle| handle["session"].is_string())
            {
                current.started_at = current.started_at.or(Some(now));
            }
            current.evidence["told"] = json!(told);
            if ack && !cancel {
                current.evidence["say"] = Value::Null;
            }
            let say = |current: &mut Run, message: &str, asked: bool| {
                current.state = State::Started;
                current.started_at = current.started_at.or(Some(now));
                current.evidence["say"] = json!(message);
                current.evidence["ask_id"] = json!(Uuid::new_v4());
                current.evidence["asked"] = json!(asked);
                current.evidence["told"] = json!(heard);
                current.check_after = None;
            };
            if status == "cancelled" || matches!(status, "orphaned" | "errored") {
                let outcome = if cancel || status == "cancelled" {
                    Outcome::Cancelled
                } else {
                    Outcome::Errored
                };
                case.end(run.id, outcome, reason)?;
                return Ok(());
            }
            if (cancel || running && say_pending && !ack) && status != "pending" {
                unknown(current);
                return Ok(());
            }
            if running && told < heard as u64 && !cancel && status != "pending" {
                say(
                    current,
                    "늦게 도착한 이유가 더 있습니다. 함께 고치세요.",
                    asked,
                );
                return Ok(());
            }
            let mut report = report.clone();
            if let Some(object) = report.as_object_mut() {
                object.remove("ask_id");
                object.remove("handle");
            }
            let rejected = if status == "invalid_result" {
                Some(reason.to_owned())
            } else {
                case.settle(run.id, &report)
                    .err()
                    .map(|error| format!("{}: {}", error.code, error.detail))
            };
            if let Some(why) = rejected {
                let current = &mut case.runs[index];
                let why = safe_prefix(&why, WHY_LIMIT);
                if cancel || status == "pending" {
                    unknown(current);
                } else if asked || !running {
                    case.end(run.id, Outcome::Errored, why)?;
                } else {
                    say(current, why, true);
                }
            } else if unheard {
                case.runs[index].check_after = None;
            }
            Ok(())
        },
    )
    .await?;
    Ok(())
}

fn keep_handle(run: &mut Run, report: &Value) -> bool {
    let incoming = &report["handle"];
    let Some(next) = incoming.as_object() else {
        if !incoming.is_null() {
            if run.handle.as_ref().is_some_and(Value::is_object) {
                return false;
            }
            run.handle = Some(incoming.clone());
        }
        return true;
    };
    let previous = run.handle.as_ref().and_then(Value::as_object);
    for key in ["run_id", "host", "provider", "session"] {
        if let Some(value) = next.get(key) {
            let bound = previous
                .and_then(|by| by.get(key))
                .filter(|by| !by.is_null());
            if bound.is_some_and(|by| by != value) || !value.is_null() && !value.is_string() {
                return false;
            }
        }
    }
    if next
        .get("run_id")
        .and_then(Value::as_str)
        .is_some_and(|id| id.parse::<Uuid>().ok() != Some(run.id))
        || run.agent().is_some_and(|by| {
            next.get("provider")
                .and_then(Value::as_str)
                .is_some_and(|provider| provider != by.provider.as_str())
        })
    {
        return false;
    }
    if let Some(turn) = next.get("turn") {
        let previous_turn = previous
            .and_then(|by| by.get("turn"))
            .and_then(Value::as_u64);
        let next_turn = turn.as_u64();
        if previous_turn.is_some_and(|by| next_turn.is_none_or(|turn| turn < by))
            || !turn.is_null() && next_turn.is_none()
        {
            return false;
        }
    }
    let mut handle = run
        .handle
        .take()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    for (key, value) in next {
        if key != "blocked" {
            handle[key] = value.clone();
        } else if let Some(blocked) = value.as_object() {
            if !handle["blocked"].is_object() {
                handle["blocked"] = json!({});
            }
            for (account, until) in blocked {
                let parse = |by: &Value| {
                    by.as_str()
                        .and_then(|by| DateTime::parse_from_rfc3339(by).ok())
                };
                if let Some(until) =
                    parse(until).filter(|until| Some(*until) > parse(&handle["blocked"][account]))
                {
                    handle["blocked"][account] = json!(
                        until
                            .with_timezone(&Utc)
                            .to_rfc3339_opts(SecondsFormat::Secs, true)
                    );
                }
            }
        }
    }
    run.handle = Some(handle);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_handle_keeps_pin_and_longest_block_across_partial_reports() {
        let mut run = Run {
            handle: Some(json!({"session": "old", "account": "first", "blocked": {
                "first": "2026-12-24T05:00:00Z"
            }})),
            ..Run::default()
        };
        assert!(keep_handle(
            &mut run,
            &json!({"handle": {"blocked": {
                "first": "2026-12-24T13:00:00+09:00", "second": "2026-12-24T06:00:00Z"
            }}}),
        ));
        let handle = run.handle.as_ref().unwrap();
        assert_eq!(handle["session"], "old");
        assert_eq!(handle["blocked"]["first"], "2026-12-24T05:00:00Z");
        assert_eq!(handle["blocked"]["second"], "2026-12-24T06:00:00Z");
        assert!(keep_handle(
            &mut run,
            &json!({"handle": {"account": "third"}})
        ));
        assert_eq!(
            run.handle.unwrap(),
            json!({"session": "old", "account": "third",
            "blocked": {"first": "2026-12-24T05:00:00Z", "second": "2026-12-24T06:00:00Z"}})
        );
    }

    #[test]
    fn a_lane_handle_rejects_conflicting_identity_and_stale_turn() {
        let id = Uuid::new_v4();
        let initial = json!({"run_id": id, "host": "mac", "provider": "claude",
            "session": "old", "account": "first", "turn": 3});
        let mut run = Run {
            id,
            ..Run::default()
        };
        assert!(!keep_handle(
            &mut run,
            &json!({"handle": {"run_id": Uuid::new_v4()}})
        ));
        assert!(run.handle.is_none());
        assert!(keep_handle(&mut run, &json!({"handle": initial.clone()})));
        for key in ["run_id", "host", "provider", "session", "turn"] {
            let mut report = json!({"handle": {"account": "wrong"}});
            for conflict in [Value::Null, json!("wrong"), json!(2)] {
                report["handle"][key] = conflict;
                assert!(!keep_handle(&mut run, &report));
                assert_eq!(run.handle.as_ref(), Some(&initial));
            }
        }
        assert!(!keep_handle(&mut run, &json!({"handle": 3})));
        assert!(keep_handle(&mut run, &json!({"status": "pending"})));
        assert!(keep_handle(
            &mut run,
            &json!({"handle": {"account": "second", "turn": 4}})
        ));
        assert!(!keep_handle(&mut run, &json!({"handle": {"turn": 3}})));
        let handle = run.handle.unwrap();
        assert_eq!(handle["session"], "old");
        assert_eq!(handle["account"], "second");
        assert_eq!(handle["turn"], 4);
    }
}
