//! DL `turn_bridge` 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[cfg(unix)]
#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests/background_child_ordering_tests.rs"]
mod background_child_ordering_tests;

#[cfg(unix)]
#[path = "turn_bridge/before_start_stop_tests.rs"]
pub(super) mod before_start_stop_tests;

#[path = "turn_bridge/entry_abort_mailbox_tests.rs"]
mod entry_abort_mailbox_tests;

#[path = "turn_bridge/headless_delivery/production_seam_tests.rs"]
mod production_seam_tests;

#[path = "turn_bridge/tmux_runtime/stop_host_tests.rs"]
mod stop_host_tests;

#[cfg(unix)]
#[path = "turn_bridge/runtime_handoff_loop/codex_replacement_tests.rs"]
mod codex_replacement_tests;

#[cfg(unix)]
#[path = "turn_bridge/tmux_runtime/codex_stop_delivery_tests.rs"]
mod codex_stop_delivery_tests;

#[path = "turn_bridge/stream_tick/footer_retirement_raw_history_tests.rs"]
mod footer_retirement_raw_history_tests;

#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/settled_delivery_tests.rs"]
mod settled_delivery_tests;

#[cfg(unix)]
#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests/o_after_done_chain_tests.rs"]
mod o_after_done_chain_tests;

#[cfg(unix)]
#[path = "turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests/o_stream_regression_tests.rs"]
mod o_stream_regression_tests;

#[cfg(unix)]
#[path = "turn_bridge/tmux_runtime/herdr_stop_pane_tests.rs"]
mod herdr_stop_pane_tests;

#[cfg(unix)]
#[path = "turn_bridge/followup_requeue/draft_kickoff_tests.rs"]
mod followup_draft_kickoff_tests;

#[path = "turn_bridge/finalize_epilogue/r1_transition_busy_tests.rs"]
mod r1_transition_busy_tests;
