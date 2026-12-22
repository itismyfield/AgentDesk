use super::*;

impl TurnViewReconciler {
    /// Remove an orphaned `⏳` from a pending `tui_direct_bot_anchor`, then
    /// delete the persisted target. The removal resolves the PERSISTED bot
    /// identity (`token_hash`, #4049) so the same `@me` that added the `⏳`
    /// removes it (add≡remove, #3164). Fail-open: a transient delivery failure
    /// keeps the record; a permanently-gone message terminates it. Returns `true` iff this call resolved the orphan.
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
            // Another completion already resolved this anchor.
            return false;
        };
        if current.applied != TurnViewState::Pending {
            // A terminal / queue-marker state is owned by the live lifecycle;
            // this only ever removes a stranded `⏳`.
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
                // Transient (5xx / rate-limit / transport): keep the record.
                self.targets.insert(target, current);
                false
            }
        }
    }
}
