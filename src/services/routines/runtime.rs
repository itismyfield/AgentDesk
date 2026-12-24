mod claimed;
pub use claimed::execute_claimed_script_run;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Column, Postgres, Row, Type, postgres::PgRow};
use std::collections::HashSet;

use super::action::RoutineAction;
use super::discord_log::RoutineDiscordLogger;
use super::discord_port::RoutineBotHttpPort;
use super::loader::{
    MAX_AUTOMATION_INVENTORY_ITEMS, MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES,
    MAX_OBSERVATION_PAYLOAD_BYTES, MAX_OBSERVATIONS_PER_TICK, ObservationLimits,
    ROUTINE_TICK_ERROR_PUBLIC_REASON, RoutineScriptLoader, RoutineTickAgent, RoutineTickContext,
    RoutineTickRoutine, RoutineTickRun,
};
use super::run_diagnostics::{self, RunEntryPath};
use super::store::{ClaimedRoutineRun, RoutineStore, terminal_failure_should_pause};

#[derive(Debug, Clone, Serialize)]
pub struct RoutineRunOutcome {
    pub run_id: String,
    pub routine_id: String,
    pub script_ref: String,
    pub action: String,
    pub status: String,
    pub result_json: Option<Value>,
    pub error: Option<String>,
}

pub struct DueTickOptions<'a> {
    pub max_due_per_tick: u32,
    pub instance_id: Option<&'a str>,
}

impl From<u32> for DueTickOptions<'_> {
    fn from(max_due_per_tick: u32) -> Self {
        Self {
            max_due_per_tick,
            instance_id: None,
        }
    }
}

pub async fn run_due_tick<'a>(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    discord_logger: Option<&RoutineDiscordLogger>,
    options: impl Into<DueTickOptions<'a>>,
    pause_on_terminal_failure: bool,
) -> Result<(usize, Vec<RoutineRunOutcome>)> {
    let options = options.into();
    let claimed = store.claim_due_runs(options.max_due_per_tick).await?;
    Ok(execute_due_runs(
        store,
        loader,
        bot_http,
        discord_logger,
        options.instance_id,
        pause_on_terminal_failure,
        claimed,
    )
    .await)
}

pub async fn execute_due_runs(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    discord_logger: Option<&RoutineDiscordLogger>,
    instance_id: Option<&str>,
    pause_on_terminal_failure: bool,
    claimed: Vec<ClaimedRoutineRun>,
) -> (usize, Vec<RoutineRunOutcome>) {
    let claimed_count = claimed.len();
    let mut outcomes = Vec::with_capacity(claimed_count);
    for run in claimed {
        run_diagnostics::started(store, &run, RunEntryPath::Scheduled, instance_id).await;
        match execute_claimed_script_run(
            store,
            loader,
            bot_http,
            run,
            pause_on_terminal_failure,
            None,
        )
        .await
        {
            Ok(Some(outcome)) => {
                run_diagnostics::outcome(store, &outcome).await;
                if let Some(logger) = discord_logger {
                    logger.log_run_outcome(store, &outcome).await;
                }
                outcomes.push(outcome);
            }
            Ok(None) => {
                tracing::info!("routine due run was closed before outcome capture");
            }
            Err(error) => {
                tracing::warn!(error = %error, "routine due run failed before outcome capture");
            }
        }
    }
    (claimed_count, outcomes)
}

/// Runs `due_tick` only once `startup_grace_secs` have passed since boot; `None` means nothing
/// was claimed, so a slot missed during the grace stays due and is claimed once afterwards.
pub async fn after_startup_grace<T>(
    since_boot: std::time::Duration,
    startup_grace_secs: u64,
    due_tick: impl std::future::Future<Output = Result<T>>,
) -> Result<Option<T>> {
    if since_boot < std::time::Duration::from_secs(startup_grace_secs) {
        return Ok(None);
    }
    due_tick.await.map(Some)
}

