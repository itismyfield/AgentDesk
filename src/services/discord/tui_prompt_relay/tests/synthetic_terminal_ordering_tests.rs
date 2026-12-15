use super::*;
use crate::services::agent_protocol::{NativeTerminalKind, StreamMessage};
use crate::services::discord::inflight::{self, InflightEpisodePin, InflightTurnIdentity};
use crate::services::provider::{ReadOutputResult, SessionProbe};
use crate::services::session_host;

#[test]
fn synthetic_terminal_duplicate_finalizer_preserves_same_nonce_recovery_actor() {
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(concat!(
        module_path!(),
        "::synthetic_terminal_duplicate_finalizer_preserves_same_nonce_recovery_actor"
    )) {
        return;
    }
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
            let output = std::fs::canonicalize(output).unwrap();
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
            let legacy_row = build_tui_direct_synthetic_inflight_state(
                provider.clone(), channel, anchor, None, "terminal ordering prompt", tmux,
                Some(&output), 0, &lease, RelayOwnerKind::None,
            );
            let original_actor = synthetic_start::tests::restore_legacy_claim(&shared, legacy_row).await;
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
            let start = original_row.turn_start_offset.unwrap();
            let (tx, frames) = std::sync::mpsc::channel();
            let (read, harvest) = crate::services::session_backend::read_claude_tui_output_file_until_result_with_harvest(
                output.to_str().unwrap(), start, tx, None, SessionProbe::process(|| true),
            ).unwrap();
            let ReadOutputResult::Completed { offset } = read else { panic!("{read:?}") };
            assert!(harvest.decoded_terminal);
            assert!(frames.try_iter().any(|frame| matches!(frame, StreamMessage::Done { .. })));
            let Some(crate::services::cluster::stream_relay::SourceFileIdentity::Unix { dev, ino }) = harvest.source_file
            else { panic!("missing captured file identity") };
            let mut anchored = original_row.clone();
            anchored.current_msg_id = anchor.get();
            let pin = InflightEpisodePin::from_state(&original_row);
            let mut locked = inflight::lock_inflight_episode(&provider, channel.get(), &pin).unwrap();
            assert_eq!(locked.persist_verified_under_guard(&anchored, "retained_terminal_fixture"),
                inflight::GuardedSaveOutcome::Saved);
            anchored = locked.state().clone();
            synthetic_start::bridge_handoff::preserve_stamped_source(&pin, &anchored);
            drop(locked);
            let mut baseline = anchored.clone();
            let identity = InflightTurnIdentity::from_state(&anchored);
            let frame = StreamMessage::ClaudeTuiTerminalDone {
                result: body.clone(),
                session_id: Some("native-ordering-session".into()),
                transcript_path: output.to_str().unwrap().into(),
                tmux_session_name: tmux.into(),
                turn_nonce: original_actor.turn_nonce().unwrap().into(),
                source_start: start,
                complete_record_end: offset,
                generation_mtime_ns: crate::services::discord::turn_stop::tmux_generation_file_mtime_ns(tmux),
                source_file_dev: dev,
                source_file_ino: ino,
                actor: Arc::downgrade(&original_actor),
                kind: NativeTerminalKind::Completed,
            };
            let (_, range, terminal, _) = anchored.admit_tui_terminal_frame(
                &mut baseline, &identity, true, (&shared, &original_actor), &body, frame,
            ).await.unwrap();
            assert!(terminal && range.is_some());
            assert!(crate::services::discord::outbound::delivery_record::read_record(&provider, channel.get())
                .is_none_or(|record| record.confirmed_deliveries.is_empty()), "admission is not a delivery receipt");
            let retained = crate::services::discord::inflight::load_inflight_state_read_only(&provider, channel.get())
                .expect("A's captured terminal remains recoverable");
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
