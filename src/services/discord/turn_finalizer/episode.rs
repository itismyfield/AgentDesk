//! Captured episode identity shared by normal finalize and operator recovery.
use super::*;

mod claim_rejection;
use claim_rejection::ClaimRejection;
mod row_retirement;
use row_retirement::episode_row_miss;
#[cfg(test)]
mod row_retirement_tests;
pub(in crate::services::discord) use row_retirement::RuntimeWitness;
pub(super) use row_retirement::{warn_no_episode_evidence, warn_same_id_row_kept};

pub(super) fn episode_fingerprint(nonce: Option<&str>) -> [u8; 32] {
    nonce
        .filter(|nonce| !nonce.is_empty())
        .map_or([0; 32], |nonce| *blake3::hash(nonce.as_bytes()).as_bytes())
}

pub(in crate::services::discord) struct CapturedFinish {
    pub(in crate::services::discord) finish: crate::services::turn_orchestrator::FinishTurnResult,
    pub(in crate::services::discord) snapshot: Option<SyntheticClaimSnapshot>,
    /// This claim itself removed the episode's row.
    pub(super) row_cleared: bool,
}

impl CapturedFinish {
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::services::discord) fn snapshot_for_test(
        &self,
    ) -> Option<&SyntheticClaimSnapshot> {
        self.snapshot.as_ref()
    }

    pub(in crate::services::discord) fn publish_release(&self, shared: &SharedData, key: TurnKey) {
        if self.finish.removed_token.is_none() {
            return;
        }
        super::super::turn_completion_events::publish_turn_completion_event(
            shared,
            super::super::turn_completion_events::TurnCompletionEvent::mailbox_released(
                key.channel_id,
                Some(key.user_msg_id),
            ),
        );
    }
}

/// The digest authenticates the observed nonce; the existing mailbox actor
/// then compares the full nonce and start cutoff at the actual mutation.
pub(in crate::services::discord) async fn claim_normal_episode(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    clear_inflight: bool,
    expected_actor: Option<Arc<crate::services::provider::CancelToken>>,
) -> Result<Option<CapturedFinish>, ClaimRejection> {
    claim_episode(shared, provider, key, clear_inflight, expected_actor, None).await
}

