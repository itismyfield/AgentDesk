use super::{claude_terminal_fixture_tests::Fixture, *};
use crate::services::discord::make_shared_data_for_tests;
use crate::services::provider::CancelToken;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe as dedupe;
use serenity::all::UserId;
use std::sync::Arc;

#[test]
fn claude_terminal_range_admits_actual_file_and_retains_receipt_after_cursor_progress() {
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(concat!(
        module_path!(),
        "::claude_terminal_range_admits_actual_file_and_retains_receipt_after_cursor_progress"
    )) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let _dedupe = dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                let mut fixture = Fixture::new(
                    temp.path(),
                    1,
                    provider.clone(),
                    make_shared_data_for_tests(),
                )
                .await;
                let mut frame = fixture.frame();
                // A parsed terminal may omit result while the same reader streamed the body.
                if let StreamMessage::ClaudeTuiTerminalDone { result, .. } = &mut frame {
                    result.clear();
                }
                let (done, range, terminal) = fixture.admit(frame).await.unwrap();
                assert!(terminal);
                assert!(matches!(done, StreamMessage::Done { result, .. } if result == "answer"));
                let range = range.unwrap();
                assert_eq!(range.source.provider, provider.as_str());
                assert_eq!(range.source.range, (0, fixture.end));
                assert_eq!(range.source_file_identity, Some(fixture.file));
                let restored: InflightTurnState =
                    serde_json::from_slice(&fixture.durable()).unwrap();
                assert!(restored.request_owner_user_id == 42_001);
                assert_eq!(
                    restored.tui_terminal_source_file_identity,
                    Some(fixture.file),
                    "restart retains the actual opened FD captured before terminal publication"
                );
                assert_eq!(
                    restored.tui_terminal_generation_mtime_ns,
                    Some(fixture.generation)
                );
                assert_eq!(
                    TuiTerminalRange::from_retained_tui_terminal(&restored)
                        .unwrap()
                        .source,
                    range.source
                );
                let mut missing_generation = restored.clone();
                missing_generation.tui_terminal_generation_mtime_ns = None;
                assert!(missing_generation.requires_pinned_terminal_recovery());
                assert!(
                    TuiTerminalRange::from_retained_tui_terminal(&missing_generation).is_none()
                );
                let mut old_row = serde_json::to_value(&restored).unwrap();
                old_row
                    .as_object_mut()
                    .unwrap()
                    .remove("tui_terminal_source_file_identity");
                old_row
                    .as_object_mut()
                    .unwrap()
                    .remove("tui_terminal_generation_mtime_ns");
                assert!(
                    serde_json::from_value::<InflightTurnState>(old_row)
                        .unwrap()
                        .tui_terminal_source_file_identity
                        .is_none(),
                    "old rows carry no inferred FD proof"
                );
                assert!(range.revalidated_source(&fixture.local).unwrap().is_some());
                session_host::with_tmux_source_authority(&fixture.tmux, |authority| {
                    assert!(range.source_authority_is_live(authority));
                    assert!(range.source_receipt_is_live(authority));
                });
                let mut binding = dedupe::runtime_binding_for_tmux_session(&fixture.tmux).unwrap();
                binding.last_offset = fixture.end + 10;
                dedupe::register_tmux_runtime_binding(&fixture.tmux, binding);
                session_host::with_tmux_source_authority(&fixture.tmux, |authority| {
                    assert!(
                        !range.source_authority_is_live(authority),
                        "live native admission cannot publish after cursor advance"
                    );
                    assert!(range.source_receipt_is_live(authority));
                    let retained = TuiTerminalRange::from_retained_tui_terminal(&restored).unwrap();
                    assert_eq!(
                        retained.source_authority_is_live(authority),
                        provider == ProviderKind::Codex,
                        "only captured Codex recovery tolerates the startup observer cursor"
                    );
                });
                // Reusing the pathname in the same generation cannot lend its identity
                // to the old file descriptor, either for publication or receipt lookup.
                std::fs::rename(
                    &fixture.transcript,
                    fixture.transcript.with_extension("old"),
                )
                .unwrap();
                std::fs::write(&fixture.transcript, vec![b'x'; fixture.end as usize]).unwrap();
                assert!(range.receipt_source_path().is_none());
                assert!(range.revalidated_source(&fixture.local).unwrap().is_none());
            }
        });
}

