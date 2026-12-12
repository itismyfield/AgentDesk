use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::services::routines::RoutinePatch;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, StoredExecutionDefinition, definition_for_patch, notice_limit_for_patch,
};
use crate::services::routines::provider_choice::{ProviderChoice, choice_for_patch};

const PARALLEL_SAFE_MIGRATED_LAUNCHD_SCRIPT_REF: &str = "migrated-launchd/queue-stability-batch.js";

#[derive(Debug, Deserialize)]
pub struct ListRoutinesQuery {
    pub agent_id: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListRunsQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct RoutineMetricsQuery {
    pub agent_id: Option<String>,
    pub since: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct SearchRoutineRunResultsQuery {
    pub q: String,
    pub agent_id: Option<String>,
    pub status: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct RoutineRunArchiveQuery {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub date: Option<NaiveDate>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct AttachRoutineBody {
    pub hook: Option<bool>,
    pub agent_id: Option<String>,
    pub fallback_agent_id: Option<String>,
    pub max_retries: Option<i32>,
    pub script_ref: Option<String>,
    pub name: Option<String>,
    pub execution_strategy: Option<String>,
    pub schedule: Option<String>,
    pub next_due_at: Option<DateTime<Utc>>,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    pub timeout_secs: Option<i32>,
    pub execution_mode: Option<String>,
    pub runner: Option<Value>,
    pub headless_failure_notice_limit: Option<i32>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub execution_node: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PatchRoutineBody {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    fallback_agent_id: Option<Option<String>>,
    pub max_retries: Option<i32>,
    pub execution_strategy: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    schedule: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    next_due_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    checkpoint: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    discord_thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    timeout_secs: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    execution_mode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    runner: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    headless_failure_notice_limit: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    agent_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    provider: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    execution_node: Option<Option<String>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ResumeRoutineBody {
    /// A missing field keeps the stored `next_due_at`; only an explicit null clears it.
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    next_due_at: Option<Option<DateTime<Utc>>>,
}

impl ResumeRoutineBody {
    fn next_due_at_update(&self) -> Option<Option<DateTime<Utc>>> {
        self.next_due_at
    }
}

/// With `#[serde(default)]`, a missing field stays `None` and an explicit null becomes `Some(None)`.
fn deserialize_patch_field<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl PatchRoutineBody {
    /// Omitted fields stay `None`; an explicit null is `Some(None)` and is rejected downstream.
    fn execution_definition_patch(
        &self,
        current: &StoredExecutionDefinition,
    ) -> Result<(Option<ExecutionDefinition>, Option<i32>), String> {
        let definition = definition_for_patch(
            self.execution_mode.as_ref().map(|value| value.as_deref()),
            self.runner.as_ref().map(Option::as_ref),
            self.execution_strategy.as_deref(),
            current,
        )?;
        let limit = notice_limit_for_patch(self.headless_failure_notice_limit)?;
        Ok((definition, limit))
    }

    /// `None` when the request leaves both provider and model alone.
    fn provider_choice_patch(
        &self,
        current: &ProviderChoice,
    ) -> Result<Option<ProviderChoice>, String> {
        let provider = self.provider.as_ref().map(Option::as_deref);
        let model = self.model.as_ref().map(Option::as_deref);
        if provider.is_none() && model.is_none() {
            return Ok(None);
        }
        choice_for_patch(provider, model, current).map(Some)
    }

    fn into_patch(
        self,
        execution_definition: Option<ExecutionDefinition>,
        headless_failure_notice_limit: Option<i32>,
    ) -> RoutinePatch {
        RoutinePatch {
            execution_definition,
            headless_failure_notice_limit,
            agent_id: self.agent_id.flatten(),
            provider_choice: None,
            execution_node: self.execution_node,
            name: self.name,
            fallback_agent_id: self.fallback_agent_id,
            max_retries: self.max_retries,
            execution_strategy: self.execution_strategy,
            schedule: self.schedule,
            next_due_at: self.next_due_at,
            checkpoint: self.checkpoint,
            discord_thread_id: self.discord_thread_id,
            timeout_secs: self.timeout_secs,
        }
    }
}

#[path = "routines/audit.rs"]
mod audit;
#[cfg(test)]
#[path = "routines/execution_mode_http_tests.rs"]
mod execution_mode_http_tests;
#[path = "routines/handlers.rs"]
mod handlers;
mod hook;
pub(super) use hook::routine_hook;
#[path = "routines/helpers.rs"]
mod helpers;
#[path = "routines/responses.rs"]
mod responses;

pub use self::handlers::{
    attach_routine, delete_routine, detach_routine, get_routine, kill_routine_session,
    list_routine_runs, list_routines, patch_routine, pause_routine, reset_routine_session,
    resume_routine, routine_metrics, routine_run_archive, run_routine_now,
    search_routine_run_results,
};

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{PatchRoutineBody, ResumeRoutineBody, StoredExecutionDefinition};

    #[test]
    fn patch_body_keeps_omitted_definition_and_rejects_explicit_null() {
        let current = StoredExecutionDefinition {
            id: "routine-1".into(),
            execution_mode: None,
            runner: None,
            execution_strategy: "fresh".into(),
            script_ref: Some("daily.js".into()),
            headless_failure_notice_limit: 3,
            execution_node: None,
        };
        let parse = |body| serde_json::from_value::<PatchRoutineBody>(body).unwrap();

        assert_eq!(
            parse(json!({})).execution_definition_patch(&current),
            Ok((None, None))
        );
        assert_eq!(
            parse(json!({"headless_failure_notice_limit": 5})).execution_definition_patch(&current),
            Ok((None, Some(5)))
        );
        for (body, expected) in [
            (json!({"execution_mode": null}), "cannot be cleared"),
            (json!({"runner": null}), "cannot be cleared"),
            (json!({"execution_mode": "thread"}), "not available"),
            (
                json!({"headless_failure_notice_limit": null}),
                "cannot be null",
            ),
            (
                json!({"headless_failure_notice_limit": 101}),
                "between 1 and 100",
            ),
        ] {
            let result = parse(body.clone()).execution_definition_patch(&current);
            let message = result.expect_err("refused");
            assert!(message.contains(expected), "{body}: {message}");
        }
    }

    #[test]
    fn patch_body_preserves_explicit_null_nullable_fields() {
        let body: PatchRoutineBody = serde_json::from_value(json!({
            "schedule": null,
            "next_due_at": null,
            "checkpoint": null,
            "discord_thread_id": null,
            "timeout_secs": null
        }))
        .unwrap();
        let patch = body.into_patch(None, None);

        assert_eq!(patch.schedule, Some(None));
        assert_eq!(patch.next_due_at, Some(None));
        assert_eq!(patch.checkpoint, Some(None));
        assert_eq!(patch.discord_thread_id, Some(None));
        assert_eq!(patch.timeout_secs, Some(None));
    }

    /// #2395 — `POST /api/routines/:id/resume` with an empty body must NOT
    /// touch `next_due_at`. Previously a `{}` body deserialized to
    /// `next_due_at: None` and the SQL UPDATE wrote `next_due_at = NULL`,
    /// stranding the routine until dcserver restart.
    #[test]
    fn resume_body_omitted_next_due_at_is_preserved() {
        let body: ResumeRoutineBody = serde_json::from_value(json!({})).unwrap();
        assert_eq!(
            body.next_due_at_update(),
            None,
            "missing next_due_at must map to None (no SQL SET) so the existing column value is preserved"
        );
    }

    /// #2395 — explicit `"next_due_at": null` is the documented way to clear
    /// the next-fire timestamp (manual-only routines), and must still be
    /// distinguishable from a missing field.
    #[test]
    fn resume_body_explicit_null_clears_next_due_at() {
        let body: ResumeRoutineBody = serde_json::from_value(json!({
            "next_due_at": null,
        }))
        .unwrap();
        assert_eq!(body.next_due_at_update(), Some(None));
    }
}
