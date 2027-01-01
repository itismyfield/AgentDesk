use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
    CloseOutcome, CloseRun, NewRequest, PAUSE_REASON_FAILURE, PAUSE_REASON_MANUAL, RoutineStore,
    StartFailure,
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
        self.finish_script_run(
            run_id,
            result_json,
            checkpoint,
            last_result,
            next_due_at,
            false,
        )
        .await
    }

    pub(in crate::services::routines) async fn finish_script_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
        skipped: bool,
    ) -> Result<bool> {
        let (run_status, action) = if skipped {
            ("skipped", "skip")
        } else {
            ("succeeded", "complete")
        };
        self.close_run(
            run_id,
            CloseRun {
                run_status,
                action: Some(action),
                result_json,
                checkpoint,
                last_result,
                next_due_at: next_due_at.map(Some),
                ..Default::default()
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
        self.pause_run(run_id, (result_json, checkpoint), last_result, None)
            .await
    }

    pub(super) async fn pause_run(
        &self,
        run_id: &str,
        (result_json, checkpoint): (Option<Value>, Option<Value>),
        last_result: Option<&str>,
        decision: Option<&NewRequest<'_>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "paused",
                action: Some("pause"),
                result_json,
                checkpoint,
                last_result,
                next_due_at: Some(None),
                pause_routine: true,
                pause_reason: Some(PAUSE_REASON_MANUAL),
                decision,
                ..Default::default()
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
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: next_due_at.map(Some),
                ..Default::default()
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

    pub(in crate::services::routines) async fn complete_agent_input(
        &self,
        run_id: &str,
        result: Value,
        checkpoint: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<CloseOutcome> {
        self.close_run_guarded(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("agent"),
                result_json: Some(result),
                checkpoint: checkpoint
                    .map(crate::services::routines::action::checkpoint::after_confirmed_delivery),
                last_result: Some("input_enqueued"),
                next_due_at: next_due_at.map(Some),
                ..Default::default()
            },
            Some(true),
            false,
        )
        .await
    }

    pub(in crate::services::routines) async fn expire_run_if_due(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        Ok(self
            .close_run_guarded(
                run_id,
                CloseRun {
                    run_status: "skipped",
                    action: Some("skip"),
                    next_due_at: Some(None),
                    pause_routine: true,
                    ..Default::default()
                },
                Some(false),
                true,
            )
            .await?
            == CloseOutcome::Expired)
    }

    pub(in crate::services::routines) async fn fail_claimed_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        pause: bool,
        start: Option<(bool, StartFailure)>,
    ) -> Result<CloseOutcome> {
        let failure = start.map(|(_, failure)| failure);
        self.close_run_guarded(
            run_id,
            CloseRun {
                run_status: "failed",
                preserve_due: failure == Some(StartFailure::KeepDue),
                consume_failed_due: failure == Some(StartFailure::Refused),
                retry_start: failure.is_some_and(|failure| failure != StartFailure::Refused),
                action: start.map(|_| "agent"),
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: pause.then_some(None),
                pause_routine: pause,
                pause_reason: pause.then_some(PAUSE_REASON_FAILURE),
                ..Default::default()
            },
            Some(start.is_some_and(|(claimed_input, _)| claimed_input)),
            false,
        )
        .await
    }
}