fn action_detail(action: &RoutineAction) -> Option<String> {
    match action {
        RoutineAction::Complete {
            result_json,
            last_result,
            ..
        } => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(text) = last_result.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(text.to_string());
            }
            if let Some(json) = result_json {
                for key in [
                    "outcome_summary",
                    "decision_summary",
                    "top_evidence_summary",
                    "suppression_summary",
                    "scoring_summary",
                    "candidates_scored",
                    "new_candidates",
                    "recommendations",
                    "suppressed",
                    "candidates",
                    "summary",
                    "status",
                ] {
                    if let Some(v) = json.get(key) {
                        parts.push(format!("{}={}", key, compact_json_val(v)));
                    }
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" / "))
            }
        }
        RoutineAction::Skip {
            reason,
            result_json,
            last_result,
            ..
        } => last_result
            .clone()
            .or_else(|| reason.clone())
            .or_else(|| result_json_summary(result_json.as_ref())),
        RoutineAction::Pause {
            reason,
            result_json,
            last_result,
            ..
        } => last_result
            .clone()
            .or_else(|| reason.clone())
            .or_else(|| result_json_summary(result_json.as_ref())),
        RoutineAction::Agent {
            prompt, checkpoint, ..
        } => {
            let char_count = prompt.chars().count();
            let preview: String = prompt.chars().take(300).collect();
            let suffix = if char_count > 300 { "…" } else { "" };
            let mut parts = Vec::new();
            if let Some(summary) = latest_recommendation_summary(checkpoint.as_ref()) {
                parts.push(summary);
            }
            parts.push(format!(
                "agent prompt generated ({char_count}자): {preview}{suffix}"
            ));
            Some(parts.join(" / "))
        }
    }
}

