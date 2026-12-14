#!/usr/bin/env python3
"""E4 census gate: pin every Legacy Discord send site and every O cutover gate.

O owns the body on delegated channels and Legacy must skip its body send at the
gated funnels; channels outside the boot writer selection stay on Legacy. This gate
keeps that cut honest on every intermediate head:

  (a) EXPECTED_PRIMITIVES pins, per file under src/services/discord/, the exact
      production count of each send/edit primitive. A new or moved send fails.
  (b) CENSUS gives every file in (a) a census row and a target. A missing row,
      an unknown target, or a `TBD`/`?` target fails ("zero undecided").
  (c) EXPECTED_GATES pins, per file under src/, each cutover helper token as
      `enclosing fn:kind` in source order: `claim` (a body is about to be sent,
      so a pending adoption ends) or `peek` (no body, the adoption is only
      read). A claim swapped for a peek or back, alone or as a pair within one
      function, fails its file's pins. CUT_D/CUT_T files and UNREACH_G gate
      files need at least one claim; R-EVID files (real delivery evidence
      readers) must have none of either, so a delegated verdict can never be
      read as Posted evidence. The retired `O_TUI_WRITER` switch token may
      appear only in the O_TUI_WRITER_FILES.
  (d) A claim is the `claim_then_send` helper, which claims just before the
      send it runs; its closure is the transport call alone. `claim_then_send_held`
      also hands back the claimed send for a body sent in more steps. `claim_at_post`
      wraps a task-response transport so each chunk post claims that way. A
      raw claim (a claiming gate fn, or under tui_o any `.claim(` call or
      `::claim` path) may appear only in the RAW_CLAIM_SITES functions, each
      listed with its reason.
  (e) TURN_MARK_SITES pins fresh-turn admission and Candidate publication.
      TURN_ADMISSION_ORDER keeps the live admission guard ahead of provider
      spawn, submission and bridge spawn along the production intake path.
  (f) CODEX_IDLE_PRODUCERS pins the retained terminal recovery call shared
      with Claude and the ownerless inflight recovery call. The
      ordinary Codex scan has no body producer.

Census PASS is not flip readiness. `flip_ready` is reported on its own line and
is true only when no census row is deferred and every FLIP_READY_TESTS funnel
test and its CHILD_FLIP_READY_TESTS row exist in src/; `--require-flip-ready` turns a false verdict into rc 1.

TO CHANGE A COUNT: edit the map in this file in the same commit that moves the
call, and say in the commit message which site moved and why. A new file with a
primitive also needs a CENSUS row. A branch whose condition is negated while its
two gates keep their order is not seen; the per-site adoption tests cover that.

LEXICAL LIMITS: this scans stripped production text (comments, strings and
`#[cfg(test)]` items removed by the durable frontier gate's classifier). It
does not resolve types, `use .. as` aliases, re-exports or name-building
macros, so a primitive reached through one of those is not counted. Helper
references passed as values (`.is_some_and(helper)`) are counted as gates.
"""

from __future__ import annotations

import importlib.util
import hashlib
import json
import re
import sys
from collections import Counter
from pathlib import Path

PRIMITIVE_ROOT = "src/services/discord/"
CODEX_IDLE_ROLLOUT = PRIMITIVE_ROOT + "tui_prompt_relay/codex_idle_rollout.rs"
CODEX_IDLE_PRODUCERS = {
    "recover_idle_partial_response": "retained_terminal_recovery",
    "run_codex_idle_response_tail": "ownerless_inflight_recovery",
}
CLAUDE_IDLE_RUNTIME = PRIMITIVE_ROOT + "tui_prompt_relay/claude_idle_runtime.rs"
CLAUDE_PERIODIC_IDLE_PRODUCERS = {
    "spawn_claude_idle_response_tail_once": "retained_unpublished_recovery",
    "recover_idle_partial_response": "retained_terminal_recovery",
}
PRIMITIVES: dict[str, str] = {
    "send_channel_message*": r"\bsend_channel_message\w*\s*\(",
    "dispatch_channel_message": r"\bdispatch_channel_message\s*\(",
    "edit_channel_message*": r"\bedit_channel_message\w*\s*\(",
    "replace_long_message*": r"\breplace_long_message\w*\s*\(",
    "send_long_message*": r"\bsend_long_message\w*\s*\(",
    "replace_message_with_outcome": r"\breplace_message_with_outcome\s*\(",
    ".send_message": r"\.\s*send_message\s*\(",
    ".edit_message": r"\.\s*edit_message\s*\(",
    "TurnGateway::send_message": r"\bTurnGateway\s*::\s*send_message\s*\(",
    ".send_notice_once": r"\.\s*send_notice_once\s*\(",
    "TurnGateway::send_notice_once": r"\bTurnGateway\s*::\s*send_notice_once\s*\(",
    "send_terminal_notice": r"\bsend_terminal_notice\s*\(",
    "send_terminal_notice_http_once": r"\bsend_terminal_notice_http_once\s*\(",
    "TurnGateway::edit_message": r"\bTurnGateway\s*::\s*edit_message\s*\(",
    "deliver_turn_output*": r"\bdeliver_turn_output\w*\s*\(",
    "relay_recovered_terminal_text_to_placeholder": (
        r"\brelay_recovered_terminal_text_to_placeholder\s*\("
    ),
    "relay_recovered_body_to_placeholder": r"\brelay_recovered_body_to_placeholder\s*\(",
    "send_task_response_chunks_with_card_repair": (
        r"\bsend_task_response_chunks_with_card_repair\s*\("
    ),
    ".say": r"\.\s*say\s*\(",
    "send_outbound_message": r"\bsend_outbound_message\s*\(",
    "edit_outbound_message": r"\bedit_outbound_message\s*\(",
}
_OWNS = r"o_owns_tui_output(?:_for_channel_tmux|_for_channel|_for_tmux_session|_with)?(?:_reserving)?"
_CLAIM_METHOD = r"claim(?:_body(?:_from)?)?"
_RAW_CLAIM = rf"\b{_OWNS}\b|\bcandidate\s*\.\s*{_CLAIM_METHOD}\s*\("
RAW_CLAIM_RE = re.compile(_RAW_CLAIM)
# `Candidate::claim` and `claim_body` are visible only under tui_o, so there every such call
# and path counts, whatever the receiver or chain, and whether called or taken as a value.
TUI_O_ROOT = "src/services/tui_o/"
TUI_O_RAW_CLAIM_RE = re.compile(rf"{_RAW_CLAIM}|\.\s*{_CLAIM_METHOD}\s*\(|::\s*{_CLAIM_METHOD}\b")
GATE_RES = {
    "claim": re.compile(rf"{_RAW_CLAIM}|\bclaim_then_(?:direct_)?send(?:_held)?(?:_at)?\b|\bclaim_at_post\b"),
    "peek": re.compile(rf"\b(?:peek_{_OWNS}(?:_quiet)?|bridge_o_body_peek_decision)\b"),
}
FLAG_RE = re.compile(r"\bO_TUI_WRITER\b")
TURN_MARK_RES = {
    "admit": re.compile(r"\b(?:mark_codex_turn_admitted|admit_codex_first)\b"),
    "mark": re.compile(r"\.\s*(?:mark_turn_admitted|admit_first)\s*\(|::\s*(?:mark_turn_admitted|admit_first)\b"),
}
TURN_ADMISSION_PATTERNS = {
    # Distinguish provider launch from the earlier follow-up readiness probe.
    "provider_spawn": re.compile(r"\bspawn_blocking\s*\(\s*move\s*\|\|\s*\{\s*let\s+mut\s+first_admission\b"),
}
DEFN_RE = re.compile(r"\bfn\s+$")
FN_RE = re.compile(r"\bfn\s+(\w+)")
# The retired build switch lived in these files; the token may not reappear elsewhere.
O_TUI_WRITER_FILES = {
    "src/services/tui_o/cutover.rs",
    "src/services/tui_o/cutover/channel_gate.rs",
    "src/services/tui_o/topology.rs",
    "src/services/discord/runtime_bootstrap/intake.rs",
    "src/services/discord/health/provider_probe.rs",
}

# CUT_D/CUT_T: gated here, or at the transport in the third field's file. COV:<row>: covered
# by that row's funnel gate. UNREACH_G: guarded in the third field's file. KEEP_36: kept output (§3.6).
# KEEP_NONBODY: panel/card/notice/command reply. KEEP_TRANSPORT: raw transport
# or primitive owner, cut at its callers. DEFER_*: ungated for now; census passes
# but flip_ready stays false.
TARGETS = {
    "CUT_D", "CUT_T", "KEEP_36", "KEEP_MIXED", "KEEP_NONBODY", "KEEP_TRANSPORT", "UNREACH_G",
}
DEFER_RE = re.compile(r"DEFER_[A-Z0-9_]+")
R_EVID = (
    "src/services/discord/outbound/delivery_record.rs",
    "src/services/discord/outbound/delivery_record/",
    "src/services/discord/outbound/completed_turn_ledger.rs",
    "src/services/discord/catch_up.rs",
    "src/services/discord/catch_up/",
    "src/services/turn_orchestrator/active_source_dedup.rs",
    "src/services/discord/turn_bridge/terminal_outcome_delivery/rowless_receipt.rs",
    "src/services/discord/tmux_placeholder_suppression/evidence.rs",
    "src/services/discord/tmux_watcher/committed_placeholder_cleanup.rs",
    "src/services/discord/session_relay_sink/idle_jsonl.rs",
)