/// `claim_normal_episode`; a cleanup claim given `drift` also retires this episode's row whose
/// finalizer id drifted, right after its own release and before any caller side effect.
pub(super) async fn claim_episode(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    clear_inflight: impl crate::services::discord::receipt_settle::ClaimClear,
    expected_actor: Option<Arc<crate::services::provider::CancelToken>>,
    drift: Option<RuntimeWitness<'_>>,
) -> Result<Option<CapturedFinish>, ClaimRejection> {
    let (clear_inflight, receipt) = clear_inflight.split();
    if key.episode.is_none() {
        return Ok(None);
    }
    let captured_actor = expected_actor.as_ref().map(Arc::downgrade);
    let observed_before = drift
        .and_then(|w| w.native_prepared_before)
        .map_or_else(std::time::Instant::now, |captured| {
            captured.min(std::time::Instant::now())
        });
    let observed = match shared.mailbox_peek(key.channel_id) {
        Some(mailbox) => Some(mailbox.snapshot().await),
        None => None,
    };
    let observed_nonce = observed
        .as_ref()
        .and_then(|snapshot| snapshot.active_turn_nonce.as_deref());
    let reject = |reason: ClaimRejection| {
        let actor = captured_actor.as_ref().and_then(std::sync::Weak::upgrade);
        let captured_nonce = drift
            .and_then(|witness| witness.claim_snapshot)
            .and_then(|snapshot| snapshot.turn_nonce.as_deref())
            .or_else(|| actor.as_ref().and_then(|token| token.turn_nonce()));
        reason.warn(provider, key, captured_nonce, observed_nonce);
        Err(reason)
    };
    if key.user_msg_id == 0
        || observed.as_ref().is_some_and(|snapshot| {
            snapshot.cancel_token.is_some() && !key.matches_episode_nonce(observed_nonce)
        })
    {
        return reject(ClaimRejection::IdentityMismatch);
    }
    let loaded = super::super::inflight::load_inflight_state(provider, key.channel_id.get());
    let row_miss = episode_row_miss(loaded.as_ref(), key);
    let row = loaded.as_ref().filter(|_| row_miss.is_none());
    let finish = if let Some(active) = observed.as_ref().filter(|s| s.cancel_token.is_some()) {
        super::super::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            shared,
            provider,
            key.channel_id,
            serenity::model::id::MessageId::new(key.user_msg_id),
            active.active_turn_nonce.clone(),
            observed_before,
            expected_actor,
        )
        .await
    } else {
        crate::services::turn_orchestrator::FinishTurnResult {
            removed_token: None,
            has_pending: false,
            mailbox_online: observed.is_some(),
            queue_exit_events: Vec::new(),
            persistence_error: None,
        }
    };
    if finish.removed_token.is_none() && finish.persistence_error.is_some() {
        return reject(ClaimRejection::NativeControlCustodyDenied);
    }
    let drifted = loaded
        .as_ref()
        .filter(|_| clear_inflight && row_miss == Some("finalizer_id_mismatch"));
    if captured_actor.is_some() && finish.removed_token.is_none() {
        // A strict actor miss authorizes neither row cleanup nor finalization
        // side effects, even when the replacement kept the same ID and nonce.
        if let Some(loaded) = drifted.filter(|_| drift.is_some()) {
            row_retirement::warn_declined(
                provider,
                key,
                loaded,
                &finish,
                "proof",
                "not_finalized",
                None,
            );
        }
        return reject(ClaimRejection::ActorMiss);
    }
    // Same-episode ID misses retain the ordinary guarded-miss recovery owner.
    // Only the separately gated reconciler may release that residual anchor.
    // Row cleanup is independently authorized by the captured row identity;
    // the lock-held recheck still preserves any successor that replaced it.
    let mut row_cleared = false;
    if clear_inflight
        && let Some(row) = row
        && receipt.record_before_clear(shared, row).await
    {
        let outcome = super::super::inflight::clear_inflight_state_for_captured_episode(
            provider,
            key.channel_id.get(),
            &super::super::inflight::InflightTurnIdentity::from_state(row),
            row.turn_nonce.as_deref(),
        );
        row_cleared = outcome == super::super::inflight::GuardedClearOutcome::Cleared;
        if !matches!(
            outcome,
            super::super::inflight::GuardedClearOutcome::Cleared
                | super::super::inflight::GuardedClearOutcome::Missing
        ) {
            let reason = format!("{outcome:?}");
            warn_episode_row_retained(provider, key, Some(row), "cas", &reason, &finish);
        }
    } else if let (Some(loaded), Some(witness)) = (drifted, drift) {
        row_cleared = row_retirement::retire_drifted_row(
            provider,
            key,
            observed.as_ref(),
            loaded,
            &finish,
            witness,
        );
    } else if clear_inflight
        && (loaded.is_some() || finish.removed_token.is_some())
        && let Some(reason) = row_miss
    {
        // Only a late duplicate that releases nothing and finds no row stays silent.
        warn_episode_row_retained(
            provider,
            key,
            loaded.as_ref(),
            "row_filter",
            reason,
            &finish,
        );
    }
    Ok(Some(CapturedFinish {
        snapshot: row.map(|row| {
            let mut snapshot = SyntheticClaimSnapshot::from_row(row);
            snapshot.recovery_actor = captured_actor;
            snapshot
        }),
        finish,
        row_cleared,
    }))
}

/// Why the loaded row is not this episode's cleanup target; `None` when it is.

