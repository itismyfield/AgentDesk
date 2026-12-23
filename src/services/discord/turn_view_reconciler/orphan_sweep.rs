use super::*;

impl TurnViewReconciler {
    pub(in crate::services::discord) async fn clear_orphan_pending_tui_anchor(
        &self,
        shared: &SharedData,
        channel_id: ChannelId,
        message_id: MessageId,
        source: &'static str,
    ) -> bool {
        let target = TurnViewTarget::tui_direct_bot_anchor(channel_id, message_id);
        let target_lock = self.target_lock(target);
        let _guard = target_lock.lock().await;
        let current = self
            .targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, source));
        let Some(current) = current else {
            return false;
        };
        if current.applied != TurnViewState::Pending {
            self.targets.insert(target, current);
            return false;
        }
        let delivery = self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                TurnViewState::None,
                &current.identity,
                source,
            )
            .await;
        match delivery {
            TurnViewDelivery::Delivered | TurnViewDelivery::FailedPermanent => {
                self.discard_target_locked(target, source, &target_lock);
                true
            }
            TurnViewDelivery::Failed => {
                self.targets.insert(target, current);
                false
            }
        }
    }
}