# Keys are relative to PRIMITIVE_ROOT.
EXPECTED_PRIMITIVES: dict[str, dict[str, int]] = {
    "abandon_request_store.rs": {"edit_outbound_message": 1},
    "admin_host_guard.rs": {".say": 1},
    "commands/config.rs": {".say": 2},
    "commands/control.rs": {".say": 12, "send_long_message*": 1},
    "commands/control/relaunch.rs": {".say": 1},
    "commands/diagnostics/mod.rs": {"send_long_message*": 4},
    "commands/fast_mode.rs": {".say": 2},
    "commands/goals.rs": {".say": 2},
    "commands/help.rs": {".say": 2},
    "commands/inspect/mod.rs": {"send_long_message*": 2},
    "commands/mod.rs": {".say": 1},
    "commands/model_picker.rs": {".say": 1, ".send_message": 1},
    "commands/node.rs": {".say": 3},
    "commands/receipt.rs": {"send_long_message*": 1},
    "commands/restart.rs": {".say": 1, "send_channel_message*": 1},
    "commands/session.rs": {".say": 5, "send_long_message*": 1},
    "commands/skill.rs": {".say": 7, "send_long_message*": 2},
    "commands/system_prompt.rs": {".say": 3},
    "commands/tui_passthrough.rs": {".say": 4},
    "commands/tool_call.rs": {".say": 1},
    "delegation_card.rs": {"send_channel_message*": 1},
    "discord_io.rs": {"dispatch_channel_message": 1},
    "footer_view_reconciler/mod.rs": {"edit_channel_message*": 6},
    "formatting/delivery.rs": {".say": 2, "dispatch_channel_message": 1, "send_channel_message*": 6, "send_long_message*": 2},
    "formatting/long_send_rollback.rs": {"send_channel_message*": 6, "send_long_message*": 3},
    "formatting/replace_long_message.rs": {"edit_channel_message*": 1, "replace_long_message*": 5, "send_channel_message*": 1, "send_long_message*": 1},
    "formatting/restart_marker.rs": {"edit_channel_message*": 1, "send_channel_message*": 1},
    "gateway.rs": {".edit_message": 1, ".send_message": 2, "TurnGateway::send_message": 2, "send_terminal_notice_http_once": 1, "replace_long_message*": 2, "replace_message_with_outcome": 1, "send_long_message*": 1, "send_outbound_message": 1},
    "gateway/headless_exact.rs": {"TurnGateway::send_message": 1, "TurnGateway::edit_message": 1, "replace_message_with_outcome": 1, "send_long_message*": 1},
    "health/channel_clear.rs": {".say": 1},
    "health/recovery.rs": {"edit_channel_message*": 1, "send_channel_message*": 1},
    "http.rs": {".edit_message": 1, ".send_message": 5, "send_channel_message*": 2, "dispatch_channel_message": 2},
    "monitoring_status.rs": {".edit_message": 1, "dispatch_channel_message": 1},
    "outbound/confirmation.rs": {".send_notice_once": 1, "send_channel_message*": 1},
    "outbound/delivery.rs": {".edit_message": 1},
    "outbound/manual_delivery.rs": {"dispatch_channel_message": 3},
    "outbound/o_writer_io.rs": {".send_message": 1},
    "outbound/o_writer_io/attachment.rs": {".send_message": 1},
    "outbound/serenity_reference.rs": {".send_message": 2},
    "outbound/transport.rs": {".send_message": 1, ".edit_message": 1},
    "outbound/turn_output_controller.rs": {"deliver_turn_output*": 3},
    "outbound/turn_output_controller/transport.rs": {
        ".edit_message": 1, ".send_message": 2, ".send_notice_once": 1,
        "replace_message_with_outcome": 1, "send_long_message*": 3,
    },
    "placeholder_controller.rs": {".edit_message": 1},
    "placeholder_controller/queued_card_gate.rs": {"edit_channel_message*": 1},
    "placeholder_sweeper.rs": {"edit_outbound_message": 1},
    "queue_io/turn_admission.rs": {"send_channel_message*": 1},
    "recovery_engine/completion_delivery.rs": {"relay_recovered_body_to_placeholder": 3},
    "recovery_engine/herdr_before_start_restart.rs": {"replace_message_with_outcome": 1},
    "recovery_engine/herdr_row_end.rs": {"edit_channel_message*": 1, "send_terminal_notice_http_once": 1},
    "recovery_engine/restart_notice.rs": {"send_terminal_notice_http_once": 1},
    "recovery_engine/restore_inflight.rs": {"relay_recovered_terminal_text_to_placeholder": 2},
    "recovery_engine/terminal_text_idempotency.rs": {"replace_long_message*": 2, "send_long_message*": 2},
    "recovery_paths/controller_cutover.rs": {"deliver_turn_output*": 1},
    "recovery_paths/restart.rs": {"relay_recovered_body_to_placeholder": 1},
    "router/herdr_consent.rs": {"send_channel_message*": 1},
    "router/herdr_consent/return_input.rs": {"send_channel_message*": 1},
    "router/herdr_consent/transport.rs": {"edit_channel_message*": 2, "send_channel_message*": 1},
    "router/intake_dispatch/boot_custody.rs": {"dispatch_channel_message": 1},
    "router/intake_dispatch/notice.rs": {"dispatch_channel_message": 1, "send_channel_message*": 1},
    "router/intake_gate.rs": {".say": 3},
    "router/intake_gate/busy_inject.rs": {".say": 1},
    "router/message_handler/attachments.rs": {"dispatch_channel_message": 4},
    "router/message_handler/goal_lifecycle.rs": {".say": 1},
    "router/message_handler/intake_turn.rs": {".say": 2},
    "router/message_handler/intake_turn/host_refusal.rs": {".say": 1},
    "router/message_handler/pre_admission_control.rs": {".say": 1},
    "router/message_handler/tui_followup.rs": {"edit_channel_message*": 1},
    "session_relay_sink.rs": {"replace_long_message*": 1, "replace_message_with_outcome": 1},
    "session_relay_sink/journal.rs": {"send_long_message*": 2},
    "session_relay_sink/short_controller.rs": {"deliver_turn_output*": 1},
    "session_relay_sink/task_notification_context.rs": {"send_long_message*": 1, "send_task_response_chunks_with_card_repair": 1},
    "startup_reclaim.rs": {"edit_outbound_message": 1},
    "subagent_card.rs": {"edit_channel_message*": 1, "send_channel_message*": 1},
    "task_notification_delivery/response_chunks.rs": {"send_channel_message*": 2},
    "tmux_placeholder_suppression/ops.rs": {"edit_channel_message*": 1},
    "tmux_restart_handoff.rs": {"replace_long_message*": 1},
    "tmux_watcher.rs": {"edit_channel_message*": 1},
    "tmux_watcher/pre_emit_guard.rs": {"edit_channel_message*": 1},
    "tmux_watcher/provider_output_guard.rs": {"edit_channel_message*": 1},
    "tmux_watcher/streaming_status_tick.rs": {"edit_channel_message*": 3, "send_channel_message*": 2},
    "tmux_watcher/streaming_status_tick/existing_panel_update.rs": {"edit_channel_message*": 1},
    # W01g still sends for headless, agy and unconfirmed runtime identities.
    "tmux_watcher/task_response_authority.rs": {"send_task_response_chunks_with_card_repair": 1},
    "tmux_watcher/terminal_abort_exits.rs": {"edit_channel_message*": 1, "send_channel_message*": 1},
    "tmux_watcher/terminal_direct_fallback.rs": {"send_long_message*": 1},
    "tmux_watcher/terminal_direct_fallback_edit.rs": {"replace_long_message*": 1, "send_long_message*": 1},
    # W01e-f sends remain for runtimes outside the confirmed Claude/Codex TUI cut.
    "tmux_watcher/terminal_long_chunks.rs": {"deliver_turn_output*": 1, "send_long_message*": 1},
    "tmux_watcher/terminal_send.rs": {"deliver_turn_output*": 1},
    "tui_prompt_relay.rs": {"dispatch_channel_message": 2},
    "tui_prompt_relay/bridge_gateway.rs": {"send_terminal_notice_http_once": 1, "edit_outbound_message": 1, "replace_long_message*": 1, "send_long_message*": 1, "send_outbound_message": 1},
    "tui_prompt_relay/synthetic_start_wiring.rs": {"dispatch_channel_message": 3},
    "turn_bridge/before_start_stop.rs": {"replace_message_with_outcome": 1},
    "turn_bridge/bridge_entry_persist.rs": {"TurnGateway::send_message": 1},
    "turn_stop/native_stop.rs": {"send_terminal_notice_http_once": 1},
    "turn_end_summary.rs": {"send_terminal_notice": 1},
    "turn_bridge/current_message_anchor.rs": {"TurnGateway::send_message": 1},
    "turn_bridge/headless_delivery.rs": {"edit_channel_message*": 1, "send_long_message*": 1},
    "turn_bridge/mod.rs": {"TurnGateway::edit_message": 1},
    "turn_bridge/status_panel.rs": {".edit_message": 1, "TurnGateway::edit_message": 1, "edit_channel_message*": 2},
    "turn_bridge/stream_loop/types.rs": {"replace_message_with_outcome": 1},
    "turn_bridge/stream_tick/o_panel.rs": {"TurnGateway::edit_message": 1},
    "turn_bridge/stream_tick/output.rs": {"TurnGateway::edit_message": 3, "TurnGateway::send_message": 1},
    "turn_bridge/stream_tick/rollover_guard.rs": {"TurnGateway::edit_message": 2},
    "turn_bridge/terminal_controller_cutover.rs": {"deliver_turn_output*": 2},
    "turn_bridge/terminal_delivery.rs": {"send_long_message*": 1},
    "turn_bridge/terminal_outcome_delivery.rs": {"TurnGateway::edit_message": 1, "replace_message_with_outcome": 1},
    "turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs": {"replace_message_with_outcome": 2},
    "turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs": {"TurnGateway::send_message": 1},
    "turn_bridge/terminal_outcome_delivery/recovery_retry.rs": {".edit_message": 1},
    "turn_presence/supervisor.rs": {".say": 1},
}
# file (relative to PRIMITIVE_ROOT): (census rows, target[, gate file]).
CENSUS: dict[str, tuple[str, ...]] = {
    "abandon_request_store.rs": ("1-D-notice", "KEEP_NONBODY"),
    "admin_host_guard.rs": ("CMD", "KEEP_NONBODY"),
    "commands/config.rs": ("CMD", "KEEP_NONBODY"),
    "commands/control.rs": ("CMD", "KEEP_NONBODY"),
    "commands/control/relaunch.rs": ("INTAKE", "KEEP_NONBODY"),
    "commands/diagnostics/mod.rs": ("CMD", "KEEP_NONBODY"),
    "commands/fast_mode.rs": ("CMD", "KEEP_NONBODY"),
    "commands/tool_call.rs": ("CMD", "KEEP_NONBODY"),
    "commands/goals.rs": ("CMD", "KEEP_NONBODY"),
    "commands/help.rs": ("CMD", "KEEP_NONBODY"),
    "commands/inspect/mod.rs": ("CMD", "KEEP_NONBODY"),
    "commands/mod.rs": ("CMD", "KEEP_NONBODY"),
    "commands/model_picker.rs": ("CMD", "KEEP_NONBODY"),
    "commands/node.rs": ("CMD", "KEEP_NONBODY"),
    "commands/receipt.rs": ("CMD", "KEEP_NONBODY"),
    "commands/restart.rs": ("CMD", "KEEP_NONBODY"),
    "commands/session.rs": ("CMD", "KEEP_NONBODY"),
    "commands/skill.rs": ("CMD", "KEEP_NONBODY"),
    "commands/system_prompt.rs": ("CMD", "KEEP_NONBODY"),
    "commands/tui_passthrough.rs": ("CMD", "KEEP_NONBODY"),
    "delegation_card.rs": ("DELEGATION-CARD", "KEEP_NONBODY"),
    "discord_io.rs": ("W19", "KEEP_TRANSPORT"),
    # W04 still edits bodyless panels and body-bearing targets outside confirmed Claude/Codex TUI.
    "footer_view_reconciler/mod.rs": ("1-B-panel/W04", "KEEP_MIXED"),
    "formatting/delivery.rs": ("W19", "KEEP_TRANSPORT"),
    "formatting/long_send_rollback.rs": ("W19", "KEEP_TRANSPORT"),
    "formatting/replace_long_message.rs": ("W19", "KEEP_TRANSPORT"),
    "formatting/restart_marker.rs": ("W34", "KEEP_NONBODY"),
    "gateway.rs": ("W19", "KEEP_TRANSPORT"),
    "gateway/headless_exact.rs": ("W19", "KEEP_TRANSPORT"),
    "health/channel_clear.rs": ("CMD", "KEEP_NONBODY"),
    "health/recovery.rs": ("W33", "CUT_D"),
    "http.rs": ("W19", "KEEP_TRANSPORT"),
    "monitoring_status.rs": ("OPS", "KEEP_NONBODY"),
    "outbound/confirmation.rs": ("TURN-END-TRANSPORT", "KEEP_TRANSPORT"),
    "outbound/delivery.rs": ("W19", "KEEP_TRANSPORT"),
    "outbound/manual_delivery.rs": ("W19", "KEEP_TRANSPORT"),
    "outbound/o_writer_io.rs": ("O", "KEEP_TRANSPORT"),
    "outbound/o_writer_io/attachment.rs": ("O", "KEEP_TRANSPORT"),
    "outbound/serenity_reference.rs": ("W19", "KEEP_TRANSPORT"),
    "outbound/transport.rs": ("W19", "KEEP_TRANSPORT"),
    "outbound/turn_output_controller.rs": ("W19", "KEEP_TRANSPORT"),
    "outbound/turn_output_controller/transport.rs": ("W19", "KEEP_TRANSPORT"),
    "placeholder_controller.rs": ("1-B-panel", "KEEP_NONBODY"),
    "placeholder_controller/queued_card_gate.rs": ("1-B-panel", "KEEP_NONBODY"),
    "placeholder_sweeper.rs": ("1-D-notice", "KEEP_NONBODY"),
    # Control Notice via the reference helper; no O body authority or original/body text.
    "queue_io/turn_admission.rs": ("INPUT-FENCE-notice", "KEEP_NONBODY"),
    # W30 confirmed TUI exits before these shared funnels. Keep non-target W30 and W31 coverage.
    "recovery_engine/completion_delivery.rs": ("W30,W31", "CUT_D"),
    # Dormant restart stop notice on the turn's own message, sent only when O peek is Ok(false).
    "recovery_engine/herdr_before_start_restart.rs": ("1-D-notice", "KEEP_NONBODY"),
    # Neutral restart notice on the turn's own card or a new message: no body, claim or context.
    "recovery_engine/herdr_row_end.rs": ("1-D-notice", "KEEP_NONBODY"),
    "recovery_engine/restart_notice.rs": ("W30-notice", "KEEP_NONBODY"),
    "recovery_engine/restore_inflight.rs": ("1-D-notice", "KEEP_NONBODY"),
    "recovery_engine/terminal_text_idempotency.rs": ("W32", "COV:W32"),
    "recovery_paths/controller_cutover.rs": ("W30a", "COV:W30"),
    "recovery_paths/restart.rs": ("W35", "CUT_D", "recovery_engine/terminal_text_idempotency.rs"),
    "router/herdr_consent.rs": ("HERDR-CONSENT", "KEEP_NONBODY"),
    "router/herdr_consent/return_input.rs": ("HERDR-CONSENT", "KEEP_NONBODY"),
    "router/herdr_consent/transport.rs": ("HERDR-CONSENT", "KEEP_NONBODY"),
    "router/intake_dispatch/boot_custody.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/intake_dispatch/notice.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/intake_gate.rs": ("INTAKE", "KEEP_NONBODY"),
    # Injection notices (unconfirmed paste, unknown handback); no body text.
    "router/intake_gate/busy_inject.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/message_handler/attachments.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/message_handler/goal_lifecycle.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/message_handler/intake_turn.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/message_handler/intake_turn/host_refusal.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/message_handler/pre_admission_control.rs": ("INTAKE", "KEEP_NONBODY"),
    "router/message_handler/tui_followup.rs": ("W26", "KEEP_NONBODY"),
    "session_relay_sink.rs": ("W20", "CUT_D"),
    "session_relay_sink/journal.rs": ("W20b", "COV:W20"),
    "session_relay_sink/short_controller.rs": ("W20a", "COV:W20"),
    # W21 confirmed TUI responses bypass this sink's claim and POST; W20d and non-TUI sends remain gated.
    "session_relay_sink/task_notification_context.rs": ("W20d,W21", "CUT_D"),
    "startup_reclaim.rs": ("1-D-notice", "KEEP_NONBODY"),
    "subagent_card.rs": ("SUBAGENT-CARD", "KEEP_NONBODY"),
    # Shared transport still called by the watcher and non-TUI delivery routes.
    "task_notification_delivery/response_chunks.rs": ("W21", "CUT_D"),
    "tmux_placeholder_suppression/ops.rs": ("W05", "KEEP_NONBODY"),
    "tmux_restart_handoff.rs": ("W34", "CUT_D"),
    "tmux_watcher.rs": ("W01,W03", "CUT_D", "tmux_watcher/terminal_direct_fallback.rs"),
    "tmux_watcher/pre_emit_guard.rs": ("1-A-notice", "KEEP_NONBODY"),
    "tmux_watcher/provider_output_guard.rs": ("W02b", "COV:W02"),
    "tmux_watcher/streaming_status_tick.rs": ("W02", "CUT_D"),
    "tmux_watcher/streaming_status_tick/existing_panel_update.rs": ("1-A-panel", "KEEP_NONBODY"),
    # The typed Claude/Codex TUI arm can promote cards and settle receipts only.
    "tmux_watcher/task_response_authority.rs": ("W01g", "CUT_D"),
    "tmux_watcher/terminal_abort_exits.rs": ("1-A-notice", "KEEP_NONBODY"),
    "tmux_watcher/terminal_direct_fallback.rs": ("W01a-c", "COV:W01"),
    "tmux_watcher/terminal_direct_fallback_edit.rs": ("W01a-c", "COV:W01"),
    "tmux_watcher/terminal_long_chunks.rs": ("W01e-f", "KEEP_36"),
    "tmux_watcher/terminal_send.rs": ("W01d", "COV:W01"),
    "tui_prompt_relay.rs": ("W24", "KEEP_NONBODY"),
    "tui_prompt_relay/bridge_gateway.rs": ("W23", "COV:W10"),
    "tui_prompt_relay/synthetic_start_wiring.rs": ("W24", "KEEP_NONBODY"),
    "turn_bridge/before_start_stop.rs": ("1-D-notice", "KEEP_NONBODY"),
    "turn_bridge/bridge_entry_persist.rs": ("1-D-notice", "KEEP_NONBODY"),
    "turn_stop/native_stop.rs": ("native-stop-notice", "KEEP_NONBODY"),
    "turn_bridge/current_message_anchor.rs": ("W15", "KEEP_NONBODY"),
    "turn_bridge/headless_delivery.rs": ("W17", "KEEP_36"),
    "turn_bridge/mod.rs": ("W18", "KEEP_NONBODY"),
    "turn_end_summary.rs": ("TURN-END", "KEEP_NONBODY"),
    "turn_bridge/status_panel.rs": ("1-B-panel", "KEEP_NONBODY"),
    "turn_bridge/stream_loop/types.rs": ("W10e", "COV:W10"),
    "turn_bridge/stream_tick/o_panel.rs": ("1-B-panel", "KEEP_NONBODY"),
    "turn_bridge/stream_tick/output.rs": ("W14", "CUT_D"),
    "turn_bridge/stream_tick/rollover_guard.rs": ("W14a", "COV:W14"),
    # W10c/W10d skip confirmed Claude/Codex TUI long answers; live callers are non-TUI/agy and notices.
    "turn_bridge/terminal_controller_cutover.rs": ("W10b-c", "COV:W10"),
    "turn_bridge/terminal_delivery.rs": ("W10d", "COV:W10"),
    "turn_bridge/terminal_outcome_delivery.rs": (
        "W10",
        "CUT_D",
        "turn_bridge/terminal_controller_cutover/o_body.rs",
    ),
    "turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs": ("W11", "KEEP_36"),
    "turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs": ("W13", "KEEP_36"),
    "turn_bridge/terminal_outcome_delivery/recovery_retry.rs": ("W18", "KEEP_NONBODY"),
    "turn_presence/supervisor.rs": ("1-D-notice", "KEEP_NONBODY"),
}
# Each file's cutover gates as `enclosing fn:kind`, in source order.
# claim: a body is sent here (`claim_then_send`, or a RAW_CLAIM_SITES claim). peek: only read.
EXPECTED_GATES: dict[str, tuple[str, ...]] = {
    "src/services/discord/queue_io/input_owner/claude_handoff.rs": ("busy_output_ready:peek",),
    "src/services/discord/tmux_watcher/terminal_relay_plan.rs": (
        "run_terminal_relay_plan_with_evidence_budget:peek",
    ),
    "src/services/discord/inflight/clear_store/herdr_row_end.rs": ("o_still_owns:peek",),
    "src/services/discord/turn_end_summary.rs": ("post_live:peek",),
    "src/services/discord/footer_view_reconciler/mod.rs": (
        "edit_body_message:claim",
    ),
    "src/services/discord/health/recovery.rs": (
        "maybe_recover_completed_stale_leak:peek",
        "maybe_recover_completed_stale_leak:claim",
    ),
    "src/services/discord/health/snapshot/relay_probe.rs": ("has_legacy_relay_vote:peek",),
    "src/services/discord/health/watcher_respawn/idle_relay_absence.rs": ("excluded_legacy_watcher:peek", "excluded_legacy_watcher:peek"),
    "src/services/discord/outbound/completed_turn_ledger/o_pending.rs": ("o_answers_input:peek",),
    "src/services/discord/outbound/turn_output_controller.rs": (
        "deliver_turn_output_inner:claim",
    ),
    "src/services/discord/recovery_engine/completion_delivery.rs": (
        "o_owns_recovery_body:peek",
        "relay_recovered_body_to_placeholder:claim",
    ),
    "src/services/discord/recovery_engine/herdr_row_end.rs": ("o_owns_output:peek",),
    "src/services/discord/recovery_engine/producer_resume.rs": (
        "authority:peek",
        "prepare:peek",
    ),
    "src/services/discord/recovery_engine/terminal_text_idempotency.rs": (
        "relay_no_anchor_terminal_text:claim",
        "relay_no_anchor_terminal_text:claim",
    ),
    "src/services/discord/recovery_paths/restart.rs": (
        "try_recover_anchor_repost:peek",
    ),
    "src/services/discord/router/message_handler/watchdog.rs": (
        "attach_intake_turn_watcher:peek",
    ),
    "src/services/discord/session_relay_sink.rs": (
        "deliver_response:peek",
        "deliver_response:claim",
        "deliver_response:claim",
    ),
    "src/services/discord/session_relay_sink/task_notification_context.rs": (
        # A confirmed Claude/Codex TUI task response is O's: W21 takes no Legacy claim (#7651).
        "o_answer:peek",
        "deliver_new_message_with_task_authority:claim",
        "deliver_new_message_with_task_authority:claim",
    ),
    "src/services/discord/task_notification_delivery/response_chunks.rs": (
        "post_chunk:claim",
    ),
    "src/services/discord/tmux_restart_handoff.rs": (
        "start_restart_handoff_from_state:peek",
        "start_restart_handoff_from_state:claim",
    ),
    "src/services/discord/tmux_watcher.rs": (
        "tmux_output_watcher_with_restore:peek",
    ),
    "src/services/discord/tmux_watcher/completion_producer.rs": (
        "complete_watcher_terminal_footer_or_status_panel_with_sniffer:peek",
    ),
    "src/services/discord/tmux_watcher/o_delegated_arm.rs": (
        "o_took_channel:peek",
    ),
    "src/services/discord/tmux_watcher/streaming_status_tick.rs": (
        "update_streaming_status_tick:peek",
        "update_streaming_status_tick:claim",
        "update_streaming_status_tick:claim",
    ),
    "src/services/discord/tmux_watcher/task_response_authority.rs": (
        "apply_watcher_task_response:claim",  # Remaining fallback, including unknown runtime.
    ),
    "src/services/discord/tmux_watcher/terminal_direct_fallback.rs": (
        "apply_watcher_direct_fallback_send:claim",
    ),
    "src/services/discord/tmux_watcher/terminal_direct_fallback_edit.rs": (
        "replace_or_post_after_edit_failure:claim",
    ),
    "src/services/discord/tmux_watcher/terminal_long_chunks.rs": (
        # The remaining claim is behind the runtime exclusion in terminal_direct_fallback.rs.
        "apply_watcher_long_chunks_legacy:claim",
    ),
    "src/services/discord/tui_prompt_relay/claude_idle_bridge.rs": ("idle_tail_tool_opens:peek",),
    "src/services/discord/turn_bridge/before_start_stop.rs": ("o_owns_body:peek",),
    "src/services/discord/turn_bridge/headless_delivery.rs": (
        "enqueue_claimed_headless_delivery:claim",
    ),
    "src/services/discord/turn_bridge/response_delivery.rs": ("stream_body_ownership_peek:peek",),
    "src/services/discord/turn_bridge/stream_loop/types.rs": (
        "deliver:claim",
        "deliver:claim",
    ),
    "src/services/discord/turn_bridge/stream_tick.rs": (
        "run_bridge_stream_tick:peek",
    ),
    "src/services/discord/turn_bridge/stream_tick/output.rs": (
        "refresh_streaming_response:claim",
    ),
    "src/services/discord/turn_bridge/stream_tick/rollover_guard.rs": (
        "guarded_bridge_rollover_edit:claim",
    ),
    "src/services/discord/turn_bridge/terminal_controller_cutover/o_body.rs": (
        "bridge_o_body_peek_decision:peek",
        "claimed_send:claim",
        "sent_under:claim",
    ),
    "src/services/discord/turn_bridge/terminal_outcome_delivery.rs": (
        "run_terminal_outcome_delivery:peek",
    ),
    "src/services/discord/turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs": (
        "handle_cancel_prompt_replace:peek",
        # The remaining body claim is reachable only outside Claude/Codex TUI.
        "handle_cancel_prompt_replace:claim",
    ),
    "src/services/discord/turn_bridge/terminal_outcome_delivery/completion_proof.rs": (
        "terminal_body:peek",
    ),
    "src/services/discord/turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs": (
        "handle_known_owner:peek",
        "resume_with_gateway:peek",
        "resume_with_gateway:claim",
    ),
    "src/services/discord/turn_finalizer/watcher_backstop.rs": (
        "watcher_backstop_check:peek",
    ),
    "src/services/herdr_launch.rs": ("o_owns_seeded:peek",),
    "src/services/tui_o/cutover.rs": (
        "claim_for_placement:claim",
    ),
    "src/services/tui_o/cutover/channel_gate.rs": (
        "claim_then_send:claim",
        "claim_then_send_at:claim",
        "decide_with_snapshot:claim",
        "decide_with_snapshot:claim",
    ),
}
# Functions where a raw claim may stand outside `claim_then_send`, keyed by file.
RAW_CLAIM_SITES: dict[str, tuple[str, ...]] = {
    # The helper's own claim, and the adoption transition it reaches.
    "src/services/tui_o/cutover/channel_gate.rs": ("reserve_body", "decide_with_snapshot"),
    # The caller-location wrapper forwards to the same locked body claim and origin log.
    "src/services/tui_o/channel_policy/adoption.rs": ("claim_body",),
    # Re-exports; a placement releases a pending adoption by design, with no body.
    "src/services/tui_o/cutover.rs": ("<module>", "claim_for_placement"),
    # The writer host's once-per-channel actor slot, not an adoption.
    "src/services/tui_o/writer/host/managed_start.rs": ("start_managed",),
    # Claimed right before the first unconfirmed chunk's edit or post, across a resumable loop.
    "src/services/discord/health/recovery.rs": ("maybe_recover_completed_stale_leak",),
}
# The Candidate's send/seq capture is reachable only through local fresh-turn admission.
TURN_MARK_SITES: dict[str, tuple[str, ...]] = {
    "src/services/discord/router/message_handler/intake_turn.rs": ("handle_text_message:admit",),
    "src/services/tui_o/cutover.rs": ("admit_codex_first:mark",),
    # Original input admission shares the method spelling and remains pinned.
    "src/services/discord/queue_io/input_owner/ingress.rs": ("admit_raw:mark",),
}
# Every token must occur once, in this order, inside its named production function.
TURN_ADMISSION_ORDER: dict[str, dict[str, tuple[str, ...]]] = {
    "src/services/discord/router/message_handler/intake_turn.rs": {
        "handle_text_message": (
            "log_session_strategy_diagnostic", "admit_codex_first", "provider_spawn",
            "provider_dispatch::execute", "spawn_turn_bridge",
        ),
    },
    "src/services/discord/router/turn_start.rs": {
        "log_session_strategy_diagnostic": ("spawn_blocking",),
    },
    "src/services/tui_o/cutover.rs": {
        "admit_codex_first": ("with_live_admission", "with_channels", "output_candidate", "admit_first"),
    },
}
# Funnel -> tests that drive it with O owning the channel. Each must exist as a
# non-ignored test-attributed `fn` in src/; empty funnels or missing tests block the flip.
FLIP_READY_TESTS: dict[str, tuple[str, ...]] = {
    "W01": (
        "o_delegated_watcher_turn_shows_no_body_and_records_no_frontier",
        "o_delegated_task_notification_turn_promotes_card_without_body_or_claim",
        "o_delegated_mid_turn_cutover_shows_no_post_cutover_body",
    ),
    "W02": ("o_delegated_rollover_tick_writes_no_body",),
    "W04": ("o_delegated_single_message_footer_completion_sends_no_body",),
    "W10": ("o_delegated_tui_body_is_cut_on_direct_gateways_but_not_headless",),
    "W11": ("o_delegated_cancelled_partial_body_is_not_replaced",),
    "W13": ("o_delegated_foreign_custody_follows_destination_membership",),
    "W20": ("o_delegated_idle_range_is_consumed_once_without_transport_or_evidence",),
    "W21": ("o_delegated_task_response_leaves_no_legacy_claim",),
    "W30": ("o_delegated_recovery_body_posts_only_the_marker_without_evidence",),
    "W31": ("o_delegated_captured_recovery_range_is_consumed_without_send",),
    "W33": ("o_delegated_stale_leak_recovery_resends_nothing",),
    "W34": ("o_delegated_restart_handoff_keeps_only_the_marker",),
    "W35": ("o_delegated_anchor_repost_is_skipped",),
    "backstop": ("o_delegated_done_turn_needs_no_legacy_delivery_confirmation",),
}
# Site x child: per funnel, a test re-running it with the channel as a recorded thread child of a
# selected parent. Every FLIP_READY_TESTS row needs one; the same existence rule applies.
CHILD_FLIP_READY_TESTS: dict[str, tuple[str, ...]] = {
    "W01": ("child_w01_watcher_turn_shows_no_body",),
    "W02": ("child_w02_rollover_tick_writes_no_body",),
    "W04": ("child_w04_single_message_footer_sends_no_body",),
    "W10": ("child_w10_tui_body_is_cut_on_direct_gateways",),
    "W11": ("child_w11_cancelled_partial_body_is_not_replaced",),
    "W13": ("child_w13_foreign_custody_follows_destination_membership",),
    "W20": ("child_w20_idle_range_is_consumed_without_transport",),
    "W21": ("child_w21_task_response_leaves_no_legacy_claim",),
    "W30": ("child_w30_recovery_body_posts_only_the_marker",),
    "W31": ("child_w31_captured_recovery_range_is_consumed_without_send",),
    "W33": ("child_w33_stale_leak_recovery_resends_nothing",),
    "W34": ("child_w34_restart_handoff_keeps_only_the_marker",),
    "W35": ("child_w35_anchor_repost_is_skipped",),
    "backstop": ("child_backstop_done_turn_needs_no_legacy_confirmation",),
}