/// A requested row cleanup that left the durable row in place (or found none);
/// the mailbox release may still have succeeded, so this is the only trace.
fn warn_episode_row_retained(
    provider: &ProviderKind,
    key: TurnKey,
    row: Option<&super::super::inflight::InflightTurnState>,
    gate: &str,
    reason: &str,
    finish: &crate::services::turn_orchestrator::FinishTurnResult,
) {
    tracing::warn!(
        provider = provider.as_str(),
        channel_id = key.channel_id.get(),
        user_msg_id = key.user_msg_id,
        gate,
        reason,
        row_finalizer_turn_id = row.map(|row| row.effective_finalizer_turn_id()),
        row_has_nonce = row.map(|row| row.turn_nonce.is_some()),
        mailbox_released = finish.removed_token.is_some(),
        "episode_row_cleanup_skipped: finalizer did not remove the inflight row"
    );
}

pub(in crate::services::discord) struct TerminalEvidence {
    /// Observed legacy None is distinct from an uncaptured episode.
    pub(in crate::services::discord) episode_captured: bool,
    pub(in crate::services::discord) turn_nonce: Option<String>,
    pub(in crate::services::discord) claim_snapshot: Option<SyntheticClaimSnapshot>,
    /// The tmux session a stale-busy probe proved gone, for drifted-row retirement.
    pub(in crate::services::discord) probed_tmux_session: Option<String>,
}