#[test]
fn claude_terminal_range_rejects_unproven_source_and_same_nonce_successor_without_row_mutation() {
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(concat!(
        module_path!(),
        "::claude_terminal_range_rejects_unproven_source_and_same_nonce_successor_without_row_mutation"
    )) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let _dedupe = dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                for (index, defect) in [
                    "different-fd",
                    "rotated-file",
                    "generation",
                    "empty-range",
                    "reversed-range",
                    "beyond-eof",
                    "foreign-actor",
                    "successor",
                    "known-session-conflict",
                    "unobserved-binding-session",
                ]
                .into_iter()
                .enumerate()
                {
                    let mut fixture = Fixture::new(
                        temp.path(),
                        index as u64 + 10,
                        provider.clone(),
                        make_shared_data_for_tests(),
                    )
                    .await;
                    let mut frame = fixture.frame();
                    let mut foreign_actor = None;
                    if let StreamMessage::ClaudeTuiTerminalDone {
                        source_file_ino,
                        generation_mtime_ns,
                        source_start,
                        complete_record_end,
                        actor,
                        session_id,
                        ..
                    }
                    | StreamMessage::CodexTuiTerminalDone {
                        source_start,
                        complete_record_end,
                        session_id,
                        captured_source:
                            Some(crate::services::agent_protocol::CapturedTuiTerminalSource {
                                source_file_ino,
                                generation_mtime_ns,
                                actor,
                                ..
                            }),
                        ..
                    } = &mut frame
                    {
                        if defect != "unobserved-binding-session" {
                            *session_id = Some("observed-native-session".into());
                        }
                        match defect {
                            "different-fd" => *source_file_ino = source_file_ino.wrapping_add(1),
                            "rotated-file" => {
                                std::fs::rename(
                                    &fixture.transcript,
                                    fixture.transcript.with_extension("old"),
                                )
                                .unwrap();
                                std::fs::write(
                                    &fixture.transcript,
                                    vec![b'x'; fixture.end as usize],
                                )
                                .unwrap();
                            }
                            "generation" => *generation_mtime_ns += 1,
                            "empty-range" => *complete_record_end = *source_start,
                            "reversed-range" => *source_start = *complete_record_end + 1,
                            "beyond-eof" => *complete_record_end += 1,
                            "known-session-conflict" | "unobserved-binding-session" => {
                                let mut binding =
                                    dedupe::runtime_binding_for_tmux_session(&fixture.tmux)
                                        .unwrap();
                                binding.session_id = Some("bound-original-session".into());
                                dedupe::register_tmux_runtime_binding(&fixture.tmux, binding);
                                if defect == "known-session-conflict" {
                                    *session_id = Some("different-source-session".into());
                                }
                            }
                            "foreign-actor" | "successor" => {
                                let successor = Arc::new(CancelToken::from_persisted_turn_nonce(
                                    Some("same-nonce".into()),
                                ));
                                if defect == "foreign-actor" {
                                    *actor = Arc::downgrade(&successor);
                                } else {
                                    fixture
                                        .shared
                                        .mailbox(ChannelId::new(fixture.local.channel_id))
                                        .restore_active_turn(
                                            successor.clone(),
                                            UserId::new(fixture.local.request_owner_user_id),
                                            MessageId::new(fixture.local.user_msg_id),
                                        )
                                        .await;
                                }
                                foreign_actor = Some(successor);
                            }
                            _ => unreachable!(),
                        }
                    }
                    let before = fixture.durable();
                    let local_before = serde_json::to_value(&fixture.local).unwrap();
                    let binding_session_before =
                        dedupe::runtime_binding_for_tmux_session(&fixture.tmux)
                            .unwrap()
                            .session_id;
                    assert!(
                        fixture.admit(frame).await.is_err(),
                        "{defect} must preserve the obligation"
                    );
                    assert_eq!(fixture.durable(), before, "{defect} cannot write the row");
                    assert_eq!(serde_json::to_value(&fixture.local).unwrap(), local_before);
                    assert_eq!(
                        dedupe::runtime_binding_for_tmux_session(&fixture.tmux)
                            .unwrap()
                            .session_id,
                        binding_session_before,
                        "{defect} cannot upgrade the binding"
                    );
                    if defect == "successor" {
                        let current = crate::services::discord::mailbox_snapshot(
                            &fixture.shared,
                            ChannelId::new(fixture.local.channel_id),
                        )
                        .await;
                        assert!(
                            current
                                .cancel_token
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(
                                    current,
                                    foreign_actor.as_ref().unwrap()
                                ))
                        );
                    }
                }
            }
        });
}
