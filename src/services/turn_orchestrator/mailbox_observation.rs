use std::collections::HashMap;

use super::{ChannelMailboxRegistry, ChannelMailboxSnapshot};
use crate::domain::ids::ChannelId;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MailboxObservationFailure {
        Missing => "missing",
        Unreachable => "unreachable",
    }
    pub const fn as_str(self) -> &'static str
);

impl ChannelMailboxRegistry {
    pub async fn snapshot_all(&self) -> HashMap<ChannelId, ChannelMailboxSnapshot> {
        let handles: Vec<_> = self
            .handles
            .iter()
            .map(|entry| (*entry.key(), entry.value().clone()))
            .collect();
        let mut snapshots = HashMap::new();
        for (channel_id, handle) in handles {
            snapshots.insert(channel_id, handle.snapshot().await);
        }
        snapshots
    }

    pub async fn try_snapshot_all_for_health(
        &self,
        required_channels: impl IntoIterator<Item = ChannelId>,
        deadline: tokio::time::Instant,
    ) -> HashMap<ChannelId, Result<ChannelMailboxSnapshot, MailboxObservationFailure>> {
        let handles: HashMap<_, _> = self
            .handles
            .iter()
            .map(|entry| (*entry.key(), entry.value().clone()))
            .collect();
        let mut snapshots: HashMap<_, _> = required_channels
            .into_iter()
            .filter(|channel| !handles.contains_key(channel))
            .map(|channel| (channel, Err(MailboxObservationFailure::Missing)))
            .collect();
        let observed =
            futures::future::join_all(handles.into_iter().map(|(channel, handle)| async move {
                let result = tokio::time::timeout_at(deadline, handle.try_snapshot())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .ok_or(MailboxObservationFailure::Unreachable);
                (channel, result)
            }))
            .await;
        snapshots.extend(observed);
        snapshots
    }
}
