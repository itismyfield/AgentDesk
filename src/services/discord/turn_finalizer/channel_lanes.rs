use super::*;
use dashmap::{DashMap, mapref::entry::Entry};
use std::sync::Weak;

type Lanes = DashMap<ChannelId, mpsc::UnboundedSender<FinalizeMsg>>;

pub(super) struct ChannelLanes {
    lanes: Arc<Lanes>,
    runtime: Option<tokio::runtime::Handle>,
}

impl ChannelLanes {
    pub(super) fn on_current_runtime() -> Self {
        Self {
            lanes: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    #[cfg(test)]
    pub(super) fn captured(channel: ChannelId, tx: mpsc::UnboundedSender<FinalizeMsg>) -> Self {
        Self {
            lanes: Arc::new(DashMap::from_iter([(channel, tx)])),
            runtime: None,
        }
    }

    pub(super) fn send(&self, channel: ChannelId, msg: FinalizeMsg) -> bool {
        match self.lanes.entry(channel) {
            Entry::Occupied(lane) => lane.get().send(msg).is_ok(),
            Entry::Vacant(vacant) => {
                let Some(runtime) = &self.runtime else {
                    return false;
                };
                let (tx, rx) = mpsc::unbounded_channel();
                runtime.spawn(actor_loop(LaneInbox {
                    channel,
                    rx,
                    lanes: Arc::downgrade(&self.lanes),
                }));
                vacant.insert(tx).send(msg).is_ok()
            }
        }
    }

    pub(super) fn send_if_open(&self, channel: ChannelId, msg: FinalizeMsg) -> bool {
        self.lanes
            .get(&channel)
            .is_some_and(|lane| lane.send(msg).is_ok())
    }

    #[cfg(unix)]
    pub(super) async fn pending_channels(&self) -> Option<std::collections::HashSet<ChannelId>> {
        self.runtime.as_ref()?;
        let asked: Vec<_> = self
            .lanes
            .iter()
            .map(|lane| {
                let (ack, rx) = oneshot::channel();
                let _ = lane.send(FinalizeMsg::QueryHealthPending(ack));
                (*lane.key(), rx)
            })
            .collect();
        let mut pending = std::collections::HashSet::new();
        for (channel, answer) in asked {
            if answer.await.ok()? {
                pending.insert(channel);
            }
        }
        Some(pending)
    }

    #[cfg(test)]
    pub(super) fn is_open(&self, channel: ChannelId) -> bool {
        self.lanes.contains_key(&channel)
    }
}

pub(super) struct LaneInbox {
    pub(super) channel: ChannelId,
    pub(super) rx: mpsc::UnboundedReceiver<FinalizeMsg>,
    lanes: Weak<Lanes>,
}

impl LaneInbox {
    pub(super) fn retire_if_empty(&self) -> bool {
        self.lanes.upgrade().is_some_and(|lanes| {
            lanes
                .remove_if(&self.channel, |_, _| self.rx.is_empty())
                .is_some()
        })
    }
}
