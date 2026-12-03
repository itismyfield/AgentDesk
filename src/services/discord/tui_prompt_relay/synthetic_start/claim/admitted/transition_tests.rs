use super::*;
use crate::services::discord::inflight;
use crate::services::discord::tui_prompt_relay::synthetic_start::claim::{
    SyntheticClaimIdentity, SyntheticClaimPreparation,
};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};
use tokio::sync::OwnedMutexGuard;

struct Fixture {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    logical: String,
    output: PathBuf,
    anchor: MessageId,
    lease: ExternalInputRelayLease,
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_non_herdr_fence_survives_an_unknown_exact_lookup_without_bypassing_the_actor_pin() {
    use super::super::super::admission_fence::AdmissionFence;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, load_hosted_execution_pg,
    };
    use dedupe::hosted_source::tests::Fixture as SourceFixture;

    let source_fixture = SourceFixture::new();
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgresql://test:test@127.0.0.1:1/not_connected")
        .unwrap();
    pool.close().await;
    let mut fixture = Fixture::new(source_fixture.root.path(), 7_186_781);
    fixture.lease.session_key = Some("closed-pool-exact-session".into());
    Arc::get_mut(&mut fixture.shared).unwrap().pg_pool = Some(pool.clone());
    crate::services::tmux_common::host_marker::record_tmux_host_marker(&fixture.logical);
    assert_eq!(
        dedupe::hosted_source::herdr_evidence(fixture.channel.get(), &fixture.logical, None),
        Ok(false)
    );
    assert!(matches!(
        load_hosted_execution_pg(
            &pool,
            HostedLookupKey::SessionKey(fixture.lease.session_key.as_deref().unwrap()),
        )
        .await,
        HostedLookup::Unknown(why) if why.to_ascii_lowercase().contains("closed")
    ));
    let log_path = source_fixture.root.path().join("nonherdr-unknown.log");
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(std::fs::File::create(&log_path).unwrap())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _logs = tracing::subscriber::set_default(subscriber);
    let fence = AdmissionFence::capture(
        &fixture.shared,
        &fixture.provider,
        fixture.channel,
        &fixture.logical,
        &fixture.lease,
        None,
    )
    .await
    .unwrap_or_else(|error| {
        panic!("the non-Herdr production fence refused its lookup outage: {error}")
    });
    assert!(fence.hosted_identity().is_none());
    fence.revalidate().await.unwrap();
    drop(fence);
    assert!(matches!(
        bridge_handoff::capture_session_pin(&fixture.shared, fixture.lease.session_key.as_deref())
            .await,
        Err(why) if why.to_ascii_lowercase().contains("closed")
    ));
    let claim = claim_tui_direct_synthetic_turn_prepared(fixture.prepared(None)).await;
    assert!(
        !claim.claimed,
        "a hosted lookup fallback must not bypass the existing unavailable PG actor pin"
    );
    fixture.assert_quiet().await;
    assert!(
        std::fs::read_to_string(log_path)
            .unwrap()
            .contains("synthetic_nonherdr_hosted_lookup_unknown")
    );

    let strict_channel = 7_186_782;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("closed-pool-herdr-node"),
        &[(strict_channel, "closed-pool-herdr-node")],
    );
    let mut strict = Fixture::new(source_fixture.root.path(), strict_channel);
    strict.lease.session_key = fixture.lease.session_key.clone();
    Arc::get_mut(&mut strict.shared).unwrap().pg_pool = Some(pool);
    assert!(crate::config::session_hosts::herdr_endpoint(strict_channel).is_some());
    assert!(
        !claim_tui_direct_synthetic_turn_prepared(strict.prepared(None))
            .await
            .claimed,
        "an unavailable exact lookup must still refuse an affirmative Herdr input"
    );
    strict.assert_quiet().await;
}

