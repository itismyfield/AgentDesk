//! Native-owned inputs never borrow the bridge's unscoped body or legacy completion.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Legacy,
    #[cfg(unix)]
    Pending,
    Settled,
}

pub(super) fn enabled() -> bool {
    cfg!(unix)
}

pub async fn state(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    token: &CancelToken,
) -> State {
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        let key = super::super::turn_finalizer::TurnKey::new(
            ChannelId::new(row.channel_id),
            row.effective_finalizer_turn_id(),
            row.born_generation,
        )
        .with_episode_nonce(row.turn_nonce.as_deref());
        if row.turn_nonce.as_deref() != token.turn_nonce() {
            return State::Legacy;
        }
        match shared.native_episode(key).await {
            Ok(Some(false)) => return State::Settled,
            Ok(Some(true)) | Err(_) => return State::Pending,
            Ok(None) => {}
        }
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, row, token);
    State::Legacy
}

pub async fn reject_legacy_body(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    token: &CancelToken,
    body: &mut String,
) -> bool {
    if state(shared, provider, row, token).await == State::Legacy {
        return false;
    }
    body.clear();
    true
}

pub async fn neutral_exit(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    token: &CancelToken,
) -> bool {
    state(shared, provider, row, token).await != State::Legacy
}

#[cfg(unix)]
pub(in crate::services::discord) async fn record_writer_completion(
    shared: &SharedData,
    row: &InflightTurnState,
    session: Option<&str>,
    usage: TurnTokenUsage,
    friction: crate::services::api_friction::ApiFrictionExtraction,
    events: &[SessionTranscriptEvent],
    live: bool,
) {
    use super::super::{adk_session, metrics};
    let Some(nonce) = row.turn_nonce.as_deref().filter(|nonce| !nonce.is_empty()) else {
        return;
    };
    let channel = ChannelId::new(row.channel_id);
    let provider = &shared.provider;
    let key = row.session_key.as_deref();
    let name = row.channel_name.as_deref();
    let dispatch = row.dispatch_id.as_deref();
    let binding = settings::resolve_role_binding(channel, name);
    let agent = binding.as_ref().map(|role| role.role_id.as_str());
    let tokens = persisted_context_tokens(
        usage.input_tokens,
        usage.cache_create_tokens,
        usage.cache_read_tokens,
        usage.output_tokens,
    );
    let start = if live {
        shared.turn_start_times.remove(&channel)
    } else {
        None
    };
    adk_session::post_adk_turn_terminal_status(adk_session::TurnTerminalStatus {
        session_key: key,
        name,
        model: None,
        status: IDLE,
        provider,
        session_info: None,
        tokens,
        cwd: None,
        dispatch_id: dispatch,
        thread_channel_id: row
            .thread_id
            .or_else(|| name.and_then(adk_session::parse_thread_channel_id_from_name)),
        channel_id: Some(channel),
        agent_id: agent,
        turn_nonce: Some(nonce),
    })
    .await;
    let Some((_, start)) = start else { return };
    let duration = turn_duration_ms(start);
    let turn_id = crate::db::turns::discord_turn_id(row.channel_id, row.user_msg_id);
    let pool = shared.pg_pool.as_ref();
    if let Ok(mut last) = shared.last_turn_at.lock() {
        *last = Some(chrono::Local::now().to_rfc3339());
    }
    crate::services::observability::emit_turn_finished_with_dispatch_kind(
        provider.as_str(),
        row.channel_id,
        dispatch,
        key,
        Some(&turn_id),
        "completed",
        duration,
        false,
        None,
    );
    emit_turn_quality_event(
        provider,
        channel,
        dispatch,
        key,
        &turn_id,
        binding.as_ref(),
        "turn_complete",
        serde_json::json!({"outcome":"completed","duration_ms":duration}),
    );
    if row.user_msg_id != 0 {
        persist_turn_analytics_row_with_handles(
            pool,
            provider,
            channel,
            MessageId::new(row.user_msg_id),
            binding.as_ref(),
            dispatch,
            key,
            session,
            row,
            usage,
            duration,
        );
    }
    let memory = writer_memory(
        shared,
        row,
        session,
        binding.as_ref(),
        &turn_id,
        friction,
        events,
    )
    .await;
    let (memory_input_tokens, memory_output_tokens) = optional_metric_token_fields(memory);
    metrics::record_turn(&metrics::TurnMetric {
        channel_id: row.channel_id,
        provider: provider.as_str().to_owned(),
        timestamp: chrono::Local::now().to_rfc3339(),
        duration_secs: duration as f64 / 1000.0,
        model: None,
        input_tokens: tokens,
        output_tokens: (usage.output_tokens > 0).then_some(usage.output_tokens),
        memory_input_tokens,
        memory_output_tokens,
    });
    store_writer_reminders(pool, provider, row, &turn_id).await;
}

