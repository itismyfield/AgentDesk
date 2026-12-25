use super::{
    ApiFrictionExtraction, ChannelId, ExecutionContext, ProviderKind, SessionTranscriptEvent,
    SharedData, TurnTokenUsage,
};
use crate::db::{
    session_agent_resolution::session_row_agent_pg,
    session_status::IDLE,
    turns::{PersistTurnOwned, TerminalOutcome, TurnMeasurement},
};
use crate::domain::memory::{MemoryBackendKind, ResolvedMemorySettings};
use crate::services::api_friction::{
    ApiFrictionRecordContext, ApiFrictionReport, PendingFrictionMemory, remember_api_friction,
    store_api_friction_reports,
};
use crate::services::discord::turn_finalizer::recall_feedback::{
    analyze_recall_feedback_turn, transcript_contains_explicit_memento_tool_call,
};
use crate::services::discord::{
    adk_session, metrics,
    settings::{self, RoleBinding, SettingsChannel},
    turn_end_wip_warning,
};
use crate::services::memory::{
    CaptureRequest, TokenUsage, build_resolved_memory_backend, resolve_memory_role_id,
};
use crate::services::observability::{AgentQualityEvent, RecordedTurnCompletion};

const MEMORY_CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct TurnRole {
    pub binding: Option<RoleBinding>,
    pub agent_id: Option<String>,
}

pub async fn turn_role(
    pool: Option<&sqlx::PgPool>,
    channel: ChannelId,
    name: Option<&str>,
    session_key: Option<&str>,
) -> TurnRole {
    let settings = SettingsChannel::of(channel, name);
    let owner = match (settings.inherited_parent(), pool, session_key) {
        (Some(_), Some(pool), Some(key)) => session_row_agent_pg(pool, key).await,
        _ => None,
    };
    let binding = settings::resolve_role_binding(&settings)
        .filter(|role| owner.as_ref().is_none_or(|owner| *owner == role.role_id));
    let agent_id = owner.or_else(|| binding.as_ref().map(|role| role.role_id.clone()));
    TurnRole { binding, agent_id }
}

pub async fn post_terminal_idle(
    shared: &SharedData,
    turn: &ExecutionContext,
    usage: TurnTokenUsage,
) {
    let Some(nonce) = turn.turn_nonce.as_deref().filter(|nonce| !nonce.is_empty()) else {
        return;
    };
    let channel = ChannelId::new(turn.channel_id);
    let name = turn.channel_name.as_deref();
    let binding = settings::resolve_role_binding(&SettingsChannel::of(channel, name));
    adk_session::post_adk_turn_terminal_status(adk_session::TurnTerminalStatus {
        session_key: turn.session_key.as_deref(),
        name,
        model: None,
        status: IDLE,
        provider: &shared.provider,
        session_info: None,
        tokens: usage.context_tokens(),
        cwd: None,
        thread_channel_id: turn
            .thread_id
            .or_else(|| name.and_then(adk_session::parse_thread_channel_id_from_name)),
        channel_id: Some(channel),
        agent_id: binding.as_ref().map(|role| role.role_id.as_str()),
        turn_nonce: Some(nonce),
    })
    .await;
}