impl Fixture {
    fn new(root: &Path, id: u64) -> Self {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(id);
        let logical = format!("borrowed-transition-claim-{id}");
        let output = root.join(format!("{id}.jsonl"));
        std::fs::write(&output, b"").unwrap();
        dedupe::register_tmux_runtime_binding(
            &logical,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: output.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: None,
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let mut lease = ExternalInputRelayLease::unassigned(Some(id));
        lease.turn_id = Some(format!("original-external-turn-{id}"));
        lease.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        lease.relay_owner = ExternalInputRelayOwner::BridgeAdapter;
        let lease = dedupe::record_external_input_turn_lease("claude", &logical, lease);
        Self {
            shared,
            provider: ProviderKind::Claude,
            channel,
            logical,
            output,
            anchor: MessageId::new(id + 1),
            lease,
        }
    }

    fn prepared<'a>(
        &'a self,
        transition: Option<&'a OwnedMutexGuard<()>>,
    ) -> SyntheticClaimPreparation<'a> {
        SyntheticClaimPreparation {
            identity: SyntheticClaimIdentity {
                shared: &self.shared,
                provider: &self.provider,
                channel_id: self.channel,
                tmux_session_name: &self.logical,
                prompt_text: "an already submitted input",
                anchor_message_id: self.anchor,
                lease: &self.lease,
                register_deferred_start: false,
                native_turn: None,
                transition,
            },
            output_path: Some(self.output.clone()),
            start_offset: 0,
            relay_owner: ExternalInputRelayOwner::BridgeAdapter,
            relay_owner_kind: RelayOwnerKind::None,
        }
    }

    async fn assert_quiet(&self) {
        let actor = crate::services::discord::mailbox_snapshot(&self.shared, self.channel).await;
        assert!(actor.cancel_token.is_none());
        assert!(actor.active_user_message_id.is_none());
        assert!(
            inflight::load_inflight_state_read_only(&self.provider, self.channel.get()).is_none()
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn prepared_claim_rejects_a_guard_for_another_channel_runtime_or_mutex() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    for (index, foreign_kind) in ["channel", "runtime", "mutex"].into_iter().enumerate() {
        let fixture = Fixture::new(root.path(), 7_186_712 + index as u64 * 10);
        let foreign_runtime = crate::services::discord::make_shared_data_for_tests();
        let other = match foreign_kind {
            "channel" => fixture
                .shared
                .session_transition_locks
                .lock(ChannelId::new(fixture.channel.get() + 2)),
            "runtime" => foreign_runtime
                .session_transition_locks
                .lock(fixture.channel),
            _ => Arc::new(tokio::sync::Mutex::new(())),
        };
        let foreign = other.clone().lock_owned().await;
        assert!(
            fixture
                .shared
                .session_transition_locks
                .lock(fixture.channel)
                .try_lock_owned()
                .is_ok(),
            "the actual target mutex starts free"
        );
        let claim =
            claim_tui_direct_synthetic_turn_prepared(fixture.prepared(Some(&foreign))).await;
        assert!(
            !claim.claimed,
            "a foreign {foreign_kind} guard granted actor admission"
        );
        fixture.assert_quiet().await;
        assert!(
            other.clone().try_lock_owned().is_err(),
            "the failed borrowed claim released the foreign caller's guard"
        );
        assert!(
            fixture
                .shared
                .session_transition_locks
                .lock(fixture.channel)
                .try_lock_owned()
                .is_ok(),
            "a rejected guard must not retain the target transition"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn failed_existing_actor_readoption_preserves_the_original_actor_and_saved_row() {
    use crate::services::discord::tui_prompt_relay::synthetic_start::bridge_handoff;
    use std::sync::atomic::Ordering;

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let fixture = Fixture::new(root.path(), 7_186_752);
    let held = fixture
        .shared
        .session_transition_locks
        .lock(fixture.channel)
        .lock_owned()
        .await;
    assert!(
        claim_tui_direct_synthetic_turn_prepared(fixture.prepared(Some(&held)))
            .await
            .claimed
    );
    let before = crate::services::discord::mailbox_snapshot(&fixture.shared, fixture.channel).await;
    let original = before.cancel_token.clone().unwrap();
    let row =
        inflight::load_inflight_state_read_only(&fixture.provider, fixture.channel.get()).unwrap();
    let row_bytes = serde_json::to_vec(&row).unwrap();
    let active_count = fixture.shared.restart.global_active.load(Ordering::SeqCst);
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    *bridge_handoff::ADMISSION_PAUSE.lock().unwrap() =
        Some((fixture.channel.get(), entered.clone(), resume.clone()));
    let change = async {
        tokio::time::timeout(std::time::Duration::from_secs(1), entered.notified())
            .await
            .expect("the real readoption reached its post-admission checkpoint");
        let current =
            crate::services::discord::mailbox_snapshot(&fixture.shared, fixture.channel).await;
        assert!(
            current
                .cancel_token
                .as_ref()
                .is_some_and(|actor| Arc::ptr_eq(actor, &original)),
            "readoption must still refer to the original allocation"
        );
        dedupe::install_herdr_execution(&fixture.logical, "a-newly-observed-execution");
        dedupe::admit_herdr_execution(&fixture.logical, "a-newly-observed-execution");
        resume.notify_one();
    };
    let (retry, ()) = tokio::join!(
        claim_tui_direct_synthetic_turn_prepared(fixture.prepared(Some(&held))),
        change,
    );
    assert!(
        !retry.claimed,
        "the changed host trace must refuse the late save"
    );
    let after = crate::services::discord::mailbox_snapshot(&fixture.shared, fixture.channel).await;
    assert!(
        after
            .cancel_token
            .as_ref()
            .is_some_and(|actor| Arc::ptr_eq(actor, &original)),
        "failure cleanup must not release an actor that this attempt did not create"
    );
    assert_eq!(after.active_user_message_id, before.active_user_message_id);
    assert_eq!(after.active_turn_nonce, before.active_turn_nonce);
    assert!(!original.cancelled.load(Ordering::SeqCst));
    assert_eq!(
        fixture.shared.restart.global_active.load(Ordering::SeqCst),
        active_count
    );
    let after_row =
        inflight::load_inflight_state_read_only(&fixture.provider, fixture.channel.get()).unwrap();
    assert_eq!(serde_json::to_vec(&after_row).unwrap(), row_bytes);
    assert!(
        fixture
            .shared
            .session_transition_locks
            .lock(fixture.channel)
            .try_lock_owned()
            .is_err()
    );
}

impl Fixture {
    /// The row a lost allocation left behind for this anchor: no live actor, no witness.
    fn seed_persisted_episode(&self, nonce: Option<&str>) -> InflightTurnState {
        let mut row = build_tui_direct_synthetic_inflight_state(
            self.provider.clone(),
            self.channel,
            self.anchor,
            None,
            "an already submitted input",
            &self.logical,
            Some(self.output.as_path()),
            0,
            &self.lease,
            RelayOwnerKind::None,
        );
        row.turn_nonce = nonce.map(str::to_owned);
        inflight::save_inflight_state(&row).unwrap();
        inflight::load_inflight_state_read_only(&self.provider, self.channel.get()).unwrap()
    }

    fn row(&self) -> InflightTurnState {
        inflight::load_inflight_state_read_only(&self.provider, self.channel.get()).unwrap()
    }
}

#[derive(Clone, Copy, Debug)]
enum FenceRace {
    SameEpisodeAdvanced,
    SuccessorEpisode,
    SameNonceOtherAllocation,
}

/// A change that lands while the transition waits on its last fence refuses the N2 save: the
/// row keeps whatever the racing writer left, and the claim's own fresh actor is released.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn synthetic_readoption_replaced_episode_7219() {
    use crate::services::discord::tui_prompt_relay::synthetic_start::bridge_handoff;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let races = [
        FenceRace::SameEpisodeAdvanced,
        FenceRace::SuccessorEpisode,
        FenceRace::SameNonceOtherAllocation,
    ];
    for (index, race) in races.into_iter().enumerate() {
        let fixture = Fixture::new(root.path(), 7_219_721 + 10 * index as u64);
        let persisted = fixture.seed_persisted_episode(Some("lost-allocation-n1"));
        let pause = || {
            let (entered, resume) = (
                Arc::new(tokio::sync::Notify::new()),
                Arc::new(tokio::sync::Notify::new()),
            );
            *bridge_handoff::PREPARE_PAUSE.lock().unwrap() =
                Some((fixture.channel.get(), entered.clone(), resume.clone()));
            (entered, resume)
        };
        let (prepared, resume_prepared) = pause();
        let racer = async {
            let wait = std::time::Duration::from_secs(5);
            tokio::time::timeout(wait, prepared.notified())
                .await
                .unwrap();
            let (refreshing, resume_refresh) = pause();
            resume_prepared.notify_one();
            tokio::time::timeout(wait, refreshing.notified())
                .await
                .expect("the re-adoption reached its last fence");
            let mut impostor = None;
            match race {
                FenceRace::SameEpisodeAdvanced => {
                    let mut advanced = persisted.clone();
                    advanced.full_response = "the same episode moved on".into();
                    inflight::save_inflight_state(&advanced).unwrap();
                }
                FenceRace::SuccessorEpisode => {
                    let mut successor = persisted.clone();
                    successor.turn_nonce = Some("successor-episode".into());
                    successor.born_generation += 1;
                    inflight::save_inflight_state(&successor).unwrap();
                }
                FenceRace::SameNonceOtherAllocation => {
                    let admitted = crate::services::discord::mailbox_snapshot(
                        &fixture.shared,
                        fixture.channel,
                    )
                    .await
                    .cancel_token
                    .unwrap();
                    let other = Arc::new(CancelToken::from_persisted_turn_nonce(
                        admitted.turn_nonce().map(str::to_owned),
                    ));
                    crate::services::discord::mailbox_finish_turn(
                        &fixture.shared,
                        &fixture.provider,
                        fixture.channel,
                    )
                    .await;
                    assert!(
                        crate::services::discord::mailbox_try_start_turn(
                            &fixture.shared,
                            fixture.channel,
                            other.clone(),
                            serenity::UserId::new(1),
                            fixture.anchor,
                        )
                        .await
                    );
                    impostor = Some(other);
                }
            }
            let raced = serde_json::to_vec(&fixture.row()).unwrap();
            resume_refresh.notify_one();
            (raced, impostor)
        };
        let (claim, (raced, impostor)) = tokio::join!(
            claim_tui_direct_synthetic_turn_prepared(fixture.prepared(None)),
            racer
        );
        assert!(!claim.claimed, "{race:?}: the late N2 save was accepted");
        assert_eq!(
            serde_json::to_vec(&fixture.row()).unwrap(),
            raced,
            "{race:?}: the racing row was overwritten"
        );
        let slot = crate::services::discord::mailbox_snapshot(&fixture.shared, fixture.channel)
            .await
            .cancel_token;
        match impostor {
            Some(other) => assert!(
                slot.is_some_and(|held| Arc::ptr_eq(&held, &other)),
                "{race:?}: the other allocation lost its slot"
            ),
            None => assert!(
                slot.is_none(),
                "{race:?}: the refused fresh actor kept the slot"
            ),
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn admitted_tui_claim_clears_the_recorded_idle_card_pg() {
    use crate::services::discord::session_idle_cleanup::test_support::{
        assert_cleared, discord, seed_for_channel,
    };
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "tui_claim_recap",
        "TUI admitted claim legacy card wiring",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let mut fixture = Fixture::new(root.path(), 7_274_203);
    Arc::get_mut(&mut fixture.shared).unwrap().pg_pool = Some(pool.clone());
    seed_for_channel(&pool, 4242, fixture.channel.get()).await;
    let (http, deletes, server) = discord("📦 응답 완료 · 이어서 질문 가능", true).await;
    let _http = crate::services::discord::shared_state::test_rest::install(http);
    let claim = claim_tui_direct_synthetic_turn_prepared(fixture.prepared(None)).await;
    assert!(
        claim.claimed,
        "the TUI fixture must reach the admitted production claim"
    );
    assert_cleared(&pool, &deletes, "the admitted TUI claim").await;
    server.abort();
    pool.close().await;
    db.drop().await;
}
