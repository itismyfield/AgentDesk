use super::super::store::{PAUSE_REASON_FAILURE, ROUTINE_HISTORY_GUIDANCE};
use super::*;

const RUN_ATTENTION_REASON: &str = "routine_run_attention";

pub(super) fn attention_message(routine: &RoutineRecord, summary: &str) -> String {
    format!(
        "루틴 {} · {summary}\n{ROUTINE_HISTORY_GUIDANCE}",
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
        if attention != AttentionTarget::Thread {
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
        let (status, mode): (String, Option<String>) = sqlx::query_as(
            "SELECT status, run_spec ->> 'execution_mode'
             FROM routine_runs WHERE id = $1 AND routine_id = $2",
        )
        .bind(run_id)
        .bind(&routine.id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|error| error.to_string())?;
        let attention = attention_target(mode.as_deref());
        if attention == AttentionTarget::None {
            return Ok(false);
        }
        let thread = attention == AttentionTarget::Thread;
        let failure_paused = routine.status == "paused"
            && (thread || routine.pause_reason.as_deref() == Some(PAUSE_REASON_FAILURE));
        let summary = match status.as_str() {
            "failed" if failure_paused => "실행 실패 · 일시정지됨",
            "failed" if thread => "실행 실패 · 점검이 필요합니다",
            "paused" => "일시정지됨 · 실행 이력을 확인해 주세요",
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

    pub(super) async fn routine_attention_target(
        &self,
        store: &RoutineStore,
        routine: &RoutineRecord,
    ) -> Result<AttentionTarget, String> {
        let definitions = store
            .load_execution_definitions(std::slice::from_ref(&routine.id))
            .await
            .map_err(|error| error.to_string())?;
        let mode = definitions.get(&routine.id);
        Ok(attention_target(
            mode.and_then(|row| row.execution_mode.as_deref()),
        ))
    }
}
