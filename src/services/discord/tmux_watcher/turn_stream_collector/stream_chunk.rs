use super::*;
use crate::services::cluster::stream_relay::{SourceFileIdentity, SourceWitness};
use std::ops::ControlFlow;

pub(super) struct StreamChunkState<'a> {
    pub(super) shared: &'a Arc<SharedData>,
    pub(super) watcher_provider: &'a ProviderKind,
    pub(super) tmux_session_name: &'a str,
    pub(super) channel_id: ChannelId,
    pub(super) watcher_instance_id: u64,
    pub(super) source_authority: WatcherSourceAuthority,
    pub(super) mixed_read_provenance: &'a mut bool,
    pub(super) retained_source: bool,
    pub(super) read_witness: Option<SourceWitness>,
    pub(super) chunk: &'a [u8],
    pub(super) off: u64,
    pub(super) file_identity: SourceFileIdentity,
    pub(super) current_offset: &'a mut u64,
    pub(super) ready_for_input_tracker: &'a mut crate::services::provider::ReadyForInputIdleTracker,
    pub(super) utf8_decoder: &'a mut Utf8ChunkDecoder,
    pub(super) all_data: &'a mut String,
    pub(super) all_data_start_offset: &'a mut u64,
    pub(super) state: &'a mut StreamLineState,
    pub(super) full_response: &'a mut String,
    pub(super) tool_state: &'a mut WatcherToolState,
    pub(super) turn_identity_for_panel:
        &'a Option<crate::services::discord::inflight::InflightTurnIdentity>,
    pub(super) producer_registry: &'a Arc<RelayProducerRegistry>,
    pub(super) cached_relay_producer: &'a mut Option<RelayProducer>,
    pub(super) all_data_fully_mirrored_to_session_relay: &'a mut bool,
    pub(super) all_data_session_bound_relay_ack: &'a mut Option<SessionBoundRelayAckTarget>,
    pub(super) all_data_first_forwarded_relay_sequence: &'a mut Option<u64>,
    pub(super) session_bound_relay_turn_fully_mirrored: &'a mut bool,
    pub(super) session_bound_relay_turn_first_forwarded_sequence: &'a mut Option<u64>,
    pub(super) split_trailing_turn_follows: &'a mut bool,
    pub(super) last_output_at: &'a mut tokio::time::Instant,
    pub(super) single_message_panel_footer_mode: bool,
    pub(super) last_status_update: &'a mut tokio::time::Instant,
    pub(super) found_result: &'a mut bool,
    pub(super) terminal_kind: &'a mut Option<WatcherTerminalKind>,
    pub(super) terminal_evidence_offset: &'a mut Option<u64>,
    pub(super) soft_terminal_seen_at: &'a mut Option<tokio::time::Instant>,
    pub(super) is_prompt_too_long: &'a mut bool,
    pub(super) stale_resume_detected: &'a mut bool,
    pub(super) task_notification_kind: &'a mut Option<TaskNotificationKind>,
    pub(super) task_notification_context: &'a mut Option<
        crate::services::discord::task_notification_delivery::TaskNotificationContext,
    >,
    pub(super) assistant_text_seen: &'a mut bool,
    pub(super) fresh_assistant_text_seen: &'a mut bool,
}