/// One policy close, built from the row the notice ACK returned: the finalizer owns it, and only
/// the captured mailbox actor may commit its mailbox half.
pub(in crate::services::discord) struct PolicyCloseIntent {
    pub(in crate::services::discord) key: TurnKey,
    pub(in crate::services::discord) provider: ProviderKind,
    pub(in crate::services::discord) mailbox:
        crate::services::turn_orchestrator::ChannelMailboxHandle,
    pub(in crate::services::discord) request:
        crate::services::turn_orchestrator::policy_close::PolicyCloseRequest,
    pub(in crate::services::discord) snapshot: SyntheticClaimSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serenity::model::id::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    async fn start_episode(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        nonce: Option<&str>,
        plan: CompletionAdmissionPlan,
    ) -> (Arc<CancelToken>, TurnKey) {
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(
            nonce.map(str::to_owned),
        ));
        shared
            .mailbox(channel)
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(123))
            .await;
        shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
        let key =
            TurnKey::new(channel, 123, shared.restart.current_generation).with_episode_nonce(nonce);
        shared
            .turn_finalizer
            .register_start_with_completion_admission(
                key,
                ProviderKind::Codex,
                RelayOwnerKind::Watcher,
                plan,
                shared,
            );
        (token, key)
    }

    #[tokio::test]
    async fn normal_successor_keeps_admission_and_cleanup_for_modern_and_legacy_episode() {
        super::super::tests::with_isolated_runtime_root(|| async {
            for successor_nonce in [Some("episode-b"), None] {
                let shared = super::super::super::make_shared_data_for_tests_with_storage(None);
                let channel = ChannelId::new(575407);
                let (_, original) = start_episode(
                    &shared,
                    channel,
                    Some("episode-a"),
                    CompletionAdmissionPlan::Immediate,
                )
                .await;
                shared
                    .turn_finalizer
                    .submit_terminal(
                        original,
                        ProviderKind::Codex,
                        TerminalEvent::Complete,
                        FinalizeContext::bridge(),
                        shared.clone(),
                    )
                    .await;
                let (token, successor) = start_episode(
                    &shared,
                    channel,
                    successor_nonce,
                    CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
                )
                .await;
                shared.turn_finalizer.note_terminal_projection_settled(
                    successor,
                    false,
                    shared.clone(),
                );
                shared.turn_finalizer.note_terminal_disposition_settled(
                    successor,
                    false,
                    shared.clone(),
                );
                shared
                    .dispatch
                    .role_overrides
                    .insert(channel, ChannelId::new(575408));
                let recovery = shared.mailboxes.recovery_done(channel);
                recovery.reset();
                let mut events =
                    super::super::super::turn_completion_events::subscribe_turn_completion_events(
                        &shared,
                    );

                shared
                    .turn_finalizer
                    .submit_terminal(
                        original,
                        ProviderKind::Codex,
                        TerminalEvent::Complete,
                        FinalizeContext::bridge(),
                        shared.clone(),
                    )
                    .await;
                assert!(
                    !token.cancelled.load(Ordering::Acquire),
                    "late A must not cancel B"
                );
                assert!(events.try_recv().is_err());

                let outcome = shared
                    .turn_finalizer
                    .submit_terminal_with_episode_nonce(
                        successor,
                        ProviderKind::Codex,
                        TerminalEvent::Complete,
                        FinalizeContext::bridge(),
                        successor_nonce.map(str::to_owned),
                        shared.clone(),
                    )
                    .await;
                assert!(matches!(
                    outcome,
                    FinalizeOutcome::Finalized {
                        removed_token: Some(_),
                        ..
                    }
                ));
                assert!(
                    !shared.dispatch.role_overrides.contains_key(&channel),
                    "normal cleanup must run"
                );
                assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
                tokio::time::timeout(Duration::from_millis(50), recovery.wait())
                    .await
                    .expect("normal release wakes recovery");
                assert!(!events.try_recv().unwrap().queue_is_eligible());
                assert!(
                    events.try_recv().is_err(),
                    "negative B evidence must block QueueEligible"
                );
            }
        })
        .await;
    }

    #[tokio::test]
    async fn rowless_submission_transports_original_episode_without_snapshot() {
        let shared = super::super::super::make_shared_data_for_tests_with_storage(None);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let finalizer = TurnFinalizer {
            tx,
            guarded_finish_residues: Default::default(),
        };
        let mut source_nonce = "episode-a".to_string();
        let request = finalizer.submit_terminal_with_episode_nonce(
            TurnKey::new(ChannelId::new(575406), 123, 0),
            ProviderKind::Codex,
            TerminalEvent::Complete,
            FinalizeContext::bridge(),
            Some(source_nonce.clone()),
            shared,
        );
        source_nonce = "episode-b".to_string();
        let receiver = async {
            let FinalizeMsg::Terminal { evidence, ack, .. } = rx.recv().await.unwrap() else {
                panic!("expected terminal evidence");
            };
            assert_eq!(source_nonce, "episode-b");
            assert_eq!(evidence.turn_nonce.as_deref(), Some("episode-a"));
            assert!(evidence.episode_captured);
            assert!(
                evidence.claim_snapshot.is_none(),
                "rowless proof must not manufacture output metadata"
            );
            assert!(ack.send(FinalizeOutcome::Deferred).is_ok());
        };
        let (outcome, ()) = tokio::join!(request, receiver);
        assert!(matches!(outcome, FinalizeOutcome::Deferred));
    }

    #[tokio::test]
    async fn unique_generation_producer_keeps_successor_safe_after_external_release() {
        super::super::tests::with_isolated_runtime_root(|| async {
            let shared = super::super::super::make_shared_data_for_tests_with_storage(None);
            let channel = ChannelId::new(575410);
            let mailbox = shared.mailbox(channel);
            let original = Arc::new(CancelToken::new());
            let first =
                TurnKey::new(channel, 123, 1 << 48).with_episode_nonce(original.turn_nonce());
            mailbox
                .restore_active_turn(original.clone(), UserId::new(7), MessageId::new(123))
                .await;
            shared.turn_finalizer.register_start(
                first,
                ProviderKind::Codex,
                RelayOwnerKind::Watcher,
                &shared,
            );
            // Model an external lease release that leaves the old producer pending.
            let released = mailbox
                .finish_turn_if_matches_episode_started_before(
                    MessageId::new(123),
                    original.turn_nonce().map(str::to_owned),
                    std::time::Instant::now(),
                    super::super::super::queue_persistence_context(
                        &shared,
                        &ProviderKind::Codex,
                        channel,
                    ),
                )
                .await;
            assert!(released.removed_token.is_some());
            let successor = Arc::new(CancelToken::new());
            let second = TurnKey::new(channel, 123, (1 << 48) + 1)
                .with_episode_nonce(successor.turn_nonce());
            mailbox
                .restore_active_turn(successor.clone(), UserId::new(7), MessageId::new(123))
                .await;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            shared.turn_finalizer.register_start(
                second,
                ProviderKind::Codex,
                RelayOwnerKind::Watcher,
                &shared,
            );
            for generation in [first.generation, (1 << 48) + 99] {
                shared
                    .turn_finalizer
                    .submit_terminal(
                        TurnKey::new(channel, 123, generation),
                        ProviderKind::Codex,
                        TerminalEvent::Complete,
                        FinalizeContext::bridge(),
                        shared.clone(),
                    )
                    .await;
                assert!(!successor.cancelled.load(Ordering::Acquire));
                assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
            }
            let completed = shared
                .turn_finalizer
                .submit_terminal(
                    TurnKey::new(channel, 123, second.generation),
                    ProviderKind::Codex,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(
                completed,
                FinalizeOutcome::Finalized {
                    removed_token: Some(_),
                    ..
                }
            ));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        })
        .await;
    }

    #[tokio::test]
    async fn recovery_retains_captured_nonce_and_refuses_same_id_successor() {
        super::super::tests::with_isolated_runtime_root(|| async {
            for nonce in [Some("restored-a"), None] {
                let shared = super::super::super::make_shared_data_for_tests_with_storage(None);
                let channel = ChannelId::new(575409);
                // No tmux/process target: this is an isolated mailbox identity check.
                let mut row = super::super::super::inflight::InflightTurnState::new(
                    ProviderKind::Codex,
                    channel.get(),
                    None,
                    7,
                    123,
                    124,
                    "restore".to_string(),
                    None,
                    None,
                    None,
                    None,
                    0,
                );
                row.turn_nonce = nonce.map(str::to_owned);
                assert!(
                    crate::services::discord::recovery::reregister_active_turn_from_inflight(
                        &shared, &row
                    )
                    .await
                );
                assert_eq!(
                    shared
                        .mailbox(channel)
                        .snapshot()
                        .await
                        .active_turn_nonce
                        .as_deref(),
                    nonce
                );
                let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                    "successor".to_string(),
                )));
                shared
                    .mailbox(channel)
                    .restore_active_turn(successor.clone(), UserId::new(7), MessageId::new(123))
                    .await;
                assert!(
                    !crate::services::discord::recovery::reregister_active_turn_from_inflight(
                        &shared, &row
                    )
                    .await
                );
                let live = shared
                    .mailbox(channel)
                    .snapshot()
                    .await
                    .cancel_token
                    .unwrap();
                assert!(Arc::ptr_eq(&live, &successor));
                assert!(!successor.cancelled.load(Ordering::Acquire));
            }
        })
        .await;
    }

    #[test]
    fn missing_snapshot_is_not_an_observed_legacy_episode() {
        let evidence = TerminalEvidence::from_snapshot(None);
        assert!(!evidence.episode_captured);
        assert!(evidence.turn_nonce.is_none());
    }

    #[derive(Clone, Default)]
    struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Runs the real claim with cleanup requested and returns its cleanup-skip WARN lines.
    async fn claim_capturing_skip_warns(
        shared: &Arc<SharedData>,
        key: TurnKey,
    ) -> (Option<CapturedFinish>, Vec<String>) {
        let sink = LogSink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        let claimed = claim_normal_episode(shared, &ProviderKind::Codex, key, true, None).await;
        drop(guard);
        let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let warns = logs
            .lines()
            .filter(|line| line.contains("episode_row_cleanup_skipped"))
            .map(str::to_owned)
            .collect();
        (claimed.expect("claim"), warns)
    }

    /// A surviving row names the filter or delete that kept it, released by this call or not; a
    /// cleared row and an empty late duplicate on an idle mailbox stay silent.
    #[tokio::test]
    async fn a_retained_cleanup_row_names_the_gate_that_kept_it() {
        super::super::tests::with_isolated_runtime_root(|| async {
            let held = true;
            let cases = [
                (
                    held,
                    None::<(u64, &str, bool)>,
                    Some("gate=\"row_filter\" reason=\"row_missing\""),
                ),
                (
                    held,
                    Some((124, "episode-a", false)),
                    Some("reason=\"finalizer_id_mismatch\""),
                ),
                (
                    held,
                    Some((123, "episode-b", false)),
                    Some("reason=\"episode_nonce_mismatch\""),
                ),
                (
                    held,
                    Some((123, "episode-a", true)),
                    Some("gate=\"cas\" reason=\"RebindOriginSkipped\""),
                ),
                (held, Some((123, "episode-a", false)), None),
                (!held, None, None),
                (
                    !held,
                    Some((124, "episode-a", false)),
                    Some("reason=\"finalizer_id_mismatch\""),
                ),
                (
                    !held,
                    Some((123, "episode-b", false)),
                    Some("reason=\"episode_nonce_mismatch\""),
                ),
            ];
            for (index, (held, row, expected)) in cases.into_iter().enumerate() {
                let shared = super::super::super::make_shared_data_for_tests_with_storage(None);
                let channel = ChannelId::new(648_401 + index as u64);
                if held {
                    let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                        "episode-a".to_string(),
                    )));
                    shared
                        .mailbox(channel)
                        .restore_active_turn(token, UserId::new(7), MessageId::new(123))
                        .await;
                }
                if let Some((user_msg_id, nonce, rebind_origin)) = row {
                    let mut state = super::super::super::inflight::InflightTurnState::new(
                        ProviderKind::Codex,
                        channel.get(),
                        None,
                        7,
                        user_msg_id,
                        124,
                        "prompt".to_string(),
                        None,
                        None,
                        None,
                        None,
                        0,
                    );
                    state.turn_nonce = Some(nonce.to_string());
                    state.rebind_origin = rebind_origin;
                    super::super::super::inflight::save_inflight_state(&state).expect("seed row");
                }
                let path = super::super::super::inflight::inflight_state_path(
                    &super::super::super::inflight::inflight_runtime_root().unwrap(),
                    &ProviderKind::Codex,
                    channel.get(),
                );
                let before = std::fs::read(&path).ok();
                let key = TurnKey::new(channel, 123, shared.restart.current_generation)
                    .with_episode_nonce(Some("episode-a"));
                let (captured, warns) = claim_capturing_skip_warns(&shared, key).await;
                let captured = captured.expect("episode captured");
                assert_eq!(
                    captured.finish.removed_token.is_some(),
                    held,
                    "case {index}"
                );
                match expected {
                    Some(fragment) => {
                        assert_eq!(warns.len(), 1, "case {index}: {warns:?}");
                        assert!(warns[0].contains(fragment), "case {index}: {}", warns[0]);
                        let released = format!("mailbox_released={held}");
                        assert!(warns[0].contains(&released), "case {index}: {}", warns[0]);
                        assert_eq!(std::fs::read(&path).ok(), before, "case {index}: row bytes");
                    }
                    None => {
                        assert!(warns.is_empty(), "case {index}: {warns:?}");
                        assert!(!path.exists(), "case {index}: no row left behind");
                    }
                }
            }
        })
        .await;
    }
}