pub(super) async fn record_metadata(
    shared: &SharedData,
    turn: &ExecutionContext,
    session: Option<&str>,
    usage: TurnTokenUsage,
    friction: ApiFrictionExtraction,
    events: &[SessionTranscriptEvent],
    live: bool,
) {
    if !live || turn.turn_nonce.as_deref().is_none_or(str::is_empty) {
        return;
    }
    let channel = ChannelId::new(turn.channel_id);
    let recorded_duration = shared
        .turn_start_times
        .remove(&channel)
        .map(|(_, start)| i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX))
        .or_else(|| metrics::recovered_turn_duration_ms(Some(&turn.started_at)));
    let duration = recorded_duration.unwrap_or_default();
    let role = turn_role(
        shared.pg_pool.as_ref(),
        channel,
        turn.channel_name.as_deref(),
        turn.session_key.as_deref(),
    )
    .await;
    persist_turn(shared, turn, &role, session, usage, recorded_duration);
    let ended = (TerminalOutcome::Completed, duration);
    crate::services::observability::emit_agent_quality_event(completion_event(
        &shared.provider,
        turn,
        &role,
        ended,
    ));
    let pending = match &shared.pg_pool {
        Some(pool) => store_friction(pool, &shared.provider, turn, &friction.reports)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "writer API friction capture failed");
                Vec::new()
            }),
        None => Vec::new(),
    };
    note_last_turn(shared, chrono::Utc::now());
    crate::services::observability::emit_turn_finished(
        shared.provider.as_str(),
        turn.channel_id,
        turn.session_key.as_deref(),
        Some(&crate::db::turns::discord_turn_id(
            turn.channel_id,
            turn.user_msg_id,
        )),
        TerminalOutcome::Completed.as_str(),
        duration,
        false,
    );
    let memory = record_effects(shared, turn, &role, session, (friction, pending), events).await;
    let measured = TurnMeasurement {
        finished_at: chrono::Utc::now(),
        duration_ms: duration,
        first: true,
    };
    measure_completion(shared, turn, (usage, memory), measured);
}

async fn store_friction(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    reports: &[ApiFrictionReport],
) -> Result<Vec<PendingFrictionMemory>, String> {
    if reports.is_empty() {
        return Ok(Vec::new());
    }
    let context = ApiFrictionRecordContext {
        channel_id: turn.channel_id,
        session_key: turn.session_key.as_deref(),
        provider: provider.as_str(),
        turn_id: None,
    };
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let pending = store_api_friction_reports(&mut tx, &context, reports).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(pending)
}

fn completion_event(
    provider: &ProviderKind,
    turn: &ExecutionContext,
    role: &TurnRole,
    (outcome, duration): (TerminalOutcome, i64),
) -> AgentQualityEvent {
    let turn_id = crate::db::turns::discord_turn_id(turn.channel_id, turn.user_msg_id);
    AgentQualityEvent {
        source_event_id: Some(turn_id.clone()),
        correlation_id: Some(turn_id.clone()),
        agent_id: role.agent_id.clone(),
        provider: Some(provider.as_str().to_owned()),
        channel_id: Some(turn.channel_id.to_string()),
        card_id: None,
        event_type: "turn_complete".to_owned(),
        payload: serde_json::json!({
            "turn_id": turn_id,
            "session_key": turn.session_key,
            "details": {"outcome": outcome.as_str(), "duration_ms": duration},
        }),
    }
}

pub async fn record_completion(
    conn: &mut sqlx::PgConnection,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    role: &TurnRole,
    ended: (TerminalOutcome, i64),
) -> Result<RecordedTurnCompletion, String> {
    crate::services::observability::record_turn_completion(
        conn,
        completion_event(provider, turn, role, ended),
        (
            provider.as_str(),
            turn.channel_id,
            turn.session_key.as_deref(),
        ),
        (ended.0.as_str(), ended.1),
    )
    .await
    .map_err(|error| error.to_string())
}

pub fn note_last_turn(shared: &SharedData, finished: chrono::DateTime<chrono::Utc>) {
    if let Ok(mut last) = shared.last_turn_at.lock()
        && last
            .as_deref()
            .and_then(|last| chrono::DateTime::parse_from_rfc3339(last).ok())
            .is_none_or(|last| last < finished)
    {
        *last = Some(finished.with_timezone(&chrono::Local).to_rfc3339());
    }
}

pub fn measure_completion(
    shared: &SharedData,
    turn: &ExecutionContext,
    (usage, memory): (TurnTokenUsage, TokenUsage),
    measured: TurnMeasurement,
) {
    let metric = metrics::TurnMetric {
        turn_id: Some(crate::db::turns::discord_turn_id(
            turn.channel_id,
            turn.user_msg_id,
        )),
        channel_id: turn.channel_id,
        provider: shared.provider.as_str().to_owned(),
        timestamp: measured
            .finished_at
            .with_timezone(&chrono::Local)
            .to_rfc3339(),
        duration_secs: measured.duration_ms as f64 / 1000.0,
        model: None,
        input_tokens: usage.context_tokens(),
        output_tokens: (usage.output_tokens > 0).then_some(usage.output_tokens),
        memory_input_tokens: (memory.input_tokens > 0).then_some(memory.input_tokens),
        memory_output_tokens: (memory.output_tokens > 0).then_some(memory.output_tokens),
    };
    metrics::record_turn(&metric, !measured.first);
}

