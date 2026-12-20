use super::apply::display_result;
use super::*;

pub(super) const CLASSIFIER_ABORT_SOURCE: &str = "native_classifier_abort";

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum ClassifierView {
    Pending(TurnStartAttempt),
    Queued,
    QueuedMerged,
    QueuedReconcile,
}

impl TurnViewReconciler {
    #[cfg(unix)]
    pub(in crate::services::discord) async fn capture_classifier_view(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        (pending, queued): (u64, u64),
    ) -> Result<Option<serde_json::Value>, String> {
        let lock = self.target_lock(target);
        let guard = lock.lock().await;
        let result = self.read_classifier_view(shared, target, (pending, queued));
        drop(guard);
        drop(lock);
        self.prune_target_lock_if_idle(target);
        result?
            .map(|(_, pin)| serde_json::to_value(pin).map_err(|error| error.to_string()))
            .transpose()
    }

    #[cfg(unix)]
    fn read_classifier_view(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        (pending, queued): (u64, u64),
    ) -> Result<Option<(AppliedTarget, ClassifierView)>, String> {
        if target.kind != TurnViewTargetKind::IntakeUserMessage
            || !reaction_lifecycle::is_real_discord_message_id(target.message_id)
        {
            return Ok(None);
        }
        let Some(current) = self.classifier_view(shared, target) else {
            let path =
                Self::persisted_target_path(target).ok_or("classifier view path unavailable")?;
            return match std::fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                _ => Err("classifier view unreadable".into()),
            };
        };
        if current.identity.token_hash.as_deref() != Some(shared.token_hash.as_str()) {
            return Ok(None);
        }
        let owns = |generation| {
            current.owner
                == TurnViewOwner::for_message(target.channel_id, target.message_id, generation)
        };
        let pin = if current.applied == TurnViewState::Pending && owns(pending) {
            current.start_attempt.map(ClassifierView::Pending)
        } else if owns(queued) {
            match current.applied {
                TurnViewState::Queued => Some(ClassifierView::Queued),
                TurnViewState::QueuedMerged => Some(ClassifierView::QueuedMerged),
                TurnViewState::QueuedReconcile => Some(ClassifierView::QueuedReconcile),
                _ => None,
            }
        } else {
            None
        };
        Ok(pin.map(|pin| (current, pin)))
    }

    #[cfg(unix)]
    pub(in crate::services::discord) async fn close_classifier_view(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        generations: (u64, u64),
        expected: serde_json::Value,
    ) -> Result<(), String> {
        let expected = serde_json::from_value::<ClassifierView>(expected)
            .map_err(|error| error.to_string())?;
        let lock = self.target_lock(target);
        let guard = lock.lock().await;
        let result = async {
            let Some((view, pin)) = self.read_classifier_view(shared, target, generations)? else {
                return Ok(());
            };
            if pin != expected {
                return Ok(());
            }
            let delivery =
                if view.applied.is_queue_marker() && !view.legacy_queue_reactions.is_empty() {
                    self.remove_legacy_queue_reactions(
                        shared,
                        target,
                        &view.legacy_queue_reactions,
                        &view.identity,
                        CLASSIFIER_ABORT_SOURCE,
                    )
                    .await
                } else {
                    self.apply_diff_or_cold_terminal(
                        shared,
                        target,
                        view.applied,
                        TurnViewState::None,
                        false,
                        &view.legacy_queue_reactions,
                        &view.identity,
                        CLASSIFIER_ABORT_SOURCE,
                    )
                    .await
                };
            if delivery == TurnViewDelivery::Failed {
                return Err("native classifier waiting view not settled".into());
            }
            self.discard_target_locked(target, CLASSIFIER_ABORT_SOURCE, &lock);
            Ok(())
        }
        .await;
        drop(guard);
        drop(lock);
        self.prune_target_lock_if_idle(target);
        result
    }

    fn classifier_view(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
    ) -> Option<AppliedTarget> {
        self.targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, CLASSIFIER_ABORT_SOURCE))
    }

    pub(super) fn classifier_abort_view_locked(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: &TurnViewOwner,
        attempt: TurnStartAttempt,
    ) -> Option<AppliedTarget> {
        self.classifier_view(shared, target).filter(|view| {
            view.owner == *owner
                && view.applied == TurnViewState::Pending
                && view.start_attempt == Some(attempt)
                && view.classifier_abort_attempt == Some(attempt)
                && view.identity.token_hash.as_deref() == Some(shared.token_hash.as_str())
        })
    }

    pub(super) async fn clear_classifier_abort_locked(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        view: &AppliedTarget,
        lock: &Arc<tokio::sync::Mutex<()>>,
    ) -> TurnViewDelivery {
        let delivery = self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                TurnViewState::None,
                &view.identity,
                CLASSIFIER_ABORT_SOURCE,
            )
            .await;
        if delivery != TurnViewDelivery::Failed {
            self.discard_target_locked(target, CLASSIFIER_ABORT_SOURCE, lock);
        }
        delivery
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
        let effect =
            self.note_state_delivery_with_attempt(shared, target, owner, identity, desired, source);
        let observe = target.kind == TurnViewTargetKind::IntakeUserMessage
            && (desired == TurnViewState::Pending || desired.is_queue_marker());
        let (delivery, _) = crate::logging::intake_stage::after_if(observe, effect).await;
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
        let intake_message = if target.kind == TurnViewTargetKind::IntakeUserMessage
            && (desired == TurnViewState::Pending || desired.is_queue_marker())
        {
            target.message_id.get()
        } else {
            0
        };
        let target_guard = crate::logging::intake_stage::lock_wait_for(
            intake_message,
            "reaction_target_lock",
            target_lock.lock(),
        )
        .await;

        if desired.is_queue_marker()
            && target.kind == TurnViewTargetKind::IntakeUserMessage
            && super::super::inject_disposition::terminal(
                Some(&shared.provider),
                target.message_id,
                time::Instant::now(),
            ) == Some(super::super::inject_disposition::InjectionOutcome::Observed)
        {
            display_result(target, desired, "already_injected");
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
            display_result(target, desired, "already_finalized");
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
                && owner.generation <= current.owner.generation
                && (current.applied == TurnViewState::Completed
                    || current.applied == TurnViewState::Joined
                        && desired == TurnViewState::Pending)
            {
                self.finalize_target_locked(target, current, source, &target_lock);
                display_result(target, desired, "already_finalized");
                return (TurnViewDelivery::Delivered, None);
            }
            if current.is_none() && finalized == Some(TurnViewState::Completed)
                || desired == TurnViewState::Pending && finalized == Some(TurnViewState::Joined)
            {
                drop(target_guard);
                drop(target_lock);
                self.prune_target_lock_if_idle(target);
                display_result(target, desired, "already_finalized");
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
                display_result(target, desired, "already_started");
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
                        display_result(target, desired, "already_visible");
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
                    display_result(target, desired, "stale_owner");
                    return (TurnViewDelivery::Delivered, None);
                }
            }
            if current.applied == desired {
                display_result(target, desired, "already_visible");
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
                None => {
                    display_result(target, desired, "identity_unavailable");
                    return (TurnViewDelivery::Failed, None);
                }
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