impl TerminalEvidence {
    pub(super) fn from_snapshot(claim_snapshot: Option<SyntheticClaimSnapshot>) -> Self {
        Self {
            episode_captured: claim_snapshot.is_some(),
            turn_nonce: claim_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.turn_nonce.clone()),
            claim_snapshot,
            probed_tmux_session: None,
        }
    }
}

impl TurnFinalizer {
    /// A rowless recovery may still carry the mailbox episode it observed
    /// before proving eligibility. It must not manufacture a row snapshot.
    pub(in crate::services::discord) async fn submit_terminal_with_episode_nonce(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        event: TerminalEvent,
        ctx: FinalizeContext,
        turn_nonce: Option<String>,
        shared: Arc<SharedData>,
    ) -> FinalizeOutcome {
        let evidence = TerminalEvidence {
            episode_captured: true,
            turn_nonce,
            claim_snapshot: None,
            probed_tmux_session: None,
        };
        self.submit_terminal_evidence(key, provider, event, ctx, evidence, shared)
            .await
    }

    pub(super) async fn submit_terminal_evidence(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        event: TerminalEvent,
        ctx: FinalizeContext,
        evidence: TerminalEvidence,
        shared: Arc<SharedData>,
    ) -> FinalizeOutcome {
        let submitted = self.submit_cleaning(key, provider, event, ctx, evidence, shared);
        submitted.await.0
    }