pub async fn record_effects(
    shared: &SharedData,
    turn: &ExecutionContext,
    role: &TurnRole,
    session: Option<&str>,
    friction: (ApiFrictionExtraction, Vec<PendingFrictionMemory>),
    events: &[SessionTranscriptEvent],
) -> TokenUsage {
    let turn_id = crate::db::turns::discord_turn_id(turn.channel_id, turn.user_msg_id);
    let memory = writer_memory(shared, turn, session, role, &turn_id, friction, events).await;
    store_writer_reminders(shared.pg_pool.as_ref(), &shared.provider, turn).await;
    memory
}

fn persist_turn(
    shared: &SharedData,
    turn: &ExecutionContext,
    role: &TurnRole,
    session: Option<&str>,
    usage: TurnTokenUsage,
    duration_ms: Option<i64>,
) {
    let Some(pool) = shared.pg_pool.clone().filter(|_| turn.user_msg_id != 0) else {
        return;
    };
    let provider = &shared.provider;
    let name = turn.channel_name.as_deref();
    let thread = turn
        .thread_id
        .or_else(|| name.and_then(adk_session::parse_thread_channel_id_from_name));
    let entry = PersistTurnOwned {
        turn_id: crate::db::turns::discord_turn_id(turn.channel_id, turn.user_msg_id),
        session_key: turn.session_key.clone(),
        thread_id: thread.map(|id| id.to_string()),
        thread_title: turn.thread_title.clone(),
        channel_id: turn
            .logical_channel_id
            .unwrap_or(turn.channel_id)
            .to_string(),
        agent_id: role.agent_id.clone(),
        provider: Some(provider.as_str().to_owned()),
        session_id: session
            .map(str::to_owned)
            .or_else(|| turn.session_id.clone()),
        started_at: Some(turn.started_at.clone()),
        finished_at: Some(chrono::Utc::now().to_rfc3339()),
        duration_ms,
        token_usage: usage,
    };
    tokio::spawn(async move {
        if let Err(error) = crate::db::turns::upsert_turn_owned_db(Some(&pool), &entry).await {
            tracing::warn!(%error, "turn analytics row not stored");
        }
    });
}

async fn writer_memory(
    shared: &SharedData,
    turn: &ExecutionContext,
    session: Option<&str>,
    role: &TurnRole,
    turn_id: &str,
    (friction, pending): (ApiFrictionExtraction, Vec<PendingFrictionMemory>),
    events: &[SessionTranscriptEvent],
) -> TokenUsage {
    let settings = settings::memory_settings_for_binding(role.binding.as_ref());
    let pool = shared.pg_pool.as_ref();
    let provider = &shared.provider;
    let channel = ChannelId::new(turn.channel_id);
    for error in friction.parse_errors {
        tracing::warn!(%error, "invalid API friction marker");
    }
    let mut memory = TokenUsage::default();
    if let Some(pool) = pool {
        let result = remember_api_friction(pool, &settings, pending).await;
        memory = result.token_usage;
        for error in result.memory_errors {
            tracing::warn!(%error, "writer API friction memory failed");
        }
    }
    let role_id = resolve_memory_role_id(role.agent_id.as_deref());
    record_writer_feedback(pool, provider, turn_id, &role_id, events).await;
    if let Some(session) = session
        && !friction.cleaned_response.trim().is_empty()
    {
        let mut core = shared.core.lock().await;
        if let Some(current) = core
            .sessions
            .get_mut(&channel)
            .filter(|current| !current.cleared && current.session_id.as_deref() == Some(session))
        {
            use crate::ui::ai_screen::{HistoryItem, HistoryType};
            current.history.extend([
                HistoryItem {
                    item_type: HistoryType::User,
                    content: turn.user_text.clone(),
                },
                HistoryItem {
                    item_type: HistoryType::Assistant,
                    content: friction.cleaned_response.clone(),
                },
            ]);
            if transcript_contains_explicit_memento_tool_call(events) {
                current.note_memento_context_loaded();
            }
            drop(core);
            if settings.backend != MemoryBackendKind::Memento {
                let request = CaptureRequest {
                    provider: provider.clone(),
                    role_id,
                    channel_id: turn.channel_id,
                    session_id: session.to_owned(),
                    user_text: turn.user_text.clone(),
                    assistant_text: friction.cleaned_response,
                };
                let captured = capture_memory(channel, settings, request).await;
                memory.input_tokens = memory.input_tokens.saturating_add(captured.input_tokens);
                memory.output_tokens = memory.output_tokens.saturating_add(captured.output_tokens);
            }
        }
    }
    memory
}

