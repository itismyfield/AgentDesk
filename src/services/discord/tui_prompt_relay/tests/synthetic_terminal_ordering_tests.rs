//! A recovered synthetic terminal keeps a same-nonce successor actor from its duplicate finalizer.
use super::*;
use crate::services::session_host;

#[test]
fn synthetic_terminal_duplicate_finalizer_preserves_same_nonce_recovery_actor() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let _telemetry = crate::services::observability::lock_env_then_runtime();
    crate::services::observability::reset_for_tests();
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
        .block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let runtime = RuntimeHandoffKind::ClaudeTui;
            let channel = ChannelId::new(583_310_001);
            let anchor = MessageId::new(583_310_002_000_000);
            let tmux = "synthetic-terminal-ordering-5833";
            let generation_path = session_host::session_temp_path(tmux, "generation");
            std::fs::write(&generation_path, b"1").unwrap();
            let output = temp.path().join("transcript.jsonl");
            let body = "synthetic terminal publication keeps its original actor ".repeat(12);
            let user = serde_json::json!({"type":"user", "sessionId":"native-ordering-session", "message":{"content":"terminal ordering prompt"}});
            let assistant = serde_json::json!({"type":"assistant", "sessionId":"native-ordering-session", "message":{"content":[{"type":"text", "text":body}]}});
            let terminal = serde_json::json!({"type":"result", "session_id":"native-ordering-session", "subtype":"success", "result":body});
            std::fs::write(&output, format!("{user}\n{assistant}\n{terminal}\n")).unwrap();
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(tmux,
                crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                    runtime_kind: runtime,
                    output_path: output.to_str().unwrap().into(),
                    relay_output_path: None, input_fifo_path: None,
                    session_id: None, last_offset: 0, relay_last_offset: None,
                });
            let mut lease = ExternalInputRelayLease::unassigned(Some(channel.get()));
            lease.turn_id = Some("external-5833-terminal-ordering".into());
            lease.relay_owner = ExternalInputRelayOwner::BridgeAdapter;
            lease.runtime_kind = Some(runtime);
            let lease = crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
                provider.as_str(), tmux, lease);
            assert!(synthetic_start::claim_tui_direct_synthetic_turn(
                &shared, &provider, channel, tmux, "terminal ordering prompt", anchor, &lease,
            ).await.claimed);
            let original_actor = crate::services::discord::mailbox_snapshot(&shared, channel)
                .await.cancel_token.expect("synthetic admission retains A");
            let original_row = crate::services::discord::inflight::load_inflight_state_read_only(
                &provider, channel.get()).expect("synthetic admission persists A's row");
            assert_eq!(original_actor.turn_nonce(), original_row.turn_nonce.as_deref());
            {
                use crate::services::discord::turn_view_reconciler::{TurnViewTarget, TurnViewOwner, TurnViewIdentity};
                assert!(shared.turn_view_reconciler.note_turn_started(
                    &shared, TurnViewTarget::intake_user_message(channel, anchor),
                    TurnViewOwner::for_message(channel, anchor, original_row.born_generation),
                    TurnViewIdentity::IntakeShared, "admitted_source_fixture",
                ).await);
            }
            let gateway = Arc::new(S3Gateway { local_delivery: true, ..Default::default() });
            let (tx, rx) = mpsc::channel();
            let (reader_end_tx, reader_end_rx) = tokio::sync::oneshot::channel();
            let reader = super::synthetic_bridge_handoff_pg_tests::spawn_handoff_reader(
                &output, 0, tmux, tx, reader_end_tx,
            );
            let delivered = tokio::time::timeout(Duration::from_secs(5),
                claude_idle_bridge::stream_tui_idle_response_with_gateway(
                    &shared, provider.clone(), channel,
                    claude_idle_bridge::IdleBridgeSource {
                        tmux_session_name: tmux, output_path: &output, start_offset: 0,
                        prompt_text: "terminal ordering prompt", lease: &lease,
                    },
                    (Vec::new(), rx, Some(reader_end_rx)), gateway.clone(), 0,
                )).await.expect("terminal transport must settle");
            tokio::task::spawn_blocking(move || reader.join().unwrap()).await.unwrap();
            assert!(delivered.is_err(), "an unowned TUI answer cannot signal live completion");
            tokio::time::timeout(Duration::from_secs(5), async {
                while shared.restart.finalizing_turns.load(std::sync::atomic::Ordering::Acquire) != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("unresolved bridge finishes its postlude within a bound");
            assert!(crate::services::discord::outbound::delivery_record::read_record(&provider, channel.get())
                .is_none_or(|record| record.confirmed_deliveries.is_empty()), "the live bridge records no receipt");
            let retained = crate::services::discord::inflight::load_inflight_state_read_only(&provider, channel.get())
                .expect("the live bridge retains A's delivery obligation");
            assert_eq!(retained.turn_nonce, original_row.turn_nonce);
            assert_eq!(retained.full_response, body);
            assert!(!retained.terminal_delivery_committed);
            assert!(crate::services::discord::mailbox_snapshot(&shared, channel).await.cancel_token
                .is_some_and(|current| Arc::ptr_eq(&current, &original_actor)), "A owns the turn until recovery");
            assert!(!original_actor.cancelled.load(std::sync::atomic::Ordering::Acquire));
            let http = Arc::new(serenity::Http::new("Bot test-token"));
            let recovered = tokio::time::timeout(Duration::from_secs(5),
                crate::services::discord::recovery_engine::recover_idle_partial_response_from_ready_source(
                    &http, &shared, &retained, &output, gateway.as_ref(),
                )).await.expect("dormant recovery stays within its bound");
            assert!(recovered, "retained recovery settles A; gateway traffic: {}", gateway.traffic_dump());
            let record = crate::services::discord::outbound::delivery_record::read_record(&provider, channel.get()).unwrap();
            assert_eq!(record.confirmed_deliveries.len(), 1, "one exact receipt settles the original obligation");
            assert_eq!(record.confirmed_deliveries[0].source.turn_nonce, original_actor.turn_nonce().unwrap());
            assert!(crate::services::discord::inflight::load_inflight_state_read_only(&provider, channel.get()).is_none());
            assert!(gateway.bodies.lock().unwrap().iter().any(|sent| sent.contains(&body)));
            assert!(crate::services::discord::mailbox_snapshot(&shared, channel).await.cancel_token.is_none(),
                "A releases only after its recovered publication");
            let replacement = Arc::new(CancelToken::from_persisted_turn_nonce(
                original_actor.turn_nonce().map(str::to_owned)));
            crate::services::discord::mailbox_recovery_kickoff(
                &shared, channel, replacement.clone(),
                serenity::UserId::new(TUI_DIRECT_SYNTHETIC_OWNER_USER_ID), Some(anchor),
            ).await;
            crate::services::discord::inflight::save_inflight_state(&original_row).unwrap();
            let mut snapshot = crate::services::discord::turn_finalizer::SyntheticClaimSnapshot::from_row(&original_row);
            snapshot.recovery_actor = Some(Arc::downgrade(&original_actor));
            let duplicate_outcome = shared.turn_finalizer.submit_terminal_with_claim_snapshot(
                crate::services::discord::turn_finalizer::TurnKey::new(
                    channel, original_row.effective_finalizer_turn_id(), shared.restart.current_generation,
                ).with_episode_nonce(original_row.turn_nonce.as_deref()),
                provider.clone(), crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                crate::services::discord::turn_finalizer::FinalizeContext::bridge(), Some(snapshot), shared.clone(),
            ).await;
            assert!(matches!(duplicate_outcome,
                crate::services::discord::turn_finalizer::FinalizeOutcome::AlreadyFinalized));
            let after = crate::services::discord::mailbox_snapshot(&shared, channel).await;
            assert!(after.cancel_token.as_ref().is_some_and(|active| Arc::ptr_eq(active, &replacement)),
                "same-nonce RecoveryKickoff actor survives A's duplicate finalizer");
            assert!(!replacement.cancelled.load(std::sync::atomic::Ordering::Acquire));
            let row = crate::services::discord::inflight::load_inflight_state_read_only(
                &provider, channel.get()).expect("same-episode successor's row survives");
            assert_eq!(row.current_msg_id, original_row.current_msg_id,
                "A must not change the anchor held when B acquired the mailbox");
        });
}
