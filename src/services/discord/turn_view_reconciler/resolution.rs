use super::{api::RECOVERED_COMPLETION, *};

impl TurnViewReconciler {
    pub(super) async fn finish_recovered_completion(
        &self,
        shared: &SharedData,
        view: &CompletionView,
    ) -> CompletionViewResult {
        use CompletionViewResult::{AlreadyApplied, Applied, Gone, Retry, Superseded};
        let target = view.target();
        let owner = view.owner();
        let lock = self.target_lock(target);
        let guard = lock.lock().await;
        let recorded = match Self::read_completion_target(target) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(channel_id = target.channel_id.get(), %error, "completion reaction owner unreadable");
                return Retry;
            }
        };
        let live = self.targets.get(&target).map(|entry| entry.clone());
        if let Some(current) = live.as_ref() {
            if current.owner != owner
                || current.identity.token_hash.as_deref() != Some(view.token_hash.as_str())
                || (current.applied == TurnViewState::Pending
                    && current.start_attempt != Some(view.attempt))
            {
                return Superseded;
            }
            if current.applied == TurnViewState::Completed {
                return AlreadyApplied;
            }
            if current.applied != TurnViewState::Pending {
                return Superseded;
            }
        }
        if let Some(record) = recorded.as_ref() {
            if !view.matches_record(record, shared.provider.as_str()) {
                return Superseded;
            }
        } else if self.recently_finalized_state(target, owner.generation)
            == Some(TurnViewState::Completed)
        {
            drop(guard);
            drop(lock);
            self.prune_target_lock_if_idle(target);
            return AlreadyApplied;
        }

        let Some(http) = Self::completion_http(shared, &view.token_hash) else {
            return Retry;
        };
        if recorded.is_none() {
            let result = Self::probe_completion_view(&http, target).await;
            drop(guard);
            drop(lock);
            self.prune_target_lock_if_idle(target);
            return result;
        }

        let identity = ResolvedIdentity {
            label: target.kind.identity_label().into(),
            token_hash: Some(view.token_hash.clone()),
            #[cfg(not(any(test, feature = "test-support")))]
            http: http.clone(),
        };
        let delivery = self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                TurnViewState::Completed,
                &identity,
                RECOVERED_COMPLETION,
            )
            .await;
        let result = match delivery {
            TurnViewDelivery::Delivered => Applied,
            TurnViewDelivery::FailedPermanent => Self::probe_completion_view(&http, target).await,
            TurnViewDelivery::Failed => Retry,
        };
        if matches!(result, Applied | AlreadyApplied | Gone) {
            match Self::delete_matching_completion_view(view, shared.provider.as_str()) {
                Ok(true) => {}
                Ok(false) => return Superseded,
                Err(error) => {
                    tracing::warn!(channel_id = target.channel_id.get(), %error, "completion reaction receipt awaits exact target retirement");
                    return Retry;
                }
            }
            if result != Gone {
                let finished =
                    Self::applied_target(owner, TurnViewState::Completed, identity, None);
                self.remember_finalized(target, &finished);
            }
            self.release_target_locked(target, &lock, true);
        }
        result
    }

    pub(super) async fn note_state(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        desired: TurnViewState,
        source: &'static str,
    ) -> bool {
        self.note_state_delivery(shared, target, owner, identity, desired, source)
            .await
            .delivered()
    }

    pub(super) async fn note_state_delivery(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        desired: TurnViewState,
        source: &'static str,
    ) -> TurnViewDelivery {
        let (delivery, _) = self
            .note_state_delivery_with_attempt(shared, target, owner, identity, desired, source)
            .await;
        delivery
    }

    pub(super) async fn note_state_delivery_with_attempt(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        desired: TurnViewState,
        source: &'static str,
    ) -> (TurnViewDelivery, Option<TurnStartAttempt>) {
        self.note_state_delivery_with_clear_attempt_guard(
            shared, target, owner, identity, desired, None, source,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn note_state_delivery_with_clear_attempt_guard(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        desired: TurnViewState,
        clear_start_attempt: Option<TurnStartAttempt>,
        source: &'static str,
    ) -> (TurnViewDelivery, Option<TurnStartAttempt>) {
        let start_attempt = self.start_attempt_for(desired);
        if !reaction_lifecycle::is_real_discord_message_id(target.message_id) {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                desired = ?desired,
                source,
                "turn view reaction skipped for non-Discord/synthetic message id"
            );
            return (TurnViewDelivery::Delivered, None);
        }

        let target_lock = self.target_lock(target);
        let _target_guard = target_lock.lock().await;

        if desired.is_queue_marker()
            && target.kind == TurnViewTargetKind::IntakeUserMessage
            && super::super::inject_disposition::terminal(
                Some(&shared.provider),
                target.message_id,
                time::Instant::now(),
            ) == Some(super::super::inject_disposition::InjectionOutcome::Observed)
        {
            return (TurnViewDelivery::Delivered, None);
        }

        let finalized = self.recently_finalized_state(target, owner.generation);
        if desired.is_queue_marker()
            && finalized.is_some()
            && !queue_repair::allows(shared, target, None, source).await
        {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                source,
                queued_generation = owner.generation,
                "turn view queued notification ignored for recently finalized generation"
            );
            return (TurnViewDelivery::Delivered, None);
        }

        let current = self
            .targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, source));
        // A successful human input has one final view. Completion reports and delayed
        // cleanup can arrive after the original live view was evicted.
        if target.kind == TurnViewTargetKind::IntakeUserMessage {
            if let Some(current) = current.as_ref()
                && current.applied == TurnViewState::Completed
                && owner.generation <= current.owner.generation
            {
                self.finalize_target_locked(target, current, source, &target_lock);
                return (TurnViewDelivery::Delivered, None);
            }
            if current.is_none() && finalized == Some(TurnViewState::Completed) {
                drop(_target_guard);
                drop(target_lock);
                self.prune_target_lock_if_idle(target);
                return (TurnViewDelivery::Delivered, None);
            }
        }
        if let Some(current) = current.as_ref() {
            if desired == TurnViewState::None
                && clear_start_attempt.is_none()
                && !current.legacy_queue_reactions.is_empty()
            {
                let delivery = self
                    .remove_legacy_queue_reactions(
                        shared,
                        target,
                        &current.legacy_queue_reactions,
                        &current.identity,
                        source,
                    )
                    .await;
                if delivery.delivered() || matches!(delivery, TurnViewDelivery::FailedPermanent) {
                    self.discard_target_locked(target, source, &target_lock);
                }
                return (delivery, None);
            }
            if desired == TurnViewState::None
                && let Some(clear_start_attempt) = clear_start_attempt
                && (current.owner != owner
                    || current.applied != TurnViewState::Pending
                    || current.start_attempt != Some(clear_start_attempt))
            {
                tracing::debug!(
                    channel_id = target.channel_id.get(),
                    message = target.message_id.get(),
                    target_kind = ?target.kind,
                    source,
                    current_state = ?current.applied,
                    current_generation = current.owner.generation,
                    current_turn_id = %current.owner.turn_id,
                    current_start_attempt = current.start_attempt.map(TurnStartAttempt::get),
                    clear_generation = owner.generation,
                    clear_turn_id = %owner.turn_id,
                    clear_start_attempt = clear_start_attempt.get(),
                    "turn view attempt-scoped clear ignored because current state is not the matching pending start attempt"
                );
                self.targets.insert(target, current.clone());
                return (TurnViewDelivery::Delivered, None);
            }
            if current.owner == owner
                && desired.is_queue_marker()
                && current.applied.started_or_terminal()
                && !queue_repair::allows(shared, target, Some(current.applied), source).await
            {
                tracing::debug!(
                    channel_id = target.channel_id.get(),
                    message = target.message_id.get(),
                    target_kind = ?target.kind,
                    source,
                    current_state = ?current.applied,
                    "turn view queued notification ignored after target already started"
                );
                if current.applied.terminal() {
                    self.finalize_target_locked(target, current, source, &target_lock);
                } else {
                    self.targets.insert(target, current.clone());
                }
                return (TurnViewDelivery::Delivered, None);
            }
            if current.owner != owner {
                if desired == TurnViewState::Pending
                    && current.applied == TurnViewState::Queued
                    && current.owner.turn_id == owner.turn_id
                {
                    // Restart generation handoff: the same queued message may
                    // be promoted by a fresh dcserver generation. This remains
                    // monotonic (`Queued` -> `Pending`) and preserves the
                    // original reaction identity for the mailbox removal.
                } else if desired == TurnViewState::Pending || desired.is_queue_marker() {
                    if current.applied == desired {
                        let transferred = Self::applied_target(
                            owner,
                            current.applied,
                            current.identity.clone(),
                            start_attempt,
                        );
                        self.targets.insert(target, transferred.clone());
                        self.persist_target(target, &transferred, shared, source);
                        return (TurnViewDelivery::Delivered, transferred.start_attempt);
                    }
                } else {
                    tracing::debug!(
                        channel_id = target.channel_id.get(),
                        message = target.message_id.get(),
                        target_kind = ?target.kind,
                        desired = ?desired,
                        source,
                        current_generation = current.owner.generation,
                        current_turn_id = %current.owner.turn_id,
                        stale_generation = owner.generation,
                        stale_turn_id = %owner.turn_id,
                        "turn view reaction notification ignored for stale owner"
                    );
                    if current.applied.terminal() {
                        self.finalize_target_locked(target, current, source, &target_lock);
                    }
                    return (TurnViewDelivery::Delivered, None);
                }
            }
            if current.applied == desired {
                if desired == TurnViewState::Pending {
                    let attempt = self.update_matching_pending_attempt(
                        shared,
                        target,
                        owner,
                        current,
                        start_attempt,
                        source,
                    );
                    return (TurnViewDelivery::Delivered, attempt);
                }
                self.targets.insert(target, current.clone());
                if desired.terminal() {
                    self.finalize_target_locked(target, current, source, &target_lock);
                }
                return (TurnViewDelivery::Delivered, None);
            }
        }

        let resolved_identity = match current.as_ref() {
            Some(current) => current.identity.clone(),
            None => match self.resolve_identity(shared, target.kind, identity, source) {
                Some(identity) => identity,
                None => return (TurnViewDelivery::Failed, None),
            },
        };

        if current.is_none() && desired == TurnViewState::None {
            let delivery = self
                .apply_unknown_clear(shared, target, &resolved_identity, source)
                .await;
            if delivery.delivered() {
                self.discard_target_locked(target, source, &target_lock);
            }
            return (delivery, None);
        }

        let applied = current
            .as_ref()
            .map(|entry| entry.applied)
            .unwrap_or_else(|| {
                if desired.terminal() {
                    TurnViewState::Pending
                } else {
                    TurnViewState::None
                }
            });

        let delivery = self
            .apply_diff_or_cold_terminal(
                shared,
                target,
                applied,
                desired,
                current.is_none(),
                current
                    .as_ref()
                    .map(|entry| entry.legacy_queue_reactions.as_slice())
                    .unwrap_or_default(),
                &resolved_identity,
                source,
            )
            .await;
        if !delivery.delivered() {
            if matches!(delivery, TurnViewDelivery::FailedPermanent) {
                self.discard_target_locked(target, source, &target_lock);
            }
            return (delivery, None);
        }
        if desired == TurnViewState::None {
            self.discard_target_locked(target, source, &target_lock);
        } else if desired.terminal() {
            let applied_target = Self::applied_target(owner, desired, resolved_identity, None);
            self.targets.insert(target, applied_target.clone());
            self.finalize_target_locked(target, &applied_target, source, &target_lock);
        } else {
            let applied_target =
                Self::applied_target(owner, desired, resolved_identity, start_attempt);
            self.targets.insert(target, applied_target.clone());
            self.persist_target(target, &applied_target, shared, source);
        }
        (TurnViewDelivery::Delivered, start_attempt)
    }
}
