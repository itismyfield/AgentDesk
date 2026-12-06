//! Test mailbox actors: ones that answer nothing or only what a test asks for, and a barrier in
//! front of a live actor that answers the first Snapshot and then waits until released.

use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use dashmap::DashMap;
use poise::serenity_prelude::ChannelId;
use tokio::sync::mpsc;
#[cfg(unix)]
use tokio::sync::oneshot;

#[cfg(unix)]
use super::ChannelMailboxMsg;
use super::test_support::{closed_handle, make_intervention};
use super::{
    ChannelMailboxHandle, ChannelMailboxRegistry, GLOBAL_CHANNEL_MAILBOXES, RecoveryDoneSignal,
};

/// How long a test waits for a barrier signal before it fails instead of hanging.
#[cfg(unix)]
const SIGNAL_WAIT: Duration = Duration::from_secs(6);

/// The installed barrier. Dropping it ends the test actor and puts the live actor back.
#[cfg(unix)]
pub struct HealthBarrier {
    handles: Arc<DashMap<ChannelId, ChannelMailboxHandle>>,
    channel: ChannelId,
    actor: ChannelMailboxHandle,
    front: ChannelMailboxHandle,
    received: Option<oneshot::Receiver<()>>,
    answered: Option<oneshot::Receiver<()>>,
    release: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl ChannelMailboxRegistry {
    /// Puts a barrier in front of `channel`'s live actor; it must be called inside a runtime.
    pub fn install_health_barrier_for_test(&self, channel: ChannelId) -> HealthBarrier {
        self.install_snapshot_barrier(channel, false)
    }

    /// Holds the first snapshot request before forwarding it to the live actor.
    pub fn hold_health_snapshot_for_test(&self, channel: ChannelId) -> HealthBarrier {
        self.install_snapshot_barrier(channel, true)
    }

    fn install_snapshot_barrier(&self, channel: ChannelId, hold_first: bool) -> HealthBarrier {
        let actor = self
            .peek(channel)
            .expect("a live actor to put the barrier in front of");
        let (received_tx, received) = oneshot::channel();
        let (answered_tx, answered) = oneshot::channel();
        let (release, released) = oneshot::channel::<()>();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let live = actor.clone();
        let task = tokio::spawn(async move {
            let mut released = Some(released);
            let (mut received_tx, mut answered_tx) = (Some(received_tx), Some(answered_tx));
            while let Some(msg) = receiver.recv().await {
                let ChannelMailboxMsg::Snapshot { reply } = msg else {
                    let _ = live.sender.send(msg);
                    continue;
                };
                if let Some(received_tx) = received_tx.take() {
                    let _ = received_tx.send(());
                    if hold_first && let Some(released) = released.take() {
                        let _ = released.await;
                    }
                }
                if let Ok(snapshot) = live.try_snapshot().await {
                    let _ = reply.send(snapshot);
                }
                if let Some(answered_tx) = answered_tx.take() {
                    let _ = answered_tx.send(());
                    // Only the permit moves the actor on; a dropped permit also releases it.
                    if let Some(released) = released.take() {
                        let _ = released.await;
                    }
                    break;
                }
            }
            while let Some(msg) = receiver.recv().await {
                let _ = live.sender.send(msg);
            }
        });
        let front = ChannelMailboxHandle {
            sender,
            recovery_done: actor.recovery_done.clone(),
        };
        self.handles.insert(channel, front.clone());
        GLOBAL_CHANNEL_MAILBOXES.insert(channel, front.clone());
        HealthBarrier {
            handles: self.handles.clone(),
            channel,
            actor,
            front,
            received: Some(received),
            answered: Some(answered),
            release: Some(release),
            task,
        }
    }
}

#[cfg(unix)]
impl HealthBarrier {
    /// The live actor itself, which the barrier does not hold.
    pub fn actor(&self) -> &ChannelMailboxHandle {
        &self.actor
    }

    /// Waits until the first Snapshot has reached the test actor, before the live actor sees it.
    pub async fn first_received(&mut self) {
        wait_for(self.received.take(), "the first Snapshot's arrival").await;
    }

    /// Waits until the test actor has answered its first Snapshot and stopped reading.
    pub async fn first_answered(&mut self) {
        wait_for(self.answered.take(), "its first answer").await;
    }

    /// Lets the test actor read again; every later message goes straight to the live actor.
    pub fn release(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

/// Fails the test when `signal` does not come within `SIGNAL_WAIT`.
#[cfg(unix)]
async fn wait_for(signal: Option<oneshot::Receiver<()>>, what: &str) {
    let signal = signal.unwrap_or_else(|| panic!("{what} awaited twice"));
    match tokio::time::timeout(SIGNAL_WAIT, signal).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => panic!("the test actor ended before {what}"),
        Err(_) => panic!("the test actor gave no signal of {what} within {SIGNAL_WAIT:?}"),
    }
}

#[cfg(unix)]
impl Drop for HealthBarrier {
    fn drop(&mut self) {
        self.release();
        self.task.abort();
        let restore = |slot: &mut ChannelMailboxHandle| {
            if slot.same_actor(&self.front) {
                *slot = self.actor.clone();
            }
        };
        if let Some(mut slot) = self.handles.get_mut(&self.channel) {
            restore(&mut slot);
        }
        if let Some(mut slot) = GLOBAL_CHANNEL_MAILBOXES.get_mut(&self.channel) {
            restore(&mut slot);
        }
    }
}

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
