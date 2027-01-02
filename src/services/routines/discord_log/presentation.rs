use super::super::store::{PAUSE_REASON_FAILURE, PAUSE_REASON_MANUAL, ROUTINE_HISTORY_GUIDANCE};
use super::failure_alert::*;
use super::*;

const RUN_ATTENTION_REASON: &str = "routine_run_attention";

pub(super) fn public_name(routine: &RoutineRecord) -> &str {
    let script = routine.script_ref.as_deref().unwrap_or_default();
    shown_name(&routine.name, script, routine.post_prompt)
}

pub fn resume_guidance(has_next_run: bool) -> &'static str {
    if has_next_run {
        "이 채널에 다시 켜 달라고 쓰면 돼요."
    } else {
        "이 채널에 다시 켜 달라고 쓰면 돼요. 언제 다시 할지 시각과 함께 써 주세요."
    }
}

pub(super) fn attention_message(routine: &RoutineRecord, summary: &str) -> String {
    let name = compact(public_name(routine), 80);
    format!("‘{name}’ {summary}\n{ROUTINE_HISTORY_GUIDANCE}")
}

pub(super) fn resume_hint(routine: &RoutineRecord, target: &str) -> String {
    let has_next_run = routine.schedule.is_some() || routine.next_due_at.is_some();
    let resumable = routine.status == "paused"
        && matches!(
            routine.pause_reason.as_deref(),
            Some(PAUSE_REASON_FAILURE | PAUSE_REASON_MANUAL) | None
        )
        && routine.expires_at.is_none_or(|at| at > chrono::Utc::now())
        && target
            .strip_prefix("channel:")
            .is_some_and(|id| routine.resume_channel_id.as_deref() == Some(id));
    resumable
        .then(|| format!("\n{}", resume_guidance(has_next_run)))
        .unwrap_or_default()
}

impl RoutineDiscordLogger {
    pub async fn settle_answer_failures(&self, store: &RoutineStore) -> Result<u64> {
        use crate::db::postgres::PooledAdvisoryLock;
        let candidates: Vec<(String, String, String, bool)> = sqlx::query_as(
            "SELECT rr.id, rr.routine_id, rr.result_json->'answer_tracking'->>'origin',
                    COALESCE(rr.result_json->'answer_retry_count' = '1'::jsonb, false)
               FROM routine_runs rr
              WHERE rr.status = 'failed' AND rr.error = 'routine_answer_failed'
                AND rr.discord_log_status IS NULL
                AND rr.updated_at <= NOW() - INTERVAL '1 minute'
                AND NOT EXISTS (SELECT FROM global_stop)
                AND NOT EXISTS (SELECT FROM audit_logs a
                    WHERE a.entity_type = 'routine_card'
                      AND a.entity_id = rr.result_json->'answer_tracking'->>'origin'
                      AND (a.detail->>'post' IN ('prepared','posting','posted','done')
                           OR a.detail->>'message_id' IS NOT NULL
                           OR a.detail->>'post_started_at' IS NOT NULL))
              ORDER BY rr.updated_at, rr.id LIMIT 16",
        )
        .fetch_all(&*self.pool)
        .await?;
        let mut count = 0;
        for (id, routine_id, origin, retried) in candidates {
            let lock = match tokio::time::timeout(
                std::time::Duration::from_secs(1),
                PooledAdvisoryLock::acquire(&self.pool, "routine_card", &origin),
            )
            .await
            {
                Ok(lock) => lock?,
                Err(_) => continue,
            };
            let tracked: Option<(String, String, String, String, Option<String>)> = sqlx::query_as(
                "SELECT rr.result_json->'answer_tracking'->>'agent',
                        rr.result_json->'answer_tracking'->>'channel',
                        rr.result_json->'answer_tracking'->>'parent',
                        rr.result_json->'answer_tracking'->>'provider',
                        rr.run_spec->>'execution_mode'
                   FROM routine_runs rr
                  WHERE rr.id = $1 AND rr.error = 'routine_answer_failed'
                    AND rr.discord_log_status IS NULL
                    AND NOT EXISTS (SELECT FROM global_stop)
                    AND NOT EXISTS (SELECT FROM audit_logs a
                        WHERE a.entity_type = 'routine_card' AND a.entity_id = $2
                          AND (a.detail->>'post' IN ('prepared','posting','posted','done')
                               OR a.detail->>'message_id' IS NOT NULL
                               OR a.detail->>'post_started_at' IS NOT NULL))",
            )
            .bind(&id)
            .bind(&origin)
            .fetch_optional(&*self.pool)
            .await?;
            if let Some((agent, channel, parent, provider, mode)) = tracked {
                let routine = store.get_routine(&routine_id).await?;
                let posted = match routine.as_ref() {
                    Some(routine) if routine.agent_id.as_deref() == Some(agent.as_str()) => {
                        let attention = attention_target(
                            mode.as_deref(),
                            routine.requester_thread_id.is_some(),
                        );
                        match parse_channel_id(&channel)
                            .zip(parse_channel_id(&parent))
                            .filter(|_| attention != AttentionTarget::None)
                        {
                            Some((channel_id, parent_id)) => match self
                                .resolve_answer_log_target(&agent, &provider, parent_id, channel_id)
                                .await
                            {
                                Ok(Some(target)) => {
                                    let mut subject =
                                        RoutineLogSubject::new(store, routine, attention);
                                    subject.pinned_target = Some(target);
                                    let summary =
                                        failure_reason(Some("routine_answer_failed"), "", retried);
                                    let message = attention_message(routine, summary);
                                    let key =
                                        format!("routine:{routine_id}:answer:{origin}:attention");
                                    self.log_to_routine_target(
                                        subject,
                                        RUN_ATTENTION_REASON,
                                        &key,
                                        &message,
                                        LogDedupe::Persistent,
                                    )
                                    .await
                                }
                                Ok(None) => Ok(false),
                                Err(error) => Err(error),
                            },
                            None => Ok(false),
                        }
                    }
                    _ => Ok(false),
                };
                match posted {
                    Ok(posted) => {
                        let status = if posted { "ok" } else { "skipped" };
                        store.record_discord_log_result(&id, status, None).await?;
                        if posted {
                            count += 1;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(run_id=%id, %error, "routine answer failure notice could not be queued");
                        sqlx::query(
                            "UPDATE routine_runs SET updated_at = NOW()
                                     WHERE id = $1 AND discord_log_status IS NULL",
                        )
                        .bind(&id)
                        .execute(&*self.pool)
                        .await?;
                    }
                }
            }
            lock.unlock().await?;
        }
        Ok(count)
    }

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
        let input_thread: Option<String> = sqlx::query_scalar(
            "SELECT result_json ->> 'input_thread_id'
             FROM routine_runs WHERE id = $1 AND routine_id = $2",
        )
        .bind(run_id)
        .bind(&routine.id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|error| error.to_string())?;
        if let Some(thread) = input_thread.as_deref().and_then(parse_channel_id) {
            subject.thread_id = Some(thread);
        }
        Ok(subject)
    }

