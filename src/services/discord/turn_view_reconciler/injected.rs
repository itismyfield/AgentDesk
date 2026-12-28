use super::*;

#[derive(Default)]
pub(super) struct Pending {
    channels: std::sync::Mutex<HashMap<ChannelId, HashMap<MessageId, TurnViewIdentity>>>,
}

impl Pending {
    pub(super) fn remember(&self, target: TurnViewTarget, identity: TurnViewIdentity) {
        self.channels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(target.channel_id)
            .or_default()
            .insert(target.message_id, identity);
    }

    pub(super) fn forget(&self, target: TurnViewTarget) {
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(messages) = channels.get_mut(&target.channel_id) {
            messages.remove(&target.message_id);
            if messages.is_empty() {
                channels.remove(&target.channel_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn target(message: u64) -> TurnViewTarget {
        TurnViewTarget::intake_user_message(
            ChannelId::new(100_000_000_079_920),
            MessageId::new(message),
        )
    }

    #[tokio::test]
    async fn confirmed_cold_injection_has_exactly_one_plus_op() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let reconciler = &shared.turn_view_reconciler;
        reconciler
            .note_confirmed_injection(
                &shared,
                &shared.provider,
                target(100_000_000_079_911),
                TurnViewIdentity::Test("intake"),
            )
            .await;
        assert_eq!(
            reconciler
                .ops()
                .iter()
                .map(|op| (op.emoji, op.add))
                .collect::<Vec<_>>(),
            [('➕', true)]
        );
    }

    #[tokio::test]
    async fn confirmed_injection_keeps_terminal_receipts_and_live_pending_distinct() {
        use crate::domain::provider::ProviderKind;
        use crate::services::turn_orchestrator::queued_head::root_test_support::human;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let view = &shared.turn_view_reconciler;
        let generation = shared.restart.current_generation;
        let confirm = |target| {
            view.note_confirmed_injection(
                &shared,
                &shared.provider,
                target,
                TurnViewIdentity::IntakeShared,
            )
        };
        let marker = |target: TurnViewTarget, state| {
            view.native_marker(&shared, target.channel_id, target.message_id, state)
        };
        let start = |target: TurnViewTarget| {
            view.note_turn_started(
                &shared,
                target,
                TurnViewOwner::for_message(target.channel_id, target.message_id, generation),
                TurnViewIdentity::IntakeShared,
                "fixture",
            )
        };
        let pending = |target: TurnViewTarget| view.pending_injected_count(target.channel_id);
        let plus = |before| {
            view.ops()[before..]
                .iter()
                .filter(|op| op.emoji == '➕' && op.add)
                .count()
        };
        for (offset, state) in [(0, TurnViewState::Completed), (2, TurnViewState::Stopped)] {
            for retain in [false, true] {
                let target = target(100_000_000_079_940 + offset + u64::from(retain));
                let held = retain.then(|| view.target_lock(target));
                assert!(marker(target, state).await.delivered());
                let before = view.ops().len();
                confirm(target).await;
                assert_eq!(view.ops().len(), before, "{state:?} retain={retain}");
                assert_eq!(pending(target), 0);
                drop(held);
                if retain {
                    confirm(target).await;
                    assert_eq!(view.ops().len(), before);
                    assert_eq!(pending(target), 0);
                    assert!(view.current_view(&shared, target, "fixture").is_none());
                }
            }
        }

        for (offset, joined) in [(4, false), (5, true)] {
            let target = target(100_000_000_079_940 + offset);
            if joined {
                assert!(marker(target, TurnViewState::Joined).await.delivered());
            } else {
                assert!(start(target).await);
            }
            let before = view.ops().len();
            confirm(target).await;
            assert_eq!(plus(before), 1);
            assert_eq!(pending(target), 1);
            assert!(marker(target, TurnViewState::Completed).await.delivered());
            assert_eq!(pending(target), 0);
        }

        let returned = target(100_000_000_079_946);
        assert!(marker(returned, TurnViewState::Joined).await.delivered());
        let mailbox = shared.mailbox(returned.channel_id);
        let persistence = shared.queue_persistence_context(&shared.provider);
        mailbox
            .v2_ensure_channel(&persistence, returned.channel_id)
            .await
            .unwrap();
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            returned.channel_id,
            human(returned.message_id.get(), 1, "returned"),
            &persistence,
        )
        .await
        .unwrap();
        assert!(marker(returned, TurnViewState::Queued).await.delivered());
        assert_eq!(view.recently_finalized_state(returned, generation), None);
        let before = view.ops().len();
        confirm(returned).await;
        assert_eq!(plus(before), 1);
        assert_eq!(pending(returned), 1);
        assert!(marker(returned, TurnViewState::Completed).await.delivered());
        assert_eq!(pending(returned), 0);

        for tracked in [false, true] {
            let target = target(100_000_000_079_947 + u64::from(tracked));
            if tracked {
                assert!(start(target).await);
            }
            let before = view.ops().len();
            let lock = view.target_lock(target);
            let guard = lock.lock().await;
            let mut done = Box::pin(marker(target, TurnViewState::Completed));
            assert!(futures::poll!(done.as_mut()).is_pending());
            let mut injection = Box::pin(confirm(target));
            assert!(futures::poll!(injection.as_mut()).is_pending());
            drop(guard);
            let (done, ()) = tokio::join!(done, injection);
            assert!(done.delivered());
            assert_eq!(plus(before), 0);
            assert_eq!(view.ops().len() - before, 6);
            assert_eq!(pending(target), 0);
        }

        let sending = target(100_000_000_079_949);
        let before = view.ops().len();
        let mut injection = Box::pin(confirm(sending));
        assert!(futures::poll!(injection.as_mut()).is_pending());
        let mut done = Box::pin(marker(sending, TurnViewState::Completed));
        assert!(futures::poll!(done.as_mut()).is_pending());
        let ((), done) = tokio::join!(injection, done);
        assert!(done.delivered());
        assert_eq!(plus(before), 1);
        assert_eq!(pending(sending), 0);
        assert_eq!(view.ops().len() - before, 7);

        let failed = target(100_000_000_079_950);
        view.queue_test_deliveries(vec![TurnViewDelivery::Failed]);
        let result = view
            .confirmed_injection_attempt(
                &shared,
                &shared.provider,
                failed,
                TurnViewIdentity::IntakeShared,
            )
            .await;
        assert_eq!(result, TurnViewDelivery::Failed);
        assert_eq!(pending(failed), 1);
        assert!(marker(failed, TurnViewState::Stopped).await.delivered());
        let before = view.ops().len();
        confirm(failed).await;
        assert_eq!(view.ops().len(), before);
        assert_eq!(pending(failed), 0);
    }

    #[tokio::test]
    async fn confirmed_persisted_injection_clears_legacy_and_live_queue_markers() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        for version in [1_u32, 2, 3, 4] {
            let target = target(100_000_000_079_920 + u64::from(version));
            let path = TurnViewReconciler::persisted_target_path(target).unwrap();
            let record = serde_json::json!({"version":version,"provider":shared.provider.as_str(),
                "kind":target.kind.as_str(),"channel_id":target.channel_id.get(),"message_id":target.message_id.get(),
                "owner_generation":1,"owner_turn_id":"legacy-input","applied":"queued_merged",
                "identity_label":target.kind.identity_label(),"token_hash":shared.token_hash});
            runtime_store::atomic_write(&path, &record.to_string()).unwrap();
            let reconciler = TurnViewReconciler::default();
            let old = match version {
                2 => &['➕', '⏳'][..],
                4 => &['📬'][..],
                _ => &['➕'][..],
            };
            reconciler
                .ops
                .lock()
                .unwrap()
                .extend(old.iter().map(|emoji| TestReactionOp {
                    target,
                    emoji: *emoji,
                    add: true,
                    identity: target.kind.identity_label().into(),
                }));
            reconciler
                .note_confirmed_injection(
                    &shared,
                    &shared.provider,
                    target,
                    TurnViewIdentity::Test("intake"),
                )
                .await;
            let mut visible = std::collections::BTreeSet::new();
            for op in reconciler.ops() {
                if op.add {
                    visible.insert(op.emoji);
                } else {
                    visible.remove(&op.emoji);
                }
            }
            assert_eq!(
                visible.into_iter().collect::<Vec<_>>(),
                ['➕'],
                "version {version}"
            );
            assert!(!path.exists());
            for emoji in old {
                assert!(
                    reconciler
                        .ops()
                        .iter()
                        .any(|op| op.emoji == *emoji && !op.add),
                    "version {version} must remove its owned old marker"
                );
            }
        }
    }
}

async fn retry_delivery<F, Fut>(mut attempt: F) -> TurnViewDelivery
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = TurnViewDelivery>,
{
    for _ in 0..2 {
        let delivery = attempt().await;
        if delivery != TurnViewDelivery::Failed {
            return delivery;
        }
    }
    TurnViewDelivery::Failed
}

impl TurnViewReconciler {
    pub(super) fn injection_finished(
        &self,
        target: TurnViewTarget,
        generation: u64,
        current: Option<&AppliedTarget>,
    ) -> bool {
        target.kind == TurnViewTargetKind::IntakeUserMessage
            && match current {
                Some(view) => {
                    generation <= view.owner.generation
                        && matches!(
                            view.applied,
                            TurnViewState::Completed | TurnViewState::Stopped
                        )
                }
                None => matches!(
                    self.recently_finalized_state(target, generation),
                    Some(TurnViewState::Completed | TurnViewState::Stopped)
                ),
            }
    }

