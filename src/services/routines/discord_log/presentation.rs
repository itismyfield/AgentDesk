use super::super::store::{PAUSE_REASON_FAILURE, ROUTINE_HISTORY_GUIDANCE};
use super::*;

const RUN_ATTENTION_REASON: &str = "routine_run_attention";

pub(super) fn attention_message(routine: &RoutineRecord, summary: &str) -> String {
    format!(
        "‘{}’ {summary}\n{ROUTINE_HISTORY_GUIDANCE}",
        compact(&routine.name, 80)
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
        let (status, mode, retry, has_card): (String, Option<String>, Option<bool>, bool) = sqlx::query_as(
            "SELECT status, run_spec ->> 'execution_mode',
                    action = 'agent' AND result_json -> 'thread_lookup_retry' = 'true'::jsonb,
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
        let summary = match status.as_str() {
            "failed" if retry == Some(true) => return Ok(false),
            "failed" if failure_paused => {
                "실행에 실패해 예약 작업이 멈췄어요. 확인한 뒤 작업을 다시 시작해 주세요."
            }
            "failed" if thread => "실행에 실패했어요.",
            "paused" => "예약 작업이 멈췄어요.",
            _ => return Ok(false),
        };
        self.log_to_routine_target(
            self.run_log_subject(store, routine, run_id, attention)
                .await?,
            RUN_ATTENTION_REASON,
            &format!("routine:{}:run:{run_id}:attention", routine.id),
            &attention_message(routine, summary),
            LogDedupe::Persistent,
        )
        .await
    }
}
