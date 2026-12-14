use super::*;

impl TurnViewReconciler {
    pub(super) async fn probe_completion_view(
        http: &serenity::Http,
        target: TurnViewTarget,
    ) -> CompletionViewResult {
        use CompletionViewResult::{AlreadyApplied, Gone, Retry};
        match http.get_message(target.channel_id, target.message_id).await {
            Ok(message) => {
                let own = |emoji: &str| {
                    message.reactions.iter().any(|record| {
                    record.me
                        && matches!(&record.reaction_type, serenity::ReactionType::Unicode(value) if value == emoji)
                })
                };
                if own("✅") && !own("⏳") {
                    AlreadyApplied
                } else {
                    Retry
                }
            }
            Err(serenity::Error::Http(error))
                if error
                    .status_code()
                    .is_some_and(|status| matches!(status.as_u16(), 404 | 410)) =>
            {
                Gone
            }
            Err(_) => Retry,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn apply_diff_or_cold_terminal(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        applied: TurnViewState,
        desired: TurnViewState,
        cold: bool,
        legacy_queue_reactions: &[char],
        identity: &ResolvedIdentity,
        source: &'static str,
    ) -> TurnViewDelivery {
        if cold && desired.terminal() {
            let mut delivery = self
                .apply_unknown_clear(shared, target, identity, source)
                .await;
            if !matches!(delivery, TurnViewDelivery::FailedPermanent) {
                delivery = delivery.merge(
                    self.apply_diff(
                        shared,
                        target,
                        TurnViewState::None,
                        desired,
                        identity,
                        source,
                    )
                    .await,
                );
            }
            return delivery;
        }

        if !legacy_queue_reactions.is_empty() {
            let delivery = self
                .remove_legacy_queue_reactions(
                    shared,
                    target,
                    legacy_queue_reactions,
                    identity,
                    source,
                )
                .await;
            if !delivery.delivered() {
                return delivery;
            }
        }
        self.apply_diff(shared, target, applied, desired, identity, source)
            .await
    }

    pub(super) async fn remove_legacy_queue_reactions(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        reactions: &[char],
        identity: &ResolvedIdentity,
        source: &'static str,
    ) -> TurnViewDelivery {
        for emoji in reactions {
            let delivery = self
                .apply_reaction(shared, target, *emoji, false, identity, source)
                .await;
            if !delivery.delivered() {
                return delivery;
            }
        }
        TurnViewDelivery::Delivered
    }

    pub(super) async fn apply_diff(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        applied: TurnViewState,
        desired: TurnViewState,
        identity: &ResolvedIdentity,
        source: &'static str,
    ) -> TurnViewDelivery {
        let applied_reactions = reaction_set::for_state(applied);
        let desired_reactions = reaction_set::for_state(desired);
        let mut applied_ops = Vec::new();
        for emoji in applied_reactions {
            if desired_reactions.contains(emoji) {
                continue;
            }
            let delivery = self
                .apply_reaction(shared, target, *emoji, false, identity, source)
                .await;
            if !delivery.delivered() {
                self.compensate_reaction_ops(shared, target, identity, source, &applied_ops)
                    .await;
                return delivery;
            }
            applied_ops.push((*emoji, false));
        }
        for emoji in desired_reactions {
            if applied_reactions.contains(emoji) {
                continue;
            }
            let delivery = self
                .apply_reaction(shared, target, *emoji, true, identity, source)
                .await;
            if !delivery.delivered() {
                self.compensate_reaction_ops(shared, target, identity, source, &applied_ops)
                    .await;
                return delivery;
            }
            applied_ops.push((*emoji, true));
        }
        TurnViewDelivery::Delivered
    }

    pub(super) async fn compensate_reaction_ops(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        identity: &ResolvedIdentity,
        source: &'static str,
        applied_ops: &[(char, bool)],
    ) {
        for (emoji, add) in applied_ops.iter().rev() {
            let compensation = self
                .apply_reaction(shared, target, *emoji, !*add, identity, source)
                .await;
            if !compensation.delivered() {
                tracing::warn!(
                    channel_id = target.channel_id.get(),
                    message = target.message_id.get(),
                    emoji = %emoji,
                    source,
                    "turn view reaction compensation failed"
                );
            }
        }
    }

    pub(super) async fn apply_unknown_clear(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        identity: &ResolvedIdentity,
        source: &'static str,
    ) -> TurnViewDelivery {
        let mut delivery = TurnViewDelivery::Delivered;
        for emoji in TURN_VIEW_REACTIONS {
            // An untracked human input may already have completed before a replay or restart.
            if target.kind == TurnViewTargetKind::IntakeUserMessage && emoji == '✅' {
                continue;
            }
            delivery = delivery.merge(
                self.apply_reaction(shared, target, emoji, false, identity, source)
                    .await,
            );
        }
        delivery
    }

    pub(super) async fn apply_reaction(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        emoji: char,
        add: bool,
        identity: &ResolvedIdentity,
        source: &'static str,
    ) -> TurnViewDelivery {
        let started = std::time::Instant::now();
        let delivery = self
            .send_reaction(shared, target, emoji, add, identity, source)
            .await;
        if delivery == TurnViewDelivery::Delivered
            && add
            && emoji == '⏳'
            && target.kind == TurnViewTargetKind::IntakeUserMessage
        {
            let wait_ms = Some(started.elapsed().as_millis() as u64);
            crate::logging::intake_stage::defer(target.message_id.get(), "hourglass", wait_ms);
        }
        delivery
    }

    async fn send_reaction(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        emoji: char,
        add: bool,
        identity: &ResolvedIdentity,
        source: &'static str,
    ) -> TurnViewDelivery {
        debug_assert!(
            TURN_VIEW_REACTIONS.contains(&emoji)
                || QUEUE_EXIT_FEEDBACK_REACTIONS.contains(&emoji)
                || INJECTION_REACTIONS.contains(&emoji)
        );
        #[cfg(any(test, feature = "test-support"))]
        let result = if let Some(route) = self.test_reaction_route.get() {
            match route {
                reaction_hook_test_support::Route::Record(_) => {
                    tokio::task::yield_now().await;
                    self.record_reaction_op(target, emoji, add, identity);
                    return TurnViewDelivery::Delivered;
                }
                reaction_hook_test_support::Route::Http(_) => {
                    reaction_hook_test_support::deliver_http(route.http(), target, emoji, add).await
                }
            }
        } else if self.test_http_reactions.load(Ordering::Relaxed) {
            let http = shared
                .serenity_http_or_token_fallback()
                .expect("HTTP reaction tests must install a local REST client");
            reaction_hook_test_support::deliver_http(&http, target, emoji, add).await
        } else {
            tokio::task::yield_now().await;
            let delivery = self
                .test_deliveries
                .lock()
                .expect("turn view test delivery lock")
                .pop_front()
                .unwrap_or(TurnViewDelivery::Delivered);
            self.record_reaction_op(target, emoji, add, identity);
            return delivery;
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let result = if add {
            reaction_lifecycle::try_add_reaction_raw_with_shared_detailed(
                &identity.http,
                shared,
                target.channel_id,
                target.message_id,
                emoji,
                source,
            )
            .await
        } else {
            reaction_lifecycle::try_remove_reaction_raw_with_shared_detailed(
                &identity.http,
                shared,
                target.channel_id,
                target.message_id,
                emoji,
                source,
            )
            .await
        };

        let Err(error) = result else {
            return TurnViewDelivery::Delivered;
        };
        macro_rules! log_failure {
            ($level:expr) => {
                tracing::event!(
                    $level,
                    channel_id = target.channel_id.get(),
                    message = target.message_id.get(),
                    target_kind = ?target.kind,
                    identity = identity.label,
                    emoji = %emoji,
                    add,
                    source,
                    error = %error,
                    "turn view reaction apply failed"
                )
            };
        }
        if source == orphan_sweep::INTAKE_RETENTION_SOURCE && !add && error.is_unknown_channel() {
            log_failure!(tracing::Level::INFO);
        } else {
            log_failure!(tracing::Level::WARN);
        }
        TurnViewDelivery::from_reaction_error_status(error.status())
    }
}
