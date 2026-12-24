//! Reconciles the idle acceptance reaction until a start takes ownership of it.
use super::apply::display_result;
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
            let guard = crate::logging::intake_stage::lock_wait_for(
                target.message_id.get(),
                "reaction_target_lock",
                lock.lock(),
            )
            .await;
            let generation = shared.restart.current_generation;
            if self.targets.contains_key(&target)
                || self.recently_finalized_state(target, generation).is_some()
                || self.load_persisted_target(target, shared, source).is_some()
            {
                display_result(target, TurnViewState::Pending, "already_tracked");
                return false;
            }
            let Some(identity) =
                self.resolve_identity(shared, target.kind, TurnViewIdentity::IntakeShared, source)
            else {
                display_result(target, TurnViewState::Pending, "identity_unavailable");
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
            drop(guard);
            true
        })
        .await;
        if !noted && !self.targets.contains_key(&target) {
            self.prune_target_lock_if_idle(target);
        }
        noted
    }

    /// Returns persisted early inputs for this queue namespace, optionally scoped to a channel.
    pub(in crate::services::discord) fn persisted_accept_pending(
        &self,
        shared: &SharedData,
        channel: Option<ChannelId>,
    ) -> Vec<TurnViewTarget> {
        let Some(root) = runtime_store::discord_turn_view_reconciler_root() else {
            return Vec::new();
        };
        let dir = root.join(TurnViewTargetKind::IntakeUserMessage.as_str());
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let prefix = channel.map(|channel| format!("{}-", channel.get()));
        entries
            .flatten()
            .filter_map(|entry| {
                let file = entry.file_name();
                let file = file.to_str()?;
                let (channel, message) = file.strip_suffix(".json")?.split_once('-')?;
                if prefix
                    .as_ref()
                    .is_some_and(|prefix| !file.starts_with(prefix.as_str()))
                {
                    return None;
                }
                let channel: u64 = channel.parse().ok()?;
                let message: u64 = message.parse().ok()?;
                let text = fs::read_to_string(entry.path()).ok()?;
                let record = serde_json::from_str::<PersistedTargetState>(&text).ok()?;
                let matches = channel != 0
                    && message != 0
                    && record.channel_id == channel
                    && record.message_id == message
                    && record.provider == shared.provider.as_str()
                    && record.token_hash.as_deref() == Some(shared.token_hash.as_str())
                    && record.applied == TurnViewState::Pending.as_str()
                    && record.accept_attempt_id.is_some()
                    && record.accept_attempt_id == record.start_attempt_id;
                matches.then(|| {
                    TurnViewTarget::intake_user_message(
                        ChannelId::new(channel),
                        MessageId::new(message),
                    )
                })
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
            // The PUT can hold the target lock before an early view exists in memory or on disk.
            let lock = self.existing_target_lock(target).or_else(|| {
                let recorded = self.targets.get(&target).map(|view| view.early_accept);
                recorded
                    .unwrap_or_else(|| {
                        Self::persisted_target_path(target).is_some_and(|path| path.is_file())
                    })
                    .then(|| self.target_lock(target))
            });
            let Some(lock) = lock else {
                return;
            };
            let done = crate::logging::intake_stage::after(async {
                let _guard = lock.lock().await;
                self.settle_early_locked(shared, target, &desired, source, &lock)
                    .await
            })
            .await;
            drop(lock);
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

    pub(in crate::services::discord) async fn clear_told(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
    ) {
        const SOURCE: &str = "retained_notice_told";
        if let Some(view) = self.current_view(shared, target, SOURCE) {
            let identity = TurnViewIdentity::IntakeShared;
            self.note_turn_cleared(shared, target, view.owner, identity, SOURCE)
                .await;
        }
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
        let current = self.current_view(shared, target, source);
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