    /// `submit_terminal_evidence`, also naming what a late duplicate's own cleanup removed.
    pub(super) async fn submit_cleaning(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        event: TerminalEvent,
        ctx: FinalizeContext,
        evidence: TerminalEvidence,
        shared: Arc<SharedData>,
    ) -> (FinalizeOutcome, cleanup::DuplicateCleanup) {
        let none = cleanup::DuplicateCleanup::default();
        let key = if evidence.episode_captured {
            if !key.matches_episode_nonce(evidence.turn_nonce.as_deref()) {
                return (FinalizeOutcome::Deferred, none);
            }
            key.with_episode_nonce(evidence.turn_nonce.as_deref())
        } else {
            key
        };
        if let Some(snapshot) = evidence.claim_snapshot.as_ref() {
            cleanup::ensure_synthetic_claim_marker_before_clear(key, &provider, Some(snapshot));
        }
        let cleanup_snapshot = evidence.claim_snapshot.clone();
        let probed_tmux = evidence.probed_tmux_session.clone();
        let (ack, rx) = oneshot::channel();
        if self
            .tx
            .send(FinalizeMsg::Terminal {
                key,
                provider: provider.clone(),
                event: event.clone(),
                ctx,
                evidence,
                shared: shared.clone(),
                ack,
            })
            .is_err()
        {
            return (FinalizeOutcome::AlreadyFinalized, none);
        }
        let Ok(out) = rx.await else {
            return (FinalizeOutcome::AlreadyFinalized, none);
        };
        if matches!(out, FinalizeOutcome::AlreadyFinalized)
            && !(key.episode.is_none() && key.generation != shared.restart.current_generation)
            && !event.is_mute_settlement()
        {
            let cleaned = cleanup::already_finalized_active_state(
                key,
                &provider,
                &event,
                ctx,
                &shared,
                RuntimeWitness {
                    native_prepared_before: None,
                    probed_tmux: probed_tmux.as_deref(),
                    claim_snapshot: cleanup_snapshot.as_ref(),
                },
            )
            .await;
            return (out, cleaned);
        }
        (out, none)
    }

