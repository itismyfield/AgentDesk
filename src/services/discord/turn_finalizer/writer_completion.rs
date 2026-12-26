use crate::db::session_transcripts::SessionTranscriptEvent;
use crate::db::turns::TurnTokenUsage;
use crate::db::{
    session_agent_resolution::session_row_agent_pg,
    session_status::IDLE,
    turns::{self, PersistTurnOwned, TerminalOutcome, TurnMeasurement},
};
use crate::domain::memory::{MemoryBackendKind, ResolvedMemorySettings};
use crate::domain::provider::ProviderKind;
use crate::services::api_friction::ApiFrictionExtraction;
use crate::services::api_friction::{
    ApiFrictionRecordContext, PendingFrictionMemory, capture_api_friction_reports,
    remember_api_friction,
};
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
use crate::services::discord::turn_finalizer::recall_feedback::{
    analyze_recall_feedback_turn, transcript_contains_explicit_memento_tool_call,
};
use crate::services::discord::{ChannelId, SharedData};
use crate::services::discord::{
    adk_session, metrics,
    settings::{self, RoleBinding, SettingsChannel},
    turn_end_wip_warning,
};
use crate::services::memory::{
    CaptureRequest, TokenUsage, build_resolved_memory_backend, resolve_memory_role_id,
};
use crate::services::observability::{AgentQualityEvent, RecordedTurnCompletion};
use chrono::{DateTime, Utc};
use std::sync::Arc;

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
        agent_id: turn
            .agent_id
            .as_deref()
            .or_else(|| binding.as_ref().map(|role| role.role_id.as_str())),
        turn_nonce: Some(nonce),
    })
    .await;
}

pub(super) enum End<'a> {
    Native {
        session: &'a str,
        closed_at: Option<DateTime<Utc>>,
        outcome: TerminalOutcome,
    },
    Observed(Option<&'a str>),
}

pub(super) async fn record_metadata(
    shared: &SharedData,
    turn: &ExecutionContext,
    end: End<'_>,
    usage: TurnTokenUsage,
    friction: Option<ApiFrictionExtraction>,
    events: &[SessionTranscriptEvent],
) -> Result<(), String> {
    if turn.user_msg_id == 0 || turn.turn_nonce.as_deref().is_none_or(str::is_empty) {
        return Ok(());
    }
    let (session, closed_at, outcome) = match end {
        End::Native {
            session,
            closed_at,
            outcome,
        } => (Some(session), closed_at, outcome),
        End::Observed(session) => (session, Some(Utc::now()), TerminalOutcome::Completed),
    };
    let native = matches!(end, End::Native { .. });
    let channel = ChannelId::new(turn.channel_id);
    let provider = &shared.provider;
    let key = turn.session_key.as_deref();
    let name = turn.channel_name.as_deref();
    let duration = closed_at.and_then(|at| turns::completed_duration_ms(&turn.started_at, at));
    let turn_id = turns::discord_turn_id(turn.channel_id, turn.user_msg_id);
    let pool = shared.pg_pool.as_ref();
    let role = if friction.is_some() || turn.agent_id.is_none() {
        Some(turn_role(pool, channel, name, key).await)
    } else {
        None
    };
    let mut agent = turn
        .agent_id
        .clone()
        .or_else(|| role.as_ref().and_then(|role| role.agent_id.clone()));
    if let Some(pool) = pool {
        let mut thread = turn.thread_id;
        if !native && thread.is_none() {
            thread = name.and_then(adk_session::parse_thread_channel_id_from_name);
        }
        let entry = PersistTurnOwned {
            turn_id: turn_id.clone(),
            session_key: turn.session_key.clone(),
            thread_id: thread.map(|id| id.to_string()),
            thread_title: turn.thread_title.clone(),
            channel_id: turn
                .logical_channel_id
                .unwrap_or(turn.channel_id)
                .to_string(),
            agent_id: agent.clone(),
            provider: Some(provider.as_str().to_owned()),
            session_id: session
                .map(str::to_owned)
                .or_else(|| turn.session_id.clone()),
            started_at: Some(turn.started_at.clone()),
            finished_at: closed_at
                .filter(|_| duration.is_some())
                .map(|at| at.to_rfc3339()),
            duration_ms: duration,
            token_usage: usage,
        };
        if native {
            let Some(stored) = turns::complete_native_metadata(pool, &entry, outcome)
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(());
            };
            agent = stored;
        } else if let Err(error) = turns::upsert_turn_owned_db(Some(pool), &entry).await {
            tracing::warn!(%error, "turn analytics row not stored");
        }
    } else if native {
        return Err("native turn metadata storage unavailable".into());
    }
    let at = closed_at
        .filter(|_| duration.is_some())
        .unwrap_or_else(Utc::now);
    if friction.is_some() {
        note_last_turn(shared, Utc::now());
    }
    crate::services::observability::emit_turn_finished(
        provider.as_str(),
        turn.channel_id,
        key,
        Some(&turn_id),
        outcome.as_str(),
        duration,
        false,
    );
    crate::services::observability::emit_agent_quality_event(completion_event(
        provider,
        turn,
        agent.as_deref(),
        (outcome, duration),
    ));
    let memory = if let Some(friction) = friction
        && let Some(role) = role.as_ref().filter(|role| role.agent_id == agent)
    {
        let context = ApiFrictionRecordContext {
            channel_id: turn.channel_id,
            session_key: key,
            provider: provider.as_str(),
            turn_id: None,
        };
        let pending = capture_api_friction_reports(pool, &context, &friction.reports)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "writer API friction capture failed");
                Vec::new()
            });
        record_effects(shared, turn, role, session, (friction, pending), events).await
    } else {
        TokenUsage::default()
    };
    let measured = TurnMeasurement {
        finished_at: at,
        duration_ms: duration,
        first: true,
    };
    measure_completion(shared, turn, (usage, memory), measured);
    Ok(())
}

