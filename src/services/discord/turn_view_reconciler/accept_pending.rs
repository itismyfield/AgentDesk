//! Reconciles the idle acceptance reaction until a start takes ownership of it.
use super::*;

impl TurnViewReconciler {
    pub(in crate::services::discord) async fn note_accept_pending(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        source: &'static str,
    ) -> bool {
        let noted = crate::logging::intake_stage::after(async {
            let lock = self.target_lock(target);
            let _guard = lock.lock().await;
            let generation = shared.restart.current_generation;
            if self.targets.contains_key(&target)
                || self.recently_finalized_state(target, generation).is_some()
                || self.load_persisted_target(target, shared, source).is_some()
            {
                return false;
            }
            let Some(identity) =
                self.resolve_identity(shared, target.kind, TurnViewIdentity::IntakeShared, source)
            else {
                return false;
            };
            let delivery = self
                .apply_diff(
                    shared,
                    target,
                    TurnViewState::None,
                    TurnViewState::Pending,
                    &identity,
                    source,
                )
                .await;
            if !delivery.delivered() {
                return false;
            }
            let owner =
                TurnViewOwner::for_message(target.channel_id, target.message_id, generation);
            let mut applied = Self::applied_target(
                owner,
                TurnViewState::Pending,
                identity,
                Some(self.mint_start_attempt()),
            );
            applied.early_accept = true;
            self.persist_target(target, &applied, shared, source);
            self.targets.insert(target, applied);
            true
        })
        .await;
        if !noted && !self.targets.contains_key(&target) {
            self.prune_target_lock_if_idle(target);
        }
        noted
    }

    /// Returns persisted early inputs in this channel for owner recovery.
    pub(in crate::services::discord) fn persisted_accept_pending(
        &self,
        shared: &SharedData,
        channel: ChannelId,
    ) -> Vec<MessageId> {
        let Some(root) = runtime_store::discord_turn_view_reconciler_root() else {
            return Vec::new();
        };
        let dir = root.join(TurnViewTargetKind::IntakeUserMessage.as_str());
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let prefix = format!("{}-", channel.get());
        entries
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .filter_map(|entry| {
                let text = fs::read_to_string(entry.path()).ok()?;
                let record = serde_json::from_str::<PersistedTargetState>(&text).ok()?;
                let matches = record.channel_id == channel.get()
                    && record.provider == shared.provider.as_str()
                    && record.applied == TurnViewState::Pending.as_str()
                    && record.accept_attempt_id.is_some()
                    && record.accept_attempt_id == record.start_attempt_id;
                (matches && record.message_id != 0).then(|| MessageId::new(record.message_id))
            })
            .collect()
    }

    /// Resolves an untaken early reaction under its target lock. Each retry rechecks custody.
    pub(in crate::services::discord) async fn settle_accept_pending<F, Q>(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        desired: F,
        source: &'static str,
    ) where
        F: Fn() -> Q,
        Q: std::future::Future<Output = Option<TurnViewState>>,
    {
        const BACKOFF: time::Duration = time::Duration::from_millis(250);
        for attempt in 0..3 {
            // A cancellation can pass while the REST add is in flight. Ingress rechecks custody.
            let recorded = self.targets.get(&target).map(|view| view.early_accept);
            if !recorded.unwrap_or_else(|| {
                Self::persisted_target_path(target).is_some_and(|path| path.is_file())
            }) {
                return;
            }
            let done = {
                let lock = self.target_lock(target);
                let _guard = lock.lock().await;
                self.settle_early_locked(shared, target, &desired, source, &lock)
                    .await
            };
            if !self.targets.contains_key(&target) {
                self.prune_target_lock_if_idle(target);
            }
            if done {
                return;
            }
            if attempt < 2 {
                tokio::time::sleep(BACKOFF * (attempt + 1)).await;
            }
        }
        tracing::warn!(
            channel_id = target.channel_id.get(),
            message = target.message_id.get(),
            source,
            "early acceptance reaction still needs settlement"
        );
    }

    async fn settle_early_locked<F, Q>(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        desired: &F,
        source: &'static str,
        lock: &Arc<tokio::sync::Mutex<()>>,
    ) -> bool
    where
        F: Fn() -> Q,
        Q: std::future::Future<Output = Option<TurnViewState>>,
    {
        let current = self
            .targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, source));
        let Some(view) = current.filter(|view| view.early_accept) else {
            return true;
        };
        let Some(state) = desired().await else {
            return true;
        };
        let delivery = self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                state,
                &view.identity,
                source,
            )
            .await;
        match delivery {
            TurnViewDelivery::Failed => return false,
            TurnViewDelivery::Delivered if state == TurnViewState::Queued => {
                let queued = Self::applied_target(view.owner, state, view.identity, None);
                self.persist_target(target, &queued, shared, source);
                self.targets.insert(target, queued);
            }
            _ => self.discard_target_locked(target, source, lock),
        }
        true
    }
}