def _load_classifier():
    name = "durable_frontier_writer_classifier"
    if name in sys.modules:
        return sys.modules[name]
    path = Path(__file__).resolve().parent / "check_durable_frontier_writer_call_sites.py"
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def _count(pattern: re.Pattern[str], text: str) -> int:
    return sum(
        1
        for match in pattern.finditer(text)
        if not DEFN_RE.search(text[max(0, match.start() - 40) : match.start()])
    )


def _fn_bodies(text: str) -> list[tuple[str, int, int]]:
    """Each named fn's body span in stripped text (strings and comments are already blank)."""
    bodies = []
    for match in FN_RE.finditer(text):
        at = match.end()
        while at < len(text) and text[at] not in "{;":
            at += 1
        if at >= len(text) or text[at] == ";":
            continue
        depth, end = 0, at
        while end < len(text):
            depth += {"{": 1, "}": -1}.get(text[end], 0)
            if depth == 0:
                break
            end += 1
        bodies.append((match.group(1), at, end))
    return bodies


USE_RE = re.compile(r"(?:^|[;{}])\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\s*\([^)]*\))?\s+)?use\s[^;]*$")


def _gate_sites(text: str, bodies: list[tuple[str, int, int]], patterns=None) -> list[str]:
    """Each gate token as `innermost enclosing fn:kind`, in source order. Gate pins skip `use`
    items; the raw-claim scan (explicit `patterns`) keeps them, so a re-export is still seen."""
    found = []
    for kind, pattern in (patterns or GATE_RES).items():
        for match in pattern.finditer(text):
            if DEFN_RE.search(text[max(0, match.start() - 40) : match.start()]):
                continue
            if patterns is None and USE_RE.search(text[max(0, match.start() - 400) : match.start()]):
                continue
            owners = [b for b in bodies if b[1] < match.start() < b[2]]
            owner = max(owners, key=lambda b: b[1])[0] if owners else "<module>"
            found.append((match.start(), f"{owner}:{kind}"))
    return [site for _, site in sorted(found)]


