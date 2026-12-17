use chrono::Utc;

#[cfg(unix)]
use super::RoutineAgentExecutor;
use super::RunningAgentRoutineRun;

pub fn running_run(timeout_secs: Option<i32>) -> RunningAgentRoutineRun {
    RunningAgentRoutineRun {
        run_spec: None,
        run_id: "run-1".to_string(),
        routine_id: "routine-1".to_string(),
        agent_id: Some("agent-1".to_string()),
        fallback_agent_id: None,
        max_retries: 0,
        retry_count: 0,
        script_ref: "agent-checkpoint-review.js".to_string(),
        name: "Agent Checkpoint Review".to_string(),
        execution_strategy: "fresh".to_string(),
        discord_thread_id: None,
        turn_id: Some("discord:123:456".to_string()),
        next_retry_at: None,
        attempts: serde_json::json!([]),
        result_json: None,
        started_at: Utc::now(),
        timeout_secs,
    }
}

#[cfg(unix)]
pub async fn fresh_provider_session_failure_for_test(
    executor: &RoutineAgentExecutor,
    run: &RunningAgentRoutineRun,
) -> Option<String> {
    executor.fresh_provider_session_failure(run).await
}

pub async fn assert_assistant_transcript(
    pool: &sqlx::PgPool,
    turn: &str,
    channel: &str,
    session: &str,
    provider: &str,
    messages: Option<(&str, &str)>,
) {
    let completion = super::reliability::find_headless_turn_completion(
        pool,
        turn,
        chrono::DateTime::<Utc>::UNIX_EPOCH,
    )
    .await
    .unwrap();
    let stored: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT channel_id, session_key, provider, user_message FROM session_transcripts WHERE turn_id=$1",
    )
    .bind(turn)
    .fetch_optional(pool)
    .await
    .unwrap();
    let Some((user, assistant)) = messages else {
        assert!(completion.is_none());
        assert!(stored.is_none());
        return;
    };
    let completion = completion.unwrap();
    assert_eq!(
        completion.evidence,
        super::AgentTurnCompletionEvidence::AssistantTranscript
    );
    assert_eq!(completion.assistant_message.as_deref(), Some(assistant));
    assert_eq!(
        stored,
        Some((channel.into(), session.into(), provider.into(), user.into()))
    );
}