    /// The policy close's own submission: a lost send or ACK is `Unconfirmed`, never the
    /// ordinary `AlreadyFinalized` and its compensation.
    pub(in crate::services::discord) async fn submit_policy_close(
        &self,
        intent: PolicyCloseIntent,
        shared: Arc<SharedData>,
    ) -> PolicyCloseOutcome {
        use crate::services::turn_orchestrator::policy_close::Point;
        let trace = intent.request.trace.clone();
        trace.note(Point::SubmitAttempt, 1);
        let (ack, rx) = oneshot::channel();
        let msg = FinalizeMsg::PolicyClose {
            intent: Box::new(intent),
            shared,
            ack,
        };
        let sent = self.tx.send(msg).is_ok();
        trace.note(Point::SendAccepted, u64::from(sent));
        if !sent {
            #[cfg(any(test, feature = "test-support"))]
            trace.not_run(
                crate::services::turn_orchestrator::policy_close::test_hooks::Branch::SendFailed,
            );
            return PolicyCloseOutcome::Unconfirmed(PolicyStage::FinalizerSend);
        }
        let acked = rx.await;
        trace.note(Point::AckObserved, u64::from(acked.is_ok()));
        acked.unwrap_or(PolicyCloseOutcome::Unconfirmed(PolicyStage::FinalizerAck))
    }
}