def _claude_periodic_idle_problems(rel: str, text: str, bodies: list[tuple[str, int, int]]) -> list[str]:
    function = "relay_legacy_claude_bodies"
    spans = [(start + 1, end) for name, start, end in bodies if name == function]
    if len(spans) != 1:
        return [f"Claude periodic idle: {rel} needs one production {function}"]
    start, end = spans[0]
    retained, marker, fresh = text[start:end].partition("ClaudeIdleTranscriptScan::Prompt")
    calls = {name: re.compile(rf"\b{name}\s*\(") for name in CLAUDE_PERIODIC_IDLE_PRODUCERS}
    if not marker or any(pattern.search(fresh) for pattern in calls.values()):
        return [f"Claude periodic idle: {rel} cannot start a body producer on the fresh prompt path"]
    have = _gate_sites(text, bodies, calls)
    want = [f"{function}:{name}" for name in CLAUDE_PERIODIC_IDLE_PRODUCERS]
    if have != want or not re.search(r"\bresume_unpublished\s*\(", retained):
        return [f"Claude periodic idle: {rel} must retain the unpublished and pinned recovery paths"]
    return []


def _admission_order_problems(rel: str, text: str, bodies: list[tuple[str, int, int]]) -> list[str]:
    problems = []
    for owner, tokens in TURN_ADMISSION_ORDER.get(rel, {}).items():
        spans = [(start, end) for name, start, end in bodies if name == owner]
        if len(spans) != 1:
            problems.append(f"turn admission: {rel} needs one production fn {owner}")
            continue
        start, end = spans[0]
        body = text[start + 1:end]
        positions = []
        for token in tokens:
            pattern = TURN_ADMISSION_PATTERNS.get(token) or (
                r"\b" + r"\s*::\s*".join(map(re.escape, token.split("::"))) + r"\b"
            )
            matches = list(re.finditer(pattern, body))
            if len(matches) != 1:
                problems.append(
                    f"turn admission: {rel} {owner} has {len(matches)}x {token}, expected 1x"
                )
            else:
                positions.append(matches[0].start())
        if len(positions) == len(tokens) and positions != sorted(positions):
            problems.append(
                f"turn admission: {rel} {owner} must order {' -> '.join(tokens)}"
            )
    return problems



