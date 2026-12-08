use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
pub(in crate::services::discord::turn_bridge) use crate::services::tui_o::cutover::BodyClaim;
use crate::services::tui_o::cutover::{self, IdentityError};

/// TUI bodies follow destination membership on any gateway; uncertain selected identities are
/// held. Only read: a pending adoption stays pending, and a body claims at its transport instead.
pub(in crate::services::discord::turn_bridge) fn bridge_o_body_peek_decision(
    channel_id: ChannelId,
    inflight: &InflightTurnState,
    can_deliver_directly: bool,
) -> Result<bool, IdentityError> {
    let owned = bridge_body_claim(channel_id, inflight, can_deliver_directly)
        .peek_o_owns_tui_output_for_channel()?;
    Ok(cutover::o_keeps_body(
        channel_id.get(),
        owned,
        can_deliver_directly,
    ))
}

/// The claim a bridge body sends under, with the identity these decisions resolve.
pub(in crate::services::discord::turn_bridge) fn bridge_body_claim(
    channel_id: ChannelId,
    inflight: &InflightTurnState,
    can_deliver_directly: bool,
) -> BodyClaim<'static> {
    inflight
        .tui_body_claim(channel_id.get())
        .direct(can_deliver_directly)
}

/// Confirmed Claude or Codex TUI long answers never enter bridge W10c or W10d sends.
pub(super) fn confirmed_tui_long_body_blocked(
    provider: &ProviderKind,
    claim: Option<BodyClaim<'_>>,
) -> bool {
    matches!(
        (provider, claim.and_then(BodyClaim::confirmed_runtime_kind)),
        (ProviderKind::Claude, Some(RuntimeHandoffKind::ClaudeTui))
            | (ProviderKind::Codex, Some(RuntimeHandoffKind::CodexTui))
    )
}

/// Holds confirmed Claude or Codex TUI long answers before W10c/W10d without affecting notices.
pub(in crate::services::discord::turn_bridge) fn hold_confirmed_tui_long_body(
    channel_id: ChannelId,
    inflight: &InflightTurnState,
    notice_only: bool,
    preserve_inflight_for_cleanup_retry: &mut bool,
) -> bool {
    if !notice_only && inflight.is_confirmed_claude_or_codex_tui(channel_id.get()) {
        *preserve_inflight_for_cleanup_retry = true;
        return true;
    }
    false
}

/// A bridge long-chunk body sent under `claim`; confirmed Claude or Codex TUI answers, O-owned
/// channels, and held identities send nothing and read as a failed send.
pub(super) async fn claimed_send<T, F: std::future::Future<Output = Result<T, String>>>(
    provider: &ProviderKind,
    claim: Option<BodyClaim<'_>>,
    send: impl FnOnce() -> F,
) -> Result<T, String> {
    if confirmed_tui_long_body_blocked(provider, claim) {
        return Err("confirmed Claude/Codex TUI long body skipped legacy W10d".to_string());
    }
    cutover::BodySend::flatten(
        cutover::claim_then_send_at(cutover::BodySite::BridgeLongChunks, claim, send).await,
    )
}

/// The transport's own result, or `None` when O owns the channel or its identity is held and
/// nothing was sent.
pub(in crate::services::discord::turn_bridge) async fn sent_under<T, F>(
    claim: Option<BodyClaim<'_>>,
    send: impl FnOnce() -> F,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    match cutover::claim_then_send_at(cutover::BodySite::BridgeTerminal, claim, send).await {
        Ok(cutover::BodySend::Sent(sent)) => Some(sent),
        Ok(cutover::BodySend::OwnedByO) | Err(_) => None,
    }
}

#[cfg(test)]
mod first_admission_tests {
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
    use crate::services::tui_o::cutover::{BodySend, claim_then_send, test_override};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