#[cfg(all(test, unix))]
mod host_terminated_tests {
    use super::*;
    use serenity::model::id::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    #[test]
    fn m1_natural_terminal_wins_preserves_successor() {
        let _lock = crate::config::shared_test_env_lock();
        let _root = crate::config::TestRuntimeRootGuard::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let shared = super::super::super::make_shared_data_for_tests();
                let channel = ChannelId::new(5_340_111);
                let key = TurnKey::new(channel, 41, shared.restart.current_generation);
                let fin = &shared.turn_finalizer;
                fin.register_start(key, ProviderKind::Claude, RelayOwnerKind::None, &shared);
                let first = fin
                    .submit_terminal(
                        key,
                        ProviderKind::Claude,
                        TerminalEvent::Complete,
                        FinalizeContext::watcher(),
                        shared.clone(),
                    )
                    .await;
                assert!(matches!(first, FinalizeOutcome::Finalized { .. }));
                let successor = Arc::new(CancelToken::new());
                shared
                    .mailbox(channel)
                    .restore_active_turn(successor.clone(), UserId::new(7), MessageId::new(41))
                    .await;
                shared
                    .dispatch
                    .thread_parents
                    .insert(ChannelId::new(99), channel);
                shared.restart.global_active.store(1, Ordering::Relaxed);
                let late = fin
                    .submit_terminal(
                        key,
                        ProviderKind::Claude,
                        TerminalEvent::HostTerminated,
                        FinalizeContext::host_terminated(),
                        shared.clone(),
                    )
                    .await;
                assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
                let active = shared
                    .mailbox(channel)
                    .snapshot()
                    .await
                    .cancel_token
                    .unwrap();
                assert!(Arc::ptr_eq(&active, &successor));
                assert!(!successor.cancelled.load(Ordering::Relaxed));
                assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
                assert_eq!(
                    shared
                        .dispatch
                        .thread_parents
                        .get(&ChannelId::new(99))
                        .map(|v| *v),
                    Some(channel)
                );
            });
    }

    #[test]
    fn m1_host_terminated_enqueues_no_abandoned_card() {
        let _lock = crate::config::shared_test_env_lock();
        let _root = crate::config::TestRuntimeRootGuard::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let shared = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(5_340_112);
        let key = TurnKey::new(channel, 42, shared.restart.current_generation);
        let snapshot = super::super::cleanup::SyntheticClaimSnapshot {
            recovery_actor: None,
            user_msg_id: 42,
            turn_nonce: None,
            turn_source_external: false,
            relay_owner_watcher: false,
            injected_prompt_message_id: None,
            tmux_session_name: None,
            started_at: "2026-10-10T00:00:00Z".into(),
            status_message_id: Some(43),
            status_panel_generation: 1,
            save_generation: 1,
            current_tool_line: None,
            turn_start_offset: None,
            relay_ownership_only: false,
            relay_owner_kind: RelayOwnerKind::None,
        };
        super::super::cleanup::enqueue_terminal_status_panel_reconcile(
            key,
            &ProviderKind::Claude,
            &TerminalEvent::HostTerminated,
            Some(&snapshot),
            &shared,
        );
        assert!(
            super::super::super::abandon_request_store::load_pending(
                &ProviderKind::Claude,
                &shared.token_hash
            )
            .is_empty()
        );
        super::super::cleanup::enqueue_terminal_status_panel_reconcile(
            key,
            &ProviderKind::Claude,
            &TerminalEvent::Complete,
            Some(&snapshot),
            &shared,
        );
        assert_eq!(
            super::super::super::abandon_request_store::load_pending(
                &ProviderKind::Claude,
                &shared.token_hash
            )
            .len(),
            1,
            "positive control must really enqueue the card"
        );
    }
}