fn latest_recommendation_summary(checkpoint: Option<&Value>) -> Option<String> {
    let latest = checkpoint?
        .get("recommendations")
        .and_then(Value::as_array)?
        .last()?;
    let mut parts = Vec::new();
    for key in [
        "decision_summary",
        "outcome_summary",
        "top_evidence_summary",
    ] {
        if let Some(text) = latest
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            parts.push(text.to_string());
        }
    }
    if let Some(delta) = latest.get("score_delta_last_tick") {
        if let Some(delta) = delta.as_i64() {
            parts.push(format!("score_delta_last_tick={delta}"));
        } else if let Some(delta) = delta.as_f64() {
            parts.push(format!("score_delta_last_tick={delta:.1}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" / "))
    }
}

fn compact_json_val(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(arr) => format!("[{}개]", arr.len()),
        other => {
            let s = other.to_string();
            if s.len() > 80 {
                format!("{}…", crate::utils::format::safe_prefix(&s, 80))
            } else {
                s
            }
        }
    }
}

fn action_prompt(action: &RoutineAction) -> Option<&str> {
    match action {
        RoutineAction::Agent { prompt, .. } => Some(prompt.as_str()),
        _ => None,
    }
}

fn action_has_checkpoint(action: &RoutineAction) -> bool {
    match action {
        RoutineAction::Complete { checkpoint, .. }
        | RoutineAction::Skip { checkpoint, .. }
        | RoutineAction::Pause { checkpoint, .. }
        | RoutineAction::Agent { checkpoint, .. } => checkpoint.is_some(),
    }
}

fn result_json_summary(result_json: Option<&Value>) -> Option<String> {
    let value = result_json?;
    for key in ["outcome_summary", "summary", "status"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

fn merge_loaded_script_automation_inventory(
    inventory: &mut Vec<Value>,
    script_refs: Vec<String>,
    max_items: usize,
    max_payload_bytes: usize,
) {
    if max_items == 0 || max_payload_bytes == 0 {
        return;
    }

    let existing_inventory = std::mem::take(inventory);
    let mut merged = Vec::with_capacity(existing_inventory.len().min(max_items));
    let mut seen = HashSet::new();
    let mut total_bytes = 0;
    let updated_at = chrono::Utc::now().to_rfc3339();

    for script_ref in script_refs {
        let script_ref = script_ref.trim();
        if script_ref.is_empty() {
            continue;
        }
        let pattern_id = format!("{script_ref}:*");

        let item = json!({
            "pattern_id": pattern_id,
            "status": "implemented",
            "reason": "loaded routine script",
            "source_ref": format!("routine-script:{script_ref}"),
            "updated_at": updated_at,
        });
        if !push_inventory_item(
            &mut merged,
            &mut seen,
            &mut total_bytes,
            item,
            max_items,
            max_payload_bytes,
        ) {
            break;
        }
    }

    for item in existing_inventory {
        if !push_inventory_item(
            &mut merged,
            &mut seen,
            &mut total_bytes,
            item,
            max_items,
            max_payload_bytes,
        ) {
            break;
        }
    }

    *inventory = merged;
}

fn push_inventory_item(
    inventory: &mut Vec<Value>,
    seen: &mut HashSet<String>,
    total_bytes: &mut usize,
    item: Value,
    max_items: usize,
    max_payload_bytes: usize,
) -> bool {
    if inventory.len() >= max_items {
        return false;
    }
    let pattern_id = item
        .get("pattern_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if pattern_id.is_empty() || !seen.insert(pattern_id) {
        return true;
    }
    let item_bytes = item.to_string().len();
    if *total_bytes + item_bytes > max_payload_bytes {
        return false;
    }
    *total_bytes += item_bytes;
    inventory.push(item);
    true
}

async fn load_tick_agent_context(
    store: &RoutineStore,
    agent_id: Option<&str>,
) -> Result<Option<RoutineTickAgent>> {
    let Some(agent_id) = agent_id.filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };

    let row = sqlx::query(
        r#"
        SELECT a.id,
               COALESCE(NULLIF(BTRIM(a.status), ''), 'idle') AS status,
               NULL::TEXT AS current_task_id,
               (SELECT s.thread_channel_id
                  FROM sessions s
                 WHERE s.agent_id = a.id
                   AND s.status IN ('turn_active', 'awaiting_bg', 'awaiting_user', 'working')
                 ORDER BY s.last_heartbeat DESC NULLS LAST, s.id DESC
                 LIMIT 1) AS current_thread_channel_id,
               EXISTS (
                   SELECT 1
                    FROM sessions s
                   WHERE s.agent_id = a.id
                      AND s.status IN ('turn_active', 'awaiting_bg', 'awaiting_user', 'working')
               ) AS has_busy_session
          FROM agents a
         WHERE a.id = $1
        "#,
    )
    .bind(agent_id)
    .fetch_optional(store.pool())
    .await
    .map_err(|error| anyhow::anyhow!("load routine tick agent context for {agent_id}: {error}"))?;

    row.as_ref()
        .map(|row| decode_tick_agent_context(agent_id, row))
        .transpose()
        .with_context(|| format!("decode routine tick agent context for {agent_id}"))
}

fn decode_tick_agent_context(agent_id: &str, row: &PgRow) -> sqlx::Result<RoutineTickAgent> {
    let optional_text = |column: &str| {
        let ty = row.try_column(column)?.type_info();
        if !<String as Type<Postgres>>::compatible(ty) {
            return Err(sqlx::Error::ColumnDecode {
                index: column.to_owned(),
                source: format!("expected PostgreSQL text, got {ty}").into(),
            });
        }
        row.try_get::<Option<String>, _>(column)
    };
    let status: String = row.try_get("status")?;
    let current_task_id = optional_text("current_task_id")?;
    let current_thread_channel_id = optional_text("current_thread_channel_id")?;
    let has_busy_session: bool = row.try_get("has_busy_session")?;
    let is_idle = status == "idle"
        && !has_busy_session
        && current_thread_channel_id.is_none()
        && current_task_id.is_none();

    Ok(RoutineTickAgent {
        id: agent_id.to_string(),
        status,
        is_idle,
        current_task_id,
        current_thread_channel_id,
    })
}

fn public_tick_failure(_diagnostic: &str, script_ref: &str) -> (String, Option<Value>) {
    let public_reason = ROUTINE_TICK_ERROR_PUBLIC_REASON.to_string();
    let result_json = Some(json!({
        "error": public_reason,
        "diagnostic_class": ROUTINE_TICK_ERROR_PUBLIC_REASON,
        "script_ref": script_ref,
    }));
    (public_reason, result_json)
}

fn expired_outcome(claimed: ClaimedRoutineRun) -> RoutineRunOutcome {
    RoutineRunOutcome {
        run_id: claimed.run_id,
        routine_id: claimed.routine_id,
        script_ref: claimed.script_ref,
        action: "skip".into(),
        status: "skipped".into(),
        result_json: Some(json!({"reason": "expired"})),
        error: None,
    }
}

async fn close_action(
    store: &RoutineStore,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: ClaimedRoutineRun,
    action: RoutineAction,
    pause_on_terminal_failure: bool,
) -> Result<Option<RoutineRunOutcome>> {
    let action_name = action.action_name().to_string();
    match action {
        RoutineAction::Complete {
            result_json,
            checkpoint,
            last_result,
            next_due_at,
        } => {
            let closed = store
                .finish_run(
                    &claimed.run_id,
                    result_json.clone(),
                    checkpoint,
                    last_result.as_deref(),
                    next_due_at,
                )
                .await?;
            if !closed {
                return Ok(None);
            }
            Ok(Some(RoutineRunOutcome {
                run_id: claimed.run_id,
                routine_id: claimed.routine_id,
                script_ref: claimed.script_ref,
                action: action_name,
                status: "succeeded".to_string(),
                result_json,
                error: None,
            }))
        }
        RoutineAction::Skip {
            reason,
            result_json,
            checkpoint,
            last_result,
            next_due_at,
        } => {
            let result_json =
                result_json.or_else(|| reason.as_ref().map(|reason| json!({ "reason": reason })));
            let closed = store
                .skip_run(
                    &claimed.run_id,
                    result_json.clone(),
                    checkpoint,
                    last_result.as_deref().or(reason.as_deref()),
                    next_due_at,
                )
                .await?;
            if !closed {
                return Ok(None);
            }
            Ok(Some(RoutineRunOutcome {
                run_id: claimed.run_id,
                routine_id: claimed.routine_id,
                script_ref: claimed.script_ref,
                action: action_name,
                status: "skipped".to_string(),
                result_json,
                error: None,
            }))
        }
        RoutineAction::Pause {
            reason,
            result_json,
            checkpoint,
            last_result,
            decision,
            screen,
        } => {
            let result_json =
                result_json.or_else(|| reason.as_ref().map(|reason| json!({ "reason": reason })));
            let last_result = last_result.as_deref().or(reason.as_deref());
            let closed = match &decision {
                None if screen => match store.pause_for_screen(&claimed, checkpoint).await {
                    Ok(closed) => closed,
                    Err(error) => {
                        return claimed::fail_tick(
                            store,
                            claimed,
                            error,
                            pause_on_terminal_failure,
                        )
                        .await;
                    }
                },
                None => {
                    store
                        .pause_after_run(
                            &claimed.run_id,
                            result_json.clone(),
                            checkpoint,
                            last_result,
                        )
                        .await?
                }
                Some(ask) => {
                    let asked = async {
                        let (agent, _, channel) =
                            super::channel_input::agent_channel(store, &claimed).await?;
                        let saved = (result_json.clone(), checkpoint);
                        store
                            .pause_for_decision(
                                &claimed.run_id,
                                (agent, channel),
                                ask,
                                saved,
                                last_result,
                            )
                            .await
                    };
                    match asked.await {
                        Ok(closed) => closed,
                        Err(error) => {
                            let pause = pause_on_terminal_failure;
                            return claimed::fail_tick(store, claimed, error, pause).await;
                        }
                    }
                }
            };
            if !closed {
                return Ok(None);
            }
            Ok(Some(RoutineRunOutcome {
                run_id: claimed.run_id,
                routine_id: claimed.routine_id,
                script_ref: claimed.script_ref,
                action: action_name,
                status: "paused".to_string(),
                result_json,
                error: None,
            }))
        }
        RoutineAction::Agent {
            prompt,
            checkpoint,
            last_result,
            next_due_at,
        } => {
            use super::channel_input::InputOutcome;
            use super::store::CloseOutcome;
            let delivery = super::channel_input::deliver(
                store,
                bot_http,
                &claimed,
                prompt,
                checkpoint.as_ref(),
            )
            .await;
            let (closed, status, result_json, error) = match delivery {
                InputOutcome::Accepted(mut result) => {
                    if let Some(last_result) = last_result {
                        result["script_last_result"] = json!(last_result);
                    }
                    let closed = store
                        .complete_agent_input(
                            &claimed.run_id,
                            result.clone(),
                            checkpoint,
                            next_due_at,
                        )
                        .await?;
                    (closed, "succeeded", result, None)
                }
                InputOutcome::Failed {
                    error,
                    result,
                    claimed_input,
                } => {
                    if claimed_input && !store.input_admission_live(&claimed.run_id).await? {
                        return store.reject_input(&claimed, true).await;
                    }
                    let pause = terminal_failure_should_pause(pause_on_terminal_failure);
                    let closed = store
                        .fail_claimed_run(
                            &claimed.run_id,
                            &error,
                            Some(result.clone()),
                            pause,
                            Some(claimed_input),
                        )
                        .await?;
                    (closed, "failed", result, Some(error))
                }
                InputOutcome::Inactive => {
                    return store.reject_input(&claimed, false).await;
                }
            };
            match closed {
                CloseOutcome::Closed => {}
                CloseOutcome::Expired => return Ok(Some(expired_outcome(claimed))),
                CloseOutcome::Unchanged => return Ok(None),
            }
            Ok(Some(RoutineRunOutcome {
                run_id: claimed.run_id,
                routine_id: claimed.routine_id,
                script_ref: claimed.script_ref,
                action: action_name,
                status: status.to_string(),
                result_json: Some(result_json),
                error,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        RoutineRunOutcome, action_detail, merge_loaded_script_automation_inventory,
        public_tick_failure,
    };
    use crate::services::routines::RoutineAction;

    #[tokio::test]
    async fn routine_tick_agent_context_skips_retired_dispatches_pg() {
        use crate::db::test_postgres_db::{TestPostgresDb, relation_scans};

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate_with_max_connections(1).await;
        let store = super::RoutineStore::new_with_timezone_and_checkpoint_limit(
            pool.clone().into(),
            "UTC",
            256 * 1024,
        );
        for statement in [
            "INSERT INTO agents (id, name, status) VALUES ('agent-1', 'One', 'idle')",
            "INSERT INTO kanban_cards (id, title, status) VALUES ('card-1', 'One', 'in_progress')",
            "INSERT INTO task_dispatches (id, kanban_card_id, to_agent_id, dispatch_type, status, created_at)
             VALUES ('d-1', 'card-1', 'agent-1', 'review', 'dispatched', NOW())",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        let before = relation_scans(&pool, ["task_dispatches"]).await;
        let agent = super::load_tick_agent_context(&store, Some("agent-1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(relation_scans(&pool, ["task_dispatches"]).await, before);
        assert_eq!(agent.current_task_id, None);
        assert!(agent.is_idle);
    }

    #[tokio::test]
    async fn routine_tick_agent_context_rejects_schema_errors_but_accepts_sql_null_pg() {
        use crate::db::test_postgres_db::TestPostgresDb;

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for busy in [false, true] {
            let row = sqlx::query(
                "SELECT 'idle'::text AS status, NULL::text AS current_task_id,
                        NULL::text AS current_thread_channel_id, $1::boolean AS has_busy_session",
            )
            .bind(busy)
            .fetch_one(&pool)
            .await
            .unwrap();
            let context = super::decode_tick_agent_context("routine-agent", &row).unwrap();
            assert_eq!(context.is_idle, !busy);
            assert_eq!(context.current_task_id, None);
            assert_eq!(context.current_thread_channel_id, None);
        }

        for (sql, column) in [
            (
                "SELECT false AS status, NULL::text AS current_task_id,
                        NULL::text AS current_thread_channel_id, false AS has_busy_session",
                "status",
            ),
            (
                "SELECT 'idle'::text AS status, 7 AS current_task_id,
                        NULL::text AS current_thread_channel_id, false AS has_busy_session",
                "current_task_id",
            ),
            (
                "SELECT 'idle'::text AS status, NULL::text AS current_task_id,
                        NULL::integer AS current_thread_channel_id, false AS has_busy_session",
                "current_thread_channel_id",
            ),
            (
                "SELECT 'idle'::text AS status, NULL::text AS current_task_id,
                        NULL::text AS current_thread_channel_id, 'false'::text AS has_busy_session",
                "has_busy_session",
            ),
        ] {
            let row = sqlx::query(sql).fetch_one(&pool).await.unwrap();
            let error = super::decode_tick_agent_context("routine-agent", &row).unwrap_err();
            assert!(
                matches!(&error, sqlx::Error::ColumnDecode { index, .. } if index.contains(column)),
                "{error}"
            );
        }

        let missing_busy_signal = sqlx::query(
            "SELECT 'idle'::text AS status, NULL::text AS current_task_id,
                    NULL::text AS current_thread_channel_id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(matches!(
            super::decode_tick_agent_context("routine-agent", &missing_busy_signal),
            Err(sqlx::Error::ColumnNotFound(column)) if column == "has_busy_session"
        ));
        pool.close().await;
        db.drop().await;
    }

    #[test]
    fn compact_json_objects_respect_utf8_byte_budget() {
        for text in [
            "a".repeat(69),
            "a".repeat(70),
            "한".repeat(30),
            "🙂".repeat(30),
        ] {
            let value = json!({"text": text});
            let serialized = value.to_string();
            let compact = super::compact_json_val(&value);
            if serialized.len() <= 80 {
                assert_eq!(compact, serialized);
            } else {
                let prefix = compact.strip_suffix('…').expect("truncation marker");
                assert!(compact.len() <= 83);
                assert!(prefix.len() <= 80);
                assert!(serialized.starts_with(prefix));
                let next = serialized[prefix.len()..].chars().next().unwrap();
                assert!(prefix.len() + next.len_utf8() > 80);
            }
        }
        for value in [json!("한🙂"), json!(12), json!(true), json!(null)] {
            let expected = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            assert_eq!(super::compact_json_val(&value), expected);
        }
        assert_eq!(super::compact_json_val(&json!(["한", "🙂"])), "[2개]");
    }

    #[test]
    fn tick_failure_public_projection_never_contains_diagnostic() {
        let diagnostic = "routine tick failed: api_key=sk-live-secret";
        let (reason, result_json) = public_tick_failure(diagnostic, "secret.js");
        let outcome = RoutineRunOutcome {
            run_id: "run-1".to_string(),
            routine_id: "routine-1".to_string(),
            script_ref: "secret.js".to_string(),
            action: "error".to_string(),
            status: "failed".to_string(),
            result_json,
            error: Some(reason),
        };
        let api_json = serde_json::to_string(&outcome).unwrap();

        assert!(api_json.contains("routine_tick_exception"), "{api_json}");
        assert!(!api_json.contains("sk-live-secret"), "{api_json}");
        assert!(!api_json.contains(diagnostic), "{api_json}");
        assert!(
            serde_json::to_value(&outcome)
                .unwrap()
                .get("fresh_context_guaranteed")
                .is_none()
        );
    }

    #[test]
    fn loaded_script_refs_extend_automation_inventory_as_implemented_prefixes() {
        let mut inventory = vec![json!({
            "pattern_id": "monitoring/existing.js:*",
            "status": "implemented",
        })];

        merge_loaded_script_automation_inventory(
            &mut inventory,
            vec![
                "monitoring/working-watchdog.js".to_string(),
                " monitoring/automation-candidate-recommender.js ".to_string(),
                "monitoring/working-watchdog.js".to_string(),
                String::new(),
            ],
            8,
            4096,
        );

        let pattern_ids = inventory
            .iter()
            .filter_map(|item| item.get("pattern_id").and_then(|value| value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            pattern_ids,
            vec![
                "monitoring/working-watchdog.js:*",
                "monitoring/automation-candidate-recommender.js:*",
                "monitoring/existing.js:*",
            ]
        );

        let added = inventory
            .iter()
            .find(|item| {
                item.get("pattern_id").and_then(|value| value.as_str())
                    == Some("monitoring/working-watchdog.js:*")
            })
            .expect("loaded routine script inventory item");
        assert_eq!(
            added.get("status").and_then(|value| value.as_str()),
            Some("implemented")
        );
        assert_eq!(
            added.get("source_ref").and_then(|value| value.as_str()),
            Some("routine-script:monitoring/working-watchdog.js")
        );
    }

    #[test]
    fn loaded_script_inventory_respects_item_cap() {
        let mut inventory = Vec::new();

        merge_loaded_script_automation_inventory(
            &mut inventory,
            vec!["monitoring/a.js".to_string(), "monitoring/b.js".to_string()],
            1,
            4096,
        );

        assert_eq!(inventory.len(), 1);
        assert_eq!(
            inventory[0]
                .get("pattern_id")
                .and_then(|value| value.as_str()),
            Some("monitoring/a.js:*")
        );
    }

    #[test]
    fn loaded_script_inventory_is_prioritized_over_existing_items() {
        let mut inventory = vec![json!({
            "pattern_id": "existing/noisy-pattern",
            "status": "observing",
        })];

        merge_loaded_script_automation_inventory(
            &mut inventory,
            vec!["monitoring/a.js".to_string()],
            1,
            4096,
        );

        assert_eq!(inventory.len(), 1);
        assert_eq!(
            inventory[0]
                .get("pattern_id")
                .and_then(|value| value.as_str()),
            Some("monitoring/a.js:*")
        );
    }

    #[test]
    fn agent_action_detail_includes_checkpoint_decision_summary() {
        let action = RoutineAction::Agent {
            prompt: "# 자동화 후보 추천\n패턴: api-friction".to_string(),
            last_result: None,
            checkpoint: Some(json!({
                "recommendations": [{
                    "decision_summary": "선택 이유: api-friction 후보가 기준을 충족했습니다.",
                    "outcome_summary": "실패 요약: API 마찰 패턴이 7회 반복됐습니다.",
                    "top_evidence_summary": "1) /api/docs 우회 반복 (occurrences=7, weight=2)",
                    "score_delta_last_tick": 70
                }]
            })),
            next_due_at: None,
        };

        let detail = action_detail(&action).expect("agent action detail");

        assert!(detail.contains("선택 이유:"));
        assert!(detail.contains("실패 요약:"));
        assert!(detail.contains("/api/docs 우회 반복"));
        assert!(detail.contains("score_delta_last_tick=70"));
    }
}
