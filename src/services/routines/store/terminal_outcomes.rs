use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
    CloseRun, NextDueAtUpdate, PAUSE_REASON_FAILURE, PAUSE_REASON_MANUAL,
    PAUSE_REASON_MIGRATION_INVALID, RoutineStore,
};

impl RoutineStore {
    pub async fn finish_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("complete"),
                result_json,
                error: None,
                checkpoint,
                last_result,
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                pause_routine: false,
                pause_reason: None,
            },
        )
        .await
    }

    pub async fn close_command_run(
        &self,
        run_id: &str,
        status: &str,
        error: Option<&str>,
        result_json: Value,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: status,
                action: Some("command"),
                result_json: Some(result_json),
                error,
                checkpoint: None,
                last_result: error.or(Some(status)),
                next_due_at: NextDueAtUpdate::from_optional_preserve(None),
                pause_routine: false,
                pause_reason: None,
            },
        )
        .await
    }

    pub async fn skip_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "skipped",
                action: Some("skip"),
                result_json,
                error: None,
                checkpoint,
                last_result,
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                pause_routine: false,
                pause_reason: None,
            },
        )
        .await
    }

    pub async fn pause_after_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "paused",
                action: Some("pause"),
                result_json,
                error: None,
                checkpoint,
                last_result,
                next_due_at: NextDueAtUpdate::Clear,
                pause_routine: true,
                // A script-requested pause is intentional — treat as manual so
                // auto-resume does NOT restart it without operator intent.
                pause_reason: Some(PAUSE_REASON_MANUAL),
            },
        )
        .await
    }

    pub async fn fail_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                action: None,
                result_json,
                error: Some(error),
                checkpoint: None,
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                pause_routine: false,
                pause_reason: None,
            },
        )
        .await
    }

    /// Called by routine execution paths when a run has failed and the routine
    /// should be paused with `pause_reason = 'failure'`. This is the primary
    /// entry point for failure-induced pauses — use
    /// `fail_run_and_pause_as_migration_invalid` only for migrated-launchd
    /// structural-validation failures.
    #[allow(dead_code)] // public API; callers exist outside the lib (e.g. binary, integration tests)
    pub async fn fail_run_and_pause_routine(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                action: None,
                result_json,
                error: Some(error),
                checkpoint: None,
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::Clear,
                pause_routine: true,
                pause_reason: Some(PAUSE_REASON_FAILURE),
            },
        )
        .await
    }

    /// Like `fail_run_and_pause_routine` but records `migration_invalid` as the
    /// pause cause. Used when a migrated-launchd run is blocked by structural
    /// validation before execution even starts (missing script file, metadata
    /// field must be array, required connector empty, unset env var, etc.).
    /// These faults are operator-configuration issues, not runtime failures, so
    /// auto-resume would just loop immediately; marking them separately lets
    /// operators filter them and means auto-resume conservatively skips them.
    pub async fn fail_run_and_pause_as_migration_invalid(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                action: None,
                result_json,
                error: Some(error),
                checkpoint: None,
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::Clear,
                pause_routine: true,
                pause_reason: Some(PAUSE_REASON_MIGRATION_INVALID),
            },
        )
        .await
    }

    pub(in crate::services::routines) fn validate_agent_input_checkpoint(
        &self,
        checkpoint: Option<&Value>,
    ) -> Result<()> {
        use crate::services::routines::action::checkpoint;
        let checkpoint = checkpoint
            .cloned()
            .map(checkpoint::after_confirmed_delivery);
        let evidence = serde_json::json!({"completion_evidence": "input_enqueued"});
        let (settled, _) = checkpoint::settled_checkpoint(checkpoint, Some(&evidence));
        if let Some(settled) = settled
            && let Some(error) = super::checkpoint_size_error(&settled, self.max_checkpoint_bytes)?
        {
            anyhow::bail!(error);
        }
        Ok(())
    }

    pub(in crate::services::routines) async fn enqueue_agent_input(
        &self,
        run_id: &str,
        input: crate::services::message_outbox::OutboxMessage<'_>,
        result: Value,
        checkpoint: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run_guarded(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("agent"),
                result_json: Some(result),
                error: None,
                checkpoint: checkpoint
                    .map(crate::services::routines::action::checkpoint::after_confirmed_delivery),
                last_result: Some("input_enqueued"),
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                pause_routine: false,
                pause_reason: None,
            },
            Some(input),
        )
        .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn complete_agent_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: NextDueAtUpdate,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("agent"),
                result_json,
                error: None,
                checkpoint,
                last_result,
                next_due_at,
                pause_routine: false,
                pause_reason: None,
            },
        )
        .await
    }

    pub async fn fail_agent_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                action: Some("agent"),
                result_json,
                error: Some(error),
                checkpoint: None,
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                pause_routine: false,
                pause_reason: None,
            },
        )
        .await
    }
}
