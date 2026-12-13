use super::*;

pub(super) fn extract_turn_analytics_from_output(
    output_path: &str,
    start_offset: u64,
) -> (Option<String>, Option<TurnTokenUsage>) {
    crate::services::session_backend::extract_turn_analytics_from_output(output_path, start_offset)
}

pub(in crate::services::discord) fn recovered_turn_duration_ms(
    started_at: Option<&str>,
) -> Option<i64> {
    let started_at = started_at?.trim();
    if started_at.is_empty() {
        return None;
    }
    let parsed = chrono::NaiveDateTime::parse_from_str(started_at, "%Y-%m-%d %H:%M:%S").ok()?;
    let elapsed = chrono::Local::now().naive_local() - parsed;
    Some(elapsed.num_milliseconds().max(0))
}

pub(super) async fn lookup_turn_finished_dispatch_kind(
    dispatch_id: Option<&str>,
) -> Option<String> {
    let dispatch_id = dispatch_id?;
    let body = super::super::internal_api::lookup_dispatch_info(dispatch_id)
        .await
        .ok()?;
    super::super::turn_bridge::classify_turn_finished_dispatch_kind(
        body.get("dispatch_context")
            .and_then(|value| value.as_str()),
        body.get("dispatch_type").and_then(|value| value.as_str()),
    )
    .map(str::to_string)
}

/// Build the transcript turn id for a recovered turn. A message-less recovery
/// turn (`user_msg_id == 0`, e.g. TUI-direct) must NOT key on `discord:<ch>:0`
/// (collides across every such turn → overwrite, Codex P2 r2) NOR purely on the
/// session (repeated message-less turns upsert-overwrite, Codex P2 r3): instead
/// append a PER-TURN discriminator — the JSONL start offset, falling back to the
/// `started_at` timestamp when no offset is recorded.
pub fn recovered_transcript_turn_id(
    channel_id: u64,
    user_msg_id: u64,
    session_key: Option<&str>,
    turn_start_offset: Option<u64>,
    started_at: &str,
) -> String {
    if user_msg_id != 0 {
        return format!("discord:{channel_id}:{user_msg_id}");
    }
    // Per-turn discriminator: stable for THIS turn, distinct across turns.
    let turn_discriminator = match turn_start_offset {
        Some(offset) => format!("off{offset}"),
        None => format!("at{}", started_at.replace([' ', ':'], "-")),
    };
    match session_key {
        Some(key) => format!("discord:{channel_id}:session:{key}:{turn_discriminator}"),
        None => format!("discord:{channel_id}:recovery:{turn_discriminator}"),
    }
}

/// Records the execution's receipt and settles the scheduled delivery of the recovered answer
/// the caller relayed. Callers run it before the visible completion, which may drop the row.
pub(super) async fn settle_recovered_answer(
    pg_pool: Option<&sqlx::PgPool>,
    state: &inflight::InflightTurnState,
    relayed_answer: &str,
) -> Option<crate::services::discord::scheduled_turn::Settlement> {
    let relayed_answer = relayed_answer.trim();
    // The recovered answer, empty or not, ends the execution; its receipt precedes the row's drop.
    let ended = super::receipt_settle::body_outcome(relayed_answer);
    super::receipt_settle::record(pg_pool, state, ended, chrono::Utc::now()).await;
    if relayed_answer.is_empty() {
        return None;
    }
    let outcome =
        crate::services::discord::scheduled_turn::recovery_delivered_outcome(state, relayed_answer);
    crate::services::discord::scheduled_turn::settle(pg_pool, state, outcome).await
}

pub(super) async fn persist_recovered_transcript(
    pg_pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    dispatch_id: Option<&str>,
    assistant_message: &str,
    delivery: RecoveryRelayOutcome,
    (session, usage): (Option<String>, Option<TurnTokenUsage>),
) -> bool {
    let Some(pool) = pg_pool else {
        return delivery.delivered() && !assistant_message.trim().is_empty();
    };
    let dispatch_id = dispatch_id.or(state.dispatch_id.as_deref());
    if let Some(user) = optional_message_id(state.user_msg_id) {
        let channel = ChannelId::new(state.channel_id);
        turn_bridge::persist_turn_analytics_row_with_handles(
            pg_pool,
            provider,
            channel,
            user,
            resolve_role_binding(channel, state.channel_name.as_deref()).as_ref(),
            dispatch_id,
            state.session_key.as_deref(),
            session.as_deref().or(state.session_id.as_deref()),
            state,
            usage.unwrap_or_default(),
            recovered_turn_duration_ms(Some(&state.started_at)).unwrap_or(0),
        );
    }
    let assistant_message = assistant_message.trim();
    if assistant_message.is_empty() {
        return false;
    }
    let settled = if delivery.delivered()
        && crate::services::discord::scheduled_turn::fallback_settle_enabled()
    {
        settle_recovered_answer(pg_pool, state, assistant_message).await
    } else {
        None
    };
    if crate::services::discord::scheduled_turn::channel_effects(pg_pool, &[Some(state)])
        .await
        .suppressed()
    {
        return settled == Some(crate::services::discord::scheduled_turn::Settlement::Evidence);
    }

    let turn_id = recovered_transcript_turn_id(
        state.channel_id,
        state.user_msg_id,
        state.session_key.as_deref(),
        state.turn_start_offset,
        &state.started_at,
    );
    let channel_id_text = state.channel_id.to_string();
    let entry = crate::db::session_transcripts::PersistSessionTranscript {
        turn_id: &turn_id,
        session_key: state.session_key.as_deref(),
        channel_id: Some(channel_id_text.as_str()),
        agent_id: None,
        provider: Some(provider.as_str()),
        dispatch_id,
        user_message: &state.user_text,
        assistant_message,
        events: &[],
        duration_ms: None,
        turn_started_at_millis: None,
    };
    let result = if delivery.delivered() {
        crate::db::session_transcripts::persist_turn_db(pg_pool, entry).await
    } else {
        crate::db::session_transcripts::persist_dispatch_evidence(pool, entry).await
    };
    match result {
        Ok(stored) => stored,
        Err(e) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!("  [{ts}] ⚠ recovery: failed to persist session transcript: {e}");
            false
        }
    }
}
