use crate::services::discord::SharedData;
use crate::services::discord::outbound::delivery_record::{self as dr, WatcherDeliveryTarget};
use poise::serenity_prelude::ChannelId;

#[derive(Clone, Copy)]
pub struct WatcherDeliveryIdentity {
    pub generation_mtime_ns: i64,
    pub(in crate::services::discord) lease_reset_incarnation: u64,
    pub(in crate::services::discord) ledger_user_msg_id: Option<u64>,
}

pub fn watcher_delivery_identity(
    source_generation_mtime_ns: i64,
    source_reset_incarnation: u64,
    lease_key: Option<&crate::services::discord::DeliveryLeaseKey>,
) -> WatcherDeliveryIdentity {
    WatcherDeliveryIdentity {
        generation_mtime_ns: source_generation_mtime_ns,
        lease_reset_incarnation: source_reset_incarnation,
        ledger_user_msg_id: lease_key
            .map(|key| key.user_msg_id)
            .filter(|user_msg_id| *user_msg_id != 0),
    }
}

pub struct WatcherDeliveryMutation {
    _guard: crate::services::discord::RelayFrontierMutationGuard,
    identity: WatcherDeliveryIdentity,
}

pub fn begin_watcher_delivery_mutation(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
    identity: WatcherDeliveryIdentity,
) -> Option<WatcherDeliveryMutation> {
    if dr::current_generation_mtime_ns(tmux_session_name) != identity.generation_mtime_ns {
        return None;
    }
    let guard = shared.acquire_relay_frontier_mutation_for_incarnation(
        channel_id,
        identity.lease_reset_incarnation,
    )?;
    (dr::current_generation_mtime_ns(tmux_session_name) == identity.generation_mtime_ns).then_some(
        WatcherDeliveryMutation {
            _guard: guard,
            identity,
        },
    )
}

impl WatcherDeliveryMutation {
    pub fn advance(
        &self,
        target: WatcherDeliveryTarget<'_>,
        end: u64,
        context: &'static str,
    ) -> bool {
        super::advance_watcher_confirmed_end_for_generation(
            target,
            end,
            self.identity.generation_mtime_ns,
            context,
        )
    }

    pub fn persist(
        self,
        target: WatcherDeliveryTarget<'_>,
        range: (u64, u64),
        terminal_anchor_msg_id: Option<u64>,
        delivered_body: &str,
    ) -> bool {
        let WatcherDeliveryTarget {
            shared,
            provider,
            channel_id,
            tmux_session_name,
        } = target;
        dr::record_watcher_terminal_delivery(
            shared,
            provider,
            channel_id,
            tmux_session_name,
            dr::WatcherDeliveryRecordAuthority {
                lease_reset_incarnation: self.identity.lease_reset_incarnation,
                generation_mtime_ns: self.identity.generation_mtime_ns,
                ledger_user_msg_id: self.identity.ledger_user_msg_id,
            },
            range,
            terminal_anchor_msg_id,
            delivered_body,
        )
    }
}
