use super::reaction_lifecycle::ReactionRequest;
use super::*;

const RETURNED: &str = "restart_return_queued";

pub(super) fn display_result(target: TurnViewTarget, state: TurnViewState, result: &'static str) {
    use crate::logging::intake_stage::{Reaction, defer_reaction};
    if target.kind != TurnViewTargetKind::IntakeUserMessage {
        return;
    }
    let emoji = match state {
        TurnViewState::Pending => '⏳',
        TurnViewState::Queued | TurnViewState::QueuedMerged => '📬',
        TurnViewState::QueuedReconcile => '🔄',
        _ => return,
    };
    let channel = target.channel_id.get();
    defer_reaction(
        target.message_id.get(),
        "reaction_result",
        None,
        Reaction {
            channel,
            target_channel: channel,
            emoji,
            result,
        },
    );
}

impl TurnViewReconciler {
    pub(in crate::services::discord) async fn confirm_joined(
        &self,
        shared: &SharedData,
        channel: u64,
        message: u64,
    ) {
        use TurnViewState::Joined;
        self.native_marker(shared, channel.into(), message.into(), Joined)
            .await;
    }

    pub(in crate::services::discord) async fn native_marker(
        &self,
        shared: &SharedData,
        channel: ChannelId,
        message: MessageId,
        state: TurnViewState,
    ) -> TurnViewDelivery {
        if !reaction_lifecycle::is_real_discord_message_id(message) {
            return TurnViewDelivery::Delivered;
        }
        let target = TurnViewTarget::intake_user_message(channel, message);
        let lock = self.target_lock(target);
        let result = 'marker: {
            let _guard = lock.lock().await;
            let generation = shared.restart.current_generation;
            let finalized = self.recently_finalized_state(target, generation);
            let returned = state == TurnViewState::Queued;
            if match state {
                TurnViewState::Joined => finalized.is_some(),
                TurnViewState::Stopped | TurnViewState::Queued => {
                    finalized.is_some_and(TurnViewState::terminal)
                }
                _ => false,
            } {
                break 'marker TurnViewDelivery::Delivered;
            }
            if returned {
                use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
                if shared
                    .mailbox(channel)
                    .v2_input_location(message.get())
                    .await
                    != Ok(InputLocation::Queued)
                {
                    break 'marker TurnViewDelivery::Delivered;
                }
                self.recently_finalized
                    .lock()
                    .expect("turn view recently finalized guard")
                    .targets
                    .remove(&target);
            }
            let source = if returned { RETURNED } else { CONSUMED };
            let previous = returned
                .then(|| self.current_view(shared, target, source))
                .flatten();
            let Some(identity) = previous.map(|view| view.identity).or_else(|| {
                self.resolve_identity(shared, target.kind, TurnViewIdentity::IntakeShared, source)
            }) else {
                break 'marker TurnViewDelivery::Failed;
            };
            let desired = reaction_set::for_state(state)[0];
            let reactions: &[char] = match state {
                TurnViewState::Joined => &['➕', '📬', '⏳', '🔄'],
                TurnViewState::Stopped => &['🛑', '📬', '⏳', '➕', '🔄'],
                TurnViewState::Queued => &['⏳', '➕', '🔄', '📬'],
                _ => &['✅', '📬', '⏳', '➕', '🔄'],
            };
            for &emoji in reactions {
                let delivery = self
                    .apply_reaction(shared, target, emoji, emoji == desired, &identity, source)
                    .await;
                if !delivery.delivered() {
                    if returned {
                        self.discard_target_locked(target, source, &lock);
                    }
                    break 'marker delivery;
                }
            }
            let owner = TurnViewOwner::for_message(channel, message, generation);
            let applied = Self::applied_target(owner, state, identity, None);
            self.targets.insert(target, applied.clone());
            if returned {
                self.persist_target(target, &applied, shared, source);
            } else {
                self.finalize_target_locked(target, &applied, source, &lock);
                let relayed = crate::services::session_host::surface_policy::uses_relay;
                if state.terminal() && relayed(&shared.provider, target.channel_id.get()) {
                    self.injected.forget(target);
                }
            }
            TurnViewDelivery::Delivered
        };
        drop(lock);
        self.prune_target_lock_if_idle(target);
        result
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
            let request = ReactionRequest {
                emoji: *emoji,
                add: !*add,
                source,
                observe: false,
            };
            let compensation = self.send_reaction(shared, target, request, identity).await;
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
        let joined = (source == "native_clear_cancelled").then_some('➕');
        for emoji in TURN_VIEW_REACTIONS.into_iter().chain(joined) {
            if target.kind == TurnViewTargetKind::IntakeUserMessage
                && (FINAL_INTAKE_REACTIONS.contains(&emoji)
                    || source == "native_clear_cancelled" && emoji == '⚠')
            {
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
        let observe = target.kind == TurnViewTargetKind::IntakeUserMessage
            && add
            && matches!(emoji, '⏳' | '📬' | '🔄' | '➕' | '❓');
        let request = ReactionRequest {
            emoji,
            add,
            source,
            observe,
        };
        self.send_reaction(shared, target, request, identity).await
    }

    async fn send_reaction(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        request: ReactionRequest,
        identity: &ResolvedIdentity,
    ) -> TurnViewDelivery {
        let ReactionRequest {
            emoji, add, source, ..
        } = request;
        debug_assert!(
            TURN_VIEW_REACTIONS.contains(&emoji)
                || QUEUE_EXIT_FEEDBACK_REACTIONS.contains(&emoji)
                || INJECTION_REACTIONS.contains(&emoji)
        );
        let http = &identity.http;
        #[cfg(any(test, feature = "test-support"))]
        let http = match self.test_reaction_route.get() {
            Some(reaction_hook_test_support::Route::Http(client)) => client,
            None if self.test_http_reactions.load(Ordering::Relaxed) => shared
                .http
                .cached_serenity_ctx
                .get()
                .map_or(http, |ctx| &ctx.http),
            _ => {
                tokio::task::yield_now().await;
                let delivery = self
                    .test_deliveries
                    .lock()
                    .expect("turn view test delivery lock")
                    .pop_front()
                    .unwrap_or(TurnViewDelivery::Delivered);
                self.record_reaction_op(target, emoji, add, identity);
                return delivery;
            }
        };
        #[cfg(any(test, feature = "test-support"))]
        assert!(
            http.ratelimiter.is_none()
                && http
                    .proxy
                    .as_deref()
                    .and_then(|url| url.strip_prefix("http://"))
                    .and_then(|host| host.parse::<std::net::SocketAddr>().ok())
                    .is_some_and(|address| address.ip().is_loopback())
        );
        let result = if matches!(source, CONSUMED | recovered::SOURCE) {
            reaction_lifecycle::try_reaction_raw_once_on_channel_detailed(
                http,
                (target.channel_id, target.channel_id, target.message_id),
                request,
            )
            .await
        } else {
            reaction_lifecycle::try_reaction_raw_on_channel_detailed(
                http,
                target.channel_id,
                target.message_id,
                request,
            )
            .await
        };

        let Err(error) = result else {
            return TurnViewDelivery::Delivered;
        };
        tracing::warn!(
            channel_id = target.channel_id.get(),
            message = target.message_id.get(),
            target_kind = ?target.kind,
            runtime_provider = shared.provider.as_str(),
            identity = identity.label,
            emoji = %emoji,
            add,
            source,
            error = %error,
            "turn view reaction apply failed"
        );
        TurnViewDelivery::from_reaction_error_status(error.status())
    }
}