// Apply one nonempty read before the monitor claim and streaming status phases.
pub(super) fn process_stream_chunk(
    phase: StreamChunkState<'_>,
) -> ControlFlow<(), (bool, SupervisorRelayForward)> {
    let StreamChunkState {
        shared,
        watcher_provider,
        tmux_session_name,
        channel_id,
        watcher_instance_id,
        source_authority,
        mixed_read_provenance,
        retained_source,
        read_witness,
        chunk,
        off,
        file_identity,
        current_offset,
        ready_for_input_tracker,
        utf8_decoder,
        all_data,
        all_data_start_offset,
        state,
        full_response,
        tool_state,
        turn_identity_for_panel,
        producer_registry,
        cached_relay_producer,
        all_data_fully_mirrored_to_session_relay,
        all_data_session_bound_relay_ack,
        all_data_first_forwarded_relay_sequence,
        session_bound_relay_turn_fully_mirrored,
        session_bound_relay_turn_first_forwarded_sequence,
        split_trailing_turn_follows,
        last_output_at,
        single_message_panel_footer_mode,
        last_status_update,
        found_result,
        terminal_kind,
        terminal_evidence_offset,
        soft_terminal_seen_at,
        is_prompt_too_long,
        stale_resume_detected,
        task_notification_kind,
        task_notification_context,
        assistant_text_seen,
        fresh_assistant_text_seen,
    } = phase;
    let authority = if retained_source {
        // This is the original opened descriptor, not a new file/marker
        // pair observed through a path that may have been replaced.
        WatcherSourceAuthority {
            source_file: file_identity,
            ..source_authority
        }
    } else {
        source_authority_for_read(
            source_authority,
            tmux_session_name,
            read_witness,
            file_identity,
        )
    };
    *current_offset = off;
    ready_for_input_tracker.record_output();
    let chunk_start = current_offset.saturating_sub(chunk.len() as u64);
    let decoded_chunk =
        utf8_decoder.decode_source_for_buffer(chunk, chunk_start, authority, all_data);
    *mixed_read_provenance |= decoded_chunk.mixed_read_provenance;
    tool_state.set_native_codex_read_source(
        o_evidence_source(
            source_authority,
            *mixed_read_provenance
                || !retained_source
                || file_identity != source_authority.source_file,
        ),
        source_authority.relay_epoch(),
    );
    let authority = authority_for_decoded_text(authority, decoded_chunk.mixed_read_provenance);
    // Defer forwarding until parsing attaches the terminal fence.
    let chunk_buffer_was_empty = all_data.is_empty();
    if chunk_buffer_was_empty {
        *all_data_start_offset = decoded_chunk.start_offset.unwrap_or(chunk_start);
    }
    if decoded_chunk.text.is_empty() && all_data.is_empty() {
        return ControlFlow::Break(());
    }
    all_data.push_str(&decoded_chunk.text);
    let chunk_buffer_start_offset = *all_data_start_offset;
    let chunk_buffer_len = all_data.len();
    let turn_terminal_start_offset = turn_identity_for_panel
        .as_ref()
        .and_then(|identity| identity.turn_start_offset)
        .unwrap_or(chunk_buffer_start_offset);
    let outcome = process_watcher_lines_for_turn(
        all_data,
        state,
        full_response,
        tool_state,
        Some(chunk_buffer_start_offset),
        Some(turn_terminal_start_offset),
    );
    #[cfg(any(test, feature = "test-support"))]
    o_test::response_inner(watcher_provider.clone(), channel_id, full_response.clone());
    // #3041 P1-3 (Part a, B1): deferred forward of THIS streaming
    // chunk. `outcome.found_result` now tells us whether this is
    // the RESULT-bearing chunk; if so it rides a TERMINAL frame
    // carrying the commit fence (consumed_end + pinned identity).
    // E5 (#2412): every decoded chunk is still pushed into the
    // relay MPSC; only the terminality of the frame changed.
    let chunk_forward = forwarded_chunk(
        &decoded_chunk.text,
        chunk_buffer_len,
        chunk_buffer_start_offset,
        outcome.pre_turn_bytes_skipped,
        authority,
        watcher_instance_id,
    );
    let streaming_terminal_fence = watcher_terminal_commit_fence(
        outcome.found_result,
        chunk_buffer_start_offset,
        terminal_event_consumed_offset(*current_offset, all_data),
        turn_identity_for_panel.as_ref(),
        tmux_session_name,
    );
    let chunk_forwarded_to_session_relay = forward_turn_chunk_to_supervisor_relay(
        tmux_session_name,
        &chunk_forward,
        all_data.len(),
        producer_registry,
        cached_relay_producer,
        turn_identity_for_panel.as_ref(),
        streaming_terminal_fence,
    );
    apply_streaming_supervisor_relay_forward(
        all_data_fully_mirrored_to_session_relay,
        all_data_session_bound_relay_ack,
        all_data_first_forwarded_relay_sequence,
        session_bound_relay_turn_fully_mirrored,
        session_bound_relay_turn_first_forwarded_sequence,
        split_trailing_turn_follows,
        &chunk_forwarded_to_session_relay,
        chunk_buffer_was_empty,
        all_data.is_empty(),
        turn_identity_for_panel.as_ref(),
    );
    *last_output_at = tokio::time::Instant::now();
    *all_data_start_offset =
        advance_buffer_start_offset(chunk_buffer_start_offset, chunk_buffer_len, all_data.len());
    if watcher_live_events_dirty_should_force_status_update(
        flush_placeholder_live_events(shared, channel_id, tool_state),
        single_message_panel_footer_mode,
    ) {
        force_next_watcher_status_update(last_status_update);
    }
    *found_result = *found_result || outcome.found_result;
    if outcome.found_result {
        *terminal_kind = outcome.terminal_kind.or(*terminal_kind);
        *terminal_evidence_offset = outcome
            .terminal_evidence_offset
            .or(*terminal_evidence_offset);
    }
    if outcome.soft_terminal_candidate && soft_terminal_seen_at.is_none() {
        *soft_terminal_seen_at = Some(tokio::time::Instant::now());
        *terminal_kind = outcome
            .terminal_kind
            .or(*terminal_kind)
            .or(Some(WatcherTerminalKind::SoftStopHookSummary));
        *terminal_evidence_offset = outcome
            .terminal_evidence_offset
            .or(*terminal_evidence_offset);
    }
    *is_prompt_too_long = *is_prompt_too_long || outcome.is_prompt_too_long;
    *stale_resume_detected = *stale_resume_detected || outcome.stale_resume_detected;
    if let Some(kind) = outcome.task_notification_kind {
        *task_notification_kind = merge_task_notification_kind(*task_notification_kind, kind);
    }
    if let Some(context) = outcome.task_notification_context {
        *task_notification_context = merge_context(task_notification_context.take(), context);
    }
    *assistant_text_seen |= outcome.assistant_text_seen;
    *fresh_assistant_text_seen |= outcome.assistant_text_seen;
    #[cfg(any(test, feature = "test-support"))]
    o_test::inner(
        watcher_provider.clone(),
        channel_id,
        *task_notification_kind,
    );
    ControlFlow::Continue((outcome.auto_compacted, chunk_forwarded_to_session_relay))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::session_transcripts::SessionTranscriptEventKind;
    use crate::services::discord::make_shared_data_for_tests;
    use crate::services::discord::tmux::tmux_watcher::streaming_status_tick::committed_progress_test_support::{
        isolate_root, recorder_for_cycle,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    #[test]
    fn native_codex_exec_ms_requires_one_source_across_utf8_read_boundary() {
        const CHUNK_SIZE: usize = 16 * 1024;
        const OPEN: &str = concat!(
            r#"{"timestamp":"2026-12-12T00:01:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-split"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-12T00:01:02.345Z","type":"response_item","payload":{"type":"function_call","name":"shell","call_id":"span-split","arguments":{"command":["ls"]}}}"#,
            "\n",
            r#"{"timestamp":"2026-12-12T00:01:02.500Z","type":"event_msg","payload":{"type":"exec_command_begin","turn_id":"turn-split","call_id":"span-split"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-12T00:01:02.910Z","type":"event_msg","payload":{"type":"exec_command_end","turn_id":"turn-split","call_id":"span-split","padding":""#,
        );
        const CLOSE: &str = concat!(
            "\"}}\n",
            r#"{"timestamp":"2026-12-12T00:01:03Z","type":"response_item","payload":{"type":"function_call_output","call_id":"span-split","output":"ok"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-12T00:01:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-split","last_agent_message":"done"}}"#,
            "\n",
        );
        let (_lock, root) = isolate_root();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(await_within(
                async {
                    let channel_id = ChannelId::new(8_556_001);
                    let recorder = recorder_for_cycle(channel_id, true, false).await;
                    let original = root.root.path().join("original.jsonl");
                    let foreign = root.root.path().join("foreign.jsonl");
                    let ctx = TurnStreamCollectorContext {
                        http: recorder.http.clone(),
                        shared: make_shared_data_for_tests(),
                        channel_id,
                        watcher_provider: ProviderKind::Codex,
                        tmux_session_name: format!("tool-duration-{}", uuid::Uuid::new_v4()),
                        output_path: original.to_str().unwrap().into(),
                        input_fifo_path: String::new(),
                        watcher_thread_channel_id: None,
                        cancel: Arc::new(AtomicBool::new(false)),
                        paused: Arc::new(AtomicBool::new(false)),
                        pause_epoch: Arc::new(AtomicU64::new(0)),
                        turn_delivered: Arc::new(AtomicBool::new(false)),
                        last_heartbeat_ts_ms: Arc::new(AtomicI64::new(0)),
                        jsonl_notify: Arc::new(tokio::sync::Notify::new()),
                        dead_marker_notify: Arc::new(tokio::sync::Notify::new()),
                        turn_result_relayed: false,
                        restored_injected_prompt_message_id: None,
                        host: Arc::new(HostSnapshot::new(WatchHost::Legacy)),
                        watcher_instance_id: 1,
                    };
                    for (case, scalar, same_file, expected_mixed, expected_ms) in [
                        ("same file with UTF-8 carry", "한", true, false, Some(410)),
                        ("foreign file with UTF-8 carry", "한", false, true, None),
                        ("foreign file without UTF-8 carry", "x", false, false, None),
                    ] {
                        let pad = "x".repeat(CHUNK_SIZE - OPEN.len() - 1);
                        let transcript = format!("{OPEN}{pad}{scalar}{CLOSE}");
                        std::fs::write(&original, &transcript).unwrap();
                        let (data, mut offset, source_file, original_file) =
                            read_watcher_source_chunk(&ctx.output_path, 0)
                                .unwrap()
                                .into_retained_parts();
                        assert_eq!(offset, CHUNK_SIZE as u64, "{case}");
                        assert_eq!(data.len(), CHUNK_SIZE, "{case}");
                        if scalar.len() > 1 {
                            let partial = std::str::from_utf8(&data).unwrap_err();
                            assert_eq!(partial.valid_up_to(), CHUNK_SIZE - 1, "{case}");
                            assert_eq!(partial.error_len(), None, "{case}");
                        } else {
                            assert!(std::str::from_utf8(&data).is_ok(), "{case}");
                        }
                        let retained = if same_file {
                            original_file
                        } else {
                            std::fs::write(&foreign, &transcript).unwrap();
                            Arc::new(std::fs::File::open(&foreign).unwrap())
                        };
                        assert_eq!(
                            source_file == SourceFileIdentity::from_open_file(&retained),
                            same_file,
                            "{case}"
                        );
                        let mut decoder = Utf8ChunkDecoder::default();
                        let outcome = collect_turn_stream_until_terminal(
                            &ctx,
                            TurnStreamCollectorIo {
                                data,
                                data_start_offset: 0,
                                epoch_snapshot: 0,
                                source_authority: WatcherSourceAuthority::for_test(
                                    source_file,
                                    1,
                                    0,
                                    None,
                                ),
                            },
                            &mut TurnParseState {
                                retained_source: &Some(retained),
                                continuation: &mut None,
                                current_offset: &mut offset,
                                all_data: &mut String::new(),
                                all_data_start_offset: &mut 0,
                                utf8_decoder: &mut decoder,
                                pending_terminal_rewind_seed: &mut None,
                                restored_turn: &mut None,
                                terminal_rewind_attempt_key: &mut None,
                                terminal_rewind_attempts: &mut 0,
                                watcher_turn_nonce: &None,
                                watcher_turn_identity: &None,
                                last_activity_heartbeat_at: &mut None,
                                active_stream_inflight_reacquire_logged: &mut false,
                            },
                            &mut SupervisorRelayState {
                                producer_registry: &Arc::new(RelayProducerRegistry::new()),
                                cached_relay_producer: &mut None,
                                all_data_fully_mirrored_to_session_relay: &mut true,
                                all_data_session_bound_relay_ack: &mut None,
                                all_data_first_forwarded_relay_sequence: &mut None,
                            },
                            &mut MonitorAutoTurnState::default(),
                            &mut RenderSeedState::default(),
                        )
                        .await;
                        let CollectOutcome::Fallthrough(turn) = outcome else {
                            panic!("{case}: collector did not return the turn");
                        };
                        assert!(turn.found_result, "{case}");
                        assert_eq!(turn.full_response, "done", "{case}");
                        assert_eq!(offset, transcript.len() as u64, "{case}");
                        assert!(!decoder.has_pending(), "{case}");
                        assert_eq!(turn.mixed_read_provenance, expected_mixed, "{case}");
                        let times: Vec<_> = turn
                            .tool_state
                            .transcript_events
                            .iter()
                            .filter(|event| {
                                event.kind == SessionTranscriptEventKind::ToolUse
                                    && event.span_id.as_deref() == Some("span-split")
                            })
                            .map(|event| event.exec_ms)
                            .collect();
                        assert_eq!(times, [expected_ms], "{case}");
                    }
                },
                WAIT_CAP,
            ));
    }
}
