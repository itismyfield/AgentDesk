use std::collections::HashSet;

use crate::services::discord::health::HealthRegistry;
use crate::services::discord::health::tick_mailboxes::TickMailboxes;
use crate::services::discord::queue_io::input_owner::closed::closed;
use crate::services::discord::tui_direct_pending_start::{
    PendingStartState, TuiDirectPendingStart, demote_leaked_foreign_inflight_if_current,
};
use crate::services::discord::{ChannelId, inflight};
use crate::services::provider::ProviderKind;

pub(super) async fn sweep_leaked_inflight_rows(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    tick: &TickMailboxes,
) -> usize {
    let mut applied = 0;
    let mut seen = HashSet::new();
    for (state, _) in inflight::load_inflight_states_for_sweep(provider) {
        let session = state.tmux_session_name.as_deref().map_or("", str::trim);
        if session.is_empty() || state.channel_id == 0 || !seen.insert(state.channel_id) {
            continue;
        }
        let channel = ChannelId::new(state.channel_id);
        if tick.is_unknown(channel) {
            continue;
        }
        let Some(shared) = registry
            .shared_for_provider_on_channel(provider, channel)
            .await
        else {
            continue;
        };
        let record = TuiDirectPendingStart {
            provider: provider.as_str().to_string(),
            channel_id: state.channel_id,
            tmux_session_name: session.to_string(),
            prompt_text: String::new(),
            anchor_message_id: u64::MAX,
            lease_relay_owner: String::new(),
            lease_runtime_kind: None,
            lease_turn_id: None,
            lease_session_key: None,
            generation: shared.restart.current_generation,
            created_at_ms: 0,
            observed_at_ms: 0,
            state: PendingStartState::Waiting,
            attempt_count: 0,
            captured_source: None,
            native_turn_id: None,
            hosted_source: None,
            hosted_source_checked: false,
        };
        let recovery = demote_leaked_foreign_inflight_if_current(&shared, &record).await;
        if recovery.mailbox_unreachable {
            tick.mark_unknown(channel);
            continue;
        }
        if recovery.resumes() {
            closed(&shared, provider, channel, "leaked_row_sweep");
        }
        applied += usize::from(recovery.cleared);
    }
    applied
}
