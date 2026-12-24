use super::*;
use dashmap::{DashMap, mapref::entry::Entry};
use std::sync::Weak;

type Lanes = DashMap<ChannelId, mpsc::UnboundedSender<FinalizeMsg>>;

pub(super) struct ChannelLanes {
    pub(super) lanes: Arc<Lanes>,
    pub(super) runtime: Option<tokio::runtime::Handle>,
}

impl ChannelLanes {
    pub(super) fn on_current_runtime() -> Self {
        Self {
            lanes: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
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
