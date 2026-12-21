//! #3479 task/session-panel line rendering + active-placeholder-card helpers,
//! moved verbatim out of turn_bridge/mod.rs (Option A giant-file reduction;
//! behavior-preserving — only visibility prefixes and `super::` depth adjusted).

use super::*;
use crate::services::observability::turn_lifecycle::{
    SessionStrategyDetails, TurnEvent, TurnLifecycleEmit, emit_turn_lifecycle,
};

pub fn process_resumed_event(session_id: &str) -> TurnEvent {
    TurnEvent::SessionResumed(SessionStrategyDetails::resumed(
        "process_resumed",
        session_id,
    ))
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
    session_id: &str,
) -> bool {
    tracing::info!(
        channel_id = channel_id.get(),
        turn_id,
        reason = "process_resumed",
        "provider confirmed session resume"
    );
    emit_session_strategy_lifecycle(
        shared.pg_pool.as_ref(),
        channel_id,
        turn_id,
        inflight.session_key.as_deref(),
        inflight.dispatch_id.as_deref(),
        process_resumed_event(session_id),
    )
    .await;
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
        .and_then(session_panel_instance_key);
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

#[cfg(unix)]
/// Build the stable session-INSTANCE key the status panel uses to detect a
/// genuine new-session boundary (#3087): `"{tmux_session_name}#{nonce}"`, where
/// `nonce` is the per-spawn `.spawn_nonce` marker CONTENT (a v4 UUID). The nonce
/// is written once per spawn and never touched by the live wrapper, so this key
/// is invariant across every status tick and every TURN of one session, and
/// across the `None`→`Some` provider-session-id assignment — yet it changes on a
/// real respawn (`/clear`, idle-timeout, cancel→respawn, …) because each spawn
/// mints a fresh UUID.
///
/// Returns `None` when `tmux_session_name` is blank OR no readable nonce exists
/// yet (headless / pre-spawn / unreadable marker). Crucially, a missing nonce
/// yields `None` rather than a `{name}#0` key: a `None` key is gated NOT to
/// reset on the `None`→`Some` availability transition (so no false reset) AND
/// does not collide across respawns of the same name (so no suppressed real
/// reset — the provider-session delta remains the secondary boundary). This is
/// the codex Edge-3/Edge-4 fix: switching from mtime (non-unique, missing→`#0`
/// collision) to a per-spawn nonce (unique, missing→`None`).
pub(in crate::services::discord) fn session_panel_instance_key(
    tmux_session_name: &str,
) -> Option<String> {
    let name = tmux_session_name.trim();
    if name.is_empty() {
        return None;
    }
    let nonce = crate::services::discord::execution_identity::read_spawn_nonce(name)?;
    Some(format!("{name}#{nonce}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::session_panel_instance_key;
    use crate::services::tmux_common::spawn_markers::write_spawn_nonce;

    #[test]
    fn panel_instance_changes_when_the_same_logical_key_respawns() {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        let name = format!("adk-panel-{}", uuid::Uuid::new_v4().simple());
        assert_eq!(session_panel_instance_key(&name), None);
        let first_nonce = write_spawn_nonce(&name).unwrap();
        let first = session_panel_instance_key(&name);
        assert_eq!(first, Some(format!("{name}#{first_nonce}")));
        assert_eq!(first, session_panel_instance_key(&name));
        let next_nonce = write_spawn_nonce(&name).unwrap();
        let next = session_panel_instance_key(&name);
        assert_eq!(next, Some(format!("{name}#{next_nonce}")));
        assert_ne!(first, next);
        drop(env);
    }
}