# The transport inventory is independent of the unchanged body census.
TRANSPORT_PROBES = {
    'RAW:outbound/transport.rs:post_message:1': {'id': 'RAW:outbound/transport.rs:post_message:1', 'path': 'src/services/discord/outbound/transport.rs', 'entrypoint': 'post_message', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:outbound/transport.rs:edit_message:1': {'id': 'RAW:outbound/transport.rs:edit_message:1', 'path': 'src/services/discord/outbound/transport.rs', 'entrypoint': 'edit_message', 'occurrence': 1, 'op': 'EDIT', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:outbound/serenity_reference.rs:post_message:1': {'id': 'RAW:outbound/serenity_reference.rs:post_message:1', 'path': 'src/services/discord/outbound/serenity_reference.rs', 'entrypoint': 'post_message', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:outbound/serenity_reference.rs:post_message_with_reference:1': {'id': 'RAW:outbound/serenity_reference.rs:post_message_with_reference:1', 'path': 'src/services/discord/outbound/serenity_reference.rs', 'entrypoint': 'post_message_with_reference', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:http.rs:dispatch_channel_message:1': {'id': 'RAW:http.rs:dispatch_channel_message:1', 'path': 'src/services/discord/http.rs', 'entrypoint': 'dispatch_channel_message', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:http.rs:send_channel_message_with_nonce:1': {'id': 'RAW:http.rs:send_channel_message_with_nonce:1', 'path': 'src/services/discord/http.rs', 'entrypoint': 'send_channel_message_with_nonce', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:http.rs:send_channel_message_with_reference:1': {'id': 'RAW:http.rs:send_channel_message_with_reference:1', 'path': 'src/services/discord/http.rs', 'entrypoint': 'send_channel_message_with_reference', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:http.rs:send_channel_message_with_reference_and_nonce:1': {'id': 'RAW:http.rs:send_channel_message_with_reference_and_nonce:1', 'path': 'src/services/discord/http.rs', 'entrypoint': 'send_channel_message_with_reference_and_nonce', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:http.rs:dispatch_channel_edit:1': {'id': 'RAW:http.rs:dispatch_channel_edit:1', 'path': 'src/services/discord/http.rs', 'entrypoint': 'dispatch_channel_edit', 'occurrence': 1, 'op': 'EDIT', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:http.rs:delete_channel_message:1': {'id': 'RAW:http.rs:delete_channel_message:1', 'path': 'src/services/discord/http.rs', 'entrypoint': 'delete_channel_message', 'occurrence': 1, 'op': 'DELETE', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:gateway.rs:post_message:1': {'id': 'RAW:gateway.rs:post_message:1', 'path': 'src/services/discord/gateway.rs', 'entrypoint': 'post_message', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:gateway.rs:post_message_with_reference:1': {'id': 'RAW:gateway.rs:post_message_with_reference:1', 'path': 'src/services/discord/gateway.rs', 'entrypoint': 'post_message_with_reference', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:gateway.rs:edit_message:1': {'id': 'RAW:gateway.rs:edit_message:1', 'path': 'src/services/discord/gateway.rs', 'entrypoint': 'edit_message', 'occurrence': 1, 'op': 'EDIT', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:gateway.rs:delete_message:1': {'id': 'RAW:gateway.rs:delete_message:1', 'path': 'src/services/discord/gateway.rs', 'entrypoint': 'delete_message', 'occurrence': 1, 'op': 'DELETE', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:tui_prompt_relay/bridge_gateway.rs:delete_message:1': {'id': 'RAW:tui_prompt_relay/bridge_gateway.rs:delete_message:1', 'path': 'src/services/discord/tui_prompt_relay/bridge_gateway.rs', 'entrypoint': 'delete_message', 'occurrence': 1, 'op': 'DELETE', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'RAW:outbound/transport.rs:post_serenity_message_with_nonce:1': {'id': 'RAW:outbound/transport.rs:post_serenity_message_with_nonce:1', 'path': 'src/services/discord/outbound/transport.rs', 'entrypoint': 'post_serenity_message_with_nonce', 'occurrence': 1, 'op': 'POST', 'guard': 'RAW_OPERATION_OBSERVED_ONCE'},
    'O_GATEWAY_CREATED_ACK': {'id': 'O_GATEWAY_CREATED_ACK', 'path': 'src/services/discord/outbound/o_writer_io.rs', 'entrypoint': 'post/post_origin', 'op': 'POST', 'guard': 'O_CREATED_ACK_ONCE'},
    'O_REPOST_CREATED_ACK': {'id': 'O_REPOST_CREATED_ACK', 'path': 'src/services/discord/outbound/o_writer_repost_io.rs', 'entrypoint': 'create', 'op': 'POST', 'guard': 'O_CREATED_ACK_ONCE'},
}

CLAIM_PROBES = {'CLAIM_GATE_REASON': {'id': 'CLAIM_GATE_REASON', 'path': 'src/services/tui_o/cutover/channel_gate.rs', 'entrypoint': 'decide_with_snapshot', 'guard': 'CLAIM_REASON_AT_DECISION'}, 'CLAIM_ADOPTION_REASON': {'id': 'CLAIM_ADOPTION_REASON', 'path': 'src/services/tui_o/channel_policy/adoption.rs', 'entrypoint': 'claim_body_from', 'guard': 'CLAIM_REASON_UNDER_STATE_LOCK'}, 'CLAIM_SITE_NONE_HELD': {'id': 'CLAIM_SITE_NONE_HELD', 'path': 'src/services/tui_o/cutover/channel_gate.rs', 'entrypoint': 'claim_then_send_at/claim_then_send_held_at', 'guard': 'SITE_NONE_HELD_INHERITED_ONLY'}}


def _claim_guard_problems(root: Path, source) -> list[str]:
    try:
        rows = json.loads((root / "scripts/tui_o_body_probes.json").read_bytes())["claim_probes"]
        active = {row["id"] for row in rows if row["status"] == "VERIFIED"}
    except (OSError, KeyError, TypeError, ValueError):
        return []  # Manifest parsing reports missing or malformed data.
    if not active:
        return []
    gate_path = "src/services/tui_o/cutover/channel_gate.rs"
    adoption_path = "src/services/tui_o/channel_policy/adoption.rs"

    def body(path, name):
        text, bodies = source(path, optional=True)
        spans = [(start, end) for fn, start, end in bodies if fn == name]
        return re.sub(r"\s+", "", text[spans[0][0] + 1:spans[0][1]]) if len(spans) == 1 else ""

    problems = []
    decide = body(gate_path, "decide_with_snapshot")
    if "CLAIM_GATE_REASON" in active and not all(token in decide for token in (
        "ifsnapshot.channels().is_empty(){returnoutside_selection(snapshot,channel_id,ClaimReason::EmptySelection);}",
        "if!snapshot.channels().contains(&channel_id){returnoutside_selection(snapshot,channel_id,ClaimReason::NonMember);}",
        "letSome(candidate)=snapshot.candidate(channel_id)else{returnOk(legacy(ClaimReason::NoCandidate));};",
        "execution.permit.is_err(){ClaimReason::OwnedHeld}",
        "Some(origin)=>candidate.claim_body_from(channel_id,origin)",
    )):
        problems.append("claim guard: gate reasons no longer follow the actual decision branches")
    take = body(adoption_path, "take")
    claim = body(adoption_path, "claim_body_from")
    reason = body(adoption_path, "claim_reason")
    locked = all(token in take for token in (
        "letmutstate=self.lock();letreason=state.claim_reason();",
        "if*state==Adoption::Pending{*state=Adoption::Released;", "(state,reason)",
    )) and all(token in claim for token in (
        "let(state,reason)=self.take(channel);letowned=state.owned();",
        "self.sends.started.fetch_add(1,Ordering::SeqCst)",
        "drop(state);BodyClaimed{owned,send,reason,}",
    )) and all(f"Self::{state}=>ClaimReason::{value}" in reason for state, value in (
        ("Pending", "PendingReleased"), ("Released", "Released"), ("Deferred", "Deferred"),
        ("Committed", "OwnedByO"), ("Held", "OwnedHeld"),
    ))
    if "CLAIM_ADOPTION_REASON" in active and not locked:
        problems.append("claim guard: reason/send must be decided under the same adoption lock")
    inherited = body(gate_path, "inherited")
    reserved = body(gate_path, "reserve_body")
    held = body(gate_path, "claim_then_send_held_at")
    scoped = "letmuttag=current_census();" in inherited and "tag.as_mut().and_then(Value::as_object_mut)" in inherited
    scoped = scoped and "!object.contains_key(" in inherited and "json!(site)" in inherited and "json!(reason)" in inherited
    scoped = scoped and "Self{_send:send,tag}" in inherited and not any(token in inherited for token in ("tag=None", "send.is_some()", "send.is_none()", "Some(json!"))
    scoped = scoped and all(token in reserved for token in (
        "letSome(claim)=claimelse{returnOk(legacy(ClaimReason::NoClaim));};", "letclaimed=claim.claim()?;",
    ))
    scoped = scoped and all(token in held for token in (
        "letclaimed=reserve_body(claim)?;", "BodyTransport::inherited(site,claimed.send,claimed.reason)",
        "context.run(async{send().await}).await",
    ))
    scoped = scoped and "ifself.tag.is_some(){census_scope(self.tag.clone(),next).await}else{next.await}" in body(gate_path, "run")
    scoped = scoped and "claim_then_send_held_at(site,claim,send).await?" in body(gate_path, "claim_then_send_at")
    legacy = body(gate_path, "claim_then_send_held")
    scoped = scoped and "reserve_body(claim)?" in legacy and "BodySend::Sent(send().await)" in legacy and "census_scope" not in legacy
    scoped = scoped and not re.search(r"\b(?:tokio|task_supervisor|thread)\s*::\s*spawn|\bspawn_blocking\s*\(", source(gate_path, optional=True)[0])
    if "CLAIM_SITE_NONE_HELD" in active and not scoped:
        problems.append("claim guard: site/None/held must preserve inherited metadata across the full transport")
    return problems

TRANSPORT_REQUESTS = {(row["path"], row["entrypoint"], row["occurrence"]): row["op"] for row in TRANSPORT_PROBES.values() if "occurrence" in row}

RAW_REQUEST_RE = re.compile(r"\braw_output\s*::\s*request(?:_for_channel)?\s*\(")
RAW_OPERATION_RE = re.compile(
    r"\s*\w+\s*,\s*(?:\w+\s*::\s*)*Operation\s*::\s*(Post|Edit|Delete)\s*,"
)


def _transport_requests(rel: str, text: str, bodies: list[tuple[str, int, int]]) -> tuple[dict, list[str]]:
    if "raw_output" not in text:
        return {}, []
    matches = list(RAW_REQUEST_RE.finditer(text))
    if not matches:
        return {}, []
    measured, occurrences, problems = {}, Counter(), []
    for match in matches:
        owners = [span for span in bodies if span[1] < match.start() < span[2]]
        owner = max(owners, key=lambda span: span[1])[0] if owners else "<module>"
        occurrences[owner] += 1
        slot = (rel, owner, occurrences[owner])
        op = RAW_OPERATION_RE.match(text, match.end())
        measured[slot] = op[1].upper() if op else "UNKNOWN"
        if TRANSPORT_REQUESTS.get(slot) != measured[slot]:
            problems.append(f"transport request: {slot} op={measured[slot]}, expected {TRANSPORT_REQUESTS.get(slot)}")
    return measured, problems


def _transport_guard_problems(root: Path, sources: dict, ack_sites: dict) -> list[str]:
    try:
        rows = json.loads((root / "scripts/tui_o_body_probes.json").read_bytes())["transport_probes"]
        active = {row["id"] for row in rows if row["status"] == "VERIFIED"}
    except (OSError, KeyError, TypeError, ValueError):
        return []  # The manifest parser reports malformed or missing inventories.
    problems = []
    if active & {"O_GATEWAY_CREATED_ACK", "O_REPOST_CREATED_ACK"} and ack_sites != {
        "src/services/discord/outbound/o_writer_io.rs": ["post:ack"],
        "src/services/discord/outbound/o_writer_io/attachment.rs": ["post:ack"],
        "src/services/discord/outbound/o_writer_repost_io.rs": ["create:ack"],
    }:
        problems.append("transport guard: O ACK callers moved outside the two Created ports")

    def body(path, name):
        text, bodies = sources.get(path, ("", ()))
        spans = [(start, end) for fn, start, end in bodies if fn == name]
        return text[spans[0][0] + 1:spans[0][1]] if len(spans) == 1 else ""

    raw_path = "src/services/discord/outbound/raw_output.rs"
    context_path = "src/services/legacy_body_census/request_context.rs"
    request = body(raw_path, "request")
    owner = body(context_path, "scope")
    census = body(context_path, "census_scope")
    compact = lambda value: re.sub(r"\s+", "", value)
    raw_ok = all(token in compact(request) for token in (
        "op!=Operation::Delete", "context.scope.as_ref()", "context.artifact.as_ref()",
        "guard.run(async{letresult=raw.await;", "Some(outcome(&result))",
    )) and request.count("raw.await") == 2 and len(re.findall(r"transport\s*::\s*record\s*\(", request)) == 4
    raw_ok = raw_ok and all("CONTEXT.try_with(Clone::clone).unwrap_or_default()" in compact(value) for value in (owner, census))
    raw_ok = raw_ok and not re.search(r"context\s*\.\s*census\s*=", owner)
    raw_ok = raw_ok and "context.census=tag;" in compact(census)
    raw_ok = raw_ok and not re.search(r"context\s*\.\s*(?:scope|artifact|body)\s*=", census)
    if any(key.startswith("RAW:") for key in active) and not raw_ok:
        problems.append("transport guard: raw outcome/operation/owner-census composition drifted")
    if active & {"RAW:outbound/transport.rs:post_message:1", "RAW:outbound/transport.rs:edit_message:1"}:
        adapter = compact(body(raw_path, "request_for_channel"))
        adapter_ok = all(token in adapter for token in (
            "channel.parse::<std::num::NonZeroU64>()",
            "request(ChannelId::new(id.get()),op,raw).await",
            "observation_unknown(", "raw.await",
        )) and adapter.count("raw.await") == 1 and adapter.count("request(") == 1
        adapter_ok = adapter_ok and not re.search(r"transport\s*::\s*record\s*\(", adapter)
        if not adapter_ok:
            problems.append("transport guard: string channel adapter must delegate once or invalidate an unknown destination")
    ack_path = "src/services/legacy_body_census/transport.rs"
    ack = compact(body(ack_path, "record_o_created"))
    ack_ok = all(token in ack for token in ("ifstarted_at_ms.is_some_and(|started|created_at_ms<=started){return;}", "ifid>bucket.latest_id{", "saturating_add(1)"))
    if "O_GATEWAY_CREATED_ACK" in active:
        path = "src/services/discord/outbound/o_writer_io.rs"
        post, origin = compact(body(path, "post")), compact(body(path, "post_origin"))
        ok = True
        ok = ok and re.search(r"Ok\(message\)=>\{crate::services::legacy_body_census::transport::record_o_created\(channel,message.id.get\(\),None,?\);PostOutcome::Created\(seen\(message\)\)\}", post)
        ok = ok and post.count("record_o_created(") == 1 and "self.post(channel,content.clone())" in origin and "record_o_created(" not in origin
        ok = ok and "request_context::census_scope(None,ChannelId::new(channel).send_message" in post
        if not (ok and ack_ok):
            problems.append("transport guard: O gateway ACK must follow its sole Created response")
    if "O_REPOST_CREATED_ACK" in active:
        create = compact(body("src/services/discord/outbound/o_writer_repost_io.rs", "create"))
        ok = "letstarted_at=chrono::Utc::now().timestamp_millis();" in create
        ok = ok and re.search(r"letoutcome=settle\(response\).await;ifletWireOutcome::Created\(created\)=&outcome\{crate::services::legacy_body_census::transport::record_o_created\(channel_id.get\(\),created.id,Some\(started_at\),?\);\}returnoutcome;", create)
        ok = ok and create.count("record_o_created(") == 1 and "request_context::census_scope(None,hold.run(asyncmove{" in create
        if not (ok and ack_ok):
            problems.append("transport guard: O repost ACK must follow its sole Created response")
    return problems


def _future_scope_args(text: str, opening: int):
    """Argument spans in classifier-stripped text; ambiguous syntax never certifies a scope."""
    stack, start, args = [")"], opening + 1, []
    pairs = {"(": ")", "[": "]", "{": "}"}
    for at in range(opening + 1, len(text)):
        char = text[at]
        if char in pairs:
            stack.append(pairs[char])
        elif char in ")]}":
            if not stack or stack.pop() != char:
                return []
            if not stack:
                if text[start:at].strip():
                    args.append((start, at))
                return args
        elif char == "," and len(stack) == 1:
            args.append((start, at))
            start = at + 1
    return []


def _body_future_guard(row: dict, text: str, bodies: list[tuple[str, int, int]]) -> tuple[bool, int]:
    spans = [(start, end) for name, start, end in bodies if name == row["function"]]
    primitive = re.compile(PRIMITIVES[row["primitive"]])
    if (row["path"] == "src/services/discord/task_notification_delivery/response_chunks.rs"
            and row["function"] == "post_chunk"):
        spans = [(start, end) for start, end in spans
                 if primitive.search(text, start + 1, end)]
    if len(spans) != 1:
        return False, 0
    start, end = spans[0]
    calls = list(primitive.finditer(text, start + 1, end))
    occurrence = int(row["id"].rsplit(":", 1)[1])
    if not 0 < occurrence <= len(calls):
        return False, 0
    call = calls[occurrence - 1]
    for scope in re.finditer(r"\.\s*observe\s*\(|\bforward\s*\(", text[start + 1:end]):
        opening = start + 1 + scope.end() - 1
        args = _future_scope_args(text, opening)
        inherited = scope.group().lstrip().startswith("forward")
        if len(args) != (1 if inherited else 3):
            continue
        future_start, future_end = args[-1]
        if not future_start <= call.start() < call.end() <= future_end:
            continue
        # A future is polled inside the scope. An awaited argument ran before it.
        future = text[future_start:future_end]
        awaited = re.search(r"\.\s*await\b", future)
        async_block = re.match(r"\s*async(?:\s+move)?\s*\{", future)
        if bool(awaited) != bool(async_block):
            continue
        if inherited:
            if row.get("guard") == "INHERITED_FUTURE" and row.get("site") == "INHERITED":
                return True, text.count("\n", 0, call.start()) + 1
            continue
        site = re.sub(r"\s+", "", text[args[0][0]:args[0][1]])
        offer = re.sub(r",(?=\))", "", re.sub(r"\s+", "", text[args[1][0]:args[1][1]]))
        if (row.get("guard") == "BODY_FUTURE_SCOPE"
                and site.endswith("BodySite::" + row.get("site_variant", "<missing>"))
                and offer.endswith("BodyOffer::" + row.get("offer", "<missing>"))):
            return True, text.count("\n", 0, call.start()) + 1
    return False, text.count("\n", 0, call.start()) + 1


def _body_guard_problems(root: Path, source) -> list[str]:
    try:
        rows = json.loads((root / "scripts/tui_o_body_probes.json").read_bytes())["probes"]
    except (OSError, KeyError, TypeError, ValueError):
        return []
    checked, problems = False, []
    for row in rows:
        if row["status"] != "VERIFIED" and "guard" not in row:
            continue
        checked = True
        if not _body_future_guard(row, *source(row["path"], optional=True))[0]:
            problems.append(f"body guard: {row['id']} primitive is not inside its declared transport future")
    if checked:
        helper = _load_classifier()._production_text(root / "src/services/discord/outbound/body_census.rs")
        compact = re.sub(r"\s+", "", helper)
        if ("census_scope(Some(tag),next).await" not in compact
                or "census_scope(current_census(),next).await" not in compact
                or ".extend(outer)" not in compact
                or re.search(r"\b(?:try_record|record|append|try_append|spawn|spawn_blocking)\s*\(", helper)):
            problems.append("body guard: metadata scopes must preserve the outer tag without I/O or counters")
    return problems


def measure(root: Path, pinned_test_only_files=None):
    classifier = _load_classifier()
    if pinned_test_only_files is None:
        pinned_test_only_files = classifier.PINNED_TEST_ONLY_MODULE_FILES
    files, skips = classifier._scan_inputs(root, pinned_test_only_files)
    compiled = {name: re.compile(regex) for name, regex in PRIMITIVES.items()}
    primitives: dict[str, dict[str, int]] = {}
    gates: dict[str, list[str]] = {}
    raw: dict[str, list[str]] = {}
    flags: dict[str, int] = {}
    marks: dict[str, list[str]] = {}
    admission_problems: list[str] = []
    transport_enabled = (root / "scripts/tui_o_body_probes.json").is_file()
    transport_sites, ack_sites = {}, {}
    sources: dict[str, tuple[str, list[tuple[str, int, int]]]] = {}

    def source(rel, *, optional=False):
        if rel not in sources:
            path = root / rel
            text = classifier._production_text(path) if not optional or path.is_file() else ""
            sources[rel] = text, _fn_bodies(text)
        return sources[rel]

    for path in files:
        if path in skips:
            continue
        rel = path.relative_to(root).as_posix()
        text, bodies = source(rel)
        if rel == CLAUDE_IDLE_RUNTIME:
            admission_problems.extend(_claude_periodic_idle_problems(rel, text, bodies))
        if rel == CODEX_IDLE_ROLLOUT:
            names = (*CODEX_IDLE_PRODUCERS, "recover_idle_partial_response")
            calls = {name: re.compile(rf"\b{name}\s*\(") for name in names}
            have = _gate_sites(text, bodies, calls)
            want = [f"replay_and_relay_codex_sources:{name}" for name in CODEX_IDLE_PRODUCERS]
            if have != want:
                admission_problems.append(f"Codex idle producers: {rel} has {have}, expected {want}")
        if transport_enabled:
            sites, errors = _transport_requests(rel, text, bodies)
            transport_sites.update(sites)
            admission_problems.extend(errors)
            if "record_o_created" in text and (sites := _gate_sites(text, bodies, {"ack": re.compile(r"\brecord_o_created\s*\(")})):
                ack_sites[rel] = sites
        admission_problems.extend(_admission_order_problems(rel, text, bodies))
        if sites := _gate_sites(text, bodies, TURN_MARK_RES):
            marks[rel] = sites
        if rel.startswith(PRIMITIVE_ROOT):
            for name, pattern in compiled.items():
                if n := _count(pattern, text):
                    primitives.setdefault(rel[len(PRIMITIVE_ROOT) :], {})[name] = n
        if sites := _gate_sites(text, bodies):
            gates[rel] = sites
        raw_re = TUI_O_RAW_CLAIM_RE if rel.startswith(TUI_O_ROOT) else RAW_CLAIM_RE
        if sites := _gate_sites(text, bodies, {"raw": raw_re}):
            raw[rel] = [site.removesuffix(":raw") for site in sites]
        if n := len(FLAG_RE.findall(text)):
            flags[rel] = n
    for rel in sorted(TURN_ADMISSION_ORDER.keys() - sources.keys()):
        admission_problems.append(f"turn admission: missing production file {rel}")
    if transport_enabled:
        for slot in sorted(set(TRANSPORT_REQUESTS) - set(transport_sites)):
            admission_problems.append(f"transport request: missing {slot}")
        admission_problems.extend(_transport_guard_problems(root, sources, ack_sites))
        admission_problems.extend(_claim_guard_problems(root, source))
        admission_problems.extend(_body_guard_problems(root, source))
    return primitives, gates, flags, raw, marks, admission_problems


def problems_for(primitives, gates, flags, raw, marks, admission_problems) -> list[str]:
    problems: list[str] = []
    problems.extend(admission_problems)
    for rel in sorted(set(TURN_MARK_SITES) | set(marks)):
        want, have = list(TURN_MARK_SITES.get(rel, ())), marks.get(rel, [])
        if want != have:
            problems.append(f"turn mark sites: {rel} has {have}, expected {want}")
    for rel, owners in sorted(raw.items()):
        for owner in sorted(set(owners) - set(RAW_CLAIM_SITES.get(rel, ()))):
            problems.append(
                f"raw claim: {rel} claims in {owner} outside claim_then_send and RAW_CLAIM_SITES"
            )
    # Fail closed: an exception whose claim moved away must leave the list with it.
    for rel, allowed in sorted(RAW_CLAIM_SITES.items()):
        for owner in sorted(set(allowed) - set(raw.get(rel, ()))):
            problems.append(f"raw claim: stale RAW_CLAIM_SITES entry {rel} {owner}")
    for rel in sorted(set(EXPECTED_PRIMITIVES) | set(primitives)):
        want, have = EXPECTED_PRIMITIVES.get(rel, {}), primitives.get(rel, {})
        for name in sorted(set(want) | set(have)):
            if want.get(name, 0) != have.get(name, 0):
                problems.append(
                    f"primitive {name}: {rel} has {have.get(name, 0)}x, "
                    f"expected {want.get(name, 0)}x"
                )
    for rel in sorted(set(primitives) | set(CENSUS)):
        row = CENSUS.get(rel)
        if row is None:
            problems.append(f"census: {rel} sends but has no CENSUS row")
            continue
        if rel not in primitives:
            problems.append(f"census: stale CENSUS row for {rel} (no primitive left)")
        target = row[1] if len(row) > 1 else ""
        if (
            target not in TARGETS
            and not re.fullmatch(r"COV:W\d+", target)
            and not DEFER_RE.fullmatch(target)
        ):
            problems.append(f"census: {rel} has undecided target {target!r}")
            continue
        gate_file = PRIMITIVE_ROOT + (row[2] if len(row) > 2 else rel)
        claims = [site for site in gates.get(gate_file, []) if site.endswith(":claim")]
        if target in {"CUT_D", "CUT_T", "UNREACH_G"} and not claims:
            problems.append(f"census: {target} row {row[0]} has no claim gate in {gate_file}")
    for rel in sorted(set(EXPECTED_GATES) | set(gates)):
        want, have = list(EXPECTED_GATES.get(rel, ())), gates.get(rel, [])
        if want != have:
            problems.append(f"gate sites: {rel} has {have}, expected {want}")
        if gates.get(rel) and any(
            rel == evid or (evid.endswith("/") and rel.startswith(evid)) for evid in R_EVID
        ):
            problems.append(f"gate: cutover helper in R-EVID file {rel}")
    for rel in sorted(set(flags) - O_TUI_WRITER_FILES):
        problems.append(f"flag: O_TUI_WRITER outside {sorted(O_TUI_WRITER_FILES)}: {rel}")
    return problems


def flip_readiness(root: Path) -> tuple[bool, str]:
    """Fail closed: deferred rows, no funnel tests, or a missing test all block the flip."""
    reasons: list[str] = []
    deferred = sorted(rel for rel, row in CENSUS.items() if DEFER_RE.fullmatch(row[1]))
    if deferred:
        reasons.append(f"deferred census rows: {', '.join(deferred)}")
    names = sorted({name for tests in FLIP_READY_TESTS.values() for name in tests})
    if not names:
        reasons.append("FLIP_READY_TESTS is empty")
    empty = sorted(funnel for funnel, tests in FLIP_READY_TESTS.items() if not tests)
    if empty:
        reasons.append(f"funnel test lists empty: {', '.join(empty)}")
    no_child = sorted(f for f in FLIP_READY_TESTS if not CHILD_FLIP_READY_TESTS.get(f))
    if no_child:
        reasons.append(f"funnels without a child test: {', '.join(no_child)}")
    stray = sorted(set(CHILD_FLIP_READY_TESTS) - set(FLIP_READY_TESTS))
    if stray:
        reasons.append(f"child tests for unknown funnels: {', '.join(stray)}")
    child_names = sorted({n for tests in CHILD_FLIP_READY_TESTS.values() for n in tests})
    funnel_names = names
    reused = sorted(set(child_names) & set(funnel_names))
    if reused:
        reasons.append(f"child rows name funnel tests: {', '.join(reused)}")
    rows = Counter(n for tests in CHILD_FLIP_READY_TESTS.values() for n in tests)
    repeated = sorted(n for n, count in rows.items() if count > 1)
    if repeated:
        reasons.append(f"child tests repeated across rows: {', '.join(repeated)}")
    names = sorted(set(names) | set(child_names))
    defined: set[str] = set()
    src = root / "src"
    if names and src.is_dir():
        classifier = _load_classifier()
        fn_re = re.compile(
            r"((?:#\s*\[[^\[\]]*\]\s*)+)"
            r"(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+)?fn\s+("
            + "|".join(map(re.escape, names)) + r")\s*\("
        )
        test_attr = re.compile(r"#\s*\[\s*(?:test|tokio\s*::\s*test(?:\s*\([^\[\]]*\))?)\s*\]")
        ignore_attr = re.compile(r"#\s*\[\s*ignore\b")
        for path in src.rglob("*.rs"):
            state = classifier.StripState()
            text = "\n".join(
                classifier.strip_line(line, state)
                for line in path.read_text(encoding="utf-8", errors="replace").splitlines()
            )
            # An #[ignore] test never runs by default, so it cannot vouch for the funnel.
            defined.update(
                name for attrs, name in fn_re.findall(text)
                if test_attr.search(attrs) and not ignore_attr.search(attrs)
            )
    missing = [name for name in names if name not in defined]
    if missing:
        reasons.append(f"funnel tests missing from src/: {', '.join(missing)}")
    if reasons:
        return False, "flip_ready=false: " + "; ".join(reasons)
    return True, (f"flip_ready=true: {len(funnel_names)} funnel tests over {len(FLIP_READY_TESTS)} rows, "
                  f"{len(child_names)} child tests")


def _evidence_test_ids(data):
    linked = set()
    for group in ("probes", "transport_probes", "claim_probes"):
        for row in data[group]:
            ids = row["verified_by"]
            if (not isinstance(ids, list) or not ids
                    or any(not isinstance(name, str) or "::" not in name for name in ids)
                    or len(ids) != len(set(ids))):
                raise ValueError("manifest_invalid")
            if ("recording_test" in row
                    and not any(name.rsplit("::", 1)[-1] == row["recording_test"] for name in ids)):
                raise ValueError("manifest_invalid")
            linked.update(ids)
    if not linked:
        raise ValueError("manifest_invalid")
    return linked


def _evidence_linked(data, digest, proof, identity):
    def hex_hash(value, length):
        return isinstance(value, str) and re.fullmatch("[0-9a-f]{%d}" % length, value) is not None

    try:
        if (type(proof["schema_version"]) is not int or proof["schema_version"] != 1
                or type(proof["policy_version"]) is not int or proof["policy_version"] != 1
                or not hex_hash(identity["build_sha"], 40) or not hex_hash(identity["dependency_hash"], 64)
                or proof["build_sha"] != identity["build_sha"]
                or proof["dependency_hash"] != identity["dependency_hash"]
                or proof["census_hash"] != digest or not hex_hash(identity["binary_sha256"], 64)
                or proof["binary_sha256"] != identity["binary_sha256"]):
            return False
        required = proof["required_test_ids"]
        if (not isinstance(required, list)
                or any(not isinstance(name, str) or not name for name in required)
                or len(set(required)) != len(required)):
            return False
        expected = identity["required_test_ids"]
        if (not isinstance(expected, list)
                or any(not isinstance(name, str) or not name for name in expected)
                or len(set(expected)) != len(expected) or set(required) != set(expected)):
            return False
        planned, executed = set(required), set()
        if not _evidence_test_ids(data) <= planned or not isinstance(proof["tests"], list):
            return False
        for test in proof["tests"]:
            if (test["id"] not in planned or test["id"] in executed
                    or any(type(test[key]) is not int or test[key] != count
                           for key, count in (("executed", 1), ("failed", 0), ("skipped", 0)))
                    or test["binary_sha256"] != proof["binary_sha256"]):
                return False
            executed.add(test["id"])
        return executed == planned
    except (KeyError, TypeError, ValueError):
        return False


def body_probe_snapshot(root: Path, evidence=None, identity=None) -> dict:
    """Read the same bytes embedded by Rust; incomplete or malformed data cannot certify coverage."""
    try:
        raw = (root / "scripts/tui_o_body_probes.json").read_bytes()
    except OSError:
        return dict(coverage=False, instrumentation_complete=False, census_hash=None, pending=0, error="manifest_unreadable")
    digest = hashlib.sha256(raw).hexdigest()

    def require(condition):
        if not condition:
            raise ValueError("manifest_invalid")

    try:
        data = json.loads(raw)
        require(type(data["schema_version"]) is int and data["schema_version"] == 1)
        require(data["codex_idle_producers"] == CODEX_IDLE_PRODUCERS)
        require(data["claude_periodic_idle_producers"] == CLAUDE_PERIODIC_IDLE_PRODUCERS)
        rows = data["probes"]
        require(isinstance(rows, list) and bool(rows))
        seen, measured = set(), Counter()
        pending = 0
        for row in rows:
            for key in ("id", "path", "function", "primitive"):
                require(isinstance(row[key], str) and bool(row[key]))
            require(row["id"] not in seen)
            seen.add(row["id"])
            require(type(row["line"]) is int and row["line"] > 0)
            require(row["op"] in ("POST", "EDIT", "POST_OR_EDIT"))
            require(row["classification"] in ("BODY_CAPABLE", "NONBODY"))
            status = row["status"]
            require(status == "VERIFIED" or status in {
                "PENDING_0a3", "PENDING_0b1", "PENDING_0b2", "PENDING_0c1", "PENDING_0c2",
            })
            pending += status != "VERIFIED"
            measured[(row["path"], row["primitive"])] += 1
        expected = Counter({
            (PRIMITIVE_ROOT + path, primitive): count
            for path, census in CENSUS.items()
            if census[1] in {"CUT_D", "KEEP_36"} or census[1].startswith("COV:")
            or path == "footer_view_reconciler/mod.rs"
            for primitive, count in EXPECTED_PRIMITIVES[path].items()
        })
        require(measured == expected)
        transport = data["transport_probes"]
        require(isinstance(transport, list) and len(transport) == len(TRANSPORT_PROBES))
        transport_ids = set()
        for row in transport:
            expected = TRANSPORT_PROBES.get(row["id"])
            require(expected is not None and set(row) == set(expected) | {"status", "verified_by"})
            require({key: row[key] for key in expected} == expected)
            require("occurrence" not in row or type(row["occurrence"]) is int)
            require(row["id"] not in transport_ids)
            transport_ids.add(row["id"])
            require(row["status"] in {"PENDING_0a3", "PENDING_0b2", "VERIFIED"})
            pending += row["status"] != "VERIFIED"
        claims = data["claim_probes"]
        require(isinstance(claims, list) and len(claims) == len(CLAIM_PROBES))
        claim_ids = set()
        for row in claims:
            expected = CLAIM_PROBES.get(row["id"])
            require(expected is not None and set(row) == set(expected) | {"status", "verified_by"})
            require({key: row[key] for key in expected} == expected)
            require(row["id"] not in claim_ids and row["id"] not in seen and row["id"] not in transport_ids)
            claim_ids.add(row["id"])
            require(row["status"] in {"PENDING_0a2", "VERIFIED"})
            pending += row["status"] != "VERIFIED"
        evidence_linked = _evidence_linked(data, digest, evidence, identity)
        return dict(coverage=pending == 0 and evidence_linked, instrumentation_complete=pending == 0,
                    evidence_linked=evidence_linked, evidence_error=("execution_evidence_missing" if evidence is None else
                    None if evidence_linked else "execution_evidence_invalid_or_unlinked"),
                    census_hash=digest, pending=pending, error=None)
    except (AssertionError, KeyError, TypeError, ValueError):
        return dict(coverage=False, instrumentation_complete=False, census_hash=digest, pending=0, error="manifest_invalid")


def check(root: Path, pinned_test_only_files=None) -> tuple[bool, str]:
    try:
        primitives, gates, flags, raw, marks, admission_problems = measure(root, pinned_test_only_files)
    except RuntimeError as exc:
        return False, str(exc)
    problems = problems_for(primitives, gates, flags, raw, marks, admission_problems)
    if error := body_probe_snapshot(root)["error"]:
        problems.append(f"body probes: {error}")
    sites = sum(sum(m.values()) for m in primitives.values())
    deferred = sorted(rel for rel, row in CENSUS.items() if DEFER_RE.fullmatch(row[1]))
    if problems:
        return False, (
            "FAIL: TUI O writer census drifted.\n  " + "\n  ".join(problems)
            + "\nUpdate the maps in scripts/check_tui_o_writer_census.py in the same "
            "commit (see TO CHANGE A COUNT in its docstring)."
        )
    return True, (
        f"OK: TUI O writer census: {sites} send sites in {len(primitives)} files, "
        f"{sum(map(len, gates.values()))} cutover gate sites in {len(gates)} files, "
        f"{len(deferred)} rows deferred; lexical scan (see docstring)"
    )


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    root = Path(__file__).resolve().parent.parent
    ok, message = check(root)
    print(message, file=sys.stdout if ok else sys.stderr)
    ready, verdict = flip_readiness(root)
    print(verdict)
    body = body_probe_snapshot(root)
    print(f"body_probe_coverage={str(body['coverage']).lower()} pending={body['pending']} "
          f"census_hash={body['census_hash']}")
    if not ok:
        return 1
    return 1 if "--require-flip-ready" in args and (not ready or not body["coverage"]) else 0


if __name__ == "__main__":
    raise SystemExit(main())
