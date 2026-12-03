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
