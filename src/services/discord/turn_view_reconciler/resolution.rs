#[cfg(any(unix, test))]
use super::store::PersistedReadError;
use super::*;

impl TurnViewReconciler {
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

        if desired.is_queue_marker()
            && self.recently_finalized_blocks_queued(target, owner.generation)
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
                    self.finalize_target_locked(
                        target,
                        current.owner.generation,
                        source,
                        &target_lock,
                    );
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
                        self.finalize_target_locked(
                            target,
                            current.owner.generation,
                            source,
                            &target_lock,
                        );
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
                    self.finalize_target_locked(
                        target,
                        current.owner.generation,
                        source,
                        &target_lock,
                    );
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
            let finalized_generation = owner.generation;
            let applied_target = Self::applied_target(owner, desired, resolved_identity, None);
            self.targets.insert(target, applied_target);
            self.finalize_target_locked(target, finalized_generation, source, &target_lock);
        } else {
            let applied_target =
                Self::applied_target(owner, desired, resolved_identity, start_attempt);
            self.targets.insert(target, applied_target.clone());
            self.persist_target(target, &applied_target, shared, source);
        }
        (TurnViewDelivery::Delivered, start_attempt)
    }
}

impl TurnViewReconciler {
    /// The pending owner of this message's own turn, read without changing anything.
    #[cfg(any(unix, test))]
    pub(super) async fn capture_pending(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        source: &'static str,
    ) -> Option<TurnViewCapturedPending> {
        let target_lock = self.target_lock(target);
        let current = {
            let _target_guard = target_lock.lock().await;
            self.current_target(shared, target, source)
        };
        drop(target_lock);
        if !self.targets.contains_key(&target) {
            self.prune_target_lock_if_idle(target);
        }
        let current = current.ok().flatten()?;
        (current.applied == TurnViewState::Pending
            && current.owner.turn_id == Self::message_turn_id(target))
        .then_some(TurnViewCapturedPending {
            owner_generation: current.owner.generation,
            start_attempt: current.start_attempt,
        })
    }

    /// Applies a terminal mark only while the target is still the expected execution's pending
    /// state. It never takes the cold path, so a target someone else cleared stays untouched.
    #[cfg(any(unix, test))]
    pub(super) async fn note_terminal_if_pending(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        expect: TurnViewTerminalExpect,
        mark: TurnViewTerminalMark,
        source: &'static str,
    ) -> TurnViewTerminalOutcome {
        if !reaction_lifecycle::is_real_discord_message_id(target.message_id) {
            return TurnViewTerminalOutcome::Absent;
        }
        let target_lock = self.target_lock(target);
        let outcome = {
            let _target_guard = target_lock.lock().await;
            self.terminal_if_pending_locked(shared, target, expect, mark, source, &target_lock)
                .await
        };
        drop(target_lock);
        if !self.targets.contains_key(&target) {
            self.prune_target_lock_if_idle(target);
        }
        outcome
    }

    #[cfg(any(unix, test))]
    fn message_turn_id(target: TurnViewTarget) -> String {
        TurnViewOwner::for_message(target.channel_id, target.message_id, 0).turn_id
    }

    #[cfg(any(unix, test))]
    fn current_target(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        source: &'static str,
    ) -> Result<Option<AppliedTarget>, PersistedReadError> {
        match self.targets.get(&target).map(|entry| entry.clone()) {
            Some(current) => Ok(Some(current)),
            None => self.read_persisted_target(target, shared, source),
        }
    }

    #[cfg(any(unix, test))]
    async fn terminal_if_pending_locked(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        expect: TurnViewTerminalExpect,
        mark: TurnViewTerminalMark,
        source: &'static str,
        target_lock: &Arc<tokio::sync::Mutex<()>>,
    ) -> TurnViewTerminalOutcome {
        let retry_after_delete_failure = |(path, error): (PathBuf, std::io::Error)| {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                source,
                "turn view guarded terminal kept for retry; persisted state delete failed"
            );
            TurnViewTerminalOutcome::RetryableFailure
        };
        let current = match self.current_target(shared, target, source) {
            Ok(Some(current)) => current,
            Ok(None) => return TurnViewTerminalOutcome::Absent,
            Err(error) => {
                tracing::warn!(
                    channel_id = target.channel_id.get(),
                    message = target.message_id.get(),
                    source,
                    error = ?error,
                    "turn view guarded terminal kept for retry; persisted state unreadable"
                );
                return TurnViewTerminalOutcome::RetryableFailure;
            }
        };
        if current.applied.terminal() {
            // A terminal state left in memory may still have its pending record on disk.
            return match Self::try_delete_persisted_target(target) {
                Ok(()) => {
                    self.finalize_target_locked(
                        target,
                        current.owner.generation,
                        source,
                        target_lock,
                    );
                    TurnViewTerminalOutcome::AlreadyTerminal
                }
                Err(failure) => retry_after_delete_failure(failure),
            };
        }
        let same_execution = match expect.captured {
            Some(captured) => {
                current.owner.generation == captured.owner_generation
                    && (captured.start_attempt.is_none()
                        || current.start_attempt.is_none()
                        || current.start_attempt == captured.start_attempt)
            }
            // A head queued before a restart keeps its queued generation as the owner.
            None => current.owner.generation <= expect.episode_generation,
        };
        if current.applied != TurnViewState::Pending
            || current.owner.turn_id != Self::message_turn_id(target)
            || !same_execution
        {
            tracing::warn!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                source,
                current_state = ?current.applied,
                current_generation = current.owner.generation,
                current_turn_id = %current.owner.turn_id,
                current_start_attempt = current.start_attempt.map(TurnStartAttempt::get),
                episode_generation = expect.episode_generation,
                captured = ?expect.captured,
                "turn view guarded terminal refused; the target belongs to another execution"
            );
            return TurnViewTerminalOutcome::ForeignAttempt;
        }
        let desired = mark.state();
        match self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                desired,
                &current.identity,
                source,
            )
            .await
        {
            TurnViewDelivery::Delivered => {}
            TurnViewDelivery::Failed => return TurnViewTerminalOutcome::RetryableFailure,
            // The message is gone, so nothing is left to mark.
            TurnViewDelivery::FailedPermanent => {
                return match Self::try_delete_persisted_target(target) {
                    Ok(()) => {
                        self.discard_target_locked(target, source, target_lock);
                        TurnViewTerminalOutcome::Absent
                    }
                    Err(failure) => retry_after_delete_failure(failure),
                };
            }
        }
        // The target stays pending until its record is gone, so a retry repeats this application.
        if let Err(failure) = Self::try_delete_persisted_target(target) {
            return retry_after_delete_failure(failure);
        }
        let generation = current.owner.generation;
        self.targets.insert(
            target,
            Self::applied_target(current.owner, desired, current.identity, None),
        );
        self.finalize_target_locked(target, generation, source, target_lock);
        TurnViewTerminalOutcome::Applied
    }
}