    pub async fn note_confirmed_injection(
        &self,
        shared: &SharedData,
        provider: &crate::services::provider::ProviderKind,
        target: TurnViewTarget,
        identity: TurnViewIdentity,
    ) {
        if !crate::domain::human_input::is_real_discord_message_id_value(target.message_id.get()) {
            return;
        }
        retry_delivery(|| {
            self.confirmed_injection_attempt(shared, provider, target, identity.clone())
        })
        .await;
    }

    async fn confirmed_injection_attempt(
        &self,
        shared: &SharedData,
        provider: &crate::services::provider::ProviderKind,
        target: TurnViewTarget,
        identity: TurnViewIdentity,
    ) -> TurnViewDelivery {
        let current = self.current_view(shared, target, "busy_inject_reaction");
        let tracked = current.is_some();
        let owner = current
            .as_ref()
            .map(|entry| entry.owner.clone())
            .unwrap_or_else(|| {
                turn_view_owner_for_message(
                    target.channel_id,
                    target.message_id,
                    shared.restart.current_generation,
                )
            });
        if crate::services::tui_o::cutover::owns_output(target.channel_id.get()) {
            return Box::pin(self.note_state_delivery(
                shared,
                target,
                owner,
                identity,
                TurnViewState::Pending,
                CONSUMED,
            ))
            .await;
        }
        if !tracked && self.injection_finished(target, owner.generation, None) {
            return TurnViewDelivery::Delivered;
        }
        for emoji in queue_reactions::QUEUE_PENDING_REACTION_EMOJIS
            .into_iter()
            .filter(|_| tracked)
        {
            let delivery = self
                .note_queue_marker_removed_delivery(
                    shared,
                    target,
                    owner.clone(),
                    identity.clone(),
                    (emoji, true),
                    "busy_inject_reaction",
                )
                .await;
            if !delivery.delivered() {
                return delivery;
            }
        }
        let channel = target.channel_id.get();
        let observed = crate::services::session_host::surface_policy::uses_relay(provider, channel)
            || crate::services::discord::turn_presence::supervisor::observes(provider, channel);
        self.note_busy_injected(shared, target, identity, owner.generation, observed)
            .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pending_injected_count(&self, channel: ChannelId) -> usize {
        self.injected
            .channels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&channel)
            .map_or(0, HashMap::len)
    }

    pub(in crate::services::discord) async fn note_busy_injected(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        identity: TurnViewIdentity,
        generation: u64,
        observed: bool,
    ) -> TurnViewDelivery {
        self.note_untracked_reaction(
            shared,
            target,
            identity,
            ('➕', true),
            Some((generation, observed)),
            "busy_inject_reaction",
        )
        .await
    }

    pub fn clear_busy_injected(
        &self,
        shared: Arc<SharedData>,
        channel: ChannelId,
        effect: Option<(char, bool, &'static str)>,
    ) {
        let messages = self
            .injected
            .channels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&channel)
            .unwrap_or_default();
        let Some((emoji, add, source)) = effect else {
            return;
        };
        if messages.is_empty() || crate::services::tui_o::cutover::owns_output(channel.get()) {
            return;
        }
        super::super::task_supervisor::spawn_observed("busy_inject_reaction_cleanup", async move {
            for (message, identity) in messages {
                let target = TurnViewTarget::intake_user_message(channel, message);
                retry_delivery(|| {
                    shared.turn_view_reconciler.note_untracked_reaction(
                        &shared,
                        target,
                        identity.clone(),
                        (emoji, add),
                        None,
                        source,
                    )
                })
                .await;
            }
        });
    }
}