#[cfg(unix)]
async fn writer_memory(
    shared: &SharedData,
    row: &InflightTurnState,
    session: Option<&str>,
    binding: Option<&RoleBinding>,
    turn_id: &str,
    friction: crate::services::api_friction::ApiFrictionExtraction,
    events: &[SessionTranscriptEvent],
) -> TokenUsage {
    let settings = settings::memory_settings_for_binding(binding);
    let pool = shared.pg_pool.as_ref();
    let provider = &shared.provider;
    let channel = ChannelId::new(row.channel_id);
    for error in friction.parse_errors {
        tracing::warn!(%error, "invalid API friction marker");
    }
    let mut memory = TokenUsage::default();
    if pool.is_some() && !friction.reports.is_empty() {
        use crate::services::api_friction::{
            ApiFrictionRecordContext, record_api_friction_reports,
        };
        let context = ApiFrictionRecordContext {
            channel_id: row.channel_id,
            session_key: row.session_key.as_deref(),
            dispatch_id: row.dispatch_id.as_deref(),
            provider: provider.as_str(),
        };
        match record_api_friction_reports(pool, &settings, context, &friction.reports).await {
            Ok(result) => {
                memory = result.token_usage;
                for error in result.memory_errors {
                    tracing::warn!(%error, "writer API friction memory failed");
                }
            }
            Err(error) => tracing::warn!(%error, "writer API friction capture failed"),
        }
    }
    let role_id = resolve_memory_role_id(binding.map(|role| role.role_id.as_str()));
    record_writer_feedback(pool, provider, turn_id, &role_id, events).await;
    if let Some(session) = session
        && !friction.cleaned_response.trim().is_empty()
    {
        let mut core = shared.core.lock().await;
        if let Some(current) = core
            .sessions
            .get_mut(&channel)
            .filter(|current| current.session_id.as_deref() == Some(session))
            && let Some(plan) =
                plan_turn_end_memory(current, settings.backend, false, false, false, true)
        {
            use crate::ui::ai_screen::{HistoryItem, HistoryType};
            current.history.extend([
                HistoryItem {
                    item_type: HistoryType::User,
                    content: row.user_text.clone(),
                },
                HistoryItem {
                    item_type: HistoryType::Assistant,
                    content: friction.cleaned_response.clone(),
                },
            ]);
            memory_lifecycle::note_memento_context_from_turn(
                current,
                false,
                transcript_contains_explicit_memento_tool_call(events),
            );
            drop(core);
            if plan.spawn_capture {
                let request = CaptureRequest {
                    provider: provider.clone(),
                    role_id,
                    channel_id: row.channel_id,
                    session_id: session.to_owned(),
                    dispatch_id: row.dispatch_id.clone(),
                    user_text: row.user_text.clone(),
                    assistant_text: friction.cleaned_response,
                };
                let task = BackgroundMemoryTask {
                    kind: BackgroundMemoryTaskKind::Capture,
                    handle: spawn_memory_capture_task(channel, settings, request),
                };
                observe_background_memory_tasks(
                    channel,
                    vec![task],
                    &mut memory.input_tokens,
                    &mut memory.output_tokens,
                )
                .await;
            }
        }
    }
    memory
}

#[cfg(unix)]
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

#[cfg(unix)]
async fn store_writer_reminders(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    row: &InflightTurnState,
    turn_id: &str,
) {
    use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;
    if let Some(context) = RetryPromptContext::decode(row.followup_reply_context.as_deref())
        && let Err(error) =
            retry_prompt_store::consume_confirmed(pool, provider, row.channel_id, turn_id, &context)
                .await
    {
        tracing::warn!(%error, "writer prompt prelude remains stashed");
        return;
    }
    if let Some(warning) = super::super::turn_end_wip_warning::turn_end_wip_warning_text(Some(row))
        && let Err(error) =
            recovery_text::store_turn_end_wip_warning(pool, provider, row.channel_id, &warning)
                .await
    {
        tracing::warn!(%error, "writer WIP warning not stored");
    }
}