    pub(super) async fn post_run_notice(
        &self,
        store: &RoutineStore,
        outcome: &RoutineRunOutcome,
    ) -> LogResult {
        let run_id = &outcome.run_id;
        let routine =
            &load_logged_routine(store, &outcome.routine_id, &format!("run {run_id}")).await?;
        let (status, mode, has_card, once, due, retrying, retried, answer_failed): (String, Option<String>, bool, bool, Option<String>, bool, bool, bool) = sqlx::query_as(
            "SELECT status, run_spec ->> 'execution_mode',
                    EXISTS(SELECT FROM audit_logs a WHERE a.entity_type='routine_card'
                           AND a.detail->>'post' IN ('posted','done')
                           AND a.detail->>'message_id' IS NOT NULL
                           AND (a.detail->>'run_id' = routine_runs.id OR a.entity_id = routine_runs.run_spec->>'input_origin')),
                    (SELECT r.schedule IS NULL AND r.runner #>> '{$adk,hook,tokenSha256}' IS NULL
                     FROM routines r WHERE r.id = routine_runs.routine_id),
                    run_spec ->> 'scheduled_for', next_retry_at IS NOT NULL, retry_count > 0,
                    COALESCE(error='routine_answer_failed', false)
             FROM routine_runs WHERE id = $1 AND routine_id = $2",
        )
        .bind(run_id)
        .bind(&routine.id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|error| error.to_string())?;
        if retrying || answer_failed {
            return Ok(false);
        }
        let attention = attention_target(mode.as_deref(), routine.requester_thread_id.is_some());
        if attention == AttentionTarget::None {
            return Ok(false);
        }
        let thread = attention == AttentionTarget::Thread;
        let include_run = !has_card
            && routine.status == "paused"
            && (thread || routine.pause_reason.as_deref() == Some(PAUSE_REASON_FAILURE));
        let mut repeated = false;
        let message = match status.as_str() {
            "failed" => {
                let streak = failure_streak(&self.pool, &routine.id, run_id, !thread, include_run);
                let (count, error) = streak.await.map_err(|e| e.to_string())?;
                let threshold = self.failure_threshold;
                repeated = threshold > 1 && count == i64::from(threshold);
                let first = (!has_card || retried) && (count == 1 || once && count > 1);
                let summary = if repeated {
                    format!("{threshold}번 연속 실패했어요.\n마지막 실패 이유: ")
                } else if first {
                    "실행에 실패했어요.\n실패 이유: ".to_owned()
                } else {
                    return Ok(false);
                };
                let next = match routine.status.as_str() {
                    "paused" => "\n예약 작업이 멈췄어요.",
                    "enabled" if routine.next_due_at.is_some() => {
                        "\n예약은 켜져 있고 다음 시각에 다시 해요."
                    }
                    "enabled" if once && retried => "\n예약 작업이 멈췄어요.",
                    _ => "",
                };
                let error = error.as_deref().or(outcome.error.as_deref());
                let unknown = if retried {
                    "여러 번 다시 해 봤지만 시작하지 못했어요."
                } else {
                    "알 수 없어요."
                };
                let reason = failure_reason(error, unknown, false);
                let name = super::super::text::compact_multiline(public_name(routine), 80);
                format!("### {name}\n{summary}{reason}{next}")
            }
            "paused" if !has_card => attention_message(routine, "예약 작업이 멈췄어요."),
            _ => return Ok(false),
        };
        let (reason_code, kind, dedupe) = if once || !repeated {
            (RUN_ATTENTION_REASON, "attention", LogDedupe::Persistent)
        } else {
            let ttl = LogDedupe::AlertTtl(CONSECUTIVE_FAILURES_ALERT_TTL_SECS);
            let reason = CONSECUTIVE_FAILURES_REASON_CODE;
            (reason, "consecutive_failures", ttl)
        };
        let subject = self
            .run_log_subject(store, routine, run_id, attention)
            .await?;
        let event = match due.filter(|_| once && status == "failed") {
            Some(due) => format!("due:{due}"),
            None => format!("run:{run_id}"),
        };
        let key = format!("routine:{}:{event}:{kind}", routine.id);
        self.log_to_routine_target(subject, reason_code, &key, &message, dedupe)
            .await
    }
}
