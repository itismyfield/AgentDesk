use super::super::store::{PAUSE_REASON_DECISION, PAUSE_REASON_FAILURE, ROUTINE_HISTORY_GUIDANCE};
use super::failure_alert::{consecutive_failed_runs, failure_message};
use super::*;

const RUN_ATTENTION_REASON: &str = "routine_run_attention";

pub(super) fn public_name(routine: &RoutineRecord) -> &str {
    let script = routine.script_ref.as_deref().unwrap_or_default();
    shown_name(&routine.name, script, routine.one_shot, routine.post_prompt)
}

pub(super) fn attention_message(routine: &RoutineRecord, summary: &str) -> String {
    let resume = if routine.status != "paused"
        || routine.pause_reason.as_deref() == Some(PAUSE_REASON_DECISION)
    {
        ""
    } else if routine.schedule.is_none() && routine.next_due_at.is_none() {
        "이 채널에 새 시각과 함께 다시 켜 달라고 쓰면 돼요.\n"
    } else {
        "이 채널에 다시 켜 달라고 쓰면 돼요.\n"
    };
    format!(
        "‘{}’ {summary}\n{resume}{ROUTINE_HISTORY_GUIDANCE}",
        compact(public_name(routine), 80)
    )
}

impl RoutineDiscordLogger {
    pub(super) async fn run_log_subject<'a>(
        &self,
        store: &'a RoutineStore,
        routine: &'a RoutineRecord,
        run_id: &str,
        attention: AttentionTarget,
    ) -> Result<RoutineLogSubject<'a>, String> {
        let mut subject = RoutineLogSubject::new(store, routine, attention);
        if attention != AttentionTarget::Thread || routine.requester_thread_id.is_some() {
            return Ok(subject);
        }
        let thread_failed: bool = sqlx::query_scalar(
            "SELECT result_json ->> 'thread_failure' IS NOT NULL
             FROM routine_runs WHERE id = $1 AND routine_id = $2",
        )
        .bind(run_id)
        .bind(&routine.id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|error| error.to_string())?;
        if thread_failed {
            subject.store = None;
            subject.thread_id = None;
        }
        Ok(subject)
    }

    pub(super) async fn log_public_run_outcome(
        &self,
        store: &RoutineStore,
        outcome: &RoutineRunOutcome,
    ) -> LogResult {
        let run_id = &outcome.run_id;
        let routine =
            &load_logged_routine(store, &outcome.routine_id, &format!("run {run_id}")).await?;
        let (status, mode, has_card): (String, Option<String>, bool) = sqlx::query_as(
            "SELECT status, run_spec ->> 'execution_mode',
                    EXISTS(SELECT FROM audit_logs a WHERE a.entity_type='routine_card'
                           AND a.detail->>'post' IN ('posted','done')
                           AND a.detail->>'message_id' IS NOT NULL
                           AND (a.detail->>'run_id' = routine_runs.id OR a.entity_id = routine_runs.run_spec->>'input_origin'))
             FROM routine_runs WHERE id = $1 AND routine_id = $2",
        )
        .bind(run_id)
        .bind(&routine.id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|error| error.to_string())?;
        if has_card {
            return Ok(false);
        }
        let attention = attention_target(mode.as_deref(), routine.requester_thread_id.is_some());
        if attention == AttentionTarget::None {
            return Ok(false);
        }
        let thread = attention == AttentionTarget::Thread;
        let failure_paused = routine.status == "paused"
            && (thread || routine.pause_reason.as_deref() == Some(PAUSE_REASON_FAILURE));
        let mut event = format!("run:{run_id}");
        let message = match status.as_str() {
            "failed" => {
                let (streak, error) = consecutive_failed_runs(
                    &self.pool,
                    &routine.id,
                    run_id,
                    2,
                    !thread && !failure_paused,
                    true,
                )
                .await
                .map_err(|error| error.to_string())?;
                if streak != 1 {
                    return Ok(false);
                }
                if let Some(due) = routine.next_due_at.filter(|due| *due <= chrono::Utc::now()) {
                    event = format!("due:{}", due.timestamp_micros());
                }
                let error = error.as_deref().or(outcome.error.as_deref());
                failure_message(routine, "실행에 실패했어요.\n실패 이유: ", error)
            }
            "paused" => attention_message(routine, "예약 작업이 멈췄어요."),
            _ => return Ok(false),
        };
        self.log_to_routine_target(
            self.run_log_subject(store, routine, run_id, attention)
                .await?,
            RUN_ATTENTION_REASON,
            &format!("routine:{}:{event}:attention", routine.id),
            &message,
            LogDedupe::Persistent,
        )
        .await
    }
}
