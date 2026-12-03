//! #3479 task/session-panel line rendering + active-placeholder-card helpers,
//! moved verbatim out of turn_bridge/mod.rs (Option A giant-file reduction;
//! behavior-preserving — only visibility prefixes and `super::` depth adjusted).

use super::*;
use crate::services::observability::turn_lifecycle::{
    SessionStrategyDetails, TurnEvent, TurnLifecycleEmit, emit_turn_lifecycle,
};

pub fn process_resumed_event(session_id: &str, nonce: &str) -> TurnEvent {
    let mut details = SessionStrategyDetails::resumed("process_resumed", session_id);
    details.execution_nonce = Some(nonce.to_owned());
    TurnEvent::SessionResumed(details)
}

/// Records execution `nonce`'s process resume once. A Pending re-entry, or a turn after one whose
/// row stayed Pending, finds that row and records nothing again; a lost first record is written.
/// The check is part of the insert, so a failed write records nothing and a later delivery retries.
pub async fn record_process_resume_once(
    pool: Option<&sqlx::PgPool>,
    channel_id: ChannelId,
    turn_id: &str,
    (session_key, dispatch_id): (Option<&str>, Option<&str>),
    (session_id, nonce): (&str, &str),
) -> bool {
    let Some(pool) = pool else {
        return false;
    };
    let event = process_resumed_event(session_id, nonce);
    let summary = "selected resumed provider session strategy: process_resumed";
    let mut emit = TurnLifecycleEmit::new(turn_id, channel_id.get().to_string(), event, summary);
    if let Some(session_key) = session_key.map(str::trim).filter(|value| !value.is_empty()) {
        emit = emit.session_key(session_key.to_string());
    }
    if let Some(dispatch_id) = dispatch_id.map(str::trim).filter(|value| !value.is_empty()) {
        emit = emit.dispatch_id(dispatch_id.to_string());
    }
    match emit_turn_lifecycle(pool, emit).await {
        Ok(recorded) => recorded.is_some(),
        Err(error) => {
            tracing::warn!(nonce, turn_id, "failed to record process resume: {error}");
            false
        }
    }
}

pub async fn emit_session_strategy_lifecycle(
    pool: Option<&sqlx::PgPool>,
    channel_id: ChannelId,
    turn_id: &str,
    session_key: Option<&str>,
    dispatch_id: Option<&str>,
    event: TurnEvent,
) {
    let Some(pool) = pool else {
        return;
    };
    let summary = match &event {
        TurnEvent::SessionResumed(details) => format!(
            "selected resumed provider session strategy: {}",
            details.reason
        ),
        TurnEvent::SessionFresh(details) => format!(
            "selected fresh provider session strategy: {}",
            details.reason
        ),
        _ => return,
    };
    let mut emit = TurnLifecycleEmit::new(
        turn_id.to_string(),
        channel_id.get().to_string(),
        event,
        summary,
    );
    if let Some(session_key) = session_key.map(str::trim).filter(|value| !value.is_empty()) {
        emit = emit.session_key(session_key.to_string());
    }
    if let Some(dispatch_id) = dispatch_id.map(str::trim).filter(|value| !value.is_empty()) {
        emit = emit.dispatch_id(dispatch_id.to_string());
    }
    if let Err(error) = emit_turn_lifecycle(pool, emit).await {
        tracing::warn!(
            "failed to emit session strategy lifecycle event for turn {}: {error}",
            turn_id
        );
    }
}

pub(super) async fn record_process_resume(
    shared: &SharedData,
    channel_id: ChannelId,
    turn_id: &str,
    inflight: &InflightTurnState,
    resumed: &StreamMessage,
) -> bool {
    let StreamMessage::ProviderProcessResumed {
        session_id,
        execution_nonce: nonce,
    } = resumed
    else {
        return false;
    };
    let (session_id, nonce) = (session_id.as_str(), nonce.as_str());
    tracing::info!(
        channel_id = channel_id.get(),
        turn_id,
        nonce,
        reason = "process_resumed",
        "provider confirmed session resume"
    );
    let keys = (
        inflight.session_key.as_deref(),
        inflight.dispatch_id.as_deref(),
    );
    let pool = shared.pg_pool.as_ref();
    if !record_process_resume_once(pool, channel_id, turn_id, keys, (session_id, nonce)).await {
        return false;
    }
    refresh_session_panel_line_from_lifecycle(shared, channel_id, turn_id, inflight).await
}

pub(in crate::services::discord) fn record_placeholder_live_event(
    shared: &SharedData,
    channel_id: ChannelId,
    event: Option<super::super::placeholder_live_events::RecentPlaceholderEvent>,
) {
    if let Some(event) = event {
        shared
            .ui
            .placeholder_live_events
            .push_event(channel_id, event);
    }
}

