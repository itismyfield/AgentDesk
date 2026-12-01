mod activity_heartbeat;
pub(in crate::services::discord) mod before_start_stop;
pub(in crate::services::discord) mod bridge_entry_persist;
pub(crate) mod bridge_latency_spans;
mod cancel_finalize_policy;
pub(in crate::services::discord) mod chunk_compose;
mod completion_guard;
mod completion_postlude;
mod context_window;
pub(in crate::services::discord) mod current_message_anchor;
#[cfg(unix)]
mod early_tui_completion;
pub(in crate::services::discord) mod finalize_epilogue;
pub(in crate::services::discord) mod followup_requeue;
mod guards;
pub(in crate::services::discord) mod headless_delivery;
mod memory_lifecycle;
pub(crate) mod output_lifecycle;
mod panel_lifecycle;
mod post_loop_finalize;
mod recall_feedback;
pub(in crate::services::discord) mod recovery_text;
#[cfg(test)]
pub(crate) mod replay_policy;
mod response_delivery;
pub(super) use response_delivery::stream_body_ownership_peek;
#[cfg(any(test, feature = "test-support"))]
mod stream_trace_test_support;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use stream_trace_test_support::{STREAM_TEST_EVENTS, record_stream_test_event};
pub(in crate::services::discord) mod retry_prompt_store;
mod retry_state;
pub(in crate::services::discord) mod runtime_handoff_loop;
pub(in crate::services::discord) mod single_message_footer;
mod skill_usage;
pub(in crate::services::discord) use adk_runtime::services::discord::turn_bridge::stale_resume;

pub(in crate::services::discord) mod native_input;
mod status_panel;
pub(in crate::services::discord) mod stream_loop;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use stream_loop::types::terminal_prepare_test::{
    TERMINAL_PREPARE_TEST_HOOK, TerminalPrepareTestHook,
};
pub(crate) mod session_row_writer;
mod stream_receiver;
pub(in crate::services::discord) mod stream_tick;
mod streaming_edit_text;
mod task_notification_lifecycle;
mod terminal_controller_cutover;
#[cfg(unix)]
pub(in crate::services::discord) use stream_loop::types::publish_retained_terminal_recovery;
pub(in crate::services::discord) mod terminal_delivery;
pub(in crate::services::discord) mod terminal_outcome_delivery;
mod thinking;
pub(in crate::services::discord) mod tmux_runtime;
mod turn_analytics;
mod two_message_panel;
pub(crate) mod watcher_handoff;
mod watcher_orphan_cleanup;
use super::gateway::TurnGateway;
use super::outbound::restart_report_types::{RestartAttempt, RestartReportContext};
use super::turn_view_reconciler::{
    note_intake_turn_cleared_via_shared as tv_clear,
    note_intake_turn_completed_via_shared as tv_done,
    note_intake_turn_failed_via_shared as tv_fail, note_intake_turn_stopped_via_shared as tv_stop,
};
use super::*;
use crate::db::session_observability::{BackgroundChildSpawn, close_background_child_pg};
use crate::db::session_transcripts::ChannelClearFence;
use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
use crate::db::turns::TurnTokenUsage;
use crate::services::agent_protocol::{StatusEvent, TaskNotificationKind};
use crate::services::memory::{
    CaptureRequest, TokenUsage, resolve_memory_role_id, resolve_memory_session_id,
};
use crate::services::provider::cancel_requested;
use output_lifecycle::BridgeOutputOwner;
pub(super) use panel_lifecycle::record_placeholder_live_event;
use panel_lifecycle::{
    ensure_active_placeholder_card, refresh_session_panel_line_from_lifecycle,
    refresh_task_panel_line_from_dispatch,
};
use response_delivery::{
    done_replaces_posted_parts, done_result_requires_full_terminal_replay, no_answer,
    push_transcript_event, response_portion_after_offset, rollover_parts_stay_posted,
    terminal_delivery_response_after_offset,
};
use std::collections::VecDeque;
// Re-exports for pub(super) items used by sibling modules in the discord package
pub(super) use activity_heartbeat::maybe_refresh_active_turn_activity_heartbeat;
use bridge_latency_spans::BridgeLatencySpans;
pub(super) use cancel_finalize_policy::sync_inflight_restart_mode_from_cancel;
pub(super) use cancel_finalize_policy::{
    classify_turn_finished_dispatch_kind, is_done_setting_terminal_frame,
    resolve_bridge_owner_channel, should_finalize_cancel_after_recv,
    should_record_final_turn_transcript, should_suppress_headless_delivery_for_cancel,
};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use completion_guard::RuntimeDatabase;
pub(crate) use completion_guard::build_work_dispatch_completion_result;
pub(super) use completion_guard::{
    fail_dispatch_tmux_session_died, fail_dispatch_with_retry, guard_review_dispatch_completion,
    queue_dispatch_followup_with_handles, runtime_db_fallback_complete_with_result,
    streaming_final_complete_dispatch_with_result,
};
pub(super) use recovery_text::{
    auto_retry_with_history, release_retry_pending, take_session_retry_context_for_turn_with_audit,
};
use single_message_footer::*;
pub(super) use stale_resume::result_event_has_stale_resume_error;
pub(in crate::services::discord) use status_panel::{
    complete_status_panel_v2_with_http, normalize_status_panel_message_id,
};
// #3805 P2 (PR-C): the ONE generation staleness rule shared by the sink (here)
// and the tmux WATCHER completion guard, so both paths supersede a stale
// status edit by the SAME epoch semantics (parity).
use bridge_entry_persist::capture_bridge_clear_fence;
pub(super) use stream_receiver::{
    StreamMessageReceiverAdapter, spawn_stream_message_receiver_adapter,
    turn_bridge_stream_wait_duration,
};
pub(super) use streaming_edit_text::{
    CLAUDE_TUI_FOLLOWUP_REQUEUE_DELIVERY_NOTICE, bridge_claude_tui_followup_requeue_prompt_error,
    bridge_streaming_edit_gate_open, bridge_streaming_rollover_should_skip,
    bridge_tui_transport_error_should_skip_quiescence, build_turn_bridge_streaming_edit_text,
    claude_tui_followup_requeue_streaming_aware, claude_tui_followup_same_input_occupies_pane,
};
pub(super) use task_notification_lifecycle::{
    close_all_tracked_background_children, close_next_tracked_background_child,
    merge_task_notification_kind, release_task_notification_kind,
    task_notification_closes_background_child,
};
pub(super) use tmux_runtime::bind_cancel_token_tmux_runtime;
pub(super) use tmux_runtime::cancel_active_token;
pub(super) use tmux_runtime::handoff_interrupted_message;
#[cfg(unix)]
pub(super) use tmux_runtime::herdr_marked;
pub(super) use tmux_runtime::stale_inflight_message;
pub(super) use tmux_runtime::tmux_generation_file_mtime_ns;
pub(super) use tmux_runtime::{
    ChannelJudgement, ChannelStop, CommandStop, NativeStop, begin_user_stop, keeps_turn,
};
pub(super) use tmux_runtime::{
    stop_active_turn, stop_active_turn_with_outcome, stop_approved_turn,
};
pub(in crate::services::discord) use two_message_panel::{
    two_message_should_reanchor_panel_on_rollover, two_message_status_edit_generation_is_stale,
};
pub(super) use watcher_orphan_cleanup::{
    cleanup_or_preserve_watcher_orphan_spinner,
    should_delete_bridge_created_watcher_orphan_response,
};
// Re-export pub(crate) items
pub(crate) use tmux_runtime::tmux_runtime_paths;

