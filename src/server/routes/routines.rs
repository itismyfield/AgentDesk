use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::services::routines::RoutinePatch;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, StoredExecutionDefinition, definition_for_patch,
};

#[derive(Debug, Deserialize)]
pub struct ListRoutinesQuery {
    pub agent_id: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListRunsQuery {
    pub limit: Option<i64>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize, serde::Serialize)]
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
#[serde(deny_unknown_fields)]
pub struct AttachRoutineBody {
    pub hook: Option<bool>,
    pub agent_id: Option<String>,
    pub script_ref: Option<String>,
    pub name: Option<String>,
    pub schedule: Option<String>,
    pub next_due_at: Option<DateTime<Utc>>,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    pub source_message_url: Option<String>,
    pub execution_mode: Option<String>,
    pub runner: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    post_prompt: Option<Option<bool>>,
    pub check_input: Option<Value>,
    pub requester_channel_id: Option<String>,
    pub wake_on_check: Option<bool>,
    pub one_shot: Option<bool>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchRoutineBody {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    schedule: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    next_due_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    checkpoint: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    discord_thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    source_message_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    execution_mode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    runner: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    agent_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    post_prompt: Option<Option<bool>>,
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
    ) -> Result<Option<ExecutionDefinition>, String> {
        definition_for_patch(
            self.execution_mode.as_ref().map(|value| value.as_deref()),
            self.runner.as_ref().map(Option::as_ref),
            None,
            current,
        )
    }

    fn into_patch(self, execution_definition: Option<ExecutionDefinition>) -> RoutinePatch {
        RoutinePatch {
            execution_definition,
            agent_id: self.agent_id.flatten(),
            post_prompt: self.post_prompt.flatten(),
            source_message_url: self.source_message_url,
            name: self.name,
            schedule: self.schedule,
            next_due_at: self.next_due_at,
            checkpoint: self.checkpoint,
            discord_thread_id: self.discord_thread_id,
            ..Default::default()
        }
    }
}

#[cfg(test)]
#[path = "routines/execution_mode_http_tests.rs"]
mod execution_mode_http_tests;
#[path = "routines/handlers.rs"]
pub(super) mod handlers;
mod hook;
pub(super) use hook::routine_hook;
#[path = "routines/helpers.rs"]
mod helpers;
#[path = "routines/responses.rs"]
mod responses;

pub use self::handlers::{
    attach_routine, detach_routine, list_routine_runs, list_routines, patch_routine, pause_routine,
    resume_routine, routine_metrics, routine_run_archive, run_routine_now,
    search_routine_run_results, watch_receipt,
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
        };
        let parse = |body| serde_json::from_value::<PatchRoutineBody>(body).unwrap();

        assert_eq!(
            parse(json!({})).execution_definition_patch(&current),
            Ok(None)
        );
        for (body, expected) in [
            (json!({"execution_mode": null}), "cannot be cleared"),
            (json!({"runner": null}), "cannot be cleared"),
            (json!({"execution_mode": "headless"}), "headless"),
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
            "discord_thread_id": null
        }))
        .unwrap();
        let patch = body.into_patch(None);

        assert_eq!(patch.schedule, Some(None));
        assert_eq!(patch.next_due_at, Some(None));
        assert_eq!(patch.checkpoint, Some(None));
        assert_eq!(patch.discord_thread_id, Some(None));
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
        let cleared: ResumeRoutineBody =
            serde_json::from_value(json!({"next_due_at": null})).unwrap();
        assert_eq!(cleared.next_due_at_update(), Some(None));
    }
}