fn completion_event(
    provider: &ProviderKind,
    turn: &ExecutionContext,
    agent: Option<&str>,
    (outcome, duration): (TerminalOutcome, Option<i64>),
) -> AgentQualityEvent {
    let turn_id = turns::discord_turn_id(turn.channel_id, turn.user_msg_id);
    AgentQualityEvent {
        source_event_id: Some(turn_id.clone()),
        correlation_id: Some(turn_id.clone()),
        agent_id: agent.map(str::to_owned),
        provider: Some(provider.as_str().to_owned()),
        channel_id: Some(turn.channel_id.to_string()),
        card_id: None,
        event_type: if outcome == TerminalOutcome::Completed {
            "turn_complete"
        } else {
            "turn_error"
        }
        .to_owned(),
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
    ended: (TerminalOutcome, Option<i64>),
) -> Result<RecordedTurnCompletion, String> {
    crate::services::observability::record_turn_completion(
        conn,
        completion_event(provider, turn, role.agent_id.as_deref(), ended),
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

pub fn note_last_turn(shared: &SharedData, finished: DateTime<Utc>) {
    if let Ok(mut last) = shared.last_turn_at.lock()
        && last
            .as_deref()
            .and_then(|last| DateTime::parse_from_rfc3339(last).ok())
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
        turn_id: Some(turns::discord_turn_id(turn.channel_id, turn.user_msg_id)),
        channel_id: turn.channel_id,
        provider: shared.provider.as_str().to_owned(),
        timestamp: measured
            .finished_at
            .with_timezone(&chrono::Local)
            .to_rfc3339(),
        duration_secs: measured.duration_ms.map(|ms| ms as f64 / 1000.0),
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
    let turn_id = turns::discord_turn_id(turn.channel_id, turn.user_msg_id);
    let memory = writer_memory(shared, turn, session, role, &turn_id, friction, events).await;
    store_writer_reminders(shared.pg_pool.as_ref(), &shared.provider, turn).await;
    memory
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
    if let Some(warning) = turn
        .worktree_path
        .as_deref()
        .and_then(turn_end_wip_warning::turn_end_wip_warning_text)
        && let Err(error) = turn_end_wip_warning::store(pool, provider, channel, &warning).await
    {
        tracing::warn!(%error, "writer WIP warning not stored");
    }
}

impl crate::services::discord::shared_state::ChannelOwners {
    pub async fn import_delivery(
        &self,
        shared: &crate::services::discord::SharedData,
        delivery: &crate::services::turn_orchestrator::native_settlement::Delivery,
    ) -> Result<
        (
            Arc<crate::services::discord::native_owners::ChannelOwner>,
            bool,
        ),
        String,
    > {
        use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
        let owner = self.channel(delivery.channel).await?;
        let mut store = owner.lock().await;
        if store.namespace() != format!("{}/{}", shared.provider.as_str(), shared.token_hash) {
            return Err("native delivery namespace changed".into());
        }
        store
            .delivery_event(DeliveryEvent::Import(delivery.clone()))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let awaits_receipt = store.awaits_receipt(delivery);
        drop(store);
        Ok((owner, awaits_receipt))
    }
}

impl crate::services::discord::native_owners::ChannelOwner {
    pub async fn receipt_committed(
        self: Arc<Self>,
        shared: &Arc<crate::services::discord::SharedData>,
        unreceived: Option<crate::services::turn_orchestrator::native_settlement::Delivery>,
    ) -> Result<(), String> {
        use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
        if let Some(delivery) = unreceived {
            self.lock()
                .await
                .delivery_event(DeliveryEvent::Receipt(delivery))
                .await
                .map_err(|e| format!("{e:?}"))?;
        }
        let shared = shared.clone();
        tokio::spawn(async move {
            drain_reactions(&shared, &self).await;
        });
        Ok(())
    }
}

pub(in crate::services::discord) async fn drain_reactions(
    shared: &Arc<crate::services::discord::SharedData>,
    owner: &crate::services::discord::native_owners::ChannelOwner,
) {
    use crate::services::discord::turn_view_reconciler::{TurnViewDelivery, TurnViewState};
    use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
    use TurnViewState::{Completed, Stopped};
    let _driver = owner.reactions.lock().await;
    let work = owner.lock().await.pending_reactions();
    for (delivery, id) in work {
        let channel = ChannelId::new(delivery.channel);
        let message = poise::serenity_prelude::MessageId::new(id);
        let view = &shared.turn_view_reconciler;
        let state = if delivery.stopped { Stopped } else { Completed };
        let marked = view.native_marker(shared, channel, message, state).await;
        match marked {
            TurnViewDelivery::Failed => continue,
            TurnViewDelivery::FailedPermanent => {
                tracing::warn!(
                    channel_id = channel.get(),
                    message = id,
                    "native reaction unavailable"
                );
            }
            TurnViewDelivery::Delivered => {}
        }
        if let Err(error) = owner
            .lock()
            .await
            .delivery_event(DeliveryEvent::Ack(delivery, id))
            .await
        {
            tracing::warn!(
                channel_id = channel.get(),
                message = id,
                ?error,
                "native reaction acknowledgement failed"
            );
            return;
        }
    }
}

pub fn drain_agy_at_boot(shared: &Arc<crate::services::discord::SharedData>) {
    if shared.provider != crate::services::provider::ProviderKind::Antigravity {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        let Some(owners) = shared.restart.native_channel_owners.get() else {
            return;
        };
        for channel in owners.recovery_channels() {
            if let Ok(owner) = owners.channel(channel).await {
                drain_reactions(&shared, &owner).await;
            }
        }
    });
}

#[cfg(test)]
mod agy_delivery_owner_tests {
    use crate::services::discord::shared_state::ChannelOwners;
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::native_settlement::{Delivery, boot::ActivationRoot};
    use std::sync::Arc;

    #[tokio::test]
    async fn agy_completion_after_a_posted_reply_commits_once_across_a_restart() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let base = root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let namespace = format!("antigravity/{}", shared.token_hash);
        let open = || {
            let active = ActivationRoot::activate(&authority, &base, &namespace, || Ok(()));
            ChannelOwners::new(active.unwrap()).unwrap()
        };
        let delivery = Delivery {
            channel: 8_342,
            primary: 41,
            execution: "agy-execution".into(),
            evidence: "agy-evidence".into(),
            messages: [41].into(),
            stopped: false,
        };
        let owners = open();
        let (owner, awaits) = owners.import_delivery(&shared, &delivery).await.unwrap();
        let committed = owner.lock().await.settlement().revision();
        let (_, again) = owners.import_delivery(&shared, &delivery).await.unwrap();
        assert!(awaits && again);
        assert_eq!(owner.lock().await.settlement().revision(), committed);
        drop((owner, owners));
        let owners = open();
        let owner = owners.channel(delivery.channel).await.unwrap();
        assert!(owner.lock().await.awaits_receipt(&delivery));
        assert_eq!(owner.lock().await.settlement().revision(), committed);
        owners.import_delivery(&shared, &delivery).await.unwrap();
        assert_eq!(owner.lock().await.settlement().revision(), committed);
    }
}
