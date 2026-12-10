//! The writer's side of its re-post hook: one turn per poll, and a wake for events outside it.

use super::*;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    /// One re-post turn, after this poll's owed pieces; nothing without a turn or once stopped.
    pub(crate) async fn repost_turn(&mut self) {
        if !self.suspension.is_empty() || self.is_stopped() {
            return;
        }
        let Some(mut hook) = self.repost.take() else {
            return;
        };
        hook.turn(self).await;
        self.repost = Some(hook);
    }

    /// An event the hook cannot see in its own inputs: its next turn reads PostgreSQL again.
    pub(crate) fn wake_repost(&mut self) {
        if let Some(hook) = self.repost.as_mut() {
            hook.wake();
        }
    }

    /// Whether the hook settled idle with no open piece or ledger frontier move since.
    pub(crate) fn repost_idle(&self) -> bool {
        let ledger = self.store.ledger();
        ledger.unresolved().is_none()
            && self
                .repost
                .as_ref()
                .is_some_and(|hook| hook.is_idle(ledger.next_serial()))
    }
}
