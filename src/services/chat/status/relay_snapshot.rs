use super::session_enrichment::SessionEnrichment;
use crate::domain::ids::ChannelId;
use crate::services::chat::relay_health::{
    RelayActiveTurn, RelayHealthSnapshot, observation_age_secs,
};
use crate::services::chat::watch::activity::observed_alive;
use crate::services::chat::{agy_delivery::autonomous, queue::input_owner::hold_once};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;
#[cfg(unix)]
use crate::{domain::provider::ProviderKind, services::session_host::surface_policy::uses_relay};

pub fn build_relay_health_snapshot(
    provider: &str,
    channel: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
    session: &SessionEnrichment,
    tmux_session: Option<String>,
) -> (RelayHealthSnapshot, Option<hold_once::FrontWait>) {
    let channel_id = channel.get();
    let tmux_alive = session
        .tmux_session
        .as_deref()
        .and_then(|name| observed_alive(provider, channel_id, name));
    let mailbox_has_cancel_token = snapshot.cancel_token.is_some();
    let front_wait = hold_once::front_wait(snapshot, channel_id);
    let active_turn = if !mailbox_has_cancel_token && snapshot.active_user_message_id.is_none() {
        if front_wait
            .as_ref()
            .is_some_and(|front| front.waits_for_turn)
            && autonomous::progressing(channel_id, provider)
        {
            RelayActiveTurn::ExplicitBackground
        } else {
            RelayActiveTurn::None
        }
    } else if snapshot.active_turn_kind.is_background() {
        RelayActiveTurn::ExplicitBackground
    } else {
        RelayActiveTurn::Foreground
    };
    let mailbox_active_user_msg_id = snapshot.active_user_message_id;
    let mailbox_turn_started_at_ms = snapshot
        .turn_started_at
        .map(|started_at| started_at.timestamp_millis());
    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    #[cfg(unix)]
    let writer_active = mailbox_has_cancel_token
        && match ProviderKind::from_str(provider) {
            Some(provider) if uses_relay(&provider, channel_id) => {
                crate::services::chat::agy_delivery::custody_for(channel_id, provider.as_str())
            }
            Some(provider) if provider.supports_tui_hosting() => {
                crate::services::tui_o::cutover::owns_output(channel_id)
                    && crate::services::tui_o::writer::host::channel_accepts(channel_id)
            }
            _ => false,
        };
    #[cfg(not(unix))]
    let writer_active = false;
    let last_relay_ts_ms = (session.last_relay_ts_ms > 0).then_some(session.last_relay_ts_ms);
    let health = RelayHealthSnapshot {
        provider: provider.to_string(),
        channel_id: channel,
        active_turn,
        tmux_session,
        tmux_alive,
        watcher_attached: session.attached,
        watcher_attached_stale: false,
        watcher_owner_channel_id: session.watcher_owner_channel_id,
        watcher_owns_live_relay: session.watcher_owner_channel_id == Some(channel),
        delivery_active: writer_active,
        mailbox_has_cancel_token,
        mailbox_active_user_msg_id,
        mailbox_turn_started_at_ms,
        mailbox_turn_age_secs: observation_age_secs(observed_at_ms, mailbox_turn_started_at_ms),
        queue_depth: snapshot.queue_depth(),
        queue_parked: false,
        pending_discord_callback_msg_id: mailbox_active_user_msg_id,
        pending_thread_proof: false,
        parent_channel_id: None,
        thread_channel_id: None,
        last_relay_ts_ms,
        last_relay_age_secs: observation_age_secs(observed_at_ms, last_relay_ts_ms),
        last_outbound_activity_ms: last_relay_ts_ms,
        last_capture_offset: session.last_capture_offset,
        last_relay_offset: session.last_relay_offset,
        unread_bytes: session.unread_bytes,
        desynced: session.desynced,
        stale_thread_proof: false,
    };
    (health, front_wait)
}