    #[tokio::test]
    async fn bridge_factory_retains_only_its_own_admitted_turn_before_legacy_claim() {
        let channel = 8_165_301;
        let config = serde_json::from_value(serde_json::json!({"server":{}, "agents":[{"id":"first", "name":"first", "channels":{"codex":{"id":channel.to_string(), "runtime":"tui"}}}], "tui_o":{"writer":{"channels":[channel], "late_adopt":true}}})).unwrap();
        let boot = BootChannels::validate(&config)
            .unwrap()
            .seeded_for_test(&config, |_, _| {
                Ok(std::collections::BTreeMap::from([(
                    channel,
                    Adoption::Pending,
                )]))
            })
            .unwrap();
        let candidate = boot.candidate(channel).unwrap().clone();
        let boot_guard = test_override::force_boot(boot);
        let token = crate::services::provider::CancelToken::new();
        let admission = candidate
            .admit_first(channel, token.turn_nonce().unwrap(), "hi", "first", || {
                Ok(0)
            })
            .unwrap();
        let mut row = InflightTurnState::new(
            crate::services::provider::ProviderKind::Codex,
            channel,
            None,
            7,
            8,
            9,
            "hi".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        row.turn_nonce = Some("older-turn".into());
        let old = claim_then_send(
            Some(bridge_body_claim(ChannelId::new(channel), &row, true)),
            || async { 1 },
        );
        assert!(matches!(
            await_within(old, WAIT_CAP).await.unwrap(),
            BodySend::Sent(1)
        ));
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        let mut own = Box::pin(claim_then_send(
            Some(bridge_body_claim(ChannelId::new(channel), &row, true)),
            || async { 2 },
        ));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::future::Future::poll(own.as_mut(), &mut context).is_pending());
        assert_eq!(candidate.sends(), (1, 1));
        candidate.invalidate_first(token.turn_nonce(), None);
        assert!(matches!(
            await_within(own, WAIT_CAP).await.unwrap(),
            BodySend::Sent(2)
        ));
        assert_eq!(candidate.sends(), (2, 2));
        drop(admission);
        drop(boot_guard);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod routine_process_tests {
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::discord::turn_finalizer::tests::with_isolated_runtime_root;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::channel_policy::{Adoption, Candidate};
    use crate::services::tui_o::cutover::{
        BodySend, BodySite, IdentityError, claim_then_send_at, test_override,
    };
    use crate::services::tui_o::store::{OStore, StoreConfig};
    use crate::services::tui_o::writer::activation::{ActivationFacts, activate_with};
    use serde_json::{Value, json};

    fn thread(channel: u64, parent: u64, fresh: bool) -> Candidate {
        let surface = serde_json::from_value(json!({
        "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "fixture"
    }))
    .unwrap();
        assert!(cutover::record_thread_child(&surface, fresh));
        cutover::boot_snapshot()
            .unwrap()
            .child(channel)
            .unwrap()
            .unwrap()
            .candidate
    }

    fn row(channel: u64, parent: u64) -> Value {
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            8,
            9,
            "prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some("routine-output-nonce".into());
        let mut wire = serde_json::to_value(row).unwrap();
        wire["runtime_kind"] = json!("process_backend");
        wire["routine_presentation"] = json!({"process_thread": {
            "parent_channel_id": parent, "channel_id": channel, "provider": "claude",
            "turn_nonce": "routine-output-nonce"
        }});
        wire
    }

    fn peek(channel: u64, wire: Value) -> Result<bool, IdentityError> {
        let state = serde_json::from_value(wire).unwrap();
        bridge_o_body_peek_decision(ChannelId::new(channel), &state, false)
    }

    #[tokio::test]
    async fn i8372_process_claim_preserves_other_channel_and_turn_kind_decisions() {
        with_isolated_runtime_root(|| async {
            let (parent, channel, pending) = (9_837_201, 9_837_202, 9_837_203);
            let _boot = test_override::force_channels(&[(parent, ClaudeTui)]);
            let deferred = thread(channel, parent, false);
            let pending_candidate = thread(pending, parent, true);
            let verified = row(channel, parent);
            assert_eq!(peek(channel, verified.clone()), Ok(false));
            assert_eq!(deferred.sends(), (0, 0), "peek never reserves a send");

            for pointer in [
                "/routine_presentation/process_thread/parent_channel_id",
                "/routine_presentation/process_thread/channel_id",
                "/routine_presentation/process_thread/provider",
                "/routine_presentation/process_thread/turn_nonce",
                "/tmux_session_name",
                "/input_fifo_path",
                "/silent_turn",
            ] {
                let mut foreign = verified.clone();
                match pointer {
                    "/silent_turn" => foreign["silent_turn"] = json!(true),
                    "/tmux_session_name" => foreign["tmux_session_name"] = json!("another-pane"),
                    "/input_fifo_path" => foreign["input_fifo_path"] = json!("/test/fifo"),
                    _ => {
                        *foreign.pointer_mut(pointer).unwrap() = if pointer.ends_with("_id") {
                            json!(parent + 100)
                        } else {
                            json!("unrelated")
                        };
                    }
                }
                assert!(peek(channel, foreign).is_err(), "accepted {pointer}");
            }
            assert!(peek(pending, row(pending, parent)).is_err());
            assert_eq!(pending_candidate.peek(), Adoption::Pending);
            assert!(peek(channel + 100, verified.clone()).is_err());

            let mut unproved = verified.clone();
            unproved
                .as_object_mut()
                .unwrap()
                .remove("routine_presentation");
            let decision = peek(channel, unproved.clone());
            let Err(IdentityError::KindMismatch { expected, actual }) = decision else {
                panic!("expected a kind mismatch, got {decision:?}");
            };
            assert_eq!(expected, Some(ClaudeTui));
            assert_eq!(actual.as_str(), "process_backend");
            unproved["runtime_kind"] = json!("codex_tui");
            assert_eq!(
                peek(channel, unproved.clone()),
                Err(IdentityError::KindMismatch {
                    expected: Some(ClaudeTui),
                    actual: CodexTui,
                }),
            );
            assert_eq!(peek(channel + 100, unproved), Ok(false));
            assert_eq!(deferred.sends(), (0, 0));

            assert!(deferred.confirm_store_for_test());
            assert_eq!(
                peek(channel, verified),
                Ok(false),
                "O never reads a process result, so Legacy keeps it"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn i8372_process_claim_rechecks_o_adoption_and_counts_legacy_transport() {
        with_isolated_runtime_root(|| async {
            let (parent, first, second) = (9_837_211, 9_837_212, 9_837_213);
            let _boot = test_override::force_channels(&[(parent, ClaudeTui)]);
            let winner = thread(first, parent, false);
            let sender = thread(second, parent, false);
            let first_row = serde_json::from_value(row(first, parent)).unwrap();
            let second_row = serde_json::from_value(row(second, parent)).unwrap();
            let first_claim = bridge_body_claim(ChannelId::new(first), &first_row, false);
            assert_eq!(first_claim.peek_o_owns_tui_output_for_channel(), Ok(false));
            assert_eq!(
                claim_then_send_at(BodySite::BridgeTerminal, Some(first_claim), || async {
                    panic!("only the durable headless transport can send this body")
                })
                .await,
                Err::<BodySend<()>, _>(IdentityError::ChildDeliveryHeld),
            );
            assert!(winner.confirm_store_for_test());
            let sent = claim_then_send_at(BodySite::BridgeHeadless, Some(first_claim), || async {
                assert_eq!(winner.sends(), (1, 0));
            })
            .await;
            assert_eq!(sent, Ok(BodySend::Sent(())), "O committed first");
            assert_eq!(winner.sends(), (1, 1));
            assert_eq!(winner.peek(), Adoption::Committed);
            for kept in [Adoption::Held, Adoption::Released, Adoption::Pending] {
                *winner.lock_for_test() = kept;
                let claim = bridge_body_claim(ChannelId::new(first), &first_row, false);
                assert_eq!(
                    claim_then_send_at(BodySite::BridgeHeadless, Some(claim), || async {
                        panic!("the thread takes no process result here")
                    })
                    .await,
                    Err::<BodySend<()>, _>(IdentityError::ChildDeliveryHeld),
                    "{kept:?}"
                );
                assert_eq!(winner.peek(), kept, "a refusal decides nothing");
            }

            let stores = tempfile::tempdir().unwrap();
            let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, stores.path())
                .unwrap()
                .unwrap();
            let sent = claim_then_send_at(
                BodySite::BridgeHeadless,
                Some(bridge_body_claim(
                    ChannelId::new(second),
                    &second_row,
                    false,
                )),
                || async {
                    assert_eq!(sender.sends(), (1, 0));
                    assert_eq!(
                        activate_with(
                            &store,
                            second,
                            Ok(ActivationFacts::default()),
                            || Ok(false),
                            &sender,
                            || Ok(Vec::new()),
                        ),
                        Err("Legacy body send in flight".to_owned()),
                    );
                    assert!(store.read_init(second).unwrap().is_none());
                },
            )
            .await;
            assert_eq!(sent, Ok(BodySend::Sent(())));
            assert_eq!(sender.sends(), (1, 1));
            assert_eq!(sender.peek(), Adoption::Deferred);
        })
        .await;
    }

    // The gate leaves a pinned process result to Legacy, yet its row stays unknown to cleanup: a drain
    // that read the row as Legacy would delete the message only the row names.
    #[tokio::test]
    async fn i8372_process_row_is_unknown_to_cleanup_and_keeps_its_message() {
        use crate::services::discord::delete_ownership::reach_for_target;
        use crate::services::discord::recovery_engine::o_cut_recorder;
        use crate::services::discord::{inflight, status_panel_orphan_store as orphans};
        with_isolated_runtime_root(|| async {
            let (parent, channel, panel) = (9_837_221, 9_837_222, 9_837_223);
            let provider = ProviderKind::Claude;
            let _boot = test_override::force_channels(&[(parent, ClaudeTui)]);
            assert_eq!(thread(channel, parent, false).peek(), Adoption::Deferred);
            let mut state: InflightTurnState =
                serde_json::from_value(row(channel, parent)).unwrap();
            state.injected_prompt_message_id = Some(panel);
            inflight::save_inflight_state(&state).unwrap();
            let saved = inflight::load_inflight_state_read_only(&provider, channel).unwrap();
            let decision = bridge_o_body_peek_decision(ChannelId::new(channel), &saved, false);
            assert_eq!(decision, Ok(false));

            let reach = reach_for_target(&provider, channel);
            assert_eq!(reach, cutover::CleanupReach::Unknown);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let discord = o_cut_recorder::start(channel).await;
            orphans::enqueue(&provider, "hash", channel, panel);
            let cleared = orphans::drain(&discord.http, &shared, &provider, "hash").await;
            assert_eq!((cleared, discord.calls().len()), (0, 0), "deleted");
            let kept = orphans::is_queued(&provider, "hash", channel, panel);
            assert!(kept, "the kept panel stays queued");
        })
        .await;
    }
}
