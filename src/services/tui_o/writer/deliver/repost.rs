use super::*;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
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

    pub(crate) fn wake_repost(&mut self) {
        if let Some(hook) = self.repost.as_mut() {
            hook.wake();
        }
    }
}