pub(super) async fn refresh_session_panel_line_from_lifecycle(
    shared: &SharedData,
    channel_id: ChannelId,
    turn_id: &str,
    inflight: &InflightTurnState,
) -> bool {
    let Some(pg_pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    // `session_panel_instance_key` lives in the unix-only `tmux` module; on
    // non-unix targets there is no tmux session, so the instance key is None.
    #[cfg(unix)]
    let session_instance_key = inflight
        .tmux_session_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .and_then(super::super::tmux::session_panel_instance_key);
    #[cfg(not(unix))]
    let session_instance_key = Option::<String>::None;
    let channel_id_text = channel_id.get().to_string();
    let dirty =
        match crate::services::observability::turn_lifecycle::load_latest_session_lifecycle_event(
            pg_pool,
            &channel_id_text,
            turn_id,
        )
        .await
        {
            Ok(Some(event)) => shared
                .ui
                .placeholder_live_events
                .set_session_panel_lifecycle_event_with_start(
                    channel_id,
                    session_instance_key.as_deref(),
                    &event.kind,
                    &event.details_json,
                    inflight.headless_process_start,
                ),
            Ok(None) => shared
                .ui
                .placeholder_live_events
                .clear_session_panel(channel_id),
            Err(error) => {
                tracing::debug!(
                    "[turn_bridge] failed to load session lifecycle line for turn {} in channel {}: {}",
                    turn_id,
                    channel_id,
                    error
                );
                false
            }
        };
    dirty
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskPanelDispatchMetadata {
    card_id: Option<String>,
    dispatch_type: Option<String>,
    claim_owner: Option<String>,
    card_title: Option<String>,
    dispatch_title: Option<String>,
    github_issue_number: Option<i64>,
}

async fn load_task_panel_dispatch_metadata(
    pg_pool: Option<&sqlx::PgPool>,
    dispatch_id: &str,
) -> Result<Option<TaskPanelDispatchMetadata>, String> {
    let Some(pg_pool) = pg_pool else {
        return Ok(None);
    };
    let row = sqlx::query(
        "SELECT td.kanban_card_id,
                td.dispatch_type,
                td.title AS dispatch_title,
                kc.title AS card_title,
                kc.github_issue_number,
                dox.claim_owner
         FROM task_dispatches td
         LEFT JOIN kanban_cards kc ON kc.id = td.kanban_card_id
         LEFT JOIN dispatch_outbox dox ON dox.dispatch_id = td.id
         WHERE td.id = $1
         ORDER BY dox.created_at DESC NULLS LAST
         LIMIT 1",
    )
    .bind(dispatch_id)
    .fetch_optional(pg_pool)
    .await
    .map_err(|error| format!("load task panel dispatch metadata for {dispatch_id}: {error}"))?;

    row.map(|row| {
        Ok::<TaskPanelDispatchMetadata, String>(TaskPanelDispatchMetadata {
            card_id: row
                .try_get("kanban_card_id")
                .map_err(|error| format!("decode task panel card_id for {dispatch_id}: {error}"))?,
            dispatch_type: row.try_get("dispatch_type").map_err(|error| {
                format!("decode task panel dispatch_type for {dispatch_id}: {error}")
            })?,
            claim_owner: row.try_get("claim_owner").map_err(|error| {
                format!("decode task panel claim_owner for {dispatch_id}: {error}")
            })?,
            card_title: row.try_get("card_title").map_err(|error| {
                format!("decode task panel card_title for {dispatch_id}: {error}")
            })?,
            dispatch_title: row.try_get("dispatch_title").map_err(|error| {
                format!("decode task panel dispatch_title for {dispatch_id}: {error}")
            })?,
            github_issue_number: row.try_get("github_issue_number").map_err(|error| {
                format!("decode task panel github_issue_number for {dispatch_id}: {error}")
            })?,
        })
    })
    .transpose()
}

pub(super) async fn refresh_task_panel_line_from_dispatch(
    shared: &SharedData,
    channel_id: ChannelId,
    dispatch_id: &str,
) -> bool {
    let dispatch_id = dispatch_id.trim();
    if dispatch_id.is_empty() {
        return false;
    }
    let metadata =
        match load_task_panel_dispatch_metadata(shared.pg_pool.as_ref(), dispatch_id).await {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::debug!(
                    "[turn_bridge] failed to load task line for dispatch {} in channel {}: {}",
                    dispatch_id,
                    channel_id,
                    error
                );
                None
            }
        };
    shared.ui.placeholder_live_events.set_task_panel_info(
        channel_id,
        crate::services::discord::placeholder_live_events::TaskPanelInfo {
            dispatch_id,
            card_id: metadata.as_ref().and_then(|value| value.card_id.as_deref()),
            dispatch_type: metadata
                .as_ref()
                .and_then(|value| value.dispatch_type.as_deref()),
            owner_instance_id: metadata
                .as_ref()
                .and_then(|value| value.claim_owner.as_deref()),
            card_title: metadata
                .as_ref()
                .and_then(|value| value.card_title.as_deref()),
            dispatch_title: metadata
                .as_ref()
                .and_then(|value| value.dispatch_title.as_deref()),
            github_issue_number: metadata
                .as_ref()
                .and_then(|value| value.github_issue_number),
        },
    )
}

pub(super) async fn ensure_active_placeholder_card<G: TurnGateway + ?Sized>(
    shared: &SharedData,
    gateway: &G,
    key: super::super::placeholder_controller::PlaceholderKey,
    input: super::super::placeholder_controller::PlaceholderActiveInput,
) -> super::super::placeholder_controller::PlaceholderControllerOutcome {
    if let Some(block) = shared
        .ui
        .placeholder_live_events
        .render_block(key.channel_id)
    {
        return shared
            .ui
            .placeholder_controller
            .ensure_active_with_live_events(gateway, key, input, block)
            .await;
    }
    shared
        .ui
        .placeholder_controller
        .ensure_active(gateway, key, input)
        .await
}

#[cfg(test)]
#[path = "panel_lifecycle_resume_tests.rs"]
mod resume_tests;