async fn capture_memory(
    channel: ChannelId,
    settings: ResolvedMemorySettings,
    request: CaptureRequest,
) -> TokenUsage {
    let mut capture = tokio::spawn(async move {
        build_resolved_memory_backend(&settings)
            .capture(request)
            .await
    });
    match tokio::time::timeout(MEMORY_CAPTURE_TIMEOUT, &mut capture).await {
        Ok(Ok(result)) => {
            for warning in &result.warnings {
                tracing::warn!(channel_id = channel.get(), %warning, "writer memory capture");
            }
            return result.token_usage;
        }
        Ok(Err(error)) => {
            tracing::warn!(channel_id = channel.get(), %error, "writer memory capture failed");
        }
        Err(_) => {
            capture.abort();
            tracing::warn!(
                channel_id = channel.get(),
                "writer memory capture timed out"
            );
        }
    }
    TokenUsage::default()
}

async fn record_writer_feedback(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    turn_id: &str,
    role_id: &str,
    events: &[SessionTranscriptEvent],
) {
    let analysis = analyze_recall_feedback_turn(events);
    if pool.is_some() && analysis.recall_count > 0 {
        let stat = crate::db::session_transcripts::MementoFeedbackTurnStat {
            turn_id: turn_id.to_owned(),
            stat_date: chrono::Local::now().format("%Y-%m-%d").to_string(),
            agent_id: role_id.to_owned(),
            provider: provider.as_str().to_owned(),
            recall_count: i64::try_from(analysis.recall_count).unwrap_or(i64::MAX),
            manual_tool_feedback_count: i64::try_from(analysis.manual_feedback_count)
                .unwrap_or(i64::MAX),
            manual_covered_recall_count: i64::try_from(analysis.manual_covered_recall_count)
                .unwrap_or(i64::MAX),
            auto_tool_feedback_count: 0,
            covered_recall_count: i64::try_from(analysis.manual_covered_recall_count)
                .unwrap_or(i64::MAX),
        };
        if let Err(error) =
            crate::db::session_transcripts::record_memento_feedback_turn_stats(pool, &stat).await
        {
            tracing::warn!(%error, "writer feedback stats failed");
        }
    }
}

async fn store_writer_reminders(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
) {
    use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;
    let channel = turn.channel_id;
    if let Some(warning) = RetryPromptContext::decode(turn.followup_reply_context.as_deref())
        .and_then(|context| context.selected.wip)
        && let Err(error) = turn_end_wip_warning::consume(pool, provider, channel, &warning).await
    {
        tracing::warn!(%error, "writer prompt prelude remains stashed");
        return;
    }
    let worktree = turn.worktree_path.clone();
    let warning = tokio::task::spawn_blocking(move || {
        worktree
            .as_deref()
            .and_then(turn_end_wip_warning::turn_end_wip_warning_text)
    })
    .await;
    if let Ok(Some(warning)) = warning
        && let Err(error) = turn_end_wip_warning::store(pool, provider, channel, &warning).await
    {
        tracing::warn!(%error, "writer WIP warning not stored");
    }
}