// Items used by spawn_turn_bridge from submodules
use super::watcher_lifecycle_decision::should_resume_watcher_after_turn;
use crate::db::session_status::{AWAITING_BG, AWAITING_USER, IDLE, TURN_ACTIVE};
use bridge_entry_persist::bridge_stream_relay_suppressed;
use bridge_entry_persist::unwind_and_notify;
pub(in crate::services::discord) use completion_guard::complete_work_dispatch_on_turn_end;
#[cfg(unix)]
pub(in crate::services::discord) use completion_postlude::native_completion_scope;
use context_window::{apply_context_token_update, persisted_context_tokens, resolve_done_response};
use current_message_anchor::{
    cleanup_unbound_bridge_anchor, detached_current_msg_id_from_durable,
    durable_current_msg_id_from_detached, edit_bound_current_message,
    ensure_bridge_current_message_anchor, optional_durable_current_msg_id_from_detached,
    unbound_current_message_candidate,
};
use guards::{make_bridge_guards, resolve_guard_owner_channel};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use headless_delivery::enqueue_headless_turn_row_for_test;
use headless_delivery::{
    cleanup_headless_streaming_placeholder_after_delivery, enqueue_claimed_headless_delivery,
    is_synthetic_headless_message_id,
};
use memory_lifecycle::{
    BackgroundMemoryTask, BackgroundMemoryTaskKind, observe_background_memory_tasks,
    optional_metric_token_fields, plan_turn_end_memory, spawn_memory_capture_task,
};
pub(in crate::services::discord) use memory_lifecycle::{
    spawn_memory_reflect_task, take_memento_reflect_request,
};
use recall_feedback::{
    analyze_recall_feedback_turn, build_voluntary_feedback_reminder, reminder_transcript_event,
    transcript_contains_explicit_memento_tool_call,
};
pub(super) use retry_state::spawn_retry_with_history_with_release;
use retry_state::{
    AutoRetry, bridge_confirmed_response_sent_offset_seed,
    bridge_should_reclaim_relay_from_missing_watcher, clear_local_session_state,
    reset_session_for_auto_retry, rewind_and_persist_delivery_on_reclaim,
    sync_response_delivery_state, sync_terminal_error_delivery_state_for_bridge_owner,
};
use skill_usage::record_skill_usage_from_tool_use;
use sqlx::Row;
use stale_resume::{
    output_file_has_stale_resume_error_after_offset, stream_error_has_stale_resume_error,
    stream_error_requires_terminal_session_reset,
};
use status_panel::{
    bridge_epilogue_identity_guards_inflight_clear, migrate_separate_status_panel_to_footer,
    record_status_panel_events, status_panel_completion_ready_after_terminal_body,
    status_panel_message_id_for_turn,
};
use terminal_delivery::{
    BridgeLeaseAcquire, bridge_delivery_lease_for_inflight, bridge_delivery_lease_key_for_inflight,
    bridge_epilogue_clears_inflight, bridge_epilogue_marks_watcher_delivered,
    bridge_epilogue_skip_save_is_identity_guarded, empty_sink_commits_fully_consumed_response,
    empty_sink_preserves_retry, mirror_frozen_prefix_ids, send_ordered_long_terminal_response,
    should_complete_work_dispatch_after_terminal_delivery,
    should_fail_dispatch_after_terminal_delivery, silent_turn_skip_marks_committed,
    terminal_delivery_should_send_new_chunks, turn_bridge_replace_outcome_committed,
    warn_preserved_uncommitted as td_warn,
};
pub(in crate::services::discord) use terminal_outcome_delivery::NoVisibleResultLease;
use tmux_runtime::is_dcserver_restart_command;
pub(super) use turn_analytics::persist_turn_analytics_row_with_handles;
use turn_analytics::{
    assert_response_sent_offset_progress, discord_turn_id, emit_turn_quality_event,
    record_turn_bridge_invariant, resolve_exact_completion_usage, total_model_input_tokens,
    turn_duration_ms,
};
use watcher_handoff::{live_watcher_registered_for_relay, should_delegate_bridge_relay_to_watcher};
pub(in crate::services::discord) mod context;
use super::tmux_watcher_registry::WatcherClaimIncarnation;
pub(super) use bridge_entry_persist::spawn_turn_bridge;
pub(super) use context::{BridgeCompletionSignal, TurnBridgeContext, WatcherHandoffClaimOutcome};
use context::{LIVE_LONG_RUN_HEARTBEAT_INTERVAL, SPINNER};
pub(in crate::services::discord) fn spawn_turn_bridge_with_pin(
    shared_owned: Arc<SharedData>,
    cancel_token: Arc<CancelToken>,
    rx: mpsc::Receiver<StreamMessage>,
    mut bridge: TurnBridgeContext,
    initial_watcher_delivery_pin: Option<WatcherClaimIncarnation>,
) {
    use tracing::Instrument;
    let bridge_lifetime = cancel_token.native_stop.register_bridge();
    let original_registration = super::live_bridge::retain_original(
        &bridge.provider,
        bridge.channel_id.get(),
        &cancel_token,
    );
    super::inflight::bind_native_stop_pin(&bridge.inflight_state, &cancel_token);
    let bridge_turn_id = discord_turn_id(
        &bridge.provider,
        bridge.channel_id,
        bridge.user_msg_id,
        bridge.adk_session_key.as_deref(),
        bridge.inflight_state.turn_start_offset,
    );
    // Instrument the async block so a synchronous span guard cannot cross an await
    // and attribute unrelated tasks to this channel.
    let bridge_span = tracing::info_span!(
        "discord_turn_bridge",
        channel_id = bridge.channel_id.get(),
        provider = bridge.provider.as_str(),
        dispatch_id = tracing::field::debug(bridge.dispatch_id.as_deref()),
        session_key = tracing::field::debug(bridge.adk_session_key.as_deref()),
        turn_id = %bridge_turn_id,
    );
    #[cfg(all(any(test, feature = "test-support"), unix))]
    let probe_channel = bridge.channel_id;
    let _bridge_task = super::task_supervisor::spawn_observed("discord_turn_bridge", async move {
        let _bridge_lifetime = bridge_lifetime;
        let _original_registration = original_registration;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        cancel_backstop_test_support::pause(bridge.channel_id).await;
        let channel_id = bridge.channel_id;
        let provider = bridge.provider.clone();
        let gateway = bridge.gateway.clone();
        let user_msg_id = bridge.user_msg_id;
        let turn_id = discord_turn_id(
            &provider,
            bridge.channel_id,
            bridge.user_msg_id,
            bridge.adk_session_key.as_deref(),
            bridge.inflight_state.turn_start_offset,
        );
        let user_text_owned = bridge.user_text_owned.clone();
        let request_owner_name = bridge.request_owner_name.clone();
        let role_binding = bridge.role_binding.clone();
        let adk_session_key = bridge.adk_session_key.clone();
        let adk_session_name = bridge.adk_session_name.clone();
        let adk_session_info = bridge.adk_session_info.clone();
        let adk_cwd = bridge.adk_cwd.clone();
        let dispatch_id = bridge.dispatch_id.clone();
        let dispatch_kind = bridge.dispatch_kind.clone();
        let context_window_tokens = bridge.context_window_tokens;
        let context_compact_percent = bridge.context_compact_percent;
        let mut full_response = bridge_entry_persist::seed_bridge_local_body(&bridge);
        let terminal_empty_response_notice: Option<String> = None;
        let mut last_edit_text = String::new();
        let mut done = false;
        let mut cancelled = false;
        let mut rx_disconnected = false;
        let mut current_tool_line: Option<String> = bridge.inflight_state.current_tool_line.clone();
        let mut prev_tool_status: Option<String> = bridge.inflight_state.prev_tool_status.clone();
        let mut last_tool_name: Option<String> = bridge.inflight_state.last_tool_name.clone();
        let mut last_tool_summary: Option<String> = bridge.inflight_state.last_tool_summary.clone();
        let mut accumulated_input_tokens: u64 = 0;
        let mut accumulated_cache_create_tokens: u64 = 0;
        let mut accumulated_cache_read_tokens: u64 = 0;
        let mut accumulated_output_tokens: u64 = 0;
        let accumulated_memory_input_tokens: u64 = bridge.memory_recall_usage.input_tokens;
        let accumulated_memory_output_tokens: u64 = bridge.memory_recall_usage.output_tokens;
        let mut spin_idx: usize = 0;
        let mut restart_followup_pending: Option<RestartAttempt> = None;
        let mut any_tool_used = bridge.inflight_state.any_tool_used;
        let mut has_post_tool_text = bridge.inflight_state.has_post_tool_text;
        let mut tmux_handed_off = false;
        let initial_relay_owner_kind = bridge.inflight_state.effective_relay_owner_kind();
        // #2838 (relay-stability P0-1): count turns that begin relay with an
        // Unknown owner kind (root cause #3 — ownership not cleanly assigned
        // across the three relay-launch paths). Unknown is treated as a live
        // external owner just below, so a phantom owner can make the bridge skip
        // its own delivery (no-emit); this quantifies how often that ambiguity
        // actually occurs in production.
        if matches!(
            initial_relay_owner_kind,
            super::inflight::RelayOwnerKind::Unknown
        ) {
            crate::services::observability::metrics::record_relay_owner_unknown(
                channel_id.get(),
                provider.as_str(),
            );
        }
        let mut watcher_owner_channel_id =
            resolve_guard_owner_channel(shared_owned.as_ref(), &bridge);
        let mut watcher_owns_assistant_relay =
            matches!(initial_relay_owner_kind, super::inflight::RelayOwnerKind::Watcher);
        let mut watcher_relay_available_for_turn = false;
        let mut watcher_adopted_after_done = false;
        let mut watcher_delivery_pin = initial_watcher_delivery_pin;
        let mut watcher_handoff_claim_outcome = WatcherHandoffClaimOutcome::None;
        // Durable recovery must honor typed non-bridge owners too. `Unknown`
        // is treated like a live external owner so future relay variants do
        // not fail open and duplicate bridge-owned Discord delivery.
        let mut standby_relay_owns_output = matches!(
            initial_relay_owner_kind,
            super::inflight::RelayOwnerKind::StandbyRelay
                | super::inflight::RelayOwnerKind::SessionBoundRelay
                | super::inflight::RelayOwnerKind::Unknown
        );
        // #1255 live-turn long-running tool placeholder card. Capture the last
        // non-empty assistant line for the placeholder `요약` slot, then reset
        // on tool result/completion so stale text never leaks. While Monitor /
        // background-Bash work is mid-flight, `long_running_placeholder_active`
        // stores the key so ToolResult/Done/cancel/abort hit the same handle.
        let mut last_assistant_text_line: Option<String> = None;
        // Pair the active key with the input snapshot, close-trigger kind, and
        // `ack_consumed`: rollover retargets to the new `current_msg_id`, the
        // trigger separates Monitor closes from background acks, and
        // `ack_consumed` blocks unrelated later ToolResults from closing the
        // still-running background card (codex round-6 P2 on #1308).
        let mut long_running_placeholder_active: Option<(
            super::placeholder_controller::PlaceholderKey,
            super::placeholder_controller::PlaceholderActiveInput,
            super::formatting::LongRunningCloseTrigger,
            bool, // ack_consumed
        )> = None;
        let mut active_background_child_session_ids: Vec<i64> = Vec::new();
        let (status_panel_started_at, footer_owner) = make_owner_now(user_msg_id);
        let single_message_panel_footer_mode =
            bridge_single_message_panel_footer_enabled();
        let mut transport_error = false;
        let api_friction_reports = Vec::new();
        let mut transcript_events = Vec::<SessionTranscriptEvent>::new();
        let mut resume_failure_detected = false;
        // #2451: Init is the authoritative resume-success witness; elapsed
        // time is only a backstop. Snapshot prior session state before any reset.
        let mut session_handshake_seen = false;
        let had_prior_session_id_at_turn_start = {
            let data = shared_owned.core.lock().await;
            data.sessions
                .get(&channel_id)
                .and_then(|s| s.session_id.as_ref())
                .is_some()
        };
        let mut terminal_session_reset_required = false;
        let mut recovery_retry = false;
        let mut session_row_writer = session_row_writer::SessionRowWriter::new();
        let mut pending_stream_messages: VecDeque<StreamMessage> = VecDeque::new();
        // #3084: pair tool_result → tool_use by provider tool-use id when the
        // backend supplies one. A long-running Task subagent returns its result
        // after intervening short foreground tools, so the old FIFO queue
        // popped the wrong tool name and the real subagent's SubagentEnd never
        // fired (ghost "running" marker). The HashMap pairs precisely by id;
        // the VecDeque remains the fallback for backends with no tool-use id.
        let mut pending_status_tool_results: VecDeque<String> = VecDeque::new();
        let mut pending_status_tool_results_by_id: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        // codex round-8 P1 on PR #1308: while a long-running placeholder is
        // active, bump the inflight file's mtime so the sweeper sees the turn
        // as alive. Without this, a healthy 5+ minute background tool would
        // exceed `ABANDON_THRESHOLD_SECS` and the sweeper would cancel it.
        let mut last_inflight_long_run_heartbeat = std::time::Instant::now();
        let mut last_activity_heartbeat_at: Option<std::time::Instant> = None;
        let mut terminal_control_ready_observed = false;
        let mut terminal_control_drain_until: Option<std::time::Instant> = None;
        let mut bridge_created_response_placeholder_msg_id: Option<MessageId> = None;
        // Durable absence stays an in-memory sentinel until bridge-entry
        // authority is proven. The bridge must never send/adopt a spinner first.
        let mut current_msg_id = bridge
            .current_msg_id
            .unwrap_or_else(|| detached_current_msg_id_from_durable(0));
        let mut response_sent_offset = bridge.response_sent_offset;
        let mut bridge_confirmed_response_sent_offset =
            bridge_confirmed_response_sent_offset_seed(initial_relay_owner_kind, response_sent_offset);
        let mut streamed_assistant_text_this_turn = false;
        let mut streaming_rollover_frozen_msg_ids: Vec<MessageId> = Vec::new();
        let mut terminal_full_replay_cleanup_msg_ids: Vec<MessageId> = Vec::new();
        let mut tmux_last_offset = bridge.tmux_last_offset;
        // #3041: seed the authoritative watcher owner channel so recovered
        // bridges and reused watchers lease the same cell.
        let mut new_session_id = bridge.new_session_id.clone();
        let mut new_raw_provider_session_id: Option<String> = None;
        let defer_watcher_resume = bridge.defer_watcher_resume;
        let is_external_input_tui_direct = bridge.is_external_input_tui_direct;
        let mut inflight_state = bridge.inflight_state.clone();
        inflight_state.set_watcher_owner_channel_id(watcher_owner_channel_id.get());
        let mut last_status_edit = tokio::time::Instant::now();
        // #3813: first non-empty answer may bypass the status interval once.
        let mut first_answer_relayed = false;
        let status_interval = super::status_update_interval();
        let mut last_session_panel_lifecycle_refresh = tokio::time::Instant::now() - status_interval;
        let mut status_panel_msg_id = status_panel_message_id_for_turn(
            &mut inflight_state,
            bridge.reuse_status_panel_message,
        );
        let mut last_status_panel_text = String::new();
        let mut status_panel_dirty = true;
        let mut last_status_panel_edit = tokio::time::Instant::now() - status_interval;
        let turn_start = std::time::Instant::now();
        // #5707: observe after own clear; the unbounded prior window can overlap provider work.
        let clear_fence = tokio::sync::OnceCell::new();
        let mut rx = capture_bridge_clear_fence(shared_owned.as_ref(), channel_id, rx, &clear_fence).await;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        resume_pin_tests::after_bridge_capture(channel_id).await;
        // #3813: observation-only bridge latency spans share `turn_start`.
        let mut bridge_spans = BridgeLatencySpans::starting_at(turn_start);
        // #3805: pinned panel epoch; create bumps it and completion proves it.
        let mut status_panel_generation = inflight_state.status_panel_generation;
        inflight_state.long_running_placeholder_active = false;
        let (mut resumed_placeholder_clear_applied, mut entry_was_rowless) = (false, false);
        let anchor_text = super::formatting::build_processing_status_block(SPINNER[0]).to_string();
        if let Err(notice) = bridge_entry_persist::establish_bridge_entry_authority(
            bridge_entry_persist::BridgeEntryAuthorityContext {
                entry_was_rowless: &mut entry_was_rowless,
                bridge: &mut bridge,
                shared: shared_owned.as_ref(),
                bridge_created_placeholder: &mut bridge_created_response_placeholder_msg_id,
                last_edit_text: &mut last_edit_text,
                resumed_placeholder_clear_applied: &mut resumed_placeholder_clear_applied,
                captured_nonce: cancel_token.turn_nonce(),
            },
            bridge_entry_persist::BridgeEntryRuntimeState {
                inflight_state: &mut inflight_state,
                full_response: &mut full_response,
                response_sent_offset: &mut response_sent_offset,
                bridge_confirmed_response_sent_offset:
                    &mut bridge_confirmed_response_sent_offset,
                current_msg_id: &mut current_msg_id,
                current_tool_line: &mut current_tool_line,
                prev_tool_status: &mut prev_tool_status,
                last_tool_name: &mut last_tool_name,
                last_tool_summary: &mut last_tool_summary,
                any_tool_used: &mut any_tool_used,
                has_post_tool_text: &mut has_post_tool_text,
                streaming_rollover_frozen_msg_ids: &mut streaming_rollover_frozen_msg_ids,
                tmux_last_offset: &mut tmux_last_offset,
                watcher_owner_channel_id: &mut watcher_owner_channel_id,
                watcher_owns_assistant_relay: &mut watcher_owns_assistant_relay,
                watcher_relay_available_for_turn: &mut watcher_relay_available_for_turn,
                watcher_delivery_pin: &mut watcher_delivery_pin,
                standby_relay_owns_output: &mut standby_relay_owns_output,
                status_panel_msg_id: &mut status_panel_msg_id,
                status_panel_generation: &mut status_panel_generation,
            },
            &anchor_text,
        )
        .await
        {
            return unwind_and_notify(&shared_owned, channel_id, &cancel_token, notice).await;
        }
        let mut bridge_entry_watcher_owner_epoch_current = inflight_state
            .effective_relay_owner_kind()
            == crate::services::discord::inflight::RelayOwnerKind::Watcher;
        let entry_msg_id = inflight_state.current_msg_id;
        let mut expected_current_message = (entry_msg_id, inflight_state.current_msg_len);
        let (mut completion_guard, mut inflight_guard) =
            make_bridge_guards(&mut bridge, &inflight_state, &shared_owned, &provider);
        let resumed_long_running_placeholder_notice_msg_id =
            bridge_entry_persist::resumed_long_running_placeholder_notice_message_id(
                resumed_placeholder_clear_applied,
                &bridge.inflight_state,
                &inflight_state,
            );
        if let Some(resumed_msg_id) = resumed_long_running_placeholder_notice_msg_id {
            let resumed_notice =
                "🛑 백그라운드 카드 종료됨 — 서버 재시작으로 이전 흐름이 끊겨 새 응답으로 이어집니다.";
            let _ = TurnGateway::edit_message(
                gateway.as_ref(),
                channel_id,
                resumed_msg_id,
                resumed_notice,
            )
            .await;
        }
        if single_message_panel_footer_mode {
            supersede_bridge_footer(shared_owned.as_ref(), channel_id, footer_owner).await;
            shared_owned
                .ui
                .placeholder_live_events
                .clear_channel_preserving_footer_residuals(channel_id);
        } else {
            shared_owned.ui.placeholder_live_events.clear_channel(channel_id);
        }
        if single_message_panel_footer_mode {
            // #3560: authority is proven before touching the old Discord panel.
            migrate_separate_status_panel_to_footer(
                gateway.as_ref(),
                channel_id,
                &mut inflight_state,
            )
            .await;
            status_panel_msg_id = None;
        }
        maybe_create_bridge_separate_status_panel_response(
            shared_owned.ui.two_message_panel_enabled,
            single_message_panel_footer_mode,
            gateway.as_ref(),
            channel_id,
            SPINNER[0],
            &mut current_msg_id,
            &mut status_panel_msg_id,
            &mut bridge_created_response_placeholder_msg_id,
            &mut last_edit_text,
            &mut inflight_state,
            &mut status_panel_generation,
            response_sent_offset,
            &full_response,
            &mut status_panel_dirty,
            &shared_owned,
            &provider,
        )
        .await;

        if let Some(dispatch_id) = dispatch_id.as_deref() {
            status_panel_dirty |= refresh_task_panel_line_from_dispatch(
                shared_owned.as_ref(),
                channel_id,
                dispatch_id,
            )
            .await;
        }

        crate::services::observability::emit_turn_started(
            provider.as_str(),
            channel_id.get(),
            dispatch_id.as_deref(),
            adk_session_key.as_deref(),
            Some(turn_id.as_str()),
        );
        emit_turn_quality_event(
            &provider,
            channel_id,
            dispatch_id.as_deref(),
            adk_session_key.as_deref(),
            turn_id.as_str(),
            role_binding.as_ref(),
            "turn_start",
            serde_json::json!({
                "user_msg_id": user_msg_id.map(|id| id.get()),
                "request_owner_name": request_owner_name.as_str(),
            }),
        );

        let stream_loop_output = stream_loop::run_stream_loop(
            stream_loop::StreamLoopContext {
                shared_owned: shared_owned.clone(),
                gateway: gateway.clone(),
                channel_id,
                provider: provider.clone(),
                cancel_token: cancel_token.clone(),
                adk_session_key: adk_session_key.clone(),
                adk_session_name: adk_session_name.clone(),
                adk_session_info: adk_session_info.clone(),
                adk_cwd: adk_cwd.clone(),
                dispatch_id: dispatch_id.clone(),
                role_binding: role_binding.clone(),
                turn_id: turn_id.clone(),
                single_message_panel_footer_mode,
                footer_owner,
                status_panel_started_at,
                status_interval,
                context_window_tokens,
                context_compact_percent,
            },
            stream_loop::StreamLoopState {
                rx: &mut rx,
                full_response: &mut full_response,
                last_edit_text: &mut last_edit_text,
                done: &mut done,
                cancelled: &mut cancelled,
                rx_disconnected: &mut rx_disconnected,
                current_tool_line: &mut current_tool_line,
                prev_tool_status: &mut prev_tool_status,
                last_tool_name: &mut last_tool_name,
                last_tool_summary: &mut last_tool_summary,
                accumulated_input_tokens: &mut accumulated_input_tokens,
                accumulated_cache_create_tokens: &mut accumulated_cache_create_tokens,
                accumulated_cache_read_tokens: &mut accumulated_cache_read_tokens,
                accumulated_output_tokens: &mut accumulated_output_tokens,
                spin_idx: &mut spin_idx,
                restart_followup_pending: &mut restart_followup_pending,
                any_tool_used: &mut any_tool_used,
                has_post_tool_text: &mut has_post_tool_text,
                tmux_handed_off: &mut tmux_handed_off,
                watcher_owns_assistant_relay: &mut watcher_owns_assistant_relay,
                watcher_relay_available_for_turn: &mut watcher_relay_available_for_turn,
                watcher_delivery_pin: &mut watcher_delivery_pin,
                watcher_handoff_claim_outcome: &mut watcher_handoff_claim_outcome,
                standby_relay_owns_output: &mut standby_relay_owns_output,
                last_assistant_text_line: &mut last_assistant_text_line,
                long_running_placeholder_active: &mut long_running_placeholder_active,
                active_background_child_session_ids: &mut active_background_child_session_ids,
                transport_error: &mut transport_error,
                transcript_events: &mut transcript_events,
                resume_failure_detected: &mut resume_failure_detected,
                session_handshake_seen: &mut session_handshake_seen,
                terminal_session_reset_required: &mut terminal_session_reset_required,
                recovery_retry: &mut recovery_retry,
                session_row_writer: &mut session_row_writer,
                pending_stream_messages: &mut pending_stream_messages,
                pending_status_tool_results: &mut pending_status_tool_results,
                pending_status_tool_results_by_id: &mut pending_status_tool_results_by_id,
                last_inflight_long_run_heartbeat: &mut last_inflight_long_run_heartbeat,
                last_activity_heartbeat_at: &mut last_activity_heartbeat_at,
                terminal_control_ready_observed: &mut terminal_control_ready_observed,
                terminal_control_drain_until: &mut terminal_control_drain_until,
                current_msg_id: &mut current_msg_id,
                expected_current_message: &mut expected_current_message,
                bridge_created_response_placeholder_msg_id:
                    &mut bridge_created_response_placeholder_msg_id,
                response_sent_offset: &mut response_sent_offset,
                bridge_confirmed_response_sent_offset: &mut bridge_confirmed_response_sent_offset,
                streamed_assistant_text_this_turn: &mut streamed_assistant_text_this_turn,
                streaming_rollover_frozen_msg_ids: &mut streaming_rollover_frozen_msg_ids,
                terminal_full_replay_cleanup_msg_ids: &mut terminal_full_replay_cleanup_msg_ids,
                tmux_last_offset: &mut tmux_last_offset,
                watcher_owner_channel_id: &mut watcher_owner_channel_id,
                new_session_id: &mut new_session_id,
                new_raw_provider_session_id: &mut new_raw_provider_session_id,
                inflight_state: &mut inflight_state,
                last_status_edit: &mut last_status_edit,
                first_answer_relayed: &mut first_answer_relayed,
                last_session_panel_lifecycle_refresh: &mut last_session_panel_lifecycle_refresh,
                status_panel_msg_id: &mut status_panel_msg_id,
                last_status_panel_text: &mut last_status_panel_text,
                status_panel_dirty: &mut status_panel_dirty,
                last_status_panel_edit: &mut last_status_panel_edit,
                bridge_spans: &mut bridge_spans,
                status_panel_generation: &mut status_panel_generation,
                entry_watcher_epoch_current: &mut bridge_entry_watcher_owner_epoch_current,
                watcher_adopted_after_done: &mut watcher_adopted_after_done,
            },
        )
        .await;
        let busy_attempt_cost = turn_start.elapsed();
        match stream_loop_output.outcome {
            stream_loop::StreamLoopOutcome::Completed if !native_input::enabled() || !native_input::neutral_exit(&shared_owned, &provider, &inflight_state, &cancel_token).await => {}
            _ => {
                #[cfg(all(any(test, feature = "test-support"), unix))]
                if stream_loop_output.outcome != stream_loop::StreamLoopOutcome::AuthorityLost {
                    inflight::o_seed_observation::record_event(&provider, channel_id.get(), "bridge_native_exit");
                }
                completion_guard.relinquish_bridge_authority();
                inflight_guard.defuse();
                return;
            }
        }
        #[rustfmt::skip]
        let terminal_admitted = stream_loop_output.codex_tui_terminal_range.is_some() || stream_loop_output.herdr_terminal.is_some();
        #[rustfmt::skip]
        let held = before_start_stop::exit_held(&shared_owned, &*gateway, &cancel_token, &inflight_state, current_msg_id, (cancelled, terminal_admitted, (is_external_input_tui_direct && rx_disconnected) || stream_loop::exit_reconcile::held_before_submit(&bridge.inflight_state, cancelled))).await;
        if held {
            // No admitted terminal frame: leave the row (Waiting if held) to recovery or Herdr.
            completion_guard.relinquish_bridge_authority();
            inflight_guard.defuse();
            return;
        }
        #[rustfmt::skip]
        let (pending_long_running_open_after_state_save, pending_long_running_retarget_after_state_save) = (stream_loop_output.pending_long_running_open_after_state_save, stream_loop_output.pending_long_running_retarget_after_state_save);
        let post_loop_finalize_output = post_loop_finalize::run_post_loop_finalize(
            post_loop_finalize::PostLoopFinalizeContext {
                shared_owned: shared_owned.clone(),
                gateway: gateway.clone(),
                channel_id,
                provider: provider.clone(),
                adk_session_key: adk_session_key.clone(),
                adk_session_name: adk_session_name.clone(),
                adk_session_info: adk_session_info.clone(),
                adk_cwd: adk_cwd.clone(),
                dispatch_id: dispatch_id.clone(),
                role_binding: role_binding.clone(),
                turn_id: turn_id.clone(),
                current_msg_id,
                entry_was_rowless,
                session_row_released: session_row_writer.released(),
                synthetic_actor: is_external_input_tui_direct.then(|| cancel_token.clone()),
                codex_tui_terminal_range: stream_loop_output.codex_tui_terminal_range.clone(),
                cancelled,
                transport_error,
                tui_error_classification: stream_loop_output.tui_error_classification,
                recovery_retry,
                rx_disconnected,
                tmux_handed_off,
                standby_relay_owns_output,
                watcher_owns_assistant_relay,
                watcher_relay_available_for_turn,
                watcher_adopted_after_done,
                bridge_entry_watcher_owner_epoch_current,
                response_sent_offset,
                tmux_last_offset,
                watcher_owner_channel_id,
                accumulated_input_tokens,
                accumulated_cache_create_tokens,
                accumulated_cache_read_tokens,
                accumulated_output_tokens,
            },
            post_loop_finalize::PostLoopFinalizeState {
                full_response,
                active_background_child_session_ids,
                pending_long_running_open_after_state_save,
                pending_long_running_retarget_after_state_save,
                long_running_placeholder_active,
                current_tool_line,
                prev_tool_status,
                inflight_state,
                api_friction_reports,
            },
        )
        .await;
        let full_response = post_loop_finalize_output.full_response;
        let active_background_child_session_ids =
            post_loop_finalize_output.active_background_child_session_ids;
        let pending_long_running_open_after_state_save =
            post_loop_finalize_output.pending_long_running_open_after_state_save;
        let pending_long_running_retarget_after_state_save =
            post_loop_finalize_output.pending_long_running_retarget_after_state_save;
        let long_running_placeholder_active =
            post_loop_finalize_output.long_running_placeholder_active;
        let inflight_state = post_loop_finalize_output.inflight_state;
        let api_friction_reports = post_loop_finalize_output.api_friction_reports;
        let review_dispatch_warning = post_loop_finalize_output.review_dispatch_warning;
        let is_prompt_too_long = post_loop_finalize_output.is_prompt_too_long;
        let bridge_relay_delegated_to_watcher =
            post_loop_finalize_output.bridge_relay_delegated_to_watcher;
        let bridge_output_owner = post_loop_finalize_output.bridge_output_owner;
        let should_complete_work_dispatch_after_delivery =
            post_loop_finalize_output.should_complete_work_dispatch_after_delivery;
        let should_fail_dispatch_after_delivery =
            post_loop_finalize_output.should_fail_dispatch_after_delivery;
        let final_session_status = post_loop_finalize_output.final_session_status;
        let can_chain_locally = post_loop_finalize_output.can_chain_locally;
        let has_queued_turns = post_loop_finalize_output.has_queued_turns;
        #[cfg(unix)]
        let bridge_tui_gate_outcome_early =
            post_loop_finalize_output.bridge_tui_gate_outcome_early;
        let terminal_outcome_delivery_output =
            terminal_outcome_delivery::run_terminal_outcome_delivery(
                terminal_outcome_delivery::TerminalOutcomeDeliveryContext {
                    watcher_delivery_pin: watcher_delivery_pin.clone(),
                    preloop_receipt_confirmed: post_loop_finalize_output.preloop_receipt_confirmed,
                    entry_was_rowless,
                    channel_id,
                    user_msg_id,
                    current_msg_id,
                    status_panel_msg_id,
                    cancelled,
                    transport_error,
                    recovery_retry,
                    rx_disconnected,
                    tmux_last_offset,
                    codex_tui_terminal_range: stream_loop_output.codex_tui_terminal_range,
                    watcher_owner_channel_id,
                    watcher_handoff_claim_outcome,
                    bridge_created_response_placeholder_msg_id,
                    bridge_relay_delegated_to_watcher,
                    bridge_output_owner,
                    should_complete_work_dispatch_after_delivery,
                    should_fail_dispatch_after_delivery,
                    single_message_panel_footer_mode,
                    is_prompt_too_long,
                    claude_tui_followup_pre_submit_requeue_candidate: post_loop_finalize_output
                        .claude_tui_followup_pre_submit_requeue_candidate,
                    tui_error_classification: post_loop_finalize_output.tui_error_classification,
                    had_prior_session_id_at_turn_start,
                    session_handshake_seen,
                    turn_start,
                    busy_attempt_cost,
                    #[cfg(unix)]
                    bridge_tui_gate_outcome_early,
                    transcript_terminal_error: crate::services::scheduled_messages::turn_completion::terminal_error_event(&transcript_events),
                },
                terminal_outcome_delivery::TerminalOutcomeDeliveryState {
                    shared_owned,
                    gateway,
                    provider,
                    cancel_token,
                    turn_id,
                    user_text_owned,
                    adk_session_key,
                    adk_cwd,
                    dispatch_id,
                    new_session_id,
                    new_raw_provider_session_id,
                    full_response,
                    active_background_child_session_ids,
                    pending_long_running_open_after_state_save,
                    pending_long_running_retarget_after_state_save,
                    long_running_placeholder_active,
                    inflight_state: inflight_state.with_live_submission_from(&bridge.inflight_state),
                    api_friction_reports,
                    review_dispatch_warning,
                    last_edit_text,
                    terminal_empty_response_notice,
                    terminal_full_replay_cleanup_msg_ids,
                    resume_failure_detected,
                    response_sent_offset,
                },
            )
            .await;
        terminal_outcome_delivery_output.handoff_completion_authority(&mut completion_guard);
        match terminal_outcome_delivery_output.outcome {
            terminal_outcome_delivery::TerminalOutcomeDeliveryOutcome::Completed => {}
            terminal_outcome_delivery::TerminalOutcomeDeliveryOutcome::DeferredToCustody { ref key } => {
                tracing::info!(event = "rowless_terminal_custody_handoff", channel_id = channel_id.get(), %key,
                    "detached terminal answer retained by durable custody");
            }
            terminal_outcome_delivery::TerminalOutcomeDeliveryOutcome::DeferredToOwner => {
            }
            terminal_outcome_delivery::TerminalOutcomeDeliveryOutcome::Unresolved { ref error } => {
                tracing::error!(event = "rowless_terminal_delivery_unresolved", channel_id = channel_id.get(), %error,
                    "terminal delivery remains unconfirmed; retaining any captured retry obligation");
            }
        }
        let shared_owned = terminal_outcome_delivery_output.shared_owned;
        let gateway = terminal_outcome_delivery_output.gateway;
        let provider = terminal_outcome_delivery_output.provider;
        let cancel_token = terminal_outcome_delivery_output.cancel_token;
        let turn_id = terminal_outcome_delivery_output.turn_id;
        let user_text_owned = terminal_outcome_delivery_output.user_text_owned;
        let adk_session_key = terminal_outcome_delivery_output.adk_session_key;
        let adk_cwd = terminal_outcome_delivery_output.adk_cwd;
        let dispatch_id = terminal_outcome_delivery_output.dispatch_id;
        let new_session_id = terminal_outcome_delivery_output.new_session_id;
        let new_raw_provider_session_id =
            terminal_outcome_delivery_output.new_raw_provider_session_id;
        let full_response = terminal_outcome_delivery_output.full_response;
        let _active_background_child_session_ids =
            terminal_outcome_delivery_output.active_background_child_session_ids;
        let _pending_long_running_open_after_state_save =
            terminal_outcome_delivery_output.pending_long_running_open_after_state_save;
        let _pending_long_running_retarget_after_state_save =
            terminal_outcome_delivery_output.pending_long_running_retarget_after_state_save;
        let _long_running_placeholder_active =
            terminal_outcome_delivery_output.long_running_placeholder_active;
        let inflight_state = terminal_outcome_delivery_output.inflight_state;
        let api_friction_reports = terminal_outcome_delivery_output.api_friction_reports;
        let status_panel_terminal_committed =
            terminal_outcome_delivery_output.status_panel_terminal_committed;
        let bridge_should_emit_completion =
            terminal_outcome_delivery_output.bridge_should_emit_completion;
        let completion_footer_terminal_text =
            terminal_outcome_delivery_output.completion_footer_terminal_text;
        let preserve_inflight_for_cleanup_retry =
            terminal_outcome_delivery_output.preserve_inflight_for_cleanup_retry;
        let bridge_skip_holder_owns_inflight =
            terminal_outcome_delivery_output.bridge_skip_holder_owns_inflight;
        let terminal_delivery_committed =
            terminal_outcome_delivery_output.terminal_delivery_committed;
        let resume_failure_detected = terminal_outcome_delivery_output.resume_failure_detected;
        let _terminal_empty_response_notice =
            terminal_outcome_delivery_output.terminal_empty_response_notice;
        let _terminal_full_replay_cleanup_msg_ids =
            terminal_outcome_delivery_output.terminal_full_replay_cleanup_msg_ids;
        let _response_sent_offset = terminal_outcome_delivery_output.response_sent_offset;
        let turn_start = terminal_outcome_delivery_output.turn_start;
        completion_postlude::run_completion_postlude(
            completion_postlude::CompletionPostludeContext {
                shared_owned,
                gateway,
                channel_id,
                provider,
                cancel_token,
                user_msg_id,
                turn_id,
                request_owner_name,
                final_session_status,
                status_panel_started_at,
                has_queued_turns,
                defer_watcher_resume,
                can_chain_locally,
                single_message_panel_footer_mode,
                is_external_input_tui_direct,
                context_window_tokens,
                context_compact_percent,
                clear_fence: clear_fence.into_inner().expect("bridge captured fence"),
                turn_start,
            },
            completion_postlude::CompletionPostludeState {
                watcher_delivery_pin,
                full_response,
                user_text_owned,
                role_binding,
                adk_session_key,
                adk_session_name,
                adk_session_info,
                adk_cwd,
                dispatch_id,
                dispatch_kind,
                new_session_id,
                new_raw_provider_session_id,
                status_panel_terminal_committed,
                bridge_should_emit_completion,
                current_msg_id,
                status_panel_msg_id,
                last_status_panel_text,
                completion_footer_terminal_text,
                busy_requeue_outcome: terminal_outcome_delivery_output.busy_requeue_outcome,
                auto_retry: terminal_outcome_delivery_output.auto_retry,
                spin_idx,
                status_panel_generation,
                preserve_inflight_for_cleanup_retry,
                tmux_last_offset,
                watcher_owner_channel_id,
                bridge_relay_delegated_to_watcher,
                is_prompt_too_long,
                resume_failure_detected,
                recovery_retry,
                rx_disconnected,
                tmux_handed_off,
                bridge_output_owner,
                terminal_delivery_committed,
                terminal_session_reset_required,
                transcript_events,
                accumulated_input_tokens,
                accumulated_cache_create_tokens,
                accumulated_cache_read_tokens,
                accumulated_output_tokens,
                accumulated_memory_input_tokens,
                accumulated_memory_output_tokens,
                input_not_submitted: stream_loop_output.tui_error_classification.input_not_submitted(),
                transport_error, provider_failure: terminal_outcome_delivery_output.provider_failure,
                api_friction_reports,
                cancelled,
                restart_followup_pending,
                bridge_skip_holder_owns_inflight,
                completion_guard, inflight_guard,
                inflight_state,
            },
        )
        .await;

        // completion_tx is sent automatically by CompletionGuard on drop
    }.instrument(bridge_span));
    #[cfg(all(any(test, feature = "test-support"), unix))]
    cancel_backstop_test_support::record(probe_channel, _bridge_task.abort_handle());
    #[cfg(all(any(test, feature = "test-support"), unix))]
    resume_pin_tests::observe_bridge_completion(probe_channel, _bridge_task);
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(crate) mod cancel_backstop_test_support;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use terminal_outcome_delivery::custody_test_adapter;
#[cfg(all(any(test, feature = "test-support"), unix))]
mod resume_pin_hook_test_support;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) mod resume_pin_tests {
    pub(in crate::services::discord) mod probes {
        pub(in crate::services::discord) use super::super::resume_pin_hook_test_support::{
            BRIDGE_CAPTURE_PROBE, BRIDGE_COMPLETION_PROBE, WRONG_CAPTURE_CHANNEL,
        };
    }

    pub(in crate::services::discord) use self::probes::{
        BRIDGE_CAPTURE_PROBE, BRIDGE_COMPLETION_PROBE,
    };
    pub(in crate::services::discord) use super::resume_pin_hook_test_support::completion_postlude_fixture;
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::services::discord) use super::resume_pin_hook_test_support::resume_incident_watcher;
    pub(super) use super::resume_pin_hook_test_support::{
        after_bridge_capture, capture_channel, observe_bridge_completion,
    };
}
pub(in crate::services::discord) use terminal_outcome_delivery::resume_foreign_terminal_custody;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use runtime_handoff_loop::adopt_codex_replacement_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use runtime_handoff_loop::hand_failed_followup_read_to_watcher_for_test;
