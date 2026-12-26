use std::sync::Arc;

use super::{ChannelId, RetiredExclusion, SharedData};
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::hosted_launch::runtime_marker;

pub(super) struct RetiredWake {
    shared: Arc<SharedData>,
    channel: ChannelId,
    changed: bool,
}

impl RetiredWake {
    pub(super) async fn clear_under(
        shared: &Arc<SharedData>,
        held: &RetiredExclusion,
        written: bool,
    ) -> Self {
        let mut cleared = false;
        if let Some(record) = held.execution() {
            let mut retired = record.clone();
            retired.state = HostedState::Retired;
            match runtime_marker::clear_retired(&retired).await {
                Ok(removed) => cleared = removed,
                Err(why) => tracing::warn!(
                    nonce = %retired.execution_nonce,
                    %why,
                    "hosted terminate: retired runtime hint kept"
                ),
            }
        }
        Self {
            shared: shared.clone(),
            channel: held.channel(),
            changed: written || cleared,
        }
    }

    pub(super) fn without_wake(mut self) -> Self {
        self.changed = false;
        self
    }

    pub(super) async fn after_release(self) {
        if !self.changed {
            return;
        }
        super::super::queue_io::input_owner::closed::wake_waiting_owner(&self.shared, self.channel)
            .await;
    }
}
