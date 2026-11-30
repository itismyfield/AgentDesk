//! Mailbox actors that answer nothing, or only what a test asks for.

use std::sync::Arc;

use tokio::sync::mpsc;

use super::test_support::{closed_handle, make_intervention};
use super::{
    ChannelMailboxHandle, ChannelMailboxRegistry, GLOBAL_CHANNEL_MAILBOXES, RecoveryDoneSignal,
};
use poise::serenity_prelude::ChannelId;

#[cfg(unix)]
#[path = "mailbox_unreachable_tests/health_barrier_tests.rs"]
mod health_barrier_tests;

impl ChannelMailboxRegistry {
    pub fn queued_for_test(message_id: u64) -> super::Intervention {
        make_intervention(message_id, "queued", std::time::Instant::now())
    }

    pub fn insert_snapshot_only_for_test(
        &self,
        channel: ChannelId,
        snapshot: super::ChannelMailboxSnapshot,
        refusal: super::registry_purge::MailboxRefusal,
    ) -> Arc<std::sync::atomic::AtomicUsize> {
        self.insert_snapshot_fixture(channel, snapshot, refusal, false)
    }

    pub fn insert_idle_snapshot_for_test(
        &self,
        channel: ChannelId,
        snapshot: super::ChannelMailboxSnapshot,
        refusal: super::registry_purge::MailboxRefusal,
    ) -> Arc<std::sync::atomic::AtomicUsize> {
        self.insert_snapshot_fixture(channel, snapshot, refusal, true)
    }

    fn insert_snapshot_fixture(
        &self,
        channel: ChannelId,
        snapshot: super::ChannelMailboxSnapshot,
        refusal: super::registry_purge::MailboxRefusal,
        observed_idle: bool,
    ) -> Arc<std::sync::atomic::AtomicUsize> {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = attempts.clone();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(msg) = receiver.recv().await {
                match msg {
                    super::ChannelMailboxMsg::CancelToken { reply } if observed_idle => {
                        let _ = reply.send(None);
                    }
                    super::ChannelMailboxMsg::Snapshot { reply } => {
                        let _ = reply.send(snapshot.clone());
                    }
                    super::ChannelMailboxMsg::HydratePendingQueueFromDisk { reply, .. } => {
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if refusal == super::registry_purge::MailboxRefusal::Closed {
                            reply.refuse("hydrate");
                        }
                    }
                    _ => {}
                }
            }
        });
        let handle = ChannelMailboxHandle {
            sender,
            recovery_done: Arc::new(RecoveryDoneSignal::new()),
        };
        self.handles.insert(channel, handle.clone());
        GLOBAL_CHANNEL_MAILBOXES.insert(channel, handle);
        attempts
    }

    pub fn insert_unreachable_for_test(&self, channel_id: ChannelId) {
        let handle = closed_handle();
        self.handles.insert(channel_id, handle.clone());
        GLOBAL_CHANNEL_MAILBOXES.insert(channel_id, handle);
    }

    pub fn insert_snapshot_until_finish_for_test(
        &self,
        channel: ChannelId,
        snapshot: super::ChannelMailboxSnapshot,
    ) {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(message) = receiver.recv().await {
                match message {
                    super::ChannelMailboxMsg::Snapshot { reply } => {
                        let _ = reply.send(snapshot.clone());
                    }
                    super::ChannelMailboxMsg::FinishTurnIfMatches { reply, .. } => {
                        receiver.close();
                        drop(reply);
                        break;
                    }
                    _ => {}
                }
            }
        });
        let handle = ChannelMailboxHandle {
            sender,
            recovery_done: Arc::new(RecoveryDoneSignal::new()),
        };
        self.handles.insert(channel, handle.clone());
        GLOBAL_CHANNEL_MAILBOXES.insert(channel, handle);
    }

    /// An actor that keeps every request and answers none, so each read waits until it is cut.
    #[cfg(unix)]
    pub fn insert_silent_for_test(&self, channel_id: ChannelId) {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Some(msg) = receiver.recv().await {
                held.push(msg);
            }
        });
        let handle = ChannelMailboxHandle {
            sender,
            recovery_done: Arc::new(RecoveryDoneSignal::new()),
        };
        self.handles.insert(channel_id, handle.clone());
        GLOBAL_CHANNEL_MAILBOXES.insert(channel_id, handle);
    }

    pub fn insert_reply_dropping_for_test(&self, channel_id: ChannelId) {
        let handle = reply_dropping_handle();
        self.handles.insert(channel_id, handle.clone());
        GLOBAL_CHANNEL_MAILBOXES.insert(channel_id, handle);
    }
}

pub(super) fn reply_dropping_handle() -> ChannelMailboxHandle {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(msg) = receiver.recv().await {
            drop(msg);
        }
    });
    ChannelMailboxHandle {
        sender,
        recovery_done: Arc::new(RecoveryDoneSignal::new()),
    }
}
