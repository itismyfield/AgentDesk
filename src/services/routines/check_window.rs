use chrono::{DateTime, Datelike, FixedOffset, NaiveTime, Utc, Weekday};
use serde::Deserialize;
use serde_json::{Value, json};

use super::action::{RoutineAction, without_engine_state};

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    pub static CHECK_NOW: DateTime<Utc>;
}

pub(super) fn clock_override() -> Option<DateTime<Utc>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(now) = CHECK_NOW.try_with(|now| *now) {
        return Some(now);
    }
    None
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    days: Vec<Weekday>,
    start: String,
    end: String,
}

pub(super) fn allow_check(
    check: &Value,
    now: DateTime<Utc>,
    previous_quiet_until: Option<DateTime<Utc>>,
) -> Result<Option<DateTime<Utc>>, &'static str> {
    let invalid = "check_window_invalid";
    let once = match check.get("oncePerWindow") {
        Some(value) => value.as_bool().ok_or(invalid)?,
        None => false,
    };
    let Some(window) = check.get("window") else {
        return if once { Err(invalid) } else { Ok(None) };
    };
    let window: Window = serde_json::from_value(window.clone()).map_err(|_| invalid)?;
    let start = parse_time(&window.start).ok_or(invalid)?;
    let end = parse_time(&window.end).ok_or(invalid)?;
    if window.days.is_empty() || start == end {
        return Err(invalid);
    }
    let window_end = open_window_end(&window.days, start, end, now).ok_or("check_window_closed")?;
    if once && previous_quiet_until.is_some_and(|until| now < until) {
        return Err("quiet_until");
    }
    Ok(once.then_some(window_end))
}

fn parse_time(value: &str) -> Option<NaiveTime> {
    (value.len() == 5)
        .then(|| NaiveTime::parse_from_str(value, "%H:%M").ok())
        .flatten()
        .filter(|time| time.format("%H:%M").to_string() == value)
}

fn open_window_end(
    days: &[Weekday],
    start: NaiveTime,
    end: NaiveTime,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let kst = FixedOffset::east_opt(9 * 3600).expect("KST offset");
    let local = now.with_timezone(&kst);
    let day = local.date_naive();
    let time = local.time();
    let (start_day, end_day) = if start < end && (start..end).contains(&time) {
        (day, day)
    } else if start > end && time >= start {
        (day, day.succ_opt()?)
    } else if start > end && time < end {
        (day.pred_opt()?, day)
    } else {
        return None;
    };
    if !days.contains(&start_day.weekday()) {
        return None;
    }
    Some(
        end_day
            .and_time(end)
            .and_local_timezone(kst)
            .single()?
            .to_utc(),
    )
}

pub(super) fn quiet_until(checkpoint: Option<&Value>) -> Option<DateTime<Utc>> {
    checkpoint?
        .pointer("/$adk/quiet_until")?
        .as_str()?
        .parse()
        .ok()
}

pub(super) fn script_checkpoint(checkpoint: Value) -> Option<Value> {
    if let Some(payload) = checkpoint
        .pointer("/$adk/checkpoint")
        .and_then(Value::as_array)
    {
        return payload.first().cloned();
    }
    Some(without_engine_state(checkpoint))
}

pub(super) fn stage_agent_checkpoint(action: &mut RoutineAction, until: Option<DateTime<Utc>>) {
    if let (RoutineAction::Agent { checkpoint, .. }, Some(until)) = (action, until) {
        *checkpoint = Some(with_quiet_until(checkpoint.take(), until));
    }
}

/// The pending checkpoint travels with the Agent run, including owner deferrals and retries.
/// Only the existing successful transcript settlement publishes it to the routine.
pub(super) fn settled_checkpoint(
    checkpoint: Option<Value>,
    agent_completion: Option<&Value>,
) -> (Option<Value>, Option<DateTime<Utc>>) {
    let Some(until) = quiet_until(checkpoint.as_ref()) else {
        return (checkpoint, None);
    };
    let evidence = agent_completion.and_then(|result| result["completion_evidence"].as_str());
    match evidence {
        Some("session_transcripts" | "session_transcripts_no_reply") => {
            (checkpoint.and_then(script_checkpoint), Some(until))
        }
        _ => (None, None),
    }
}

pub(super) fn preserve_quiet_until(
    checkpoint: Option<Value>,
    until: Option<DateTime<Utc>>,
    previous: Option<Value>,
) -> Option<Value> {
    if let Some(until) = until {
        let checkpoint = checkpoint.or_else(|| previous.and_then(script_checkpoint));
        return Some(with_quiet_until(checkpoint, until));
    }
    let checkpoint = checkpoint?;
    Some(match quiet_until(previous.as_ref()) {
        Some(until) => with_quiet_until(Some(checkpoint), until),
        None => checkpoint,
    })
}

fn with_quiet_until(checkpoint: Option<Value>, until: DateTime<Utc>) -> Value {
    match checkpoint {
        Some(Value::Object(mut object)) => {
            object.insert("$adk".into(), json!({"quiet_until": until}));
            Value::Object(object)
        }
        // An array with zero or one entries preserves absence and arbitrary JSON values.
        payload => {
            json!({"$adk": {"quiet_until": until, "checkpoint": payload.into_iter().collect::<Vec<_>>()}})
        }
    }
}
