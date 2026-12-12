#!/usr/bin/env python3
"""Cell-based E2E smoke driver for AgentDesk Discord relay.

Each invocation runs the YAML scenarios under ``tests/e2e/tui_relay/scenarios``
against a single (provider, runtime) cell — e.g. ``claude-pipe`` against the
``adk-claude-pipe-e2e`` channel. Multi-cell runs are orchestrated by the
``adk-e2e-orchestrator`` agent, which invokes this script once per cell.

Cell format: ``<provider>-<runtime>`` (e.g. ``claude-pipe``, ``claude-tui``,
``codex-pipe``, ``codex-tui``, ``claude-herdr``, ``codex-herdr``). A scenario is executed only when
its ``cells:`` list includes the requested cell.

Safety guards:
- Lease file at ``/tmp/agentdesk-e2e-relay.<cell>.lease`` (per-cell).
- Destructive scenarios are skipped unless ``--allow-destructive`` AND
  ``AGENTDESK_E2E_ALLOW_DESTRUCTIVE=1``.
- ``--dry-run`` prints intended steps without sending anything.

Usage:
    scripts/e2e/run_tui_relay.py \\
        --base-url http://127.0.0.1:8791 \\
        --cell claude-pipe \\
        --channel-id 1506... \\
        --output out/e2e/tui_relay/<run_id>
"""

from __future__ import annotations

import argparse
import concurrent.futures
import copy
import datetime as dt
import errno
import hashlib
import http.client
import json
import uuid
import math
import os
import re
import signal
import stat
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any, Callable

import yaml  # type: ignore[import-untyped]

sys.path.insert(0, str(Path(__file__).resolve().parent))

from tui_relay import assertions, discord, durable_delivery, feature_accounting, fixtures, herdr, known_gap, lease, normal_intake_evidence, run_marker_evidence, source_compare, tmux  # noqa: E402
from tui_relay import channel_reset, health_readiness, herdr_restart, http_auth, midturn_kill, restart_guard, surface_assertions, wait_timeout  # noqa: E402
from tui_relay import clear_fresh_session  # noqa: E402
# Share the assertion schema without importing the live driver in static tools.
from tui_relay.assertion_registry import ASSERTION_OPTIONS  # noqa: E402


SUPPORTED_CELLS: tuple[str, ...] = (
    "claude-pipe",
    "claude-tui",
    "codex-pipe",
    "codex-tui",
    "claude-herdr",
    "codex-herdr",
)
AGENT_MODES: tuple[str, ...] = ("none", "controlled", "real_live")
AGENT_MODE_RANK = {mode: rank for rank, mode in enumerate(AGENT_MODES)}
COVERAGE_CLASSES: tuple[str, ...] = ("live", "fixture", "unsupported-known-gap")
COVERAGE_CLASS_RANK = {
    "unsupported-known-gap": 0,
    "fixture": 1,
    "live": 2,
}
REAL_PROVIDER_STEP_KEYS: tuple[str, ...] = (
    "send_prompt",
    "send_discord_prompt",
    "deliver_prompt",
    "send_provider_hold_prompt",
    "send_timed_response_prompt",
    "send_prompts_concurrent",
    "send_keys",
    "local_control_then_prompt",
)
CONTROLLED_HARNESS_STEP_KEYS: tuple[str, ...] = (
    "restart_dcserver",
    "poison_claude_tui_relay_offset",
    "capture_session_identity",
    "assert_session_preserved",
    "cancel_turn",
    "delete_status_panel",
    "inject_discord_failure",
    "clear_discord_failure",
    "assert_health",
    "kill_pane",
    "send_keys_no_enter",
)
# Orchestration kinds owned by run_multi_provider_matrix.py that contact a real
# provider/cell across channels (so they plan agent_mode=real_live even though
# the single-cell driver never sees their steps). E-11 cross-channel concurrency
# and E-17 foreign-active restart-guard both hold/dispatch real provider turns.
LIVE_ORCHESTRATION_KINDS: frozenset[str] = frozenset(
    {"cross_channel", "foreign_active_restart_guard"}
)

IDLE_MAILBOX_STATUSES = {"", "idle", "none"}
IDLE_RELAY_STALL_STATES = {"", "healthy"}
RESTART_GUARD_FINALIZING_DRAIN_TIMEOUT_S = 30.0
RESTART_GUARD_POLL_INTERVAL_S = 1.0
DEFAULT_PROVIDER_HOLD_SECONDS = 60
# E-1's scenario wait/assertion is 240s while each Discord request uses the driver's
# turn-start timeout (180s by default). Keeping that existing 180/240 envelope
# means an environment override cannot turn one fetch into an unbounded wait.
E2E_TURN_START_TIMEOUT_MAX_S = 180.0
# Final refetches run after the scenario step loop, outside the 240s scenario
# wait. The 60s cap is an independent per-interval settle bound; the default is
# one second and the default two observations may be raised to at most three.
E2E_FINAL_REFETCH_INTERVAL_MAX_S = 60.0
E2E_FINAL_REFETCHES_MAX = 3
RUNTIME_QUEUE_DIRS: tuple[tuple[str, str], ...] = (
    ("pending_queue", "discord_pending_queue"),
    ("queued_placeholders", "discord_queued_placeholders"),
)
TUI_IDLE_DRAFT_GUARD_AFTER_S = float(
    os.environ.get("AGENTDESK_E2E_TUI_IDLE_DRAFT_GUARD_AFTER_S", "15")
)
TUI_IDLE_DRAFT_GUARD_POLL_S = float(
    os.environ.get("AGENTDESK_E2E_TUI_IDLE_DRAFT_GUARD_POLL_S", "2")
)
REPORT_RECORD_KEYS: tuple[str, ...] = (
    "deliver_results",
    "discord_prompt_records",
    "e36_acceptance",
    "known_gaps",
    "known_gap_rechecks",
    "completion_rechecks",
    "revalidated_after_recheck",
    "revalidated_after_idle",
    "relay_count",
    "raw_count",
    "message_updates",
    "sample_relay",
    "recent_relay",
    "sample_raw",
    "recent_raw",
    "marker_counts",
    "input_refusals",
    "clear_refusal",
    "clear_provider_sessions",
    "tmux_key_sequences",
    "herdr_key_sequences",
    "observed_notices",
    "direct_input_prompts",
    "concurrent_prompt_batches",
    "wait_timeouts",
    "step_timings",
    "provider_hold_prompts",
    "provider_hold_states",
    "cancel_turns",
    "health_assertions",
    "local_control",
    "deleted_status_panels",
    "discord_failure_injections",
    "discord_failure_clears",
    "post_scenario_idle",
    "fixture_steps",
    "fixture_replays",
    "fixture_state",
    "fixture_health",
    "fixture_followup_probes",
    "agent_mode",
    "agent_mode_actual",
    "agent_mode_contract",
    "coverage_class",
    "coverage_class_actual",
    "coverage_class_contract",
    "provider_identity",
    "real_provider_contacted",
    "controlled_harness_evidence",
    "failure_attribution",
    "autonomous_background_turn",
    "durable_record_probe",
    "dirty_active_residue",
    "restart_incarnations",
    "prompt_sends",
    "midturn_kill",
    "reaction_watch",
)


class PhaseDeadlineExpired(BaseException):
    """Hard wall-clock deadline; bypass scenario cleanup and preserve residue."""


class HarnessEvidenceError(assertions.AssertionError):
    """Required evidence could not be read; not a product root-cause verdict."""


class ChannelResetError(HarnessEvidenceError):
    def __init__(self, message: str, *, summary: dict[str, Any]):
        super().__init__(message)
        self.summary = summary


@dataclass(frozen=True)
class ObservationContext:
    """Bind native evidence to the API/channel actually exercised by the cell."""

    api_base: str
    channel_id: str
    provider: str
    transcript_root: Path | None = None


def _arm_phase_deadline(seconds: float, label_getter: Callable[[], str] | None = None):
    previous = signal.getsignal(signal.SIGALRM)

    def expire(_signum, _frame):
        scenario_label = (label_getter() if label_getter is not None else None) or "E-35"
        raise PhaseDeadlineExpired(f"{scenario_label} phase exceeded {seconds:g}s")

    signal.signal(signal.SIGALRM, expire)
    signal.setitimer(signal.ITIMER_REAL, max(seconds, 0.001))
    return previous


def _disarm_phase_deadline(previous) -> None:
    signal.setitimer(signal.ITIMER_REAL, 0)
    signal.signal(signal.SIGALRM, previous)


class ScenarioStepAssertionError(assertions.AssertionError):
    """Assertion failure that carries the partial scenario record."""

    def __init__(self, message: str, *, record: dict[str, Any]):
        super().__init__(message)
        self.record = record


class ConcurrentPromptSendError(assertions.AssertionError):
    """Concurrent prompt failure that preserves any successful sends."""

    def __init__(self, message: str, *, partial_results: list[dict[str, Any]]):
        super().__init__(message)
        self.partial_results = partial_results


def parse_args() -> argparse.Namespace:
    turn_start_timeout_default = _bounded_value(
        os.environ.get("AGENTDESK_E2E_TURN_START_TIMEOUT_S", "180"),
        source="AGENTDESK_E2E_TURN_START_TIMEOUT_S",
        default=180.0,
        minimum=1.0,
        maximum=E2E_TURN_START_TIMEOUT_MAX_S,
    )
    final_refetch_defaults = _final_refetch_settings()
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--run-id", default=uuid.uuid4().hex, help="Explicit run identity shared with source comparison")
    parser.add_argument("--base-url", default="http://127.0.0.1:8791")
    herdr_restart.add_arguments(parser)
    midturn_kill.add_arguments(parser)
    parser.add_argument("--herdr-isolated-server", action="store_true", help="Operator attests restart target is a dedicated E2E server with no other channels.")
    parser.add_argument("--herdr-endpoint", help="Boot endpoint key for this channel; required for live Herdr observations.")
    parser.add_argument("--herdr-status-bin", default="agentdesk", help="AgentDesk CLI on the target node (read-only herdr status).")
    herdr.add_degraded_reason_arguments(parser)
    parser.add_argument("--e36-intake-log", help="Explicit readable adk-tracing-text-v1 dcserver log for E36")
    parser.add_argument(
        "--cell",
        required=True,
        choices=SUPPORTED_CELLS,
        help="Provider+runtime cell to drive (e.g. claude-pipe).",
    )
    parser.add_argument(
        "--channel-id",
        required=True,
        help="Discord channel id bound to the cell's worker agent.",
    )
    parser.add_argument(
        "--thread-channel-id",
        default=os.environ.get("AGENTDESK_E2E_THREAD_CHANNEL_ID"),
        help="Discord thread id for scenarios that exercise parent-channel thread relay.",
    )
    parser.add_argument(
        "--scenarios",
        default="tests/e2e/tui_relay/scenarios",
        help="Directory of YAML scenario files.",
    )
    parser.add_argument(
        "--filter",
        default=None,
        help="Comma-separated scenario ids (exact match, e.g. E-1,E-5); an id this cell does not run is refused.",
    )
    parser.add_argument(
        "--filter-skip-other-cells",
        action="store_true",
        help="Matrix child: skip --filter ids this cell does not run instead of refusing them.",
    )
    parser.add_argument("--transcript-root", type=Path, help="Local provider transcript root for native evidence.")
    parser.add_argument("--output", default=None)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument(
        "--allow-destructive",
        action="store_true",
        help="Permit destructive steps. Also requires AGENTDESK_E2E_ALLOW_DESTRUCTIVE=1.",
    )
    parser.add_argument(
        "--reset-before-each",
        action="store_true",
        default=True,
        help="Reset through the server queue API before every scenario; preserve Herdr sessions.",
    )
    parser.add_argument(
        "--no-reset-before-each",
        dest="reset_before_each",
        action="store_false",
        help="Skip cancel/reset.",
    )
    parser.add_argument(
        "--queue-runtime-root",
        default=str(Path.home() / ".adk" / "release" / "runtime"),
        help="ADK runtime root used for runtime evidence and optional hard session reset.",
    )
    parser.add_argument(
        "--hard-reset-session-each",
        action="store_true",
        default=False,
        help="Kill the cell's tmux session before each scenario (claude TUI context burn).",
    )
    parser.add_argument(
        "--handoff-to-agent",
        default=None,
        help="Worker agent id whose channel binding receives send-to-agent prompts. "
        "Defaults to the cell's worker agent (claude-tui: adk-claude-tui-2-e2e).",
    )
    parser.add_argument(
        "--handoff-from-agent",
        default="adk-e2e-orchestrator",
        help="Source agent id stamped in the send-to-agent envelope.",
    )
    parser.add_argument(
        "--restart-script",
        default=os.environ.get("AGENTDESK_E2E_RESTART_SCRIPT"),
        help="Safe dcserver restart wrapper for restart_dcserver steps.",
    )
    parser.add_argument(
        "--restart-target-override",
        choices=("dev", "release"),
        default=os.environ.get("AGENTDESK_E2E_RESTART_TARGET"),
        help="Override restart_dcserver target.",
    )
    parser.add_argument(
        "--turn-start-timeout-s",
        default=turn_start_timeout_default,
        help="How long send_prompt retries transient mailbox-busy turn/start responses.",
    )
    parser.add_argument(
        "--phase-deadline-s",
        type=float,
        default=None,
        help="Hard wall-clock limit from lease acquisition through selected scenario execution.",
    )
    parser.add_argument(
        "--phase-deadline-per-turn-s",
        type=float,
        default=None,
        help="Phase deadline per send_discord_prompt step of the selected scenarios.",
    )
    parser.add_argument(
        "--required-agent-mode",
        choices=AGENT_MODES,
        default=os.environ.get("AGENTDESK_E2E_REQUIRED_AGENT_MODE"),
        help=(
            "Fail selected scenarios whose declared agent_mode is shallower than "
            "this required gate."
        ),
    )
    parser.add_argument(
        "--required-coverage-class",
        choices=COVERAGE_CLASSES,
        default=os.environ.get("AGENTDESK_E2E_REQUIRED_COVERAGE_CLASS"),
        help=(
            "Fail selected scenarios whose coverage_class is shallower than "
            "this required gate, e.g. live."
        ),
    )
    args = parser.parse_args()
    herdr_restart.validate_arguments(parser, args)
    herdr.validate_arguments(parser, args)
    midturn_kill.validate_arguments(parser, args)
    args.turn_start_timeout_s = _bounded_value(
        args.turn_start_timeout_s,
        source="--turn-start-timeout-s",
        default=180.0,
        minimum=1.0,
        maximum=E2E_TURN_START_TIMEOUT_MAX_S,
    )
    args.final_refetches, args.final_refetch_interval_s = final_refetch_defaults
    return args


def _bounded_value(
    raw: object,
    *,
    source: str,
    default: float | int,
    minimum: float,
    maximum: float,
    integer: bool = False,
) -> float | int:
    """Parse one operator value and warn whenever validation changes it."""

    try:
        parsed_float = float(raw)
        if not math.isfinite(parsed_float):
            raise ValueError("non-finite")
        if integer and not parsed_float.is_integer():
            raise ValueError("not an integer")
    except (TypeError, ValueError):
        print(
            f"[e2e] WARNING: {source}={raw!r} is invalid; clamped to {default}",
            file=sys.stderr,
        )
        return int(default) if integer else float(default)

    parsed: float | int = int(parsed_float) if integer else parsed_float
    clamped = min(max(parsed_float, minimum), maximum)
    if clamped != parsed_float:
        displayed = int(clamped) if integer else clamped
        print(
            f"[e2e] WARNING: {source}={raw!r} outside [{minimum:g}, {maximum:g}]; "
            f"clamped to {displayed}",
            file=sys.stderr,
        )
        parsed = displayed
    return parsed


def _final_refetch_settings() -> tuple[int, float]:
    """Return bounded final-read count and inter-read settle interval."""

    final_refetches = _bounded_value(
        os.environ.get("AGENTDESK_E2E_FINAL_REFETCHES", "2"),
        source="AGENTDESK_E2E_FINAL_REFETCHES",
        default=2,
        minimum=1.0,
        maximum=float(E2E_FINAL_REFETCHES_MAX),
        integer=True,
    )
    final_refetch_interval_s = _bounded_value(
        os.environ.get("AGENTDESK_E2E_FINAL_REFETCH_INTERVAL_S", "1"),
        source="AGENTDESK_E2E_FINAL_REFETCH_INTERVAL_S",
        default=1.0,
        minimum=0.0,
        maximum=E2E_FINAL_REFETCH_INTERVAL_MAX_S,
    )
    return int(final_refetches), float(final_refetch_interval_s)


def cell_provider(cell: str) -> str:
    return cell.split("-", 1)[0]


def cell_runtime(cell: str) -> str:
    return cell.split("-", 1)[1]


# claude-tui has its own tmux-hosted agent; adk-claude-tui-e2e's channel stays with claude-herdr.
CELL_AGENT_OVERRIDES: dict[str, str] = {"claude-tui": "adk-claude-tui-2-e2e"}


def cell_session_name(cell: str, *, thread_channel_id: str | None = None) -> str:
    """tmux session the runtime names after the worker's channel, which is named after its agent."""
    if cell_runtime(cell) == "herdr":
        raise ValueError("Herdr cells have no tmux session")
    suffix = f"-t{thread_channel_id}" if thread_channel_id else ""
    return f"AgentDesk-{cell_provider(cell)}-{cell_default_agent(cell)}{suffix}"


def cell_default_agent(cell: str) -> str:
    return CELL_AGENT_OVERRIDES.get(cell) or f"adk-{cell.replace('-herdr', '-tui')}-e2e"


def cell_replaced_agent(cell: str) -> str | None:
    """The agent an overridden cell used before; a config holding only it predates the move."""
    return f"adk-{cell}-e2e" if cell in CELL_AGENT_OVERRIDES else None


def cell_channel_kind(cell: str) -> str:
    return "cdx" if cell_provider(cell) == "codex" else "cc"


def cell_workspace_substring(cell: str) -> str:
    """Substring tagged onto runtime/jsonl paths to safely target this cell."""
    # A tmux cell runs in its agent's workspace; Herdr cells keep their cell-named tag.
    if cell_runtime(cell) == "herdr":
        return f"adk-{cell}-e2e"
    return cell_default_agent(cell)


def normalize_agent_mode(value: Any, *, scenario_id: str | None = None) -> str:
    mode = str(value or "").strip().lower()
    if mode not in AGENT_MODE_RANK:
        label = f" for {scenario_id}" if scenario_id else ""
        raise ValueError(
            f"agent_mode{label} must be one of {', '.join(AGENT_MODES)}; got {value!r}"
        )
    return mode


def scenario_agent_mode(scenario: dict[str, Any]) -> str:
    return normalize_agent_mode(
        scenario.get("agent_mode"),
        scenario_id=str(scenario.get("id") or scenario.get("__path__") or "<unknown>"),
    )


def normalize_coverage_class(value: Any, *, scenario_id: str | None = None) -> str:
    coverage = str(value or "").strip().lower()
    if coverage not in COVERAGE_CLASS_RANK:
        label = f" for {scenario_id}" if scenario_id else ""
        raise ValueError(
            f"coverage_class{label} must be one of "
            f"{', '.join(COVERAGE_CLASSES)}; got {value!r}"
        )
    return coverage


def infer_planned_coverage_class(
    scenario: dict[str, Any],
    *,
    declared: str | None = None,
) -> str:
    if scenario.get("skip_reason") and declared is not None:
        return declared
    if is_local_fixture_scenario(scenario):
        return "fixture"
    agent_mode = str(scenario.get("agent_mode") or "").strip().lower()
    if agent_mode == "none":
        return "fixture"
    return "live"


def scenario_coverage_class(scenario: dict[str, Any]) -> str:
    scenario_id = str(scenario.get("id") or scenario.get("__path__") or "<unknown>")
    if "coverage_class" not in scenario:
        return infer_planned_coverage_class(scenario)
    return normalize_coverage_class(scenario.get("coverage_class"), scenario_id=scenario_id)


def provider_identity(cell: str, channel_id: str | None = None) -> dict[str, Any]:
    identity: dict[str, Any] = {
        "cell": cell,
        "provider": cell_provider(cell),
        "runtime": cell_runtime(cell),
        "worker_agent": cell_default_agent(cell),
    }
    if channel_id is not None:
        identity["channel_id"] = str(channel_id)
    return identity


def _send_keys_sequence_contacts_provider(params: Any) -> bool:
    if isinstance(params, dict):
        return bool(params.get("mark_prompt_sent", True))
    return True


def _step_contacts_real_provider(step: dict[str, Any]) -> bool:
    if any(key in step for key in REAL_PROVIDER_STEP_KEYS):
        return True
    if "send_keys_sequence" in step:
        return _send_keys_sequence_contacts_provider(step["send_keys_sequence"])
    return False


def _controlled_harness_step_evidence(step: dict[str, Any]) -> str | None:
    if _step_contacts_real_provider(step):
        return None
    for key in CONTROLLED_HARNESS_STEP_KEYS:
        if key in step:
            return key
    if "send_keys_sequence" in step:
        return "send_keys_sequence"
    return None


def scenario_has_controlled_harness_evidence(scenario: dict[str, Any]) -> bool:
    for step in scenario.get("steps") or []:
        if isinstance(step, dict) and _controlled_harness_step_evidence(step):
            return True
    return False


def is_controlled_execution_scenario(scenario: dict[str, Any]) -> bool:
    execution = str(scenario.get("execution") or "").strip().lower()
    return execution in {
        "controlled",
        "controlled_hook",
        "controlled_provider",
        "hook",
        "scripted",
    }


def infer_planned_agent_mode(
    scenario: dict[str, Any],
    *,
    declared: str | None = None,
) -> str:
    if scenario.get("skip_reason") and declared is not None:
        return declared
    if is_local_fixture_scenario(scenario):
        return "none"
    for step in scenario.get("steps") or []:
        if isinstance(step, dict) and _step_contacts_real_provider(step):
            return "real_live"
    if scenario.get("orchestration") in LIVE_ORCHESTRATION_KINDS:
        return "real_live"
    if scenario_has_controlled_harness_evidence(scenario):
        return "controlled"
    if is_controlled_execution_scenario(scenario):
        return "controlled"
    return "none"


def validate_scenario_agent_mode(scenario: dict[str, Any]) -> str:
    declared = scenario_agent_mode(scenario)
    planned = infer_planned_agent_mode(scenario, declared=declared)
    if declared != planned:
        scenario_id = str(scenario.get("id") or scenario.get("__path__") or "<unknown>")
        raise ValueError(
            f"{scenario_id} declares agent_mode={declared!r}, but scenario steps "
            f"plan {planned!r}; update metadata or execution lane"
        )
    return declared


def validate_scenario_coverage_class(scenario: dict[str, Any]) -> str:
    scenario_id = str(scenario.get("id") or scenario.get("__path__") or "<unknown>")
    if "coverage_class" not in scenario:
        raise ValueError(f"{scenario_id} must declare coverage_class")
    declared = scenario_coverage_class(scenario)
    if declared == "unsupported-known-gap" and not scenario.get("skip_reason"):
        raise ValueError(
            f"{scenario_id} declares coverage_class='unsupported-known-gap' "
            "without skip_reason"
        )
    planned = infer_planned_coverage_class(scenario, declared=declared)
    if declared != planned:
        raise ValueError(
            f"{scenario_id} declares coverage_class={declared!r}, but scenario "
            f"steps plan {planned!r}; update metadata or execution lane"
        )
    return declared


def required_agent_mode_violation(
    *,
    declared: str,
    actual: str | None = None,
    required: str | None,
    scenario_id: str,
) -> str | None:
    if not required:
        return None
    required_mode = normalize_agent_mode(required, scenario_id=scenario_id)
    if actual is not None:
        observed_mode = normalize_agent_mode(actual, scenario_id=scenario_id)
    else:
        observed_mode = declared
    if AGENT_MODE_RANK[observed_mode] < AGENT_MODE_RANK[required_mode]:
        if actual is not None:
            return (
                f"agent_mode gate requires {required_mode}, but {scenario_id} "
                f"observed agent_mode_actual={observed_mode}"
            )
        return (
            f"agent_mode gate requires {required_mode}, but {scenario_id} "
            f"declares {declared}"
        )
    return None


def required_coverage_class_violation(
    *,
    declared: str,
    actual: str | None = None,
    required: str | None,
    scenario_id: str,
) -> str | None:
    if not required:
        return None
    required_class = normalize_coverage_class(required, scenario_id=scenario_id)
    if actual is not None:
        observed_class = normalize_coverage_class(actual, scenario_id=scenario_id)
    else:
        observed_class = declared
    if COVERAGE_CLASS_RANK[observed_class] < COVERAGE_CLASS_RANK[required_class]:
        if actual is not None:
            return (
                f"coverage_class gate requires {required_class}, but {scenario_id} "
                f"observed coverage_class_actual={observed_class}"
            )
        return (
            f"coverage_class gate requires {required_class}, but {scenario_id} "
            f"declares {declared}"
        )
    return None


def _apply_observed_required_agent_mode_gate(
    result: dict[str, Any],
    *,
    required: str | None,
    declared: str,
    scenario_id: str,
    record: dict[str, Any] | None = None,
) -> bool:
    actual = result.get("agent_mode_actual")
    if actual is None:
        return False
    violation = required_agent_mode_violation(
        declared=declared,
        actual=str(actual),
        required=required,
        scenario_id=scenario_id,
    )
    if not violation:
        return False
    result["status"] = "fail"
    result["reason"] = violation
    result["failure_attribution"] = _failure_attribution(
        "agent_mode_gate",
        violation,
        record=record,
    )
    return True


def _apply_observed_required_coverage_class_gate(
    result: dict[str, Any],
    *,
    required: str | None,
    declared: str,
    scenario_id: str,
    record: dict[str, Any] | None = None,
) -> bool:
    actual = result.get("coverage_class_actual")
    if actual is None:
        return False
    violation = required_coverage_class_violation(
        declared=declared,
        actual=str(actual),
        required=required,
        scenario_id=scenario_id,
    )
    if not violation:
        return False
    result["status"] = "fail"
    result["reason"] = violation
    result["failure_attribution"] = _failure_attribution(
        "coverage_class_gate",
        violation,
        record=record,
    )
    return True


def _agent_mode_contract(
    *,
    declared: str,
    actual: str,
    dry_run: bool,
    real_provider_contacted: bool,
) -> dict[str, Any]:
    return {
        "declared": declared,
        "actual": actual,
        "dry_run": dry_run,
        "real_provider_contacted": real_provider_contacted,
        "satisfied": dry_run or declared == actual,
    }


def _coverage_class_contract(
    *,
    declared: str,
    actual: str,
    dry_run: bool,
) -> dict[str, Any]:
    return {
        "declared": declared,
        "actual": actual,
        "dry_run": dry_run,
        "satisfied": dry_run or declared == actual,
    }


def _initial_coverage_class_actual(
    scenario: dict[str, Any],
    *,
    declared: str,
    dry_run: bool,
) -> str:
    if dry_run:
        return declared
    if is_local_fixture_scenario(scenario):
        return "fixture"
    if declared == "unsupported-known-gap":
        return "unsupported-known-gap"
    return "unsupported-known-gap"


def _failure_attribution(
    source: str,
    reason: str,
    *,
    record: dict[str, Any] | None = None,
) -> dict[str, Any]:
    attribution: dict[str, Any] = {
        "source": source,
        "raw_reason": reason,
    }
    if source == "harness":
        attribution["classification"] = "unevaluable"
    if record:
        wait_timeouts = record.get("wait_timeouts")
        if isinstance(wait_timeouts, list) and wait_timeouts:
            classifications = [
                item.get("classification")
                for item in wait_timeouts
                if isinstance(item, dict) and item.get("classification")
            ]
            if classifications:
                attribution["wait_timeout_classifications"] = classifications
        provider_states = record.get("provider_hold_states")
        if isinstance(provider_states, list) and provider_states:
            classifications = [
                item.get("classification")
                for item in provider_states
                if isinstance(item, dict) and item.get("classification")
            ]
            if classifications:
                attribution["provider_hold_classifications"] = classifications
    return attribution


def _record_send(record: dict[str, Any], step: str, prompt: str | None = None) -> dict[str, Any]:
    """Log a prompt before it leaves, so a deadline still reports it as attempted."""
    entry: dict[str, Any] = {"step": step, "send_state": "attempted"}
    markers = re.findall(r"\[E2E:[^\]\r\n]+\]", prompt) if prompt is not None else []
    if markers and record.get("track_marker_prompts") is True:
        entry["markers"] = markers
        counts = record.get("marker_counts")
        if isinstance(counts, dict):
            for marker in entry["markers"]:
                if marker in counts and counts[marker] is None:
                    counts[marker] = 0
    record.setdefault("prompt_sends", []).append(entry)
    return entry


def _ack_send(entry: dict[str, Any], response: Any) -> None:
    fields = response if isinstance(response, dict) else {}
    message_id = fields.get("message_id") or fields.get("id")
    entry.update(send_state="acknowledged", message_id=str(message_id) if message_id else None)
    if fields.get("turn_id"):
        entry["turn_id"] = str(fields["turn_id"])


def _mark_real_provider_contacted(
    record: dict[str, Any],
    *,
    declared_agent_mode: str,
    dry_run: bool,
) -> None:
    record["real_provider_contacted"] = True
    record["agent_mode_actual"] = "real_live"
    record["agent_mode_contract"] = _agent_mode_contract(
        declared=declared_agent_mode,
        actual="real_live",
        dry_run=dry_run,
        real_provider_contacted=True,
    )
    declared_coverage_class = record.get("coverage_class")
    if declared_coverage_class:
        record["coverage_class_actual"] = "live"
        record["coverage_class_contract"] = _coverage_class_contract(
            declared=str(declared_coverage_class),
            actual="live",
            dry_run=dry_run,
        )


def observed_agent_mode(scenario: dict[str, Any], record: dict[str, Any]) -> str:
    if record.get("real_provider_contacted"):
        return "real_live"
    if record.get("controlled_harness_evidence"):
        return "controlled"
    return "none"


def _refresh_agent_mode_record(
    record: dict[str, Any],
    *,
    scenario: dict[str, Any],
    declared_agent_mode: str,
    dry_run: bool,
) -> None:
    actual_mode = observed_agent_mode(scenario, record)
    record["agent_mode_actual"] = actual_mode
    record["agent_mode_contract"] = _agent_mode_contract(
        declared=declared_agent_mode,
        actual=actual_mode,
        dry_run=dry_run,
        real_provider_contacted=bool(record.get("real_provider_contacted")),
    )


def observed_coverage_class(
    scenario: dict[str, Any],
    record: dict[str, Any],
    *,
    dry_run: bool,
) -> str:
    declared = scenario_coverage_class(scenario)
    if dry_run:
        return declared
    if record.get("local_fixture") or is_local_fixture_scenario(scenario):
        return "fixture"
    if declared == "unsupported-known-gap":
        return "unsupported-known-gap"
    if record.get("real_provider_contacted") or record.get("controlled_harness_evidence"):
        return "live"
    return "unsupported-known-gap"


def _refresh_coverage_class_record(
    record: dict[str, Any],
    *,
    scenario: dict[str, Any],
    declared_coverage_class: str,
    dry_run: bool,
) -> None:
    actual_class = observed_coverage_class(scenario, record, dry_run=dry_run)
    record["coverage_class_actual"] = actual_class
    record["coverage_class_contract"] = _coverage_class_contract(
        declared=declared_coverage_class,
        actual=actual_class,
        dry_run=dry_run,
    )


def _truncate_text(value: str, *, max_chars: int = 500) -> str:
    if len(value) <= max_chars:
        return value
    return f"{value[:max_chars]}..."


def _message_debug_summary(message: dict[str, Any]) -> dict[str, Any]:
    author = message.get("author") if isinstance(message.get("author"), dict) else {}
    content = message.get("content") or ""
    return {
        "id": str(message.get("id") or ""),
        "type": message.get("type"),
        "timestamp": message.get("timestamp"),
        "edited_timestamp": message.get("edited_timestamp"),
        "author_id": str(author.get("id") or ""),
        "author_bot": author.get("bot"),
        "is_our_send": assertions.is_our_send(message),
        "is_relay_response": assertions.is_relay_response(message),
        "content": _truncate_text(str(content), max_chars=700),
    }


def _update_record_window_snapshot(
    record: dict[str, Any],
    window: assertions.Window,
) -> None:
    window = replace(window,
        messages=[m for m in window.messages if str(m.get("id")) not in window.deleted_ids],
        raw_messages=[m for m in window.raw_messages if str(m.get("id")) not in window.deleted_ids])
    record["relay_count"] = len(window.messages)
    record["raw_count"] = len(window.raw_messages)
    record["message_updates"] = len(window.message_updates)
    record["sample_relay"] = [
        (message.get("content") or "")[:120] for message in window.messages[:6]
    ]
    record["recent_relay"] = [
        _message_debug_summary(message) for message in window.messages[-6:]
    ]
    record["sample_raw"] = [
        _message_debug_summary(message) for message in window.raw_messages[:6]
    ]
    record["recent_raw"] = [
        _message_debug_summary(message) for message in window.raw_messages[-8:]
    ]


def _record_marker_counts(
    record: dict[str, Any],
    window: assertions.Window,
    markers: list[str],
) -> None:
    # Smoke markers count only after their prompt was attempted; null means a later step never ran.
    tracked = record.get("track_marker_prompts") is True
    attempted = {marker for sent in record.get("prompt_sends") or [] for marker in sent.get("markers") or []}
    if markers:
        record["marker_counts"] = {
            marker: (assertions.relay_marker_hits(window, marker=marker)
                     if not tracked or marker in attempted else None) for marker in markers
        }
    record["input_refusals"] = _input_refusals(window)


def _input_refusals(window: assertions.Window) -> list[dict[str, Any]]:
    return [_message_debug_summary(message) for message in window.raw_messages
            if "runs only on the gateway with its writer ready" in str(message.get("content") or "")
            or "herdr turn refused: o_writer_not_ready" in str(message.get("content") or "")]


def _merge_record_into_result(
    result: dict[str, Any],
    record: dict[str, Any] | None,
) -> None:
    if not record:
        return
    result["assertions"].extend(record.get("assertions") or [])
    for key in REPORT_RECORD_KEYS:
        if key in record:
            # Reaction reads may still append on a failed run; the report keeps this moment's copy.
            result[key] = copy.deepcopy(record[key]) if key == "reaction_watch" else record[key]


def resolve_output_dir(arg: str | None, cell: str) -> Path:
    if arg:
        path = Path(arg)
    else:
        run_id = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
        path = Path("out/e2e/tui_relay") / cell / run_id
    path.mkdir(parents=True, exist_ok=True)
    return path


def validate_scenario_filter(raw: str | None, scenarios_dir: Path) -> set[str]:
    """Parse an exact-id filter and reject ids absent from the global YAML set."""
    if raw is None:
        return set()
    wanted = {token.strip() for token in raw.split(",") if token.strip()}
    if not wanted:
        raise ValueError("--filter must contain at least one scenario id")

    known: set[str] = set()
    for yaml_path in sorted(scenarios_dir.glob("*.yaml")):
        with yaml_path.open("r", encoding="utf-8") as fp:
            data = yaml.safe_load(fp)
        if not isinstance(data, dict):
            raise ValueError(f"{yaml_path} did not parse to a mapping")
        if data.get("id") is not None:
            known.add(str(data["id"]))
    unknown = sorted(wanted - known)
    if unknown:
        raise ValueError("unknown scenario id(s): " + ", ".join(unknown))
    return wanted


STEP_OPTIONS = {
    "send_prompt": None, "send_discord_prompt": None, "send_keys": None, "send_keys_no_enter": None,
    "wait_for_discord_text": None, "wait_for_raw_discord_text": None, "wait_idle_s": None,
    "deliver_prompt": {"text", "source"}, "restart_dcserver": {"target", "require_status", "allowed_degraded_reasons", "allowed_target_queue_depth"},
    "kill_pane": {"reverify_session_name_substring"}, "poison_claude_tui_relay_offset": set(),
    "capture_session_identity": {"label"}, "assert_session_preserved": {"label"},
    "capture_provider_session": {"label"},
    "send_prompts_concurrent": {"prompts"}, "fixture_followup_probe": {"prompt"}, "replay_fixture": {"kind", "provider", "frames"},
    "local_control_then_prompt": {"control", "notice", "prompt", "notice_timeout_s", "admission_timeout_s", "quiet_s", "poll_interval_s"},
    "send_timed_response_prompt": {"before_marker", "after_marker", "hold_seconds"}, "send_provider_hold_prompt": {"ok_marker", "marker", "late_marker", "hold_seconds"},
    "wait_for_provider_hold_state": {"ok_marker", "marker", "late_marker", "timeout_s", "poll_interval_s"},
    "cancel_turn": {"force", "timeout_s"}, "delete_status_panel": {"panel_regex"},
    "inject_discord_failure": {"operation", "count"}, "clear_discord_failure": {"operation"},
    "send_keys_sequence": {"keys", "key_interval_s", "interval_s", "mark_prompt_sent", "diagnostic_prompt", "sleep_s"},
    "assert_health": {"timeout_s", "poll_interval_s", "global_active_max", "global_finalizing_max", "forbid_degraded_reasons", "require_status", "allowed_degraded_reasons"},
    "assert_turn_active": {"prompt_sends", "marker_absent"},
}



def validate_scenario_schema(scenario):
    """Reject unexecuted actions/options before the driver can contact a server."""
    for kind, schema in (("steps", STEP_OPTIONS), ("assertions", ASSERTION_OPTIONS)):
        entries = scenario.get(kind, [])
        if not isinstance(entries, list):
            raise ValueError(f"{kind} must be a list")
        for entry in entries:
            if not isinstance(entry, dict):
                raise ValueError(f"{kind} entry must be a mapping: {entry!r}")
            actions = set(entry) & schema.keys()
            if len(actions) != 1:
                raise ValueError(f"{kind} needs exactly one supported action: {entry!r}")
            action = next(iter(actions))
            metadata = {"requires_feature"} if kind == "assertions" else set()
            if action in {"wait_for_discord_text", "wait_for_raw_discord_text"}:
                metadata.add("timeout_s")
            if action == "wait_for_raw_discord_text":
                metadata.add("required")
                if type(entry.get("required", True)) is not bool:
                    raise ValueError("wait_for_raw_discord_text required must be a boolean")
            if action == "wait_for_discord_text":
                metadata.add("relay_author")
            if action in {"send_prompt", "send_discord_prompt", "deliver_prompt", "send_provider_hold_prompt", "send_timed_response_prompt"}:
                metadata.add("post_send_sleep_s")
            if action == "send_discord_prompt" and scenario.get("e36_normal_intake"):
                metadata.update({"request_key", "body_marker", "hold_marker", "relay_author"})
            if "relay_author" in metadata and entry.get("relay_author", "provider") != "provider":
                raise ValueError("relay_author supports only provider")
            if set(entry) - {action} - metadata:
                raise ValueError(f"unsupported {kind} sibling options: {entry!r}")
            value, allowed = entry[action], schema[action]
            if isinstance(value, dict) and (allowed is None or set(value) - allowed):
                raise ValueError(f"unsupported {action} options: {value!r}")
            if kind == "assertions":
                surface_assertions.validate(entry)
            scalar_or_mapping = {"deliver_prompt", "assert_session_preserved", "provider_hold_marker_seen", "raw_text_absent", "marker_absent", "relay_latency_within", "completion_chrome_after_body", "single_status_panel"}
            if allowed is not None and action not in scalar_or_mapping and not isinstance(value, dict):
                raise ValueError(f"{action} requires mapping options")
            if action in {"send_prompt", "send_discord_prompt", "send_keys", "send_keys_no_enter", "wait_for_discord_text", "wait_for_raw_discord_text", "provider_text_present"} and not isinstance(value, str):
                raise ValueError(f"{action} requires text")
            if action in {"no_placeholder_left", "no_duplicate_content", "no_control_chars", "no_resume_prompt_chrome", "no_suppressed_label_chrome", "no_status_chrome"} and value is not True:
                raise ValueError(f"{action} must be true")
            if action == "assert_turn_active":
                sends, marker = value.get("prompt_sends"), value.get("marker_absent")
                if (not isinstance(sends, list) or not sends
                        or any(type(n) is not int or n < 1 for n in sends)
                        or not isinstance(marker, str) or not marker.strip()):
                    raise ValueError("assert_turn_active needs prompt_sends (1-based send numbers) and marker_absent")
            if "post_send_sleep_s" in entry:
                delay = entry["post_send_sleep_s"]
                if type(delay) not in (int, float) or not math.isfinite(delay) or delay < 0:
                    raise ValueError("post_send_sleep_s must be a finite nonnegative number")
            if action == "deliver_prompt":
                text = value.get("text") if isinstance(value, dict) else value
                if not isinstance(text, str) or not text.strip():
                    raise ValueError("deliver_prompt requires nonempty text")
            if action == "deliver_result":
                if "requires_feature" in entry:
                    raise ValueError("deliver_result cannot be feature-gated")
                if not isinstance(value, dict) or not value.get("delivery") or any(not isinstance(v, list) or not v for v in value.values()):
                    raise ValueError("deliver_result requires nonempty delivery allowed values")
    if any("deliver_prompt" in step for step in scenario.get("steps", [])) and not any("deliver_result" in spec for spec in scenario.get("assertions", [])):
        raise ValueError("deliver_prompt requires deliver_result before any POST")
    known_gap.validate_known_failing(scenario)


def load_scenarios(scenarios_dir: Path, *, cell: str) -> list[dict[str, Any]]:
    scenarios: list[dict[str, Any]] = []
    for yaml_path in sorted(scenarios_dir.glob("*.yaml")):
        with yaml_path.open("r", encoding="utf-8") as fp:
            data = yaml.safe_load(fp)
        if not isinstance(data, dict):
            raise ValueError(f"{yaml_path} did not parse to a mapping")
        data = clear_fresh_session.plan(data, cell=cell)
        validate_scenario_schema(data)
        cells = data.get("cells") or []
        if not isinstance(cells, list):
            raise ValueError(f"{yaml_path} has non-list cells field")
        if cell not in cells:
            continue
        data["__path__"] = str(yaml_path)
        validate_scenario_agent_mode(data)
        validate_scenario_coverage_class(data)
        scenarios.append(data)
    return scenarios


def resolve_live_scenario_policy(scenario: dict[str, Any], *, cell: str) -> dict[str, Any]:
    """Resolve the operator's readiness waivers and E-22 exception channel."""
    steps = scenario.get("steps", [])
    baseline_steps = [
        (index, action)
        for index, step in enumerate(steps)
        for action in ("restart_dcserver", "assert_health")
        if isinstance(options := step.get(action), dict)
        and options.get("allowed_degraded_reasons") == "operator_baseline"
    ]
    needs_e22_channel = cell == "claude-tui" and known_gap.captures_e22(scenario)
    if not baseline_steps and not needs_e22_channel:
        return scenario

    setting = "AGENTDESK_E2E_RELAY_POLICY"
    try:
        policy = json.loads(os.environ.get(setting, "null"))
    except json.JSONDecodeError:
        raise ValueError(f"{setting} must be a JSON object") from None
    if not isinstance(policy, dict):
        raise ValueError(f"{setting} must be set to a JSON object")

    resolved = dict(scenario)
    if baseline_steps:
        reasons = policy.get("allowed_degraded_reasons")
        # Queue depth bounds come from the scenario's allowed_target_queue_depth.
        if not isinstance(reasons, list) or any(
            not isinstance(reason, str) or not reason or reason.strip() != reason
            or "*" in reason or health_readiness.TARGET_QUEUE.fullmatch(reason)
            for reason in reasons
        ):
            raise ValueError(f"{setting}.allowed_degraded_reasons must be an array of exact nonempty reasons")
        resolved_steps = list(steps)
        for index, action in baseline_steps:
            step = steps[index]
            resolved_steps[index] = {**step, action: {**step[action], "allowed_degraded_reasons": reasons}}
        resolved["steps"] = resolved_steps
    if needs_e22_channel:
        channel_id = policy.get("e22_channel_id")
        if not isinstance(channel_id, str) or health_readiness.channel_id(channel_id) is None:
            raise ValueError(f"{setting}.e22_channel_id must be a Discord channel ID string")
        resolved["_e22_expected_channel_id"] = channel_id
    return resolved


def is_destructive(scenario: dict[str, Any]) -> bool:
    if scenario.get("destructive") is True:
        return True
    for step in scenario.get("steps") or []:
        if not isinstance(step, dict):
            continue
        for key in (
            "restart_dcserver",
            "kill_pane",
            "kill_tui_process",
            "kill_provider_process",
            "send_keys_no_enter",
            "poison_claude_tui_relay_offset",
            "cancel_turn",
            "delete_status_panel",
            "inject_discord_failure",
        ):
            if key in step:
                return True
    return False


def is_local_fixture_scenario(scenario: dict[str, Any]) -> bool:
    if str(scenario.get("execution") or "").strip().lower() in {
        "fixture",
        "local_fixture",
    }:
        return True
    for step in scenario.get("steps") or []:
        if isinstance(step, dict) and (
            "replay_fixture" in step or "fixture_followup_probe" in step
        ):
            return True
    return False


def _scenario_thread_channel_id(
    scenario: dict[str, Any], channel_id: str
) -> str | None:
    return channel_id if scenario.get("requires_thread_channel") else None


def scenario_channel_id(scenario: dict[str, Any], args: argparse.Namespace) -> str | None:
    if scenario.get("requires_thread_channel"):
        return str(args.thread_channel_id).strip() if args.thread_channel_id else None
    return str(args.channel_id)


def hard_reset_provider_session(
    *,
    cell: str,
    channel_id: str,
    runtime_root: Path,
    thread_channel_id: str | None = None,
) -> dict[str, Any]:
    """Burn the cell's TUI session so the next prompt starts fresh."""
    session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
    workspace_substring = cell_workspace_substring(cell)
    summary: dict[str, Any] = {
        "cell": cell,
        "session_name": session_name,
        "actions": [],
    }
    if tmux.kill_session(session_name, reverify_substring=workspace_substring):
        summary["actions"].append("tmux_session_killed")

    sessions_root = runtime_root / "sessions"
    if sessions_root.is_dir():
        removed: list[str] = []
        for artefact in sessions_root.glob(f"*{session_name}*"):
            try:
                artefact.unlink()
                removed.append(artefact.name)
            except OSError:
                pass
        if removed:
            summary["actions"].append({"runtime_session_files_removed": removed})

    inflight_dir = runtime_root / "discord_inflight"
    provider = cell_provider(cell)
    inflight_path = inflight_dir / provider / f"{channel_id}.json"
    try:
        if inflight_path.exists():
            inflight_path.unlink()
            summary["actions"].append("inflight_cleared")
    except OSError:
        pass

    if provider == "claude":
        archived: list[str] = []
        for workspace in Path.home().joinpath(".claude/projects").glob(
            f"*{workspace_substring}*"
        ):
            for jsonl in workspace.glob("*.jsonl"):
                try:
                    target = Path("/tmp") / f"archived-{jsonl.name}-{int(time.time())}"
                    jsonl.rename(target)
                    archived.append(str(target))
                except OSError:
                    pass
        if archived:
            summary["actions"].append({"claude_jsonl_archived": archived})
    return summary


def reset_channel_state(
    *,
    base_url: str,
    channel_id: str,
    runtime_root: Path,
    provider: str,
) -> dict[str, Any]:
    summary: dict[str, Any] = {"channel_id": channel_id, "status": "fail", "actions": []}
    try:
        # Only the detail endpoint carries the Herdr block; the public one never does.
        _, health = _read_api_json(base_url, "/api/health/detail")
        hosts = health.get("herdr") if isinstance(health, dict) else None
        preserve = channel_reset.preserve_herdr_session(
            channel_id=channel_id,
            configured_channels=hosts.get("configured_channels") if isinstance(hosts, dict) else None,
            log=lambda action: summary["actions"].append({"host_policy": action}),
        )
        summary["host"] = "herdr" if preserve else "legacy"
        if not preserve:
            cancelled = cancel_turn(base_url=base_url, channel_id=channel_id, force=True, timeout_s=15)
            if cancelled.get("ok") is not True:
                raise ValueError("cancel success unconfirmed")
            depth = cancelled.get("queued_remaining")
            if type(depth) is not int or depth != 0:
                raise ValueError(f"cancel queue depth not confirmed empty: {depth!r}")
            summary["actions"].append({"cancel_turn": cancelled})
        mailbox = _target_mailbox(base_url, channel_id=channel_id, provider=provider)
        depths = [mailbox.get("queue_depth"), _relay_health(mailbox).get("queue_depth")]
        if any(type(depth) is not int or depth != 0 for depth in depths):
            raise ValueError(f"reset queue depths not confirmed empty: {depths!r}")
        if preserve and (reasons := _mailbox_busy_reasons(mailbox)):
            raise ValueError(f"Herdr session is busy; reset refused: {reasons}")
    except PhaseDeadlineExpired:
        raise
    except Exception as error:  # noqa: BLE001
        summary["error"] = f"{type(error).__name__}: {error}"
        raise ChannelResetError(f"channel reset refused: {summary['error']}", summary=summary) from error
    summary.update(status="ready", queue_depths=depths)
    return summary


def cancel_turn(
    *,
    base_url: str,
    channel_id: str,
    force: bool = True,
    timeout_s: float = 15.0,
) -> dict[str, Any]:
    """POST the reusable turn-cancel endpoint used by reset and scenarios."""

    url = f"{base_url.rstrip('/')}/api/turns/{channel_id}/cancel?force={'true' if force else 'false'}"
    req = urllib.request.Request(
        url,
        data=b"",
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout_s) as resp:
            raw = resp.read().decode("utf-8", "replace")
            status = int(getattr(resp, "status", 200))
    except urllib.error.HTTPError as error:
        body = error.read().decode("utf-8", "replace")
        raise assertions.AssertionError(
            f"cancel_turn HTTP {error.code} for channel={channel_id}: {body[:500]!r}"
        ) from error
    except urllib.error.URLError as error:
        raise assertions.AssertionError(
            f"cancel_turn URL error for channel={channel_id}: {error}"
        ) from error

    try:
        payload = json.loads(raw) if raw.strip() else {}
    except json.JSONDecodeError as error:
        raise assertions.AssertionError(
            f"cancel_turn returned non-JSON HTTP {status}: {raw[:500]!r}"
        ) from error
    if not isinstance(payload, dict):
        raise assertions.AssertionError(
            f"cancel_turn returned non-object HTTP {status}: {payload!r}"
        )
    if status >= 400 or payload.get("ok") is False:
        raise assertions.AssertionError(
            f"cancel_turn failed HTTP {status} for channel={channel_id}: "
            f"{_payload_summary(payload)}"
        )
    return {
        "ok": payload.get("ok"),
        "queued_remaining": payload.get("queued_remaining"),
        "queue_purged": payload.get("queue_purged"),
        "tmux_killed": payload.get("tmux_killed"),
        "lifecycle_path": payload.get("lifecycle_path"),
    }


def poison_claude_tui_relay_offset(
    *,
    cell: str,
    channel_id: str,
    runtime_root: Path,
) -> dict[str, Any]:
    """Force a stale Claude TUI offset so restart rehydrate must prefer launch state."""
    if cell_provider(cell) != "claude" or cell_runtime(cell) != "tui":
        raise assertions.AssertionError("poison_claude_tui_relay_offset requires claude-tui")
    session_name = cell_session_name(cell, thread_channel_id=channel_id)
    sessions_root = runtime_root / "sessions"
    sessions_root.mkdir(parents=True, exist_ok=True)
    matches = sorted(sessions_root.glob(f"*{session_name}.claude-tui-relay-offset.json"))
    offset_path = matches[0] if matches else sessions_root / (
        f"agentdesk-e2e-{session_name}.claude-tui-relay-offset.json"
    )
    stale_path = Path("/tmp") / f"agentdesk-e2e-stale-{session_name}.jsonl"
    try:
        stale_path.unlink()
    except OSError:
        pass
    payload = {"last_offset": 999_999_999, "output_path": str(stale_path)}
    offset_path.write_text(json.dumps(payload), encoding="utf-8")
    return {
        "session_name": session_name,
        "offset_path": str(offset_path),
        "stale_output_path": str(stale_path),
    }


def capture_session_identity(
    *,
    cell: str,
    channel_id: str,
    scenario: dict[str, Any],
) -> dict[str, Any]:
    session_name = cell_session_name(
        cell,
        thread_channel_id=_scenario_thread_channel_id(scenario, channel_id),
    )
    identity = tmux.session_identity(session_name)
    if identity is None:
        raise assertions.AssertionError(
            f"no tmux session identity for {session_name!r}"
        )
    return identity.as_dict()


def assert_session_preserved(
    *,
    before: dict[str, Any],
    cell: str,
    channel_id: str,
    scenario: dict[str, Any],
) -> dict[str, Any]:
    after = capture_session_identity(cell=cell, channel_id=channel_id, scenario=scenario)
    if after != before:
        raise assertions.AssertionError(
            "tmux session identity changed: "
            f"before={_payload_summary(before)} after={_payload_summary(after)}"
        )
    return after


def _normalize_concurrent_prompt_specs(
    params: Any,
    *,
    channel_id: str,
    cell: str,
) -> list[dict[str, Any]]:
    if isinstance(params, list):
        prompts = params
    elif isinstance(params, dict):
        prompts = params.get("prompts") or []
    else:
        raise assertions.AssertionError(
            f"send_prompts_concurrent requires a list or mapping: {params!r}"
        )
    if not isinstance(prompts, list) or not prompts:
        raise assertions.AssertionError("send_prompts_concurrent requires non-empty prompts")

    specs: list[dict[str, Any]] = []
    for idx, item in enumerate(prompts):
        if isinstance(item, str):
            specs.append(
                {
                    "index": idx,
                    "channel_id": channel_id,
                    "content": item,
                    "channel_kind": cell_channel_kind(cell),
                }
            )
            continue
        if not isinstance(item, dict):
            raise assertions.AssertionError(
                f"send_prompts_concurrent prompt {idx} must be string or mapping"
            )
        content = item.get("content") or item.get("send_prompt") or item.get("prompt")
        if content is None:
            raise assertions.AssertionError(
                f"send_prompts_concurrent prompt {idx} missing content"
            )
        target_channel = str(item.get("channel_id") or channel_id)
        specs.append(
            {
                "index": idx,
                "channel_id": target_channel,
                "content": str(content),
                "channel_kind": str(item.get("channel_kind") or cell_channel_kind(cell)),
            }
        )
    return specs


def send_prompts_concurrent(
    *,
    client: discord.DiscordClient,
    channel_id: str,
    cell: str,
    params: Any,
) -> list[dict[str, Any]]:
    """Start multiple prompt dispatches without the per-step sleep gap."""

    specs = _normalize_concurrent_prompt_specs(params, channel_id=channel_id, cell=cell)
    results: list[dict[str, Any]] = []
    failures: list[str] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(specs)) as executor:
        futures = {
            executor.submit(
                client.send_prompt,
                spec["channel_id"],
                spec["content"],
                channel_kind=spec["channel_kind"],
            ): spec
            for spec in specs
        }
        for future in concurrent.futures.as_completed(futures):
            spec = futures[future]
            try:
                response = future.result()
            except Exception as error:  # noqa: BLE001 - report every failed branch
                failures.append(
                    f"index={spec['index']} channel={spec['channel_id']}: "
                    f"{type(error).__name__}: {error}"
                )
                continue
            results.append(
                {
                    "index": spec["index"],
                    "channel_id": spec["channel_id"],
                    "message_id": response.get("message_id") or response.get("id"),
                }
            )
    if failures:
        raise ConcurrentPromptSendError(
            "send_prompts_concurrent failed " + "; ".join(failures),
            partial_results=sorted(results, key=lambda item: int(item["index"])),
        )
    return sorted(results, key=lambda item: int(item["index"]))


def send_tmux_key_sequence(
    session_name: str,
    keys: list[str],
    *,
    key_interval_s: float = 0.0,
) -> dict[str, Any]:
    if not keys:
        raise assertions.AssertionError("send_tmux_key_sequence requires keys")
    if key_interval_s <= 0:
        if not tmux.send_keys(session_name, *keys):
            raise assertions.AssertionError(
                f"tmux send-keys sequence failed for session {session_name!r}"
            )
        return {"session": session_name, "count": len(keys), "mode": "single_call"}

    sent = 0
    for idx, key in enumerate(keys):
        if not tmux.send_keys(session_name, key):
            raise assertions.AssertionError(
                "tmux send-keys sequence failed "
                f"for session {session_name!r} at index={idx} key={key!r}"
            )
        sent += 1
        if idx < len(keys) - 1:
            time.sleep(key_interval_s)
    return {
        "session": session_name,
        "count": sent,
        "mode": "per_key",
        "key_interval_s": key_interval_s,
    }


def _looks_like_tmux_control_key(key: str) -> bool:
    normalized = key.strip()
    if not normalized:
        return True
    if normalized in {
        "BSpace",
        "BTab",
        "DC",
        "Delete",
        "Down",
        "End",
        "Enter",
        "Escape",
        "Home",
        "IC",
        "Left",
        "NEnter",
        "PageDown",
        "PageUp",
        "Right",
        "Space",
        "Tab",
        "Up",
    }:
        return True
    return len(normalized) <= 16 and normalized.startswith(("C-", "M-", "S-"))


def _infer_direct_input_prompt_from_keys(keys: list[str]) -> str | None:
    submit_indexes = [
        idx for idx, key in enumerate(keys) if key.strip() in {"C-m", "Enter", "NEnter"}
    ]
    search_end = submit_indexes[-1] if submit_indexes else len(keys)
    for key in reversed(keys[:search_end]):
        if not _looks_like_tmux_control_key(key):
            return key
    for key in reversed(keys):
        if not _looks_like_tmux_control_key(key):
            return key
    return None


def build_timed_response_prompt(params: Any, *, scenario_id: str) -> str:
    """Build a live prompt that exposes a deterministic mid-turn control window."""

    if not isinstance(params, dict):
        raise assertions.AssertionError(
            f"send_timed_response_prompt requires a mapping: {params!r}"
        )
    before_marker = str(params.get("before_marker") or "").strip()
    after_marker = str(params.get("after_marker") or "").strip()
    if not before_marker or not after_marker:
        raise assertions.AssertionError(
            "send_timed_response_prompt requires before_marker and after_marker"
        )
    hold_seconds = int(params.get("hold_seconds") or DEFAULT_PROVIDER_HOLD_SECONDS)
    if hold_seconds <= 0:
        raise assertions.AssertionError(
            f"send_timed_response_prompt hold_seconds must be positive: {hold_seconds}"
        )
    return (
        f"E2E {scenario_id} timed response fixture.\n\n"
        "Follow these steps exactly:\n"
        f"1. First, emit assistant text containing exactly one line: {before_marker}\n"
        "2. Immediately use your normal shell/terminal command tool to run:\n"
        f"   python3 -c \"import time; time.sleep({hold_seconds})\"\n"
        f"3. Do not write, echo, quote, or mention {after_marker} before the command returns.\n"
        f"4. After the command returns, send exactly one line: {after_marker}\n"
    )


def build_provider_hold_prompt(params: Any, *, scenario_id: str) -> str:
    """Build a provider-agnostic stop-mid-turn prompt fixture.

    The fixture asks the model to emit an early marker, then block in its normal
    shell/terminal tool before any late marker can be produced. E-18 cancels
    during that blocking window.
    """

    if not isinstance(params, dict):
        raise assertions.AssertionError(
            f"send_provider_hold_prompt requires a mapping: {params!r}"
        )
    ok_marker = str(params.get("ok_marker") or params.get("marker") or "").strip()
    late_marker = str(params.get("late_marker") or "").strip()
    if not ok_marker:
        raise assertions.AssertionError("send_provider_hold_prompt requires ok_marker")
    if not late_marker:
        raise assertions.AssertionError("send_provider_hold_prompt requires late_marker")
    hold_seconds = int(params.get("hold_seconds") or DEFAULT_PROVIDER_HOLD_SECONDS)
    if hold_seconds <= 0:
        raise assertions.AssertionError(
            f"send_provider_hold_prompt hold_seconds must be positive: {hold_seconds}"
        )

    return (
        f"E2E {scenario_id} stop-mid-turn cancellation fixture.\n\n"
        "Follow these steps exactly:\n"
        f"1. First, emit assistant text containing exactly one line: {ok_marker}\n"
        "2. Immediately after that line, use your normal shell/terminal command tool to run:\n"
        f"   python3 -c \"import time; time.sleep({hold_seconds})\"\n"
        f"3. Do not write, echo, quote, or mention {late_marker} before the command returns.\n"
        f"4. Only if the turn is still running after the command returns, send exactly: {late_marker}\n\n"
        "The harness will cancel this turn while the command is sleeping. If cancellation arrives, stop without sending the late marker."
    )


def provider_inflight_state_path(
    *, runtime_root: str | Path, provider: str, channel_id: str
) -> Path:
    return Path(runtime_root) / "discord_inflight" / provider / f"{channel_id}.json"


def validate_provider_hold_runtime_root(runtime_root: str | Path) -> Path:
    root = Path(runtime_root)
    if not root.is_dir():
        raise assertions.AssertionError(
            f"queue_runtime_root does not exist or is not a directory: {root}"
        )
    known_runtime_children = ("discord_inflight", "sessions", "dcserver.lock")
    if not any((root / child).exists() for child in known_runtime_children):
        raise assertions.AssertionError(
            "queue_runtime_root does not look like an AgentDesk runtime root: "
            f"{root} (expected one of {', '.join(known_runtime_children)})"
        )
    return root


def _parse_discord_turn_id(turn_id: str) -> dict[str, str] | None:
    parts = turn_id.split(":")
    if len(parts) != 3 or parts[0] != "discord":
        return None
    channel_id, user_msg_id = parts[1], parts[2]
    if not channel_id.isdigit() or not user_msg_id.isdigit():
        return None
    return {"turn_id": turn_id, "channel_id": channel_id, "user_msg_id": user_msg_id}


def turn_identity_from_send_response(
    response: dict[str, Any], *, channel_id: str
) -> dict[str, str]:
    """Extract the current turn identity from a prompt send response."""

    def _with_optional_fields(identity: dict[str, str]) -> dict[str, str]:
        for key in ("dispatch_id", "started_at", "born_generation"):
            value = str(response.get(key) or "").strip()
            if value:
                identity[key] = value
        return identity

    turn_id = str(response.get("turn_id") or "").strip()
    if turn_id:
        parsed = _parse_discord_turn_id(turn_id)
        if parsed is None:
            raise assertions.AssertionError(
                f"turn/start returned malformed turn_id: {turn_id!r}"
            )
        if parsed["channel_id"] != str(channel_id):
            raise assertions.AssertionError(
                "turn/start channel mismatch: "
                f"response={parsed['channel_id']} expected={channel_id}"
            )
        return _with_optional_fields(parsed)

    message_id = str(response.get("message_id") or response.get("id") or "").strip()
    if message_id.isdigit():
        return _with_optional_fields(
            {"channel_id": str(channel_id), "user_msg_id": message_id}
        )

    raise assertions.AssertionError(
        "prompt send response did not include turn_id, message_id, or id; "
        f"cannot bind provider hold witness to the current turn: {response!r}"
    )


def _state_identity_summary(state: dict[str, Any]) -> str:
    return (
        f"channel_id={state.get('channel_id')!r} "
        f"user_msg_id={state.get('user_msg_id')!r} "
        f"dispatch_id={state.get('dispatch_id')!r} "
        f"started_at={state.get('started_at')!r} "
        f"born_generation={state.get('born_generation')!r}"
    )


def _provider_hold_identity_mismatch(
    state: dict[str, Any], expected_identity: dict[str, str]
) -> str | None:
    expected_channel = str(expected_identity.get("channel_id") or "")
    expected_user_msg = str(expected_identity.get("user_msg_id") or "")
    if not expected_channel or not expected_user_msg:
        return "expected turn identity is missing channel_id or user_msg_id"

    actual_channel = str(state.get("channel_id") or "")
    actual_user_msg = str(state.get("user_msg_id") or "")
    if actual_channel != expected_channel:
        return f"channel_id {actual_channel!r} != expected {expected_channel!r}"
    if actual_user_msg != expected_user_msg:
        return f"user_msg_id {actual_user_msg!r} != expected {expected_user_msg!r}"

    expected_dispatch = str(expected_identity.get("dispatch_id") or "").strip()
    if expected_dispatch:
        actual_dispatch = str(state.get("dispatch_id") or "").strip()
        if actual_dispatch != expected_dispatch:
            return (
                f"dispatch_id {actual_dispatch!r} != expected {expected_dispatch!r}"
            )
    expected_started_at = str(expected_identity.get("started_at") or "").strip()
    if expected_started_at:
        actual_started_at = str(state.get("started_at") or "").strip()
        if actual_started_at != expected_started_at:
            return (
                f"started_at {actual_started_at!r} != expected {expected_started_at!r}"
            )
    expected_generation = str(expected_identity.get("born_generation") or "").strip()
    if expected_generation:
        actual_generation = str(state.get("born_generation") or "").strip()
        if actual_generation != expected_generation:
            return (
                f"born_generation {actual_generation!r} "
                f"!= expected {expected_generation!r}"
            )
    return None


def _provider_hold_state_summary(
    state: dict[str, Any], *, ok_marker: str, late_marker: str
) -> str:
    full_response = str(state.get("full_response") or "")
    return (
        f"{_state_identity_summary(state)} "
        f"full_response_len={len(full_response)} "
        f"ok_seen={ok_marker in full_response} "
        f"late_seen={late_marker in full_response} "
        f"any_tool_used={state.get('any_tool_used') is True} "
        f"has_post_tool_text={state.get('has_post_tool_text') is True} "
        f"terminal_delivery_committed={state.get('terminal_delivery_committed') is True}"
    )


def _provider_hold_observation(
    *,
    path: Path,
    expected_identity: dict[str, str],
    full_response: str,
    ok_marker: str,
    late_marker: str,
    any_tool_used: bool,
    has_post_tool_text: bool,
    terminal_delivery_committed: bool,
    classification: str,
) -> dict[str, Any]:
    return {
        "path": str(path),
        "turn_identity": dict(expected_identity),
        "classification": classification,
        "provider_hold_observed": classification == "provider_hold_observed",
        "full_response_len": len(full_response),
        "ok_marker": ok_marker,
        "ok_marker_seen": ok_marker in full_response,
        "late_marker": late_marker,
        "late_marker_seen": late_marker in full_response,
        "any_tool_used": any_tool_used,
        "has_post_tool_text": has_post_tool_text,
        "terminal_delivery_committed": terminal_delivery_committed,
    }


def wait_for_provider_hold_state(
    *,
    runtime_root: str | Path,
    provider: str,
    channel_id: str,
    expected_identity: dict[str, str],
    ok_marker: str,
    late_marker: str,
    timeout_s: float,
    poll_interval_s: float,
) -> dict[str, Any]:
    """Wait until the provider has emitted pre-tool OK text and entered a tool hold.

    E-18 must cancel while the provider is still active. Waiting for the OK
    marker on Discord is too late for TUI relay paths because pre-tool and
    post-tool assistant text may be delivered in one terminal replacement.
    The durable inflight row is the stable witness that OK was captured before
    the tool call and no post-tool text has been produced yet. The row must
    match the current prompt's turn identity so stale E-18 rows cannot satisfy
    or fail the current run. Codex TUI can also complete the turn before a
    durable tool hold exists; that is classified separately when it emitted OK
    and did not emit the late marker.
    """

    if timeout_s <= 0:
        raise assertions.AssertionError(
            f"wait_for_provider_hold_state timeout_s must be positive: {timeout_s}"
        )
    if poll_interval_s <= 0:
        raise assertions.AssertionError(
            "wait_for_provider_hold_state poll_interval_s must be positive: "
            f"{poll_interval_s}"
        )
    root = validate_provider_hold_runtime_root(runtime_root)
    path = provider_inflight_state_path(
        runtime_root=root,
        provider=provider,
        channel_id=channel_id,
    )
    deadline = time.monotonic() + timeout_s
    last_state = f"inflight state missing at {path}"
    last_current_turn_state: str | None = None
    while time.monotonic() < deadline:
        try:
            raw = path.read_text(encoding="utf-8")
        except FileNotFoundError:
            if last_current_turn_state is not None:
                raise assertions.AssertionError(
                    "provider hold state disappeared before cancel after "
                    "the current turn was observed: "
                    f"path={path} last_current_state={last_current_turn_state}"
                )
            last_state = f"inflight state missing at {path}"
        except OSError as error:
            last_state = f"inflight state unreadable at {path}: {error}"
        else:
            try:
                state = json.loads(raw)
            except json.JSONDecodeError as error:
                last_state = f"inflight state invalid JSON at {path}: {error}"
            else:
                if not isinstance(state, dict):
                    last_state = f"inflight state is not an object at {path}"
                else:
                    summary = _provider_hold_state_summary(
                        state,
                        ok_marker=ok_marker,
                        late_marker=late_marker,
                    )
                    identity_mismatch = _provider_hold_identity_mismatch(
                        state,
                        expected_identity,
                    )
                    if identity_mismatch:
                        last_state = f"identity_mismatch={identity_mismatch}; {summary}"
                        time.sleep(poll_interval_s)
                        continue
                    last_current_turn_state = summary
                    full_response = str(state.get("full_response") or "")
                    ok_seen = ok_marker in full_response
                    late_seen = late_marker in full_response
                    any_tool_used = state.get("any_tool_used") is True
                    has_post_tool_text = state.get("has_post_tool_text") is True
                    terminal_delivery_committed = (
                        state.get("terminal_delivery_committed") is True
                    )
                    if late_seen:
                        raise assertions.AssertionError(
                            "late marker appeared in provider response before "
                            f"the cancel step could observe a hold: {summary}"
                        )
                    if terminal_delivery_committed:
                        if ok_seen and not any_tool_used and not has_post_tool_text:
                            return _provider_hold_observation(
                                path=path,
                                expected_identity=expected_identity,
                                full_response=full_response,
                                ok_marker=ok_marker,
                                late_marker=late_marker,
                                any_tool_used=any_tool_used,
                                has_post_tool_text=has_post_tool_text,
                                terminal_delivery_committed=True,
                                classification="fast_terminal_completion_before_hold",
                            )
                        raise assertions.AssertionError(
                            "turn delivered before provider hold was observed: "
                            f"{summary}"
                        )
                    if (
                        ok_seen
                        and any_tool_used
                        and not has_post_tool_text
                    ):
                        # Both Claude and Codex relay parsers persist
                        # `any_tool_used` from provider tool_use frames. If a
                        # provider stops doing that, this current-turn witness
                        # times out instead of matching stale content.
                        return _provider_hold_observation(
                            path=path,
                            expected_identity=expected_identity,
                            full_response=full_response,
                            ok_marker=ok_marker,
                            late_marker=late_marker,
                            any_tool_used=True,
                            has_post_tool_text=has_post_tool_text,
                            terminal_delivery_committed=False,
                            classification="provider_hold_observed",
                        )
                    last_state = summary
        time.sleep(poll_interval_s)

    raise assertions.AssertionError(
        "timeout waiting for provider hold state before cancel: "
        f"path={path} last_state={last_state}"
    )


def _read_provider_inflight(path: Path) -> dict[str, Any] | None:
    """One inflight-row read; a torn write reads as absent and the next loop reads again."""
    try:
        row = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, json.JSONDecodeError, UnicodeDecodeError):
        return None
    return row if isinstance(row, dict) else None


def _target_mailbox(base_url: str, *, channel_id: str, provider: str) -> dict[str, Any]:
    detail = _read_health_detail(base_url)
    boxes = [
        box for box in detail.get("mailboxes") or []
        if isinstance(box, dict)
        and _mailbox_channel_id(box) == channel_id and _mailbox_provider(box) == provider
    ]
    if len(boxes) != 1:
        raise HarnessEvidenceError(
            f"local control needs exactly one {provider}:{channel_id} mailbox; got {len(boxes)}"
        )
    return boxes[0]


def local_control_then_prompt(
    params: dict[str, Any],
    *,
    client: Any,
    channel_id: str,
    cell: str,
    runtime_root: str | Path,
    mark_sent: Callable[[], None],
    evidence: dict[str, Any],
) -> dict[str, Any]:
    """Send a local control, then a prompt, reading the inflight row once per loop between blocking requests.
    These are samples, not proof: a turn that opens and closes within one blocking request is not seen."""
    provider = cell_provider(cell)
    path = provider_inflight_state_path(runtime_root=runtime_root, provider=provider, channel_id=channel_id)
    loop_s = float(params.get("poll_interval_s", 0.1))
    control, notice = str(params["control"]), str(params["notice"])
    last_read = [time.monotonic()]

    def inflight() -> dict[str, Any] | None:
        row, now = _read_provider_inflight(path), time.monotonic()
        evidence["max_read_gap_s"] = round(max(evidence.get("max_read_gap_s", 0.0), now - last_read[0]), 3)
        last_read[0] = now
        return row

    def send(text: str) -> str:
        mark_sent()
        response = client.send(channel_id, text)
        return turn_identity_from_send_response(response, channel_id=channel_id)["user_msg_id"]

    def mailbox() -> dict[str, Any]:
        return _target_mailbox(client.base_url, channel_id=channel_id, provider=provider)

    def turn_witnesses(box: dict[str, Any]) -> list[str]:
        # queue_depth is left out: an idle intake may pass through the mailbox queue briefly.
        return [r for r in _mailbox_busy_reasons(box) if "queue_depth" not in r]

    def queue_depth(box: dict[str, Any]) -> tuple[int, int]:
        return (_as_nonnegative_int(box.get("queue_depth")),
                _as_nonnegative_int(_relay_health(box).get("queue_depth")))

    control_id = send(control)
    evidence.update(control=control, control_message_id=control_id)
    deadline = time.monotonic() + float(params.get("notice_timeout_s", 60))
    quiet_until: float | None = None
    next_fetch = 0.0
    while quiet_until is None or time.monotonic() < quiet_until:
        if (row := inflight()) is not None:
            raise assertions.AssertionError(
                f"local control {control!r} ran with a provider turn active: {_state_identity_summary(row)}"
            )
        if reasons := turn_witnesses(mailbox()):
            raise assertions.AssertionError(f"local control {control!r} left the mailbox busy: {reasons}")
        if quiet_until is None and time.monotonic() >= next_fetch:
            next_fetch = time.monotonic() + 1.0
            if any(notice in (message.get("content") or "") and not assertions.is_our_send(message)
                   for message in client.fetch_messages(channel_id, after_id=control_id, limit=100)):
                quiet_until = time.monotonic() + float(params.get("quiet_s", 5))
            elif time.monotonic() >= deadline:
                raise assertions.AssertionError(f"local control notice {notice!r} not observed")
        time.sleep(loop_s)
    if reasons := turn_witnesses(box := mailbox()):
        raise assertions.AssertionError(f"local control {control!r} left the mailbox busy: {reasons}")
    if any(depth := queue_depth(box)):
        raise assertions.AssertionError(f"local control {control!r} is still queued: {depth}")

    prompt_id = send(str(params["prompt"]))
    evidence["prompt_message_id"] = prompt_id
    started = time.monotonic()
    deadline = started + float(params.get("admission_timeout_s", 30))
    while True:
        row, observed_at, box = inflight(), time.monotonic(), mailbox()
        if row is not None:
            if observed_at > deadline:
                raise assertions.AssertionError(f"prompt {prompt_id} not admitted within the admission bound")
            owner = str(row.get("user_msg_id") or "")
            if owner != prompt_id:
                raise assertions.AssertionError(
                    f"prompt {prompt_id} was not admitted first; inflight owner={owner} control={control_id}"
                )
            # Normal intake writes []; only an affirmative foreign id is merge evidence.
            if any(str(source) != prompt_id for source in row.get("source_message_ids") or []):
                raise assertions.AssertionError(f"prompt admitted with merged sources {row['source_message_ids']}")
            if any(depth := queue_depth(box)):
                raise assertions.AssertionError(f"queue not empty when admission was observed: {depth}")
            evidence.update(admission_latency_s=round(observed_at - started, 3), queue_depth_at_admission=0)
            return evidence
        active = box.get("active_user_message_id")
        if _truthy_identity(active) and str(active) != prompt_id:
            raise assertions.AssertionError(f"prompt {prompt_id} queued behind message {active}")
        if time.monotonic() >= deadline:
            raise assertions.AssertionError(f"prompt {prompt_id} not admitted within the admission bound")
        time.sleep(loop_s)


def scenario_teardown_marker(scenario_id: str, *, cell: str, run_id: str) -> str:
    return f"### E2E TEARDOWN {scenario_id} cell={cell} run={run_id}"


def send_teardown_marker(
    *,
    client: discord.DiscordClient,
    channel_id: str,
    scenario_id: str,
    cell: str,
    run_id: str,
) -> dict[str, Any]:
    return client.send_control(
        channel_id,
        scenario_teardown_marker(scenario_id, cell=cell, run_id=run_id),
    )


def _read_api_json(base_url: str, path: str, *, timeout: float = 5.0) -> tuple[int, Any]:
    url = f"{base_url.rstrip('/')}{path}"
    request = urllib.request.Request(
        url,
        method="GET",
        headers=http_auth.request_headers(base_url, {"Connection": "close"}),
    )
    try:
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                raw = response.read().decode("utf-8", "replace")
                status = int(getattr(response, "status", 200))
        except urllib.error.HTTPError as error:
            raw = error.read().decode("utf-8", "replace")
            status = int(error.code)
    except (OSError, http.client.HTTPException) as error:
        raise HarnessEvidenceError(f"unable to read {path}: {type(error).__name__}: {error}") from error
    if not raw.strip():
        raise HarnessEvidenceError(f"{path} returned empty HTTP {status} body")
    try:
        payload = json.loads(raw)
    except json.JSONDecodeError as error:
        raise HarnessEvidenceError(
            f"{path} returned non-JSON HTTP {status}: {raw[:240]!r}"
        ) from error
    # These health routes use 503 for readable degradation; their existing
    # consumers must still evaluate busy/counter/recovery predicates.
    readable_health_503 = (
        status == 503 and isinstance(payload, dict)
        and isinstance(payload.get("status"), str)
        and payload.get("status") in {"healthy", "degraded", "unhealthy"}
        and all(type(payload.get(key)) is bool for key in ("ok", "fully_recovered"))
        and (path == "/api/health" or (path == "/api/health/detail"
             and isinstance(payload.get("mailboxes"), list)
             and all(isinstance(row, dict) for row in payload["mailboxes"])
             and all(type(payload.get(key)) is int for key in ("global_active", "global_finalizing"))))
    )
    if not 200 <= status < 300 and not readable_health_503:
        raise HarnessEvidenceError(f"{path} unavailable HTTP {status}: {raw[:240]!r}")
    return status, payload


def _payload_summary(payload: Any, *, max_chars: int = 500) -> str:
    try:
        text = json.dumps(payload, ensure_ascii=False, sort_keys=True)
    except TypeError:
        text = repr(payload)
    if len(text) > max_chars:
        return f"{text[:max_chars]}..."
    return text


def _read_health_detail(base_url: str, *, timeout: float = 5.0) -> dict[str, Any]:
    status, payload = _read_api_json(base_url, "/api/health/detail", timeout=timeout)
    if not isinstance(payload, dict):
        raise assertions.AssertionError(
            f"/api/health/detail returned non-object HTTP {status}: {payload!r}"
        )
    if status in {401, 403}:
        raise assertions.AssertionError(
            f"/api/health/detail unavailable HTTP {status}: {payload}"
        )
    if "mailboxes" not in payload:
        raise assertions.AssertionError(
            "/api/health/detail missing mailboxes "
            f"(HTTP {status}, payload={_payload_summary(payload)})"
        )
    return payload


def _health_reason_allowed(reason: str, allowed: tuple[str, ...]) -> bool:
    return health_readiness.reason_allowed(reason, allowed)


def _health_ready_violations(
    payload: dict[str, Any],
    *,
    allowed_statuses: tuple[str, ...] = ("healthy",),
    allowed_degraded_reasons: tuple[str, ...] = (),
    target_channel: str | None = None,
) -> list[str]:
    return health_readiness.ready_violations(payload, allowed_statuses=allowed_statuses,
        allowed_degraded_reasons=allowed_degraded_reasons, target_channel=target_channel)


def _health_summary(
    *,
    http_status: int | None,
    payload: dict[str, Any] | None,
    violations: list[str] | None = None,
    last_error: str | None = None,
) -> str:
    if payload is None:
        suffix = f" error={last_error}" if last_error else ""
        return f"http={http_status or '<none>'} payload=<unavailable>{suffix}"
    fields = {
        "http": http_status,
        "status": payload.get("status"),
        "ok": payload.get("ok"),
        "fully_recovered": payload.get("fully_recovered"),
        "degraded": payload.get("degraded"),
        "degraded_reasons": payload.get("degraded_reasons"),
        "violations": violations or [],
    }
    if last_error:
        fields["last_error"] = last_error
    return json.dumps(fields, ensure_ascii=False, sort_keys=True)


def _as_string_tuple(value: Any, *, default: tuple[str, ...] = ()) -> tuple[str, ...]:
    if value is None:
        return default
    if isinstance(value, str):
        return (value,)
    if isinstance(value, list):
        return tuple(str(item) for item in value)
    return (str(value),)


def _reason_matches(pattern: str, reason: str) -> bool:
    if pattern.endswith("*"):
        return reason.startswith(pattern[:-1])
    return pattern == reason or pattern in reason


def _as_counter_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return int(value)
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        try:
            return int(value)
        except ValueError:
            return None
    return None


def _counter_from_payloads(
    name: str, payloads: list[dict[str, Any]]
) -> tuple[int | None, str | None]:
    for payload in payloads:
        if name in payload:
            return _as_counter_int(payload.get(name)), name
    return None, None


def assert_health(
    base_url: str,
    params: dict[str, Any] | None = None,
    *,
    channel_id: str | None = None,
    cell: str | None = None,
) -> dict[str, Any]:
    """Health probe; zero global bounds require the resolved target to be idle."""

    options = params or {}
    timeout_s = float(options.get("timeout_s") or 0)
    poll_interval_s = float(options.get("poll_interval_s", 1.0))
    attempts = 0
    max_attempts = (
        max(1, int(timeout_s / max(poll_interval_s, 0.1)) + 2)
        if timeout_s > 0
        else 1
    )
    deadline = time.monotonic() + max(timeout_s, 0.0)
    last_error: assertions.AssertionError | None = None
    while attempts < max_attempts:
        attempts += 1
        try:
            return _assert_health_once(base_url, options, channel_id=channel_id, cell=cell)
        except assertions.AssertionError as error:
            last_error = error
            if timeout_s <= 0 or time.monotonic() >= deadline:
                raise
            time.sleep(poll_interval_s)

    if last_error is not None:
        if not isinstance(last_error, HarnessEvidenceError):
            last_error.args = (f"assert_health did not pass within {timeout_s}s: {last_error}",)
        raise last_error
    raise HarnessEvidenceError("assert_health failed without a captured observation")


def _assert_health_once(
    base_url: str,
    options: dict[str, Any],
    *,
    channel_id: str | None = None,
    cell: str | None = None,
) -> dict[str, Any]:
    """Single health probe attempt for assert_health polling."""

    status_code, health, from_detail = health_readiness.read_health(
        _read_api_json, base_url, _as_string_tuple(options.get("allowed_degraded_reasons")))
    if not isinstance(health, dict):
        raise assertions.AssertionError(
            f"assert_health /api/health returned non-object HTTP {status_code}: "
            f"{health!r}"
        )

    required_statuses = _as_string_tuple(
        options.get("require_status") or options.get("allowed_statuses"),
        default=("healthy",),
    )
    forbidden_reasons = _as_string_tuple(options.get("forbid_degraded_reasons"))
    degraded_reasons = health.get("degraded_reasons") or []
    if not isinstance(degraded_reasons, list):
        degraded_reasons = [degraded_reasons]
    if "allowed_degraded_reasons" in options:
        allowed_degraded_reasons = _as_string_tuple(options.get("allowed_degraded_reasons"))
    elif forbidden_reasons and {s.lower() for s in required_statuses} != {"healthy"}:
        allowed_degraded_reasons = tuple(str(reason) for reason in degraded_reasons
                                        if not health_readiness.unknown_family(reason))
    else:
        allowed_degraded_reasons = ()
    violations = _health_ready_violations(
        health,
        allowed_statuses=required_statuses,
        allowed_degraded_reasons=allowed_degraded_reasons,
        target_channel=channel_id,
    )

    blocked_reasons = [
        str(reason)
        for reason in degraded_reasons
        if any(_reason_matches(pattern, str(reason)) for pattern in forbidden_reasons)
    ]
    if blocked_reasons:
        violations.append(f"forbidden_degraded_reasons={blocked_reasons}")

    counter_payloads = [health]
    needs_detail = any(
        key in options for key in ("global_active_max", "global_finalizing_max")
    )
    detail: dict[str, Any] | None = health if from_detail else None
    target_idle = None
    if needs_detail:
        detail = detail if detail is not None else _read_health_detail(base_url)
        counter_payloads.insert(0, detail)
        if any(
            type(options[key]) is int and options[key] == 0
            for key in ("global_active_max", "global_finalizing_max") if key in options
        ):
            target_idle = _assert_health_target_idle(detail, channel_id=channel_id, cell=cell)

    counter_values: dict[str, int] = {}
    for counter_name, option_name in (
        ("global_active", "global_active_max"),
        ("global_finalizing", "global_finalizing_max"),
    ):
        if option_name not in options:
            continue
        actual, source_key = _counter_from_payloads(counter_name, counter_payloads)
        if source_key is None:
            violations.append(f"{counter_name}=<missing>")
            continue
        if actual is None:
            violations.append(f"{source_key}=<invalid>")
            continue
        counter_values[counter_name] = actual
        if actual < 0:
            violations.append(f"{source_key}={actual} < 0")
        maximum = int(options[option_name])
        target_zero = type(options[option_name]) is int and options[option_name] == 0
        if not target_zero and actual > maximum:
            violations.append(f"{source_key}={actual} > {maximum}")

    if status_code < 200 or status_code >= 300:
        violations.append(f"http={status_code}")
    if violations:
        summary_payload = dict(health)
        if detail is not None:
            summary_payload["detail_counters"] = {
                "global_active": detail.get("global_active"),
                "global_finalizing": detail.get("global_finalizing"),
            }
        raise assertions.AssertionError(
            "assert_health failed: "
            f"{_health_summary(http_status=status_code, payload=summary_payload, violations=violations)}"
        )

    return {
        "http": status_code,
        "status": health.get("status"),
        "degraded_reasons": degraded_reasons,
        **counter_values,
        **({"target_mailbox_idle": target_idle} if target_idle is not None else {}),
    }


def _health_target_mailbox(
    detail: dict[str, Any], *, channel_id: str | None, cell: str | None
) -> dict[str, Any]:
    """The one detail-health mailbox of this cell's provider on `channel_id`; zero or several fail."""
    if (
        not isinstance(channel_id, str) or not channel_id.isdecimal()
        or not channel_id.isascii() or int(channel_id) <= 0
        or cell not in SUPPORTED_CELLS
    ):
        raise assertions.AssertionError("assert_health requires a resolved channel_id and cell")
    provider = cell_provider(cell)
    mailboxes = detail.get("mailboxes")
    if not isinstance(mailboxes, list) or any(not isinstance(box, dict) for box in mailboxes):
        raise assertions.AssertionError("assert_health target mailboxes must be a list of objects")
    targets = [
        box for box in mailboxes
        if _mailbox_channel_id(box) == channel_id and _mailbox_provider(box) == provider
    ]
    if len(targets) != 1:
        raise assertions.AssertionError(
            f"assert_health requires exactly one target mailbox for {provider}:{channel_id}; "
            f"got {len(targets)}"
        )
    return targets[0]


def _assert_health_target_idle(
    detail: dict[str, Any], *, channel_id: str | None, cell: str | None
) -> dict[str, Any]:
    """Validate existing busy witnesses, without inferring a target finalizer count."""
    mailbox = _health_target_mailbox(detail, channel_id=channel_id, cell=cell)
    provider = cell_provider(cell)
    relay = mailbox.get("relay_health")
    if not isinstance(relay, dict):
        raise assertions.AssertionError("assert_health target relay_health must be an object")
    if (
        type(relay.get("provider")) is not str or relay["provider"] != provider
        or type(relay.get("channel_id")) is not int
        or relay["channel_id"] != int(channel_id)
    ):
        raise assertions.AssertionError("assert_health target relay identity missing/invalid/mismatched")
    for payload, bool_fields, identity_fields, text_fields in (
        (mailbox, ("has_cancel_token", "inflight_state_present", "recovery_started",
                   "active_dispatch_present"),
         ("active_user_message_id",), ("agent_turn_status", "relay_stall_state")),
        (relay, ("bridge_inflight_present", "mailbox_has_cancel_token", "pending_thread_proof",
                 "stale_thread_proof", "desynced"),
         ("mailbox_active_user_msg_id", "pending_discord_callback_msg_id"), ("active_turn",)),
    ):
        invalid = [key for key in bool_fields if type(payload.get(key)) is not bool]
        invalid += [
            key for key in identity_fields if key not in payload or not (
                payload[key] is None or (type(payload[key]) is int and payload[key] >= 0)
            )
        ]
        invalid += [
            key for key in text_fields
            if not isinstance(payload.get(key), str) or not payload[key]
        ]
        if type(payload.get("queue_depth")) is not int or payload["queue_depth"] < 0:
            invalid.append("queue_depth")
        if invalid:
            raise assertions.AssertionError(f"assert_health target missing/invalid witnesses: {invalid}")
    reasons = _mailbox_busy_reasons(mailbox)
    if reasons:
        raise assertions.AssertionError(f"assert_health target {provider}:{channel_id} busy: {reasons}")
    return {
        "channel_id": channel_id, "provider": provider, "mailboxes_seen": 1,
        "status": "idle", "mailbox_idle_evidence": _mailbox_idle_evidence(mailbox),
    }


def _assert_target_turn_active(
    detail: dict[str, Any], *, channel_id: str | None, cell: str | None, allowed_ids: set[str]
) -> dict[str, Any]:
    """The target mailbox is still busy on a turn opened by one of this run's Discord sends."""
    mailbox = _health_target_mailbox(detail, channel_id=channel_id, cell=cell)
    reasons = _mailbox_busy_reasons(mailbox)
    active = mailbox.get("active_user_message_id")
    if not reasons:
        raise assertions.AssertionError(
            f"assert_turn_active: target {cell}:{channel_id} is idle; the held turn already ended")
    if active is None or str(active) not in allowed_ids:
        raise assertions.AssertionError(
            f"assert_turn_active: active_user_message_id={active!r} is not one of {sorted(allowed_ids)}; "
            f"busy={reasons}")
    return {"channel_id": channel_id, "active_user_message_id": str(active), "busy": reasons}


def _as_nonnegative_int(value: Any) -> int:
    if isinstance(value, bool):
        return int(value)
    if isinstance(value, int):
        return max(value, 0)
    if isinstance(value, str) and value.isdigit():
        return int(value)
    return 0


def _truthy_identity(value: Any) -> bool:
    if value is None or value is False:
        return False
    if isinstance(value, (int, float)) and value == 0:
        return False
    if isinstance(value, str) and value.strip() in {"", "0", "none", "null"}:
        return False
    return True


def _mailbox_channel_id(mailbox: dict[str, Any]) -> str:
    value = mailbox.get("channel_id") or mailbox.get("channelId")
    return str(value or "")


def _mailbox_provider(mailbox: dict[str, Any]) -> str:
    return str(mailbox.get("provider") or mailbox.get("session_provider") or "").lower()


def _relay_health(mailbox: dict[str, Any]) -> dict[str, Any]:
    relay = mailbox.get("relay_health")
    return relay if isinstance(relay, dict) else {}


def _mailbox_busy_reasons(mailbox: dict[str, Any]) -> list[str]:
    reasons: list[str] = []
    relay = _relay_health(mailbox)

    status = str(mailbox.get("agent_turn_status") or "").lower()
    if status not in IDLE_MAILBOX_STATUSES:
        reasons.append(f"agent_turn_status={status}")
    if mailbox.get("has_cancel_token") is True:
        reasons.append("has_cancel_token=true")
    if mailbox.get("inflight_state_present") is True:
        reasons.append("inflight_state_present=true")
    if _as_nonnegative_int(mailbox.get("queue_depth")) > 0:
        reasons.append(f"queue_depth={mailbox.get('queue_depth')}")
    if mailbox.get("recovery_started") is True:
        reasons.append("recovery_started=true")
    if mailbox.get("active_dispatch_present") is True:
        reasons.append("active_dispatch_present=true")
    if _truthy_identity(mailbox.get("active_user_message_id")):
        reasons.append(f"active_user_message_id={mailbox.get('active_user_message_id')}")

    relay_active_turn = str(relay.get("active_turn") or "").lower()
    if relay_active_turn not in {"", "none"}:
        reasons.append(f"relay_health.active_turn={relay_active_turn}")
    if relay.get("bridge_inflight_present") is True:
        reasons.append("relay_health.bridge_inflight_present=true")
    if relay.get("mailbox_has_cancel_token") is True:
        reasons.append("relay_health.mailbox_has_cancel_token=true")
    if _truthy_identity(relay.get("mailbox_active_user_msg_id")):
        reasons.append(
            f"relay_health.mailbox_active_user_msg_id={relay.get('mailbox_active_user_msg_id')}"
        )
    if _as_nonnegative_int(relay.get("queue_depth")) > 0:
        reasons.append(f"relay_health.queue_depth={relay.get('queue_depth')}")
    if _truthy_identity(relay.get("pending_discord_callback_msg_id")):
        reasons.append(
            "relay_health.pending_discord_callback_msg_id="
            f"{relay.get('pending_discord_callback_msg_id')}"
        )
    if relay.get("pending_thread_proof") is True:
        reasons.append("relay_health.pending_thread_proof=true")
    if relay.get("stale_thread_proof") is True:
        reasons.append("relay_health.stale_thread_proof=true")
    if relay.get("desynced") is True:
        reasons.append("relay_health.desynced=true")

    stall_state = str(mailbox.get("relay_stall_state") or "").lower()
    if stall_state not in IDLE_RELAY_STALL_STATES:
        reasons.append(f"relay_stall_state={stall_state}")
    return reasons


def durable_probe_safety_gate(
    *, base_url: str, cell: str, channel_id: str, runtime_root: Path, lease_run_id: str
) -> dict[str, Any]:
    reasons: list[str] = []
    try:
        status, health = _read_api_json(base_url, "/api/health", timeout=5)
        detail = _read_health_detail(base_url, timeout=5)
        sessions_status, sessions_payload = _read_api_json(
            base_url, "/api/sessions", timeout=5
        )
        queue_reasons = _runtime_queue_violations(
            runtime_root=runtime_root, provider=cell_provider(cell), channel_id=str(channel_id)
        )
    except Exception as error:  # noqa: BLE001 - unreadable safety state forbids injection
        source = "safety" if isinstance(error, assertions.AssertionError) and not isinstance(error, HarnessEvidenceError) else "harness"
        reason = f"safety state refused: {type(error).__name__}: {error}"
        return {
            "status": "unevaluable",
            "dirty_active_residue": True,
            "reasons": [reason],
            "failure_attribution": _failure_attribution(source, reason),
        }
    if status >= 400 or not isinstance(health, dict) or health.get("cluster_standby") is not False:
        reasons.append("cluster_standby is true or unreadable")
    mailboxes = detail.get("mailboxes")
    provider = cell_provider(cell)
    targets = [
        box for box in mailboxes if isinstance(box, dict)
        and _mailbox_channel_id(box) == str(channel_id)
        and _mailbox_provider(box) == provider
    ] if isinstance(mailboxes, list) else []
    if not targets:
        reasons.append("target mailbox unavailable")
    for mailbox in targets:
        reasons.extend(_mailbox_busy_reasons(mailbox))
    sessions = (
        sessions_payload.get("sessions")
        if isinstance(sessions_payload, dict)
        else sessions_payload
    )
    if sessions_status >= 400 or not isinstance(sessions, list):
        reasons.append("target sessions unavailable")
    else:
        workspace = cell_workspace_substring(cell)
        for session in sessions:
            if not isinstance(session, dict):
                continue
            state = str(session.get("status") or "").lower()
            session_channel = str(
                session.get("channel_id") or session.get("channelId") or ""
            )
            session_key = str(session.get("session_key") or "")
            if state in {"turn_active", "turn_busy", "active"} and (
                session_channel == str(channel_id) or workspace in session_key
            ):
                reasons.append(f"active target session={session_key or session_channel}")
    reasons.extend(queue_reasons)
    held = lease._read_lease(lease.lease_path_for(cell))  # noqa: SLF001
    if not held or held.get("run_id") != lease_run_id:
        reasons.append("E2E cell lease is not held by this probe")
    if reasons:
        return {"status": "unevaluable", "dirty_active_residue": True, "reasons": reasons,
                "failure_attribution": _failure_attribution("safety", "; ".join(reasons))}
    return {"status": "idle", "dirty_active_residue": False}


def _mailbox_idle_evidence(mailbox: dict[str, Any]) -> dict[str, Any]:
    """Capture the /api/health/detail idle fields a regression like #2935 watches.

    Returned verbatim into ``post_scenario_idle`` so a scenario report carries the
    explicit proof that the tested mailbox released — agent_turn_status idle,
    queue_depth 0, no cancel token, no inflight state, no active user message, and
    no stale queued placeholder / pending discord callback — instead of only the
    derived ``status: idle`` verdict.
    """

    relay = _relay_health(mailbox)
    return {
        "agent_turn_status": mailbox.get("agent_turn_status"),
        "queue_depth": mailbox.get("queue_depth"),
        "has_cancel_token": mailbox.get("has_cancel_token"),
        "inflight_state_present": mailbox.get("inflight_state_present"),
        "active_user_message_id": mailbox.get("active_user_message_id"),
        "active_dispatch_present": mailbox.get("active_dispatch_present"),
        "relay_stall_state": mailbox.get("relay_stall_state"),
        "relay_health": {
            "active_turn": relay.get("active_turn"),
            "queue_depth": relay.get("queue_depth"),
            "mailbox_has_cancel_token": relay.get("mailbox_has_cancel_token"),
            "pending_discord_callback_msg_id": relay.get(
                "pending_discord_callback_msg_id"
            ),
            "bridge_inflight_present": relay.get("bridge_inflight_present"),
        },
    }


# Retained ownership and bind closure mirror SnapshotRead::v2_holds_input.
# Unsettled drop receipts still need their owner even when every retained notice was enqueued.
QUEUE_V2_KEYS = frozenset({
    "version", "items", "head_injection", "retained_inputs", "terminal_identities", "namespace",
    "admission_receipts", "admission_sequence", "admission_binds", "owed_drop_receipts",
    "refused_inputs", "refused_fronts",
})


def _owed_to_owner(entry: Any) -> bool:
    """An enqueued notice ends ownership for retry-required known/opaque unsent, disposition-free
    unconfirmed, or cleared disposition-free unconfirmed evidence; other inputs remain owed."""
    notice = entry.get("notice") if isinstance(entry, dict) else None
    return not (isinstance(notice, dict) and set(notice) == {"kind", "enqueued"} and notice["enqueued"] is True
                and ((entry.get("disposition"), notice["kind"]) in (
                    ("known_not_sent", "retained_retry_required"),
                    ("opaque_unsent", "retained_retry_required"), (None, "unconfirmed"))
                     or (entry.get("disposition") is None and notice["kind"] == "cleared"
                         and entry.get("reason") == {"kind": "unconfirmed"})))


def _queue_v2_waiting(payload: Any) -> bool | None:
    """Whether a V2 queue snapshot holds a waiting input; None when the payload is not one."""
    if (not isinstance(payload, dict) or type(payload.get("version")) is not int or payload["version"] != 2
            or not set(payload) <= QUEUE_V2_KEYS
            or not isinstance(payload.get("items"), list) or not isinstance(payload.get("retained_inputs"), list)
            or not isinstance(payload.get("terminal_identities"), list)
            or not isinstance(payload.get("owed_drop_receipts", []), list)
            or not all(isinstance(payload.get(key, []), list) for key in ("refused_inputs", "refused_fronts"))
            or "head_injection" not in payload or not isinstance(payload["head_injection"], (dict, type(None)))):
        return None
    binds = payload.get("admission_binds", [])
    if not isinstance(binds, list) or not all(isinstance(b, dict) and isinstance(b.get("at"), dict) for b in binds):
        return None
    return bool(payload["items"] or payload.get("owed_drop_receipts")
                or any(_owed_to_owner(entry) for entry in payload["retained_inputs"])
                or payload["head_injection"] is not None
                or not all(_refusal_told(key, entry) for key in ("refused_inputs", "refused_fronts") for entry in payload.get(key, []))
                or any(b["at"].get("kind") not in ("settled", "queued") and not _bind_closed_by_retained(b, payload["retained_inputs"])
                       for b in binds))


def _refusal_told(key: str, entry: Any) -> bool:
    """A refused input whose notice went out stays only as history (runtime `owes_input`); a record the
    runtime could not decode (`RefusedInput`, `RefusedFront`) is not one."""
    def shaped(value: Any, **fields: Any) -> bool:
        return isinstance(value, dict) and all(check(value.get(name)) for name, check in fields.items())

    def u64(value: Any) -> bool:
        return type(value) is int and 0 <= value < 2 ** 64

    def text(value: Any) -> bool:
        return type(value) is str

    def optional(value: Any) -> bool:
        return value is None or text(value)

    def many(check: Any, size: int | None = None) -> Any:
        return lambda value: type(value) is list and (size is None or len(value) == size) and all(map(check, value))

    def named(value: Any) -> bool:
        return shaped(value, primary=u64, queued_generation=u64,
                      sources=many(lambda source: shaped(source, message_id=u64, queued_generation=u64)))

    def origin(value: Any) -> bool:
        kind = value.get("kind") if isinstance(value, dict) else None
        if kind == "existing":
            return shaped(value, session_id=text, transcript=text, file=many(u64, 2), offset=u64)
        return kind == "pre_source" and shaped(
            value, expected_session_id=optional, expected_transcript=optional, binding_watermark=optional)

    def attempted(value: Any) -> bool:
        return shaped(value, nonce=text, provider=text, source=origin, target=lambda target: shaped(
            target, host=text, owner=text, root=text, execution_nonce=text))

    def refused(value: Any) -> bool:
        return (isinstance(value, dict) and named(value.get("identity"))
                and (key == "refused_fronts" or attempted(value.get("attempt"))))

    return (shaped(entry, input=refused, members=many(lambda member: shaped(member, identity=named, fingerprint=text)),
                   reason=text, refused_at_ms=u64, notice=lambda notice: shaped(notice, kind=text))
            and entry["notice"].get("enqueued") is True)


def _bind_closed_by_retained(bind: dict, retained: list) -> bool:
    """An unowed retained input closes the exact attempt bind of its stored identity or any member;
    an opaque bind closes through the never-attempted input its receipt names."""
    at = bind["at"]
    if at.get("kind") == "opaque":
        originals = [entry for entry in retained if _opaque_receipt_names(entry, bind.get("receipt"))]
        return len(originals) == 1 and _closed_unattempted_retention(originals[0])
    identity, attempt = at.get("identity"), at.get("attempt")
    if (at.get("kind") != "attempt" or not isinstance(identity, dict) or "primary" not in identity
            or not isinstance(attempt, dict) or not attempt.get("nonce")):
        return False
    return any(
        not _owed_to_owner(entry) and isinstance(entry.get("input"), dict)
        and entry["input"].get("attempt") == attempt
        and (entry["input"].get("identity") == identity or identity in _member_identities(entry["input"]))
        for entry in retained)


def _opaque_receipt_names(entry: Any, receipt: Any) -> bool:
    """Match the admission ticket's digest of the canonical original."""
    input_ = entry.get("input") if isinstance(entry, dict) else None
    if (not isinstance(input_, dict) or not isinstance(input_.get("original"), dict)
            or not isinstance(receipt, str) or not re.fullmatch(r"tk:[a-zA-Z0-9_-]{1,64}:[0-9a-f]{32}", receipt)):
        return False
    canonical = {k: v for k, v in input_["original"].items()
                 if k not in ("created_at_wall_time_ms", "channel_name", "queue_notice_claimed")}
    if isinstance(canonical.get("source_message_queued_generations"), list):
        canonical["source_message_queued_generations"] = [
            {k: v for k, v in s.items() if k != "enqueued_at_epoch_us"} if isinstance(s, dict) else s
            for s in canonical["source_message_queued_generations"]]
    encoded = json.dumps(canonical, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    return receipt.rsplit(":", 1)[-1] == hashlib.sha256(encoded).hexdigest()[:32]


def _closed_unattempted_retention(entry: dict) -> bool:
    input_, reason = entry["input"], entry.get("reason")
    identity = _item_identity(input_["original"])
    return (not _owed_to_owner(entry) and entry.get("disposition") == "known_not_sent"
            and isinstance(reason, dict) and reason.get("kind") == "rejected"
            and input_.get("phase") == "reserved" and identity is not None
            and input_.get("identity") == identity
            and all(input_.get(field) is None for field in (
                "attempt", "legacy_attempt", "payload", "confirmation_deadline_ms", "resolved_source")))


def _member_identities(input_: dict) -> list:
    """QueueIdentity::of for the original and every follower its one attempt carried."""
    payload = input_.get("payload")
    followers = payload.get("followers") if isinstance(payload, dict) else None
    members = [input_.get("original"), *(followers if isinstance(followers, list) else [])]
    return [_item_identity(member) for member in members]


def _item_identity(item: Any) -> dict | None:
    """A stored item's identity; None for generation 0, which the runtime fills per process."""
    if (not isinstance(item, dict) or type(item.get("message_id")) is not int
            or type(item.get("queued_generation")) is not int or item["queued_generation"] == 0):
        return None
    generation, owners = item["queued_generation"], {}
    for owner in item.get("source_message_queued_generations") or []:
        if isinstance(owner, dict) and owner.get("message_id") and owner["message_id"] not in owners:
            owners[owner["message_id"]] = owner.get("queued_generation") or generation
    ids = item.get("source_message_ids") or [item["message_id"]]
    return {"primary": item["message_id"], "queued_generation": generation,
            "sources": [{"message_id": i, "queued_generation": owners.get(i, generation)} for i in ids]}


def _runtime_payload_has_entries(payload: Any) -> bool:
    waiting = _queue_v2_waiting(payload)
    if waiting is not None:
        return waiting
    if payload in (None, False, "", [], {}):
        return False
    if isinstance(payload, list):
        return len(payload) > 0
    if isinstance(payload, dict):
        return any(_runtime_payload_has_entries(value) for value in payload.values())
    return True


def _runtime_queue_violations(
    *, runtime_root: Path, provider: str, channel_id: str
) -> list[str]:
    def optional_stat(path: Path):
        try:
            return path.stat()
        except OSError as error:
            if error.errno == errno.ENOENT:
                return None
            raise

    violations: list[str] = []
    try:
        for label, subdir in RUNTIME_QUEUE_DIRS:
            provider_dir = runtime_root / subdir / provider
            directory_stat = optional_stat(provider_dir)
            if directory_stat is None:
                continue
            if not stat.S_ISDIR(directory_stat.st_mode):
                raise HarnessEvidenceError(f"queue provider path is not a directory: {provider_dir}")
            for token_dir in provider_dir.iterdir():
                target = token_dir / f"{channel_id}.json"
                target_stat = optional_stat(target)
                if target_stat is None:
                    continue
                if not stat.S_ISREG(target_stat.st_mode):
                    raise HarnessEvidenceError(f"queue target is not a regular file: {target}")
                raw = target.read_text(encoding="utf-8").strip()
                payload = json.loads(raw) if raw else []
                if _runtime_payload_has_entries(payload):
                    violations.append(f"{label}:{target}: nonempty")
    except (OSError, ValueError) as error:
        raise HarnessEvidenceError(f"runtime queue unreadable: {error}") from error
    return violations


def _mailbox_label(mailbox: dict[str, Any]) -> str:
    return (
        f"{_mailbox_provider(mailbox) or '<provider?>'}:"
        f"{_mailbox_channel_id(mailbox) or '<channel?>'}"
    )


def assert_cell_idle(
    *,
    base_url: str,
    channel_id: str,
    cell: str,
    runtime_root: Path,
    timeout_s: float = 45.0,
    poll_interval_s: float = 2.0,
) -> dict[str, Any]:
    provider = cell_provider(cell)
    deadline = time.monotonic() + timeout_s
    last_violations: list[str] = []
    last_error: str | None = None
    last_mailbox_count = 0
    observation = "none"

    while time.monotonic() < deadline:
        try:
            detail = _read_health_detail(base_url)
            mailboxes = detail.get("mailboxes")
            if not isinstance(mailboxes, list):
                raise assertions.AssertionError(
                    "/api/health/detail mailboxes is not a list "
                    f"(payload={_payload_summary(detail)})"
                )
            last_error = None
        except Exception as error:  # noqa: BLE001 - poll through transient health errors
            observation = "readable" if isinstance(error, assertions.AssertionError) and not isinstance(error, HarnessEvidenceError) else "unreadable"
            last_error = f"{type(error).__name__}: {error}"
            time.sleep(poll_interval_s)
            continue

        target_mailboxes = [
            mailbox
            for mailbox in mailboxes
            if isinstance(mailbox, dict)
            and _mailbox_channel_id(mailbox) == str(channel_id)
            and _mailbox_provider(mailbox) == provider
        ]
        last_mailbox_count = len(target_mailboxes)
        last_violations = []
        if not target_mailboxes:
            last_violations.append(
                f"no matching mailbox for provider={provider} channel={channel_id}"
            )
        for mailbox in target_mailboxes:
            for reason in _mailbox_busy_reasons(mailbox):
                last_violations.append(f"{_mailbox_label(mailbox)} {reason}")
        try:
            last_violations.extend(
                _runtime_queue_violations(
                    runtime_root=runtime_root, provider=provider, channel_id=str(channel_id),
                )
            )
        except HarnessEvidenceError as error:
            observation, last_error = "unreadable", str(error)
            time.sleep(poll_interval_s)
            continue
        observation = "readable"

        if not last_violations:
            return {
                "channel_id": str(channel_id),
                "provider": provider,
                "mailboxes_seen": last_mailbox_count,
                "status": "idle",
                "queue_files_clear": True,
                "mailbox_idle_evidence": _mailbox_idle_evidence(target_mailboxes[0]),
            }
        time.sleep(poll_interval_s)

    error_type = assertions.AssertionError if observation == "readable" else HarnessEvidenceError
    raise error_type(
        f"post-scenario idle check failed for {cell} channel={channel_id}: "
        f"{last_violations}; mailboxes_seen={last_mailbox_count}; "
        f"last_error={last_error or '<none>'}"
    )


def _target_mailbox_idle_snapshot(
    *, base_url: str, channel_id: str, provider: str
) -> dict[str, Any] | None:
    try:
        detail = _read_health_detail(base_url)
    except Exception:  # noqa: BLE001 - marker wait should poll through transient health errors
        return None
    mailboxes = detail.get("mailboxes")
    if not isinstance(mailboxes, list):
        return None
    target_mailboxes = [
        mailbox
        for mailbox in mailboxes
        if isinstance(mailbox, dict)
        and _mailbox_channel_id(mailbox) == str(channel_id)
        and _mailbox_provider(mailbox) == provider
    ]
    if not target_mailboxes:
        return None
    violations: list[str] = []
    for mailbox in target_mailboxes:
        violations.extend(_mailbox_busy_reasons(mailbox))
    if violations:
        return None
    return {
        "provider": provider,
        "channel_id": str(channel_id),
        "mailboxes_seen": len(target_mailboxes),
        "global_active": detail.get("global_active"),
        "global_finalizing": detail.get("global_finalizing"),
        "global_queue_depth": detail.get("global_queue_depth")
        or detail.get("queue_depth"),
        "status": "idle",
    }


def _pane_tail_contains_prompt_draft(pane: str, prompt: str) -> bool:
    prompt = prompt.strip()
    if not prompt:
        return False
    for line in reversed(pane.splitlines()[-40:]):
        trimmed = line.strip().strip("\u00a0")
        if not trimmed.startswith("\u276f"):
            continue
        rest = trimmed[1:].strip().strip("\u00a0")
        if rest.lower().startswith("[user:"):
            continue
        if prompt in rest:
            return True
    return False


def _body_complete_head_for_tail(scenario: dict[str, Any], tail: str) -> str | None:
    for spec in scenario.get("assertions") or []:
        if not isinstance(spec, dict):
            continue
        params = spec.get("body_complete")
        if not isinstance(params, dict):
            continue
        if str(params.get("tail") or "") == tail:
            head = params.get("head")
            return str(head) if head is not None else None
    return None


def _expected_markers_for_wait(scenario: dict[str, Any], needle: str) -> list[str]:
    markers: list[str] = [needle]

    def add_marker(value: Any) -> None:
        if isinstance(value, str) and value and value not in markers:
            markers.append(value)

    for spec in scenario.get("assertions") or []:
        if not isinstance(spec, dict):
            continue
        add_marker(spec.get("text_present"))
        add_marker(spec.get("provider_text_present"))
        add_marker(spec.get("no_duplicate_marker"))
        ordered = spec.get("ordered_text_present")
        if isinstance(ordered, list):
            for item in ordered:
                add_marker(item)
        body = spec.get("body_complete")
        if isinstance(body, dict):
            add_marker(body.get("head"))
            add_marker(body.get("tail"))
    return markers[:12]


def _marker_presence(
    window: assertions.Window,
    markers: list[str],
) -> dict[str, dict[str, Any]]:
    presence: dict[str, dict[str, Any]] = {}
    for marker in markers:
        relay_hits = [
            str(message.get("id") or "")
            for message in window.messages
            if (body := assertions.relay_body(message)) is not None and marker in body
        ]
        raw_hits = [
            str(message.get("id") or "")
            for message in window.raw_messages
            if marker in (message.get("content") or "")
        ]
        presence[marker] = {
            "relay": bool(relay_hits),
            "relay_message_ids": relay_hits[:6],
            "raw": bool(raw_hits),
            "raw_message_ids": raw_hits[:6],
        }
    return presence


def _mailbox_debug_summary(mailbox: dict[str, Any]) -> dict[str, Any]:
    relay = _relay_health(mailbox)
    return {
        "provider": _mailbox_provider(mailbox),
        "channel_id": _mailbox_channel_id(mailbox),
        "busy_reasons": _mailbox_busy_reasons(mailbox),
        "agent_turn_status": mailbox.get("agent_turn_status"),
        "inflight_state_present": mailbox.get("inflight_state_present"),
        "active_user_message_id": mailbox.get("active_user_message_id"),
        "active_dispatch_present": mailbox.get("active_dispatch_present"),
        "queue_depth": mailbox.get("queue_depth"),
        "relay_stall_state": mailbox.get("relay_stall_state"),
        "relay_health": {
            "active_turn": relay.get("active_turn"),
            "bridge_inflight_present": relay.get("bridge_inflight_present"),
            "mailbox_active_user_msg_id": relay.get("mailbox_active_user_msg_id"),
            "pending_discord_callback_msg_id": relay.get(
                "pending_discord_callback_msg_id"
            ),
            "queue_depth": relay.get("queue_depth"),
            "desynced": relay.get("desynced"),
        },
    }


def _target_mailbox_debug_snapshot(
    *,
    base_url: str,
    channel_id: str,
    provider: str,
) -> dict[str, Any]:
    try:
        detail = _read_health_detail(base_url)
    except Exception as error:  # noqa: BLE001 - diagnostics must not mask failure
        return {"error": f"{type(error).__name__}: {error}"}
    mailboxes = detail.get("mailboxes")
    if not isinstance(mailboxes, list):
        return {
            "error": "mailboxes_not_list",
            "payload": _payload_summary(detail),
        }
    target = [
        mailbox
        for mailbox in mailboxes
        if isinstance(mailbox, dict)
        and _mailbox_channel_id(mailbox) == str(channel_id)
        and _mailbox_provider(mailbox) == provider
    ]
    return {
        "status": detail.get("status"),
        "ok": detail.get("ok"),
        "fully_recovered": detail.get("fully_recovered"),
        "global_active": detail.get("global_active"),
        "global_finalizing": detail.get("global_finalizing"),
        "global_queue_depth": detail.get("global_queue_depth")
        or detail.get("queue_depth"),
        "target_mailbox_count": len(target),
        "target_mailboxes": [_mailbox_debug_summary(mailbox) for mailbox in target],
        "target_writers": _target_writer_rows(detail, provider=provider, channel_id=channel_id),
    }


def _target_writer_rows(detail: dict[str, Any], *, provider: str, channel_id: str) -> list[dict[str, Any]] | None:
    """The target channel's tui_o writer readiness rows; None when health detail omits the list."""
    writers = detail.get("tui_o_writer_readiness")
    if not isinstance(writers, list):
        return None
    return [row for row in writers if isinstance(row, dict) and row.get("provider") == provider
            and str(row.get("channel_id")) == str(channel_id)]


def _collect_wait_timeout_diagnostics(
    *,
    base_url: str,
    channel_id: str,
    cell: str,
    scenario: dict[str, Any],
    thread_channel_id: str | None,
    after_id: str,
    wait_kind: str,
    needle: str,
    prompt: str | None,
    window: assertions.Window,
) -> dict[str, Any]:
    markers = _expected_markers_for_wait(scenario, needle)
    head = _body_complete_head_for_tail(scenario, needle)
    health = _target_mailbox_debug_snapshot(
        base_url=base_url,
        channel_id=channel_id,
        provider=cell_provider(cell),
    )
    tmux_snapshot: dict[str, Any] = {}
    prompt_draft_present: bool | None = None
    if cell_runtime(cell) == "tui":
        session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
        pane = tmux.capture_pane(session_name, -120)
        pane_tail = "\n".join(pane.splitlines()[-40:])
        prompt_draft_present = (
            _pane_tail_contains_prompt_draft(pane, prompt) if prompt else None
        )
        tmux_snapshot = {
            "session_name": session_name,
            "pane_tail": _truncate_text(pane_tail, max_chars=4000),
            "prompt_draft_present": prompt_draft_present,
            "diagnostic_prompt": _truncate_text(prompt or "", max_chars=700),
        }

    return {
        "wait_kind": wait_kind,
        "needle": needle,
        "after_id": after_id,
        "scenario_id": str(scenario.get("id") or ""),
        "cell": cell,
        "classification": wait_timeout.classify(
            window=window, needle=needle, after_id=after_id, head=head,
            prompt_draft_present=prompt_draft_present,
            health=health, provider=cell_provider(cell),
        ),
        "expected_marker": needle,
        "actual_markers": wait_timeout.marker_mismatches(window, needle, after_id, cell_provider(cell)),
        "relay_count": len(window.messages),
        "raw_count": len(window.raw_messages),
        "message_updates": len(window.message_updates),
        "body_complete_head_for_tail": head,
        "marker_presence": _marker_presence(window, markers),
        "recent_relay": [
            _message_debug_summary(message) for message in window.messages[-6:]
        ],
        "recent_raw": [
            _message_debug_summary(message) for message in window.raw_messages[-8:]
        ],
        "input_refusals": _input_refusals(window),
        "tmux": tmux_snapshot,
        "health": health,
    }


def _raise_if_tui_prompt_stuck_while_idle(
    *,
    base_url: str,
    channel_id: str,
    cell: str,
    prompt: str | None,
    thread_channel_id: str | None,
) -> None:
    if cell != "claude-tui" or not prompt:
        return
    idle = _target_mailbox_idle_snapshot(
        base_url=base_url,
        channel_id=channel_id,
        provider=cell_provider(cell),
    )
    if idle is None:
        return
    session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
    pane = tmux.capture_pane(session_name, -80)
    if not _pane_tail_contains_prompt_draft(pane, prompt):
        return
    pane_tail = "\n".join(pane.splitlines()[-24:])
    raise assertions.AssertionError(
        "Discord marker wait would stall: prompt remained in Claude TUI input "
        "buffer while mailbox was idle; "
        f"cell={cell}; channel_id={channel_id}; tmux_session={session_name}; "
        f"mailbox={idle}; prompt={prompt!r}; pane_tail={pane_tail!r}"
    )


def wait_for_discord_text_with_tui_idle_draft_guard(
    *,
    client: discord.DiscordClient,
    channel_id: str,
    cell: str,
    after_id: str,
    needle: str,
    prompt: str | None,
    thread_channel_id: str | None,
    timeout_s: float,
    debug_label: str,
    author_id: str | None = None,
) -> tuple[dict[str, Any] | None, list[dict[str, Any]]]:
    deadline = time.monotonic() + timeout_s
    guard_after_s = min(TUI_IDLE_DRAFT_GUARD_AFTER_S, max(timeout_s, 0.0))
    next_guard_at = time.monotonic() + max(guard_after_s, 0.0)
    observed: list[dict[str, Any]] = []
    observed_by_id: dict[str, dict[str, Any]] = {}
    predicate = lambda message: (  # noqa: E731
        (body := assertions.relay_body(message) if author_id is None
         else assertions.author_relay_body(message, author_id)) is not None and needle in body
    )
    retry = discord.TransportRetry()
    while time.monotonic() < deadline:
        messages = retry.fetch(lambda: client.fetch_messages(channel_id, after_id=after_id, limit=100))
        if messages is None:
            time.sleep(min(5.0, max(0.0, deadline - time.monotonic())))
            continue
        matched: dict[str, Any] | None = None
        for message in sorted(messages, key=lambda m: int(m.get("id", "0"))):
            mid = str(message.get("id") or "")
            previous = observed_by_id.get(mid)
            if mid and previous is not None and not discord._message_changed(previous, message):
                continue
            if mid:
                observed_by_id[mid] = message
            observed.append(message)
            if matched is None and predicate(message):
                matched = message
        # A duplicate later in this same page is evidence we already hold; returning on the
        # first match would discard it before the caller can record it (#5705 E36 P1).
        if matched is not None:
            return matched, observed

        now = time.monotonic()
        if now >= next_guard_at:
            _raise_if_tui_prompt_stuck_while_idle(
                base_url=client.base_url,
                channel_id=channel_id,
                cell=cell,
                prompt=prompt,
                thread_channel_id=thread_channel_id,
            )
            next_guard_at = now + max(TUI_IDLE_DRAFT_GUARD_POLL_S, 0.1)
        time.sleep(min(5.0, max(0.1, deadline - time.monotonic())))
    if os.environ.get("AGENTDESK_E2E_WAIT_DEBUG"):
        print(
            f"[wait_for_message] timeout label={debug_label!r} "
            f"after_id={after_id!r} observed_total={len(observed)}"
        )
    retry.raise_if_unobserved(observed)
    return None, observed


def run_scenario(
    scenario: dict[str, Any],
    *,
    args: argparse.Namespace,
    run_id: str,
    client: discord.DiscordClient,
    partial_result_sink: dict[str, Any] | None = None,
) -> dict[str, Any]:
    scenario = clear_fresh_session.plan(scenario, cell=args.cell)
    scenario = wait_timeout.expand_markers(scenario, run_id)
    scenario_id = str(scenario.get("id"))
    cell = args.cell
    declared_agent_mode = scenario_agent_mode(scenario)
    planned_agent_mode = infer_planned_agent_mode(
        scenario,
        declared=declared_agent_mode,
    )
    declared_coverage_class = scenario_coverage_class(scenario)
    planned_coverage_class = infer_planned_coverage_class(
        scenario,
        declared=declared_coverage_class,
    )
    initial_coverage_actual = _initial_coverage_class_actual(
        scenario,
        declared=declared_coverage_class,
        dry_run=bool(args.dry_run),
    )
    result: dict[str, Any] = {
        "id": scenario_id,
        "path": scenario.get("__path__"),
        "run_id": run_id,
        "cell": cell,
        "provider": cell_provider(cell),
        "runtime": cell_runtime(cell),
        "channel_id": args.channel_id,
        "status": "skipped",
        "reason": None,
        "started_at": dt.datetime.now().isoformat(timespec="seconds"),
        "assertions": [],
        "agent_mode": declared_agent_mode,
        "agent_mode_planned": planned_agent_mode,
        "agent_mode_actual": "none",
        "agent_mode_contract": _agent_mode_contract(
            declared=declared_agent_mode,
            actual="none",
            dry_run=bool(args.dry_run),
            real_provider_contacted=False,
        ),
        "coverage_class": declared_coverage_class,
        "coverage_class_planned": planned_coverage_class,
        "coverage_class_actual": initial_coverage_actual,
        "coverage_class_contract": _coverage_class_contract(
            declared=declared_coverage_class,
            actual=initial_coverage_actual,
            dry_run=bool(args.dry_run),
        ),
        "provider_identity": provider_identity(cell, args.channel_id),
        "real_provider_contacted": False,
        "failure_attribution": None,
    }
    if scenario_id in {"E-50", "E-51"}:
        result["track_marker_prompts"] = True
        result["marker_counts"] = dict.fromkeys(
            str(marker).replace("{run_id}", run_id) for marker in scenario.get("report_marker_counts") or []
        )
    partial_record_holder: dict[str, Any] = {}
    if partial_result_sink is not None:
        partial_result_sink["result"] = result

    if cell_runtime(cell) == "herdr":
        return herdr.run(sys.modules[__name__], scenario, args, client, run_id, result)

    target_channel_id = scenario_channel_id(scenario, args)
    if target_channel_id is None:
        result["reason"] = "requires --thread-channel-id or AGENTDESK_E2E_THREAD_CHANNEL_ID"
        result["failure_attribution"] = _failure_attribution(
            "config",
            str(result["reason"]),
        )
        if not args.dry_run:
            _apply_observed_required_agent_mode_gate(
                result,
                required=getattr(args, "required_agent_mode", None),
                declared=declared_agent_mode,
                scenario_id=scenario_id,
            )
            _apply_observed_required_coverage_class_gate(
                result,
                required=getattr(args, "required_coverage_class", None),
                declared=declared_coverage_class,
                scenario_id=scenario_id,
            )
        return result
    result["channel_id"] = target_channel_id
    result["provider_identity"] = provider_identity(cell, target_channel_id)

    if scenario.get("e36_normal_intake"):
        try:
            normal_intake_evidence.validate(scenario, args)
        except assertions.AssertionError as error:
            result.update(status="fail", reason=str(error), discord_prompt_records=[])
            result["failure_attribution"] = _failure_attribution("config", str(error))
            return result

    gate_violation = required_agent_mode_violation(
        declared=declared_agent_mode,
        required=getattr(args, "required_agent_mode", None),
        scenario_id=scenario_id,
    )
    if gate_violation:
        result["status"] = "fail"
        result["reason"] = gate_violation
        result["failure_attribution"] = _failure_attribution(
            "agent_mode_gate",
            gate_violation,
        )
        return result

    coverage_gate_violation = required_coverage_class_violation(
        declared=declared_coverage_class,
        required=getattr(args, "required_coverage_class", None),
        scenario_id=scenario_id,
    )
    if coverage_gate_violation:
        result["status"] = "fail"
        result["reason"] = coverage_gate_violation
        result["failure_attribution"] = _failure_attribution(
            "coverage_class_gate",
            coverage_gate_violation,
        )
        return result

    if scenario.get("skip_reason"):
        result["reason"] = str(scenario["skip_reason"])
        result["acceptance_criteria"] = scenario.get("acceptance_criteria")
        result["failure_attribution"] = _failure_attribution(
            "scenario_skip",
            str(result["reason"]),
        )
        if not args.dry_run:
            _apply_observed_required_agent_mode_gate(
                result,
                required=getattr(args, "required_agent_mode", None),
                declared=declared_agent_mode,
                scenario_id=scenario_id,
            )
            _apply_observed_required_coverage_class_gate(
                result,
                required=getattr(args, "required_coverage_class", None),
                declared=declared_coverage_class,
                scenario_id=scenario_id,
            )
        return result

    try:
        enabled_features = feature_accounting.scenario_features(scenario)
    except (OSError, ValueError) as error:
        result.update(status="fail", reason=str(error))
        result["failure_attribution"] = _failure_attribution("harness", str(error))
        return result
    scenario = {**scenario, "_enabled_features": enabled_features}
    required_features = {
        str(feature).strip()
        for feature in scenario.get("requires_features") or []
        if str(feature).strip()
    }
    missing_features = sorted(required_features - enabled_features)
    if missing_features:
        result["status"] = "skipped"
        result["reason"] = "explicitly disabled E2E features: " + ", ".join(missing_features)
        result.update(execution_status="dormant", dormant_reason=result["reason"],
                      required_features=sorted(required_features), disabled_features=missing_features)
        result["failure_attribution"] = _failure_attribution(
            "feature_gate",
            str(result["reason"]),
        )
        if not args.dry_run:
            _apply_observed_required_agent_mode_gate(result, required=getattr(args, "required_agent_mode", None),
                                                     declared=declared_agent_mode, scenario_id=scenario_id)
            _apply_observed_required_coverage_class_gate(result, required=getattr(args, "required_coverage_class", None),
                                                        declared=declared_coverage_class, scenario_id=scenario_id)
        return result

    destructive = is_destructive(scenario)
    if destructive and not (
        args.allow_destructive
        and os.environ.get("AGENTDESK_E2E_ALLOW_DESTRUCTIVE") == "1"
    ):
        result["status"] = "skipped"
        result["reason"] = (
            "destructive: requires --allow-destructive AND AGENTDESK_E2E_ALLOW_DESTRUCTIVE=1"
        )
        result["failure_attribution"] = _failure_attribution(
            "destructive_gate",
            str(result["reason"]),
        )
        if not args.dry_run:
            _apply_observed_required_agent_mode_gate(
                result,
                required=getattr(args, "required_agent_mode", None),
                declared=declared_agent_mode,
                scenario_id=scenario_id,
            )
            _apply_observed_required_coverage_class_gate(
                result,
                required=getattr(args, "required_coverage_class", None),
                declared=declared_coverage_class,
                scenario_id=scenario_id,
            )
        return result
    try:
        restart_guard.validate_binding(scenario, args)
        if not args.dry_run:
            scenario = resolve_live_scenario_policy(scenario, cell=cell)
    except ValueError as error:
        result.update(status="fail", reason=str(error))
        result["failure_attribution"] = _failure_attribution("config", str(error))
        return result

    durable_probe = bool(scenario.get("durable_delivery_probe"))
    if durable_probe and not args.dry_run:
        safety = durable_probe_safety_gate(
            base_url=args.base_url,
            cell=cell,
            channel_id=target_channel_id,
            runtime_root=Path(args.queue_runtime_root),
            lease_run_id=f"{cell}-{run_id}",
        )
        if safety["status"] != "idle":
            result["status"] = "fail"
            result["reason"] = "E-35 safety gate refused injection"
            result["durable_record_probe"] = {"status": "unevaluable", "reason": result["reason"]}
            result["dirty_active_residue"] = safety
            result["failure_attribution"] = safety.get("failure_attribution") or _failure_attribution("safety", str(result["reason"]))
            return result
    if args.reset_before_each and not durable_probe and not args.dry_run and not is_local_fixture_scenario(scenario):
        runtime_root = Path(args.queue_runtime_root)
        try:
            reset = reset_channel_state(
                base_url=args.base_url,
                channel_id=target_channel_id,
                runtime_root=runtime_root,
                provider=cell_provider(cell),
            )
            if args.hard_reset_session_each and reset.get("host") == "herdr":
                reset.update(status="fail", error="Herdr forbids hard session reset")
                raise ChannelResetError(reset["error"], summary=reset)
        except ChannelResetError as error:
            result.update(status="fail", reason=str(error), resets=[error.summary])
            result["failure_attribution"] = _failure_attribution("harness", str(error))
            return result
        result["resets"] = [reset]
        if args.hard_reset_session_each:
            result["hard_resets"] = [
                hard_reset_provider_session(
                    cell=cell,
                    channel_id=target_channel_id,
                    runtime_root=runtime_root,
                    thread_channel_id=(
                        target_channel_id if scenario.get("requires_thread_channel") else None
                    ),
                )
            ]
        time.sleep(2.0)

    try:
        result["executed"] = not args.dry_run
        window = run_one_cell(
            scenario=scenario,
            cell=cell,
            channel_id=target_channel_id,
            client=client,
            run_id=run_id,
            dry_run=args.dry_run,
            args=args,
            partial_record_sink=partial_record_holder,
        )
        _merge_record_into_result(result, window)
        if (result.get("failure_attribution") or {}).get("source") in {"harness", "safety"}:
            result["status"] = "fail"
            result["reason"] = result["failure_attribution"]["raw_reason"]
        elif not args.dry_run and _apply_observed_required_agent_mode_gate(
            result,
            required=getattr(args, "required_agent_mode", None),
            declared=declared_agent_mode,
            scenario_id=scenario_id,
            record=window,
        ):
            pass
        elif not args.dry_run and _apply_observed_required_coverage_class_gate(
            result,
            required=getattr(args, "required_coverage_class", None),
            declared=declared_coverage_class,
            scenario_id=scenario_id,
            record=window,
        ):
            pass
        elif not args.dry_run and result.get("agent_mode_actual") != declared_agent_mode:
            result["status"] = "fail"
            result["reason"] = (
                "agent_mode contract mismatch: "
                f"declared={declared_agent_mode} actual={result.get('agent_mode_actual')}"
            )
            result["failure_attribution"] = _failure_attribution(
                "agent_mode_contract",
                str(result["reason"]),
                record=window,
            )
        elif (
            not args.dry_run
            and result.get("coverage_class_actual") != declared_coverage_class
        ):
            result["status"] = "fail"
            result["reason"] = (
                "coverage_class contract mismatch: "
                f"declared={declared_coverage_class} "
                f"actual={result.get('coverage_class_actual')}"
            )
            result["failure_attribution"] = _failure_attribution(
                "coverage_class_contract",
                str(result["reason"]),
                record=window,
            )
        else:
            result["status"] = "dry_run" if args.dry_run else "pass"
    except HarnessEvidenceError as error:
        partial = partial_record_holder.get("record")
        if isinstance(partial, dict):
            _refresh_agent_mode_record(partial, scenario=scenario, declared_agent_mode=declared_agent_mode, dry_run=args.dry_run)
            _refresh_coverage_class_record(partial, scenario=scenario, declared_coverage_class=declared_coverage_class, dry_run=args.dry_run)
            _merge_record_into_result(result, partial)
        result["status"], result["reason"] = "fail", str(error)
        result["failure_attribution"] = _failure_attribution("harness", str(error), record=partial)
    except ScenarioStepAssertionError as error:
        partial_record_holder["record"] = error.record
        result["status"] = "fail"
        result["reason"] = f"assertion: {error}"
        _merge_record_into_result(result, error.record)
        result["failure_attribution"] = _failure_attribution(
            "assertion",
            str(error),
            record=error.record,
        )
        if not args.dry_run:
            try:
                send_teardown_marker(
                    client=client,
                    channel_id=target_channel_id,
                    scenario_id=scenario_id,
                    cell=cell,
                    run_id=run_id,
                )
            except Exception as teardown_error:  # noqa: BLE001 - report without masking failure
                result["teardown_error"] = (
                    f"{type(teardown_error).__name__}: {teardown_error}"
                )
    except assertions.AssertionError as error:
        result["status"] = "fail"
        result["reason"] = f"assertion: {error}"
        partial_record = partial_record_holder.get("record")
        if isinstance(partial_record, dict):
            _refresh_agent_mode_record(
                partial_record,
                scenario=scenario,
                declared_agent_mode=declared_agent_mode,
                dry_run=args.dry_run,
            )
            _refresh_coverage_class_record(
                partial_record,
                scenario=scenario,
                declared_coverage_class=declared_coverage_class,
                dry_run=args.dry_run,
            )
            _merge_record_into_result(result, partial_record)
        result["failure_attribution"] = _failure_attribution(
            "assertion",
            str(error),
            record=partial_record if isinstance(partial_record, dict) else None,
        )
        if not args.dry_run:
            try:
                send_teardown_marker(
                    client=client,
                    channel_id=target_channel_id,
                    scenario_id=scenario_id,
                    cell=cell,
                    run_id=run_id,
                )
            except Exception as teardown_error:  # noqa: BLE001 - report without masking failure
                result["teardown_error"] = (
                    f"{type(teardown_error).__name__}: {teardown_error}"
                )
    except Exception as error:  # noqa: BLE001 — surfaced in report
        result["status"] = "fail"
        result["reason"] = f"{type(error).__name__}: {error}"
        partial_record = partial_record_holder.get("record")
        if isinstance(partial_record, dict):
            _refresh_agent_mode_record(
                partial_record,
                scenario=scenario,
                declared_agent_mode=declared_agent_mode,
                dry_run=args.dry_run,
            )
            _refresh_coverage_class_record(
                partial_record,
                scenario=scenario,
                declared_coverage_class=declared_coverage_class,
                dry_run=args.dry_run,
            )
            _merge_record_into_result(result, partial_record)
        result["failure_attribution"] = _failure_attribution(
            "exception",
            str(result["reason"]),
            record=partial_record if isinstance(partial_record, dict) else None,
        )
        if not args.dry_run:
            try:
                send_teardown_marker(
                    client=client,
                    channel_id=target_channel_id,
                    scenario_id=scenario_id,
                    cell=cell,
                    run_id=run_id,
                )
            except Exception as teardown_error:  # noqa: BLE001 - report without masking failure
                result["teardown_error"] = (
                    f"{type(teardown_error).__name__}: {teardown_error}"
                )
    finally:
        phase_error = sys.exc_info()[1]
        if isinstance(phase_error, PhaseDeadlineExpired):
            prior_reason = result.get("reason")
            partial = partial_record_holder.get("record")
            if isinstance(partial, dict):
                _refresh_agent_mode_record(partial, scenario=scenario, declared_agent_mode=declared_agent_mode, dry_run=args.dry_run)
                _refresh_coverage_class_record(partial, scenario=scenario, declared_coverage_class=declared_coverage_class, dry_run=args.dry_run)
                if "assertions" in partial:
                    result["assertions"] = []
                _merge_record_into_result(result, partial)
            result["status"] = "fail"
            result["reason"] = str(phase_error) + (f"; prior: {prior_reason}" if prior_reason else "")
            result["failure_attribution"] = _failure_attribution("harness", result["reason"], record=partial)
            result["completed_at"] = dt.datetime.now().isoformat(timespec="seconds")
            _finish_step_timings(result)

    result["completed_at"] = dt.datetime.now().isoformat(timespec="seconds")
    _finish_step_timings(result)
    known_gap.apply_known_failing(scenario, result, run_id)
    return feature_accounting.annotate(result)


def _note_step_start(record: dict[str, Any], step: str) -> None:
    record.setdefault("step_timings", []).append({"step": str(step), "at": time.monotonic()})


def _finish_step_timings(result: dict[str, Any]) -> None:
    """Turn step start times into offsets and durations; the last step runs until the scenario ends."""
    rows = result.get("step_timings")
    if not isinstance(rows, list) or not rows or "at" not in rows[0]:
        return
    ends = [row["at"] for row in rows[1:]] + [time.monotonic()]
    result["step_timings"] = [
        {"step": row["step"], "started_s": round(row["at"] - rows[0]["at"], 1),
         "duration_s": round(end - row["at"], 1)}
        for row, end in zip(rows, ends)
    ]


def format_step_timings(rows: Any) -> str:
    """One line of `step duration` pairs; the last pair is the step the scenario ended in."""
    if not isinstance(rows, list) or not rows:
        return "unrecorded"
    try:
        return ", ".join(f"{row['step']} {float(row['duration_s']):.1f}s" for row in rows)
    except (KeyError, TypeError, ValueError):
        return "unreadable"


def post_send_sleep(step):
    delay = step.get("post_send_sleep_s", 3)
    if type(delay) not in (int, float) or not math.isfinite(delay) or delay < 0:
        raise ValueError("post_send_sleep_s must be a finite nonnegative number")
    time.sleep(delay)


def deliver_step(client, step, *, cell, run_id, channel_id, record):
    author = os.environ.get("AGENTDESK_E2E_DELIVER_AUTHOR_ID", "").strip()
    if not author:
        raise assertions.AssertionError("deliver_prompt requires AGENTDESK_E2E_DELIVER_AUTHOR_ID")
    params = step["deliver_prompt"]
    if isinstance(params, str):
        params = {"text": params}
    if not isinstance(params, dict) or not isinstance(params.get("text"), str) or not params["text"].strip():
        raise assertions.AssertionError("deliver_prompt requires nonempty text")
    if set(params) - {"text", "source"}:
        raise assertions.AssertionError(f"unsupported deliver options: {sorted(set(params) - {'text', 'source'})}")
    index = len(record.get("deliver_results", []))
    origin_id = f"{run_id}-{record.get('id', 'scenario')}-deliver-{index}"
    marker = f"[E2E:DELIVER:{origin_id}]"
    text = marker + "\n" + params["text"].replace("{run_id}", run_id)
    response = client.deliver(cell_default_agent(cell), text, author,
                              params.get("source", "adk-e2e-orchestrator"), origin_id)
    observed = {k: response.get(k) for k in ("delivery", "reason", "inject_veto", "channel_id")}
    observed.update(origin_id=origin_id, run_marker=marker)
    record["real_provider_contacted"] = True
    record.setdefault("deliver_results", []).append(observed)
    if str(response.get("channel_id")) != str(channel_id):
        raise assertions.AssertionError(f"deliver response channel mismatch: expected {channel_id}, observed {response.get('channel_id')}")
    return response


def run_one_cell(
    *,
    scenario: dict[str, Any],
    cell: str,
    channel_id: str,
    client: discord.DiscordClient,
    run_id: str,
    dry_run: bool,
    args: argparse.Namespace,
    partial_record_sink: dict[str, Any] | None = None,
) -> dict[str, Any]:
    scenario_id = scenario.get("id")
    declared_agent_mode = scenario_agent_mode(scenario)
    declared_coverage_class = scenario_coverage_class(scenario)
    if is_local_fixture_scenario(scenario):
        return run_local_fixture_scenario(
            scenario=scenario,
            cell=cell,
            channel_id=channel_id,
            run_id=run_id,
            dry_run=dry_run,
        )

    observation_context = None
    if any({"autonomous_background_turn", "run_marker_counts"} & set(spec) for spec in scenario.get("assertions") or []):
        observation_context = ObservationContext(
            api_base=client.base_url, channel_id=channel_id, provider=cell_provider(cell),
            transcript_root=getattr(args, "transcript_root", None),
        )
    setup_marker = f"### E2E SETUP {scenario_id} cell={cell} run={run_id}"
    marker_targets = [
        str(marker).replace("{run_id}", run_id)
        for marker in scenario.get("report_marker_counts") or []
    ]
    record: dict[str, Any] = {
        "track_marker_prompts": scenario_id in {"E-50", "E-51"},
        "assertions": [],
        "agent_mode": declared_agent_mode,
        "agent_mode_actual": "none",
        "agent_mode_contract": _agent_mode_contract(
            declared=declared_agent_mode,
            actual="none",
            dry_run=dry_run,
            real_provider_contacted=False,
        ),
        "coverage_class": declared_coverage_class,
        "coverage_class_actual": _initial_coverage_class_actual(
            scenario,
            declared=declared_coverage_class,
            dry_run=dry_run,
        ),
        "coverage_class_contract": _coverage_class_contract(
            declared=declared_coverage_class,
            actual=_initial_coverage_class_actual(
                scenario,
                declared=declared_coverage_class,
                dry_run=dry_run,
            ),
            dry_run=dry_run,
        ),
        "provider_identity": provider_identity(cell, channel_id),
        "real_provider_contacted": False,
    }
    if record["track_marker_prompts"]:
        record["marker_counts"] = dict.fromkeys(marker_targets)
    if scenario.get("durable_delivery_probe"):
        record["durable_record_probe"] = {
            "status": "unevaluable", "reason": "response not observed",
        }
        record["dirty_active_residue"] = {"possible": True, "cleanup_attempted": False}
    e36 = None
    if scenario.get("e36_normal_intake"):
        record["discord_prompt_records"] = []
        record["e36_acceptance"] = {"sequential10": "pending", "queued_followup": "pending"}
    if partial_record_sink is not None:
        partial_record_sink["record"] = record

    if dry_run:
        print(f"[dry-run] {scenario_id} ({cell}): would send setup → steps → teardown")
        return record

    try:
        enabled_features = (scenario["_enabled_features"] if "_enabled_features" in scenario
                            else feature_accounting.scenario_features(scenario))
    except (OSError, ValueError) as error:
        raise HarnessEvidenceError(str(error)) from error

    if scenario.get("e36_normal_intake"):
        try:
            e36 = normal_intake_evidence.Evidence(sys.modules[__name__], args, channel_id, record)
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise HarnessEvidenceError(f"E36 required source unavailable: {error}") from error

    setup_resp = client.send_control(channel_id, setup_marker)
    setup_marker_id = str(setup_resp.get("message_id") or setup_resp.get("id") or "")
    after_id = setup_marker_id
    window = assertions.Window(setup_marker_id=setup_marker_id)
    if known_gap.captures_e22(scenario):
        record["_known_gap_captures"] = []
        record["_known_gap_binding"] = {
            "scenario": scenario_id, "cell": cell, "channel_id": channel_id,
            "expected_channel_id": scenario.get("_e22_expected_channel_id"),
            "bot_id": known_gap.BOT_ID, "after_id": str(int(setup_marker_id) - 1),
        }
        client = replace(client, captures=record["_known_gap_captures"],
                         capture_after_id=record["_known_gap_binding"]["after_id"])
    try:
        client = replace(client, body_observations=record.setdefault("_body_observations", {}))
    except TypeError:
        pass
    time.sleep(8.0)

    def _ingest_observed(messages: list[dict[str, Any]]) -> None:
        for message in sorted(messages, key=lambda m: int(m.get("id", "0"))):
            if (message.get("content") or "").startswith("### E2E TEARDOWN"):
                window.teardown_marker_id = str(message.get("id"))
                continue
            window.add(message)

    def _ingest_snapshot() -> list[dict[str, Any]]:
        rows, cursor = [], after_id
        for _ in range(100):
            page = client.fetch_messages(channel_id, after_id=cursor, limit=100)
            try:
                ids = [assertions._numeric_id(row) for row in page]
            except ValueError as exc:
                raise HarnessEvidenceError("Discord snapshot contains an invalid numeric ID") from exc
            if any(mid is None or mid <= int(cursor) for mid in ids):
                raise HarnessEvidenceError("Discord snapshot pagination did not advance")
            _ingest_observed(page)
            rows.extend(page)
            captures = getattr(client, "captures", None)
            page_size = len(page)
            if isinstance(captures, list) and captures:
                page_size = len(captures[-1]["pages"][0]["messages"])
                if page_size >= 100:
                    raise HarnessEvidenceError("Discord captured snapshot incomplete: fixed capture cursor cannot paginate")
            if page_size < 100:
                window.reconcile_snapshot(rows, after_id=after_id, complete=True)
                return rows
            cursor = str(max(ids))
        raise HarnessEvidenceError("Discord snapshot incomplete after 100 pages")

    def _pending_refetch(*, post_idle: bool = False) -> list[dict[str, Any]]:
        rows = _ingest_snapshot()
        _update_record_window_snapshot(record, window)
        _record_marker_counts(record, window, marker_targets)
        revalidation = {"assertions": [], "passed": False}
        trace_key = "revalidated_after_idle" if post_idle else "revalidated_after_recheck"
        record.setdefault(trace_key, []).append(revalidation)
        final_view = replace(window,
            raw_messages=[m for m in window.raw_messages if str(m.get("id")) not in window.deleted_ids],
            messages=[m for m in window.messages if str(m.get("id")) not in window.deleted_ids]) if post_idle else window
        for previous in record["assertions"]:
            spec = previous["spec"]
            if post_idle and any(key in spec for key in (
                "autonomous_background_turn", "deliver_result", "provider_hold_marker_seen",
            )):
                continue
            try:
                # Rechecking a surface must not append another known-gap acceptance.
                run_assertion(
                    spec,
                    window=final_view,
                    record=copy.deepcopy(record) if post_idle else record,
                    enabled_features=enabled_features,
                    run_id=run_id,
                    observation_context=observation_context,
                    provider=cell_provider(cell),
                )
            except assertions.AssertionError:
                revalidation["failed_assertion"] = next(iter(spec))
                raise
            revalidation["assertions"].append(spec)
        revalidation["passed"] = True
        return rows

    record["id"] = scenario_id
    first_send_done = False

    def _advance_window_past_setup_echo() -> None:
        nonlocal after_id
        tail = client.fetch_messages(channel_id, after_id=after_id, limit=100)
        if not tail:
            return
        latest = max(int(m.get("id", "0")) for m in tail)
        after_id = str(latest)
        window.raw_messages = []
        window.messages = []

    def _prepare_first_prompt_window() -> None:
        nonlocal first_send_done
        if not first_send_done:
            _advance_window_past_setup_echo()
            first_send_done = True

    last_turn_identity: dict[str, str] | None = None
    reaction_watch = surface_assertions.ReactionWatch.for_scenario(scenario, client, channel_id, record, run_id=run_id)
    surface_assertions.before_steps(scenario, record, lambda: surface_assertions.surface_context(
        base_url=client.base_url, provider=cell_provider(cell), agent=cell_default_agent(cell), channel_id=channel_id,
        parent_channel_id=args.channel_id, thread=bool(scenario.get("requires_thread_channel")),
        herdr_status_bin=getattr(args, "herdr_status_bin", "agentdesk")), _read_api_json)
    last_sent_prompt: str | None = None
    clear_after: str | None = None

    if e36 is not None:
        _prepare_first_prompt_window()
        try:
            normal_intake_evidence.run(e36, scenario, client, window, record, run_id, after_id)
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise HarnessEvidenceError(f"E36 required source unavailable: {error}") from error
        _refresh_agent_mode_record(record, scenario=scenario, declared_agent_mode=declared_agent_mode, dry_run=False)
        _refresh_coverage_class_record(record, scenario=scenario, declared_coverage_class=declared_coverage_class, dry_run=False)

    for step in ([] if e36 is not None else scenario.get("steps") or []):
        if not isinstance(step, dict):
            continue
        _note_step_start(record, next(iter(step), "?"))
        controlled_evidence = _controlled_harness_step_evidence(step)
        if controlled_evidence:
            record.setdefault("controlled_harness_evidence", []).append(
                controlled_evidence
            )
        if "deliver_prompt" in step:
            _prepare_first_prompt_window()
            window.mark_prompt_sent()
            deliver_step(client, step, cell=cell, run_id=run_id, channel_id=channel_id, record=record)
            _mark_real_provider_contacted(record, declared_agent_mode=declared_agent_mode, dry_run=dry_run)
            post_send_sleep(step)
        elif "send_discord_prompt" in step:
            _prepare_first_prompt_window()
            if scenario.get("durable_delivery_probe"):
                safety = durable_probe_safety_gate(
                    base_url=args.base_url,
                    cell=cell,
                    channel_id=channel_id,
                    runtime_root=Path(args.queue_runtime_root),
                    lease_run_id=f"{cell}-{run_id}",
                )
                if safety["status"] != "idle":
                    record["dirty_active_residue"] = safety
                    record["failure_attribution"] = safety.get("failure_attribution") or _failure_attribution("safety", "E-35 safety gate refused injection")
                    return record
            window.mark_prompt_sent()
            last_sent_prompt = str(step["send_discord_prompt"]).replace("{run_id}", run_id)
            sent = _record_send(record, "send_discord_prompt", last_sent_prompt)
            response = client.send(channel_id, last_sent_prompt)
            _ack_send(sent, response)
            if reaction_watch is not None:
                reaction_watch.on_send(record, read_after=after_id)
            if scenario_id == "E-50" and last_sent_prompt.startswith("!clear "):
                clear_after = str(response.get("message_id") or response.get("id") or "")
            if scenario.get("durable_delivery_probe"):
                record["durable_record_probe"]["inbound_prompt_id"] = str(
                    response.get("message_id") or response.get("id") or ""
                )
            _mark_real_provider_contacted(record, declared_agent_mode=declared_agent_mode, dry_run=dry_run)
            post_send_sleep(step)
        elif "send_prompt" in step:
            _prepare_first_prompt_window()
            window.mark_prompt_sent()
            last_sent_prompt = str(step["send_prompt"])
            sent = _record_send(record, "send_prompt", last_sent_prompt)
            response = client.send_prompt(
                channel_id,
                last_sent_prompt,
                channel_kind=cell_channel_kind(cell),
            )
            _ack_send(sent, response)
            _mark_real_provider_contacted(
                record,
                declared_agent_mode=declared_agent_mode,
                dry_run=dry_run,
            )
            last_turn_identity = turn_identity_from_send_response(
                response,
                channel_id=channel_id,
            )
            post_send_sleep(step)
        elif "send_provider_hold_prompt" in step or "send_timed_response_prompt" in step:
            _prepare_first_prompt_window()
            timed_response = "send_timed_response_prompt" in step
            params = step[
                "send_timed_response_prompt" if timed_response else "send_provider_hold_prompt"
            ]
            prompt = (
                build_timed_response_prompt(params, scenario_id=str(scenario_id))
                if timed_response
                else build_provider_hold_prompt(params, scenario_id=str(scenario_id))
            )
            window.mark_prompt_sent()
            last_sent_prompt = prompt
            sent = _record_send(record, "send_timed_response_prompt" if timed_response else "send_provider_hold_prompt")
            response = client.send_prompt(
                channel_id,
                prompt,
                channel_kind=cell_channel_kind(cell),
            )
            _ack_send(sent, response)
            _mark_real_provider_contacted(
                record,
                declared_agent_mode=declared_agent_mode,
                dry_run=dry_run,
            )
            last_turn_identity = turn_identity_from_send_response(
                response,
                channel_id=channel_id,
            )
            record.setdefault("provider_hold_prompts", []).append(
                {
                    "kind": "timed_response" if timed_response else "cancel_hold",
                    "hold_seconds": int(
                        (params or {}).get(
                            "hold_seconds",
                            DEFAULT_PROVIDER_HOLD_SECONDS,
                        )
                    ),
                    "turn_identity": dict(last_turn_identity),
                }
            )
            post_send_sleep(step)
        elif "send_prompts_concurrent" in step:
            _prepare_first_prompt_window()
            params = step["send_prompts_concurrent"]
            try:
                batch = send_prompts_concurrent(
                    client=client,
                    channel_id=channel_id,
                    cell=cell,
                    params=params,
                )
            except ConcurrentPromptSendError as error:
                batch = error.partial_results
                if batch:
                    _mark_real_provider_contacted(
                        record,
                        declared_agent_mode=declared_agent_mode,
                        dry_run=dry_run,
                    )
                    for _ in batch:
                        window.mark_prompt_sent()
                    record.setdefault("concurrent_prompt_batches", []).append(batch)
                    _update_record_window_snapshot(record, window)
                    raise ScenarioStepAssertionError(str(error), record=record) from error
                raise
            _mark_real_provider_contacted(
                record,
                declared_agent_mode=declared_agent_mode,
                dry_run=dry_run,
            )
            for _ in batch:
                window.mark_prompt_sent()
            record.setdefault("concurrent_prompt_batches", []).append(batch)
        elif "local_control_then_prompt" in step:
            _prepare_first_prompt_window()
            params = step["local_control_then_prompt"]
            local_control_then_prompt(
                params, client=client, channel_id=channel_id, cell=cell,
                runtime_root=args.queue_runtime_root, mark_sent=window.mark_prompt_sent,
                evidence=record.setdefault("local_control", {}),
            )
            last_sent_prompt = str(params["prompt"])
            _mark_real_provider_contacted(record, declared_agent_mode=declared_agent_mode, dry_run=dry_run)
        elif "wait_idle_s" in step:
            time.sleep(float(step["wait_idle_s"]))
        elif "wait_for_discord_text" in step:
            needle = str(step["wait_for_discord_text"]).replace("{run_id}", run_id)
            author_id = (assertions.provider_bot_id(cell_provider(cell))
                         if step.get("relay_author") == "provider" else None)
            try:
                found, observed = wait_for_discord_text_with_tui_idle_draft_guard(
                    author_id=author_id,
                    client=client,
                    channel_id=channel_id,
                    cell=cell,
                    after_id=after_id,
                    needle=str(needle),
                    prompt=last_sent_prompt,
                    thread_channel_id=(
                        channel_id if scenario.get("requires_thread_channel") else None
                    ),
                    timeout_s=float(step.get("timeout_s", 240)),
                    debug_label=f"{scenario.get('id')}::{cell}::wait_for_text:{needle[:32]}",
                )
            except discord.FetchTransportTimeout as error:
                # Keep what the earlier lookups saw; the failure itself stays unobserved, not undelivered.
                _ingest_observed(error.observed)
                _record_marker_counts(record, window, marker_targets)
                _update_record_window_snapshot(record, window)
                raise
            _ingest_observed(observed)
            _record_marker_counts(record, window, marker_targets)
            if not found:
                diagnostic = _collect_wait_timeout_diagnostics(
                    base_url=client.base_url,
                    channel_id=channel_id,
                    cell=cell,
                    scenario=scenario,
                    thread_channel_id=(
                        channel_id if scenario.get("requires_thread_channel") else None
                    ),
                    after_id=after_id,
                    wait_kind="relay",
                    needle=str(needle),
                    prompt=last_sent_prompt,
                    window=window,
                )
                record.setdefault("wait_timeouts", []).append(diagnostic)
                _update_record_window_snapshot(record, window)
                raise ScenarioStepAssertionError(
                    f"timeout waiting for Discord text {needle!r}; "
                    f"diagnostic={_payload_summary(diagnostic, max_chars=1400)}",
                    record=record,
                )
            surface_assertions.after_answer(record, _read_api_json)
            if scenario.get("durable_delivery_probe"):
                response_id = str(found.get("id") or "")
                record["durable_record_probe"] = durable_delivery.poll_records(
                    Path(args.queue_runtime_root),
                    provider=cell_provider(cell),
                    channel_id=channel_id,
                    message_id=response_id,
                )
                record["durable_record_probe"]["coverage_scope"] = (
                    "partial coverage; not S8 TUI-surface evidence"
                    if cell == "claude-pipe"
                    else "default claude-tui live acceptance"
                )
                if record["durable_record_probe"]["status"] != "evaluated":
                    _update_record_window_snapshot(record, window)
                    raise ScenarioStepAssertionError(
                        f"durable record probe {record['durable_record_probe']['status']}: "
                        f"{record['durable_record_probe']['reason']}",
                        record=record,
                    )
        elif "wait_for_raw_discord_text" in step:
            needle = step["wait_for_raw_discord_text"]
            def current_clear_refusal(message):
                return (scenario_id == "E-50" and bool(clear_after) and clear_after.isdigit()
                        and not assertions.is_our_send(message)
                        and herdr.clear_refusal([message], after=int(clear_after), channel=channel_id))

            predicate = lambda message: (  # noqa: E731
                not assertions.is_our_send(message)
                and (current_clear_refusal(message) or needle in (message.get("content") or ""))
            )
            found, observed = client.wait_for_message(
                channel_id,
                predicate=predicate,
                after_id=after_id,
                timeout_s=float(step.get("timeout_s", 240)),
                debug_label=f"{scenario.get('id')}::{cell}::wait_for_raw:{needle[:32]}",
            )
            _ingest_observed(observed)
            _record_marker_counts(record, window, marker_targets)
            refusal_reply = next((m for m in observed if current_clear_refusal(m)), None)
            if refusal_reply is not None:
                # Preserve the pending clear boundary so the smoke judge cannot accept an old reply.
                record["clear_refusal"] = {"stage": "clear_ack", "after_id": clear_after,
                                           "reply": refusal_reply}
                _update_record_window_snapshot(record, window)
                raise ScenarioStepAssertionError(
                    f"text !clear refused by the server: {refusal_reply['content']}", record=record)
            if step.get("required", True) is False:
                # An optional notice is evidence, not a gate: record whether it arrived and move on.
                record.setdefault("observed_notices", []).append(
                    {"needle": needle, "observed": found is not None,
                     "message_id": str(found.get("id")) if found else None})
                continue
            if not found:
                diagnostic = _collect_wait_timeout_diagnostics(
                    base_url=client.base_url,
                    channel_id=channel_id,
                    cell=cell,
                    scenario=scenario,
                    thread_channel_id=(
                        channel_id if scenario.get("requires_thread_channel") else None
                    ),
                    after_id=after_id,
                    wait_kind="raw",
                    needle=str(needle),
                    prompt=last_sent_prompt,
                    window=window,
                )
                record.setdefault("wait_timeouts", []).append(diagnostic)
                _update_record_window_snapshot(record, window)
                raise ScenarioStepAssertionError(
                    f"timeout waiting for raw Discord text {needle!r}; "
                    f"diagnostic={_payload_summary(diagnostic, max_chars=1400)}",
                    record=record,
                )
        elif "wait_for_provider_hold_state" in step:
            params = step["wait_for_provider_hold_state"] or {}
            ok_marker = str(params.get("ok_marker") or params.get("marker") or "").strip()
            late_marker = str(params.get("late_marker") or "").strip()
            if not ok_marker:
                raise assertions.AssertionError(
                    "wait_for_provider_hold_state requires ok_marker"
                )
            if not late_marker:
                raise assertions.AssertionError(
                    "wait_for_provider_hold_state requires late_marker"
                )
            if last_turn_identity is None:
                raise assertions.AssertionError(
                    "wait_for_provider_hold_state requires a preceding prompt send "
                    "with a turn identity"
                )
            try:
                record.setdefault("provider_hold_states", []).append(
                    wait_for_provider_hold_state(
                        runtime_root=Path(args.queue_runtime_root),
                        provider=cell_provider(cell),
                        channel_id=channel_id,
                        expected_identity=last_turn_identity,
                        ok_marker=ok_marker,
                        late_marker=late_marker,
                        timeout_s=float(params.get("timeout_s", 180)),
                        poll_interval_s=float(params.get("poll_interval_s", 1)),
                    )
                )
            except assertions.AssertionError as error:
                _update_record_window_snapshot(record, window)
                _refresh_agent_mode_record(
                    record,
                    scenario=scenario,
                    declared_agent_mode=declared_agent_mode,
                    dry_run=dry_run,
                )
                _refresh_coverage_class_record(
                    record,
                    scenario=scenario,
                    declared_coverage_class=declared_coverage_class,
                    dry_run=dry_run,
                )
                raise ScenarioStepAssertionError(str(error), record=record) from error
        elif "restart_dcserver" in step:
            restart_options = step["restart_dcserver"] or {}
            target = restart_guard.target(restart_options, args)
            record.setdefault("restart_incarnations", []).append(restart_dcserver_for_e2e(
                target=target,
                args=args,
                base_url=client.base_url,
                cell=cell,
                channel_id=channel_id,
                require_status=_as_string_tuple(
                    restart_options.get("require_status"), default=("healthy",)
                ),
                allowed_degraded_reasons=_as_string_tuple(
                    restart_options.get("allowed_degraded_reasons")
                ) + health_readiness.target_queue_allowance(restart_options, cell_provider(cell)),
            ))
        elif "poison_claude_tui_relay_offset" in step:
            record.setdefault("poisoned_offsets", []).append(
                poison_claude_tui_relay_offset(
                    cell=cell,
                    channel_id=channel_id,
                    runtime_root=Path(args.queue_runtime_root),
                )
            )
        elif clear_fresh_session.owns(step):
            clear_fresh_session.run_step(sys.modules[__name__], step, base_url=client.base_url,
                                         channel_id=channel_id, cell=cell, record=record)
        elif "capture_session_identity" in step:
            params = step["capture_session_identity"] or {}
            label = str(params.get("label") or "default")
            record.setdefault("session_identities", {})[label] = capture_session_identity(
                cell=cell,
                channel_id=channel_id,
                scenario=scenario,
            )
        elif "assert_session_preserved" in step:
            raw_params = step["assert_session_preserved"]
            params = raw_params if isinstance(raw_params, dict) else {}
            label = str(params.get("label") or raw_params or "default")
            before = record.get("session_identities", {}).get(label)
            if not isinstance(before, dict):
                raise assertions.AssertionError(
                    f"assert_session_preserved missing captured label {label!r}"
                )
            record.setdefault("session_preserved", {})[label] = assert_session_preserved(
                before=before,
                cell=cell,
                channel_id=channel_id,
                scenario=scenario,
            )
        elif "cancel_turn" in step:
            params = step["cancel_turn"] or {}
            record.setdefault("cancel_turns", []).append(
                cancel_turn(
                    base_url=client.base_url,
                    channel_id=channel_id,
                    force=bool(params.get("force", True)),
                    timeout_s=float(params.get("timeout_s", 15)),
                )
            )
        elif "delete_status_panel" in step:
            params = step["delete_status_panel"] or {}
            panel_regex = str(
                params.get(
                    "panel_regex",
                    r"Processing\.\.\.|진행 중|응답 완료|^🟢|^✅|^🔴|^📦",
                )
            )
            _ingest_observed(client.fetch_messages(channel_id, after_id=after_id, limit=100))
            panel = assertions.latest_status_panel(window, panel_regex=panel_regex)
            message_id = str(panel.get("id") or "")
            if not message_id.isdigit():
                raise assertions.AssertionError(
                    f"delete_status_panel resolved invalid message id: {message_id!r}"
                )
            response = client.delete_message(
                channel_id,
                message_id,
                provider=cell_provider(cell),
            )
            window.raw_messages = [
                message
                for message in window.raw_messages
                if str(message.get("id") or "") != message_id
            ]
            window.messages = [
                message
                for message in window.messages
                if str(message.get("id") or "") != message_id
            ]
            record.setdefault("deleted_status_panels", []).append(
                {"message_id": message_id, "response": response}
            )
        elif "inject_discord_failure" in step:
            params = step["inject_discord_failure"] or {}
            operation = str(params.get("operation") or "").strip().lower()
            if operation not in {"send", "delete"}:
                raise assertions.AssertionError(
                    "inject_discord_failure operation must be send or delete"
                )
            response = client.inject_failure(
                channel_id,
                provider=cell_provider(cell),
                operation=operation,
                count=int(params.get("count", 1)),
            )
            record.setdefault("discord_failure_injections", []).append(response)
        elif "clear_discord_failure" in step:
            params = step["clear_discord_failure"] or {}
            operation = str(params.get("operation") or "").strip().lower()
            if operation not in {"send", "delete"}:
                raise assertions.AssertionError(
                    "clear_discord_failure operation must be send or delete"
                )
            response = client.clear_failure(
                channel_id,
                provider=cell_provider(cell),
                operation=operation,
            )
            record.setdefault("discord_failure_clears", []).append(response)
        elif "assert_health" in step:
            params = step["assert_health"] or {}
            record.setdefault("health_assertions", []).append(
                assert_health(client.base_url, params, channel_id=channel_id, cell=cell)
            )
        elif "assert_turn_active" in step:
            params = step["assert_turn_active"]
            sends = record.get("prompt_sends") or []
            allowed: set[str] = set()
            for number in params["prompt_sends"]:
                if number > len(sends) or not sends[number - 1].get("message_id"):
                    raise assertions.AssertionError(
                        f"assert_turn_active: prompt send {number} has no acknowledged message id")
                allowed.add(str(sends[number - 1]["message_id"]))
            check = _assert_target_turn_active(
                _read_health_detail(client.base_url), channel_id=channel_id, cell=cell, allowed_ids=allowed)
            # Read Discord after the busy witness so a marker relayed in between still fails the check.
            marker = str(params["marker_absent"]).replace("{run_id}", run_id)
            rows = client.fetch_messages(channel_id, after_id=after_id, limit=100)
            _ingest_observed(rows)
            author = assertions.provider_bot_id(cell_provider(cell))
            if any(marker in (assertions.author_relay_body(row, author) or "") for row in rows):
                raise assertions.AssertionError(
                    f"assert_turn_active: {marker} already relayed; the held turn ended")
            record.setdefault("turn_active_checks", []).append(check)
        elif "kill_pane" in step:
            thread_channel_id = channel_id if scenario.get("requires_thread_channel") else None
            session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
            workspace_substring = cell_workspace_substring(cell)
            panes = tmux.list_panes(session_name)
            reverify = (step["kill_pane"] or {}).get(
                "reverify_session_name_substring"
            ) or workspace_substring
            if reverify not in session_name:
                raise assertions.AssertionError(
                    f"refusing kill_pane: session {session_name!r} does not contain {reverify!r}"
                )
            if not panes:
                raise assertions.AssertionError(f"no panes for session {session_name!r}")
            target_pane = panes[0]
            cwd = target_pane.cwd or ""
            if "e2e" not in cwd and reverify and reverify not in cwd:
                raise assertions.AssertionError(
                    f"refusing kill_pane: pane cwd {cwd!r} does not look like an e2e worktree"
                )
            tmux.kill_pane(target_pane.pane_id)
        elif "send_keys_no_enter" in step:
            thread_channel_id = channel_id if scenario.get("requires_thread_channel") else None
            session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
            if not tmux.send_keys(session_name, step["send_keys_no_enter"]):
                raise assertions.AssertionError(
                    f"tmux send-keys failed for session {session_name!r}"
                )
        elif "send_keys_sequence" in step:
            thread_channel_id = channel_id if scenario.get("requires_thread_channel") else None
            session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
            raw_params = step["send_keys_sequence"]
            params = raw_params if isinstance(raw_params, dict) else {"keys": raw_params}
            keys = params.get("keys")
            if not isinstance(keys, list) or not keys:
                raise assertions.AssertionError(
                    f"send_keys_sequence requires a non-empty keys list: {step!r}"
                )
            mark_prompt_sent = bool(params.get("mark_prompt_sent", True))
            if mark_prompt_sent:
                window.mark_prompt_sent()
            key_args = [str(key) for key in keys]
            last_sent_prompt = (
                str(params["diagnostic_prompt"])
                if "diagnostic_prompt" in params
                else _infer_direct_input_prompt_from_keys(key_args)
            )
            if last_sent_prompt:
                record.setdefault("direct_input_prompts", []).append(
                    {
                        "mode": "send_keys_sequence",
                        "prompt_preview": _truncate_text(
                            last_sent_prompt,
                            max_chars=700,
                        ),
                    }
                )
            key_interval_s = float(
                params.get("key_interval_s", params.get("interval_s", 0.0))
            )
            # A Herdr-hosted channel has no tmux session; its keys go to the agent's Herdr pane.
            _, detail = _read_api_json(client.base_url, "/api/health/detail")
            if herdr.hosts_channel(detail, channel_id):
                record.setdefault("herdr_key_sequences", []).append(
                    herdr.send_key_sequence(key_args, agent_workspace=cell_default_agent(cell),
                                            agent=cell_provider(cell), key_interval_s=key_interval_s)
                )
            else:
                record.setdefault("tmux_key_sequences", []).append(
                    send_tmux_key_sequence(
                        session_name,
                        key_args,
                        key_interval_s=key_interval_s,
                    )
                )
            if mark_prompt_sent:
                _mark_real_provider_contacted(
                    record,
                    declared_agent_mode=declared_agent_mode,
                    dry_run=dry_run,
                )
            time.sleep(float(params.get("sleep_s", 0.2)))
        elif "send_keys" in step:
            thread_channel_id = channel_id if scenario.get("requires_thread_channel") else None
            session_name = cell_session_name(cell, thread_channel_id=thread_channel_id)
            window.mark_prompt_sent()
            last_sent_prompt = str(step["send_keys"])
            record.setdefault("direct_input_prompts", []).append(
                {
                    "mode": "send_keys",
                    "prompt_preview": _truncate_text(last_sent_prompt, max_chars=700),
                }
            )
            if not tmux.send_keys(session_name, step["send_keys"]):
                raise assertions.AssertionError(
                    f"tmux send-keys failed for session {session_name!r}"
                )
            time.sleep(0.2)
            if not tmux.send_keys(session_name, "C-m"):
                raise assertions.AssertionError(
                    f"tmux submit failed for session {session_name!r}"
                )
            _mark_real_provider_contacted(
                record,
                declared_agent_mode=declared_agent_mode,
                dry_run=dry_run,
            )
        elif midturn_kill.owns(step):
            midturn_kill.run_step(sys.modules[__name__], step, cell=cell, channel_id=channel_id, args=args,
                                  record=record, window=window, refresh=_ingest_snapshot)
        else:
            raise assertions.AssertionError(f"unknown step shape: {step!r}")
    if record.get("step_timings"):
        _note_step_start(record, "final_checks")
    if reaction_watch is not None:
        reaction_watch.stop()

    final_refetches = int(getattr(args, "final_refetches", 2))
    final_refetch_interval_s = float(getattr(args, "final_refetch_interval_s", 1.0))
    final_rows = []
    for attempt in range(final_refetches):
        if attempt > 0:
            time.sleep(final_refetch_interval_s)
        final_rows = _ingest_snapshot()

    _update_record_window_snapshot(record, window)
    _record_marker_counts(record, window, marker_targets)

    try:
        if e36 is not None:
            try:
                normal_intake_evidence.final_assertion(window, record, final_rows)
                for request in record["discord_prompt_records"]:
                    e36.join(request)
                normal_intake_evidence.drained(e36.watcher())
            except (OSError, ValueError, KeyError, TypeError) as error:
                raise HarnessEvidenceError(f"E36 final evidence unavailable: {error}") from error
        for assertion_spec in scenario.get("assertions") or []:
            try:
                outcome = run_assertion(
                    assertion_spec, window=window, record=record, enabled_features=enabled_features,
                    run_id=run_id, pending_refetch=_pending_refetch,
                    observation_context=observation_context, provider=cell_provider(cell),
                )
            except assertions.AssertionError as error:
                unevaluable = isinstance(error, HarnessEvidenceError)
                record["assertions"].append({"spec": assertion_spec, "status": "unevaluable" if unevaluable else "fail",
                                             "passed": None if unevaluable else False, "reason": str(error)})
                raise
            record["assertions"].append({"spec": assertion_spec, **outcome})

        idle_check = assert_cell_idle(
            base_url=client.base_url,
            channel_id=channel_id,
            cell=cell,
            runtime_root=Path(args.queue_runtime_root),
        )
        record["post_scenario_idle"] = idle_check
        settled_rows = _pending_refetch(post_idle=True)
        if e36 is not None:
            try:
                settled = normal_intake_evidence.drained(e36.watcher())
            except ValueError as error:
                raise HarnessEvidenceError(f"E36 final watcher unmeasured: {error}") from error
            if not settled:
                raise assertions.AssertionError("E36 final watcher queue/input not empty")
            try:
                # The idle wait is part of the observed run, not a blind acceptance gap.
                for request in record["discord_prompt_records"]:
                    e36.join(request)
                normal_intake_evidence.final_assertion(window, record, settled_rows)
            except (OSError, ValueError, KeyError, TypeError) as error:
                raise HarnessEvidenceError(f"E36 post-idle evidence unavailable: {error}") from error
            _update_record_window_snapshot(record, window)  # the accepted summary is the last one observed
            record["e36_acceptance"].update(sequential10="pass", queued_followup="pass", post_idle_revalidated=True)
        if scenario.get("durable_delivery_probe"):
            record["dirty_active_residue"] = {"possible": False, "cleanup_attempted": False}
        record["assertions"].append(
            {
                "spec": {"post_scenario_cell_idle": True},
                "passed": True,
                "details": idle_check,
            }
        )
    except assertions.AssertionError as error:
        _update_record_window_snapshot(record, window)
        _refresh_agent_mode_record(
            record,
            scenario=scenario,
            declared_agent_mode=declared_agent_mode,
            dry_run=dry_run,
        )
        _refresh_coverage_class_record(
            record,
            scenario=scenario,
            declared_coverage_class=declared_coverage_class,
            dry_run=dry_run,
        )
        if isinstance(error, HarnessEvidenceError):
            raise
        raise ScenarioStepAssertionError(str(error), record=record) from error

    send_teardown_marker(
        client=client,
        channel_id=channel_id,
        scenario_id=str(scenario_id),
        cell=cell,
        run_id=run_id,
    )
    _refresh_agent_mode_record(
        record,
        scenario=scenario,
        declared_agent_mode=declared_agent_mode,
        dry_run=False,
    )
    _refresh_coverage_class_record(
        record,
        scenario=scenario,
        declared_coverage_class=declared_coverage_class,
        dry_run=False,
    )
    return record


def run_local_fixture_scenario(
    *,
    scenario: dict[str, Any],
    cell: str,
    channel_id: str,
    run_id: str,
    dry_run: bool,
) -> dict[str, Any]:
    scenario_id = str(scenario.get("id"))
    declared_agent_mode = scenario_agent_mode(scenario)
    declared_coverage_class = scenario_coverage_class(scenario)
    record: dict[str, Any] = {
        "assertions": [],
        "local_fixture": True,
        "fixture_steps": [],
        "agent_mode": declared_agent_mode,
        "agent_mode_actual": "none",
        "agent_mode_contract": _agent_mode_contract(
            declared=declared_agent_mode,
            actual="none",
            dry_run=dry_run,
            real_provider_contacted=False,
        ),
        "coverage_class": declared_coverage_class,
        "coverage_class_actual": "fixture",
        "coverage_class_contract": _coverage_class_contract(
            declared=declared_coverage_class,
            actual="fixture",
            dry_run=dry_run,
        ),
        "provider_identity": provider_identity(cell, channel_id),
        "real_provider_contacted": False,
    }
    if dry_run:
        print(f"[dry-run] {scenario_id} ({cell}): would replay local fixture")
        return record

    window = assertions.Window(setup_marker_id=f"fixture-setup-{scenario_id}")
    for step in scenario.get("steps") or []:
        if not isinstance(step, dict):
            continue
        if "replay_fixture" in step:
            result = fixtures.replay_fixture(
                step["replay_fixture"],
                cell=cell,
                channel_id=channel_id,
                scenario_id=scenario_id,
                run_id=run_id,
            )
            for message in result["messages"]:
                window.add(message)
            record.setdefault("fixture_replays", []).append(result["replay"])
            record["fixture_state"] = result["state"]
            record["fixture_health"] = result["health"]
            record["fixture_steps"].append(
                {
                    "step": "replay_fixture",
                    "kind": result["replay"]["kind"],
                    "deliveries": result["replay"]["deliveries"],
                }
            )
        elif "fixture_followup_probe" in step:
            probe = fixtures.probe_followup_ready(
                record,
                step["fixture_followup_probe"],
            )
            record.setdefault("fixture_followup_probes", []).append(probe)
            record["fixture_steps"].append(
                {"step": "fixture_followup_probe", "accepted": probe["accepted"]}
            )
        elif "wait_idle_s" in step:
            time.sleep(float(step["wait_idle_s"]))
        else:
            raise assertions.AssertionError(f"unknown local fixture step shape: {step!r}")

    record["relay_count"] = len(window.messages)
    record["raw_count"] = len(window.raw_messages)
    record["message_updates"] = len(window.message_updates)
    record["sample_relay"] = [
        (message.get("content") or "")[:120] for message in window.messages[:6]
    ]

    for assertion_spec in scenario.get("assertions") or []:
        run_assertion(assertion_spec, window=window, record=record)
        record["assertions"].append({"spec": assertion_spec, "passed": True})

    idle_check = {
        "channel_id": str(channel_id),
        "provider": cell_provider(cell),
        "status": "idle",
        "source": "local_fixture",
    }
    record["post_scenario_idle"] = idle_check
    record["assertions"].append(
        {
            "spec": {"post_scenario_fixture_idle": True},
            "passed": True,
            "details": idle_check,
        }
    )
    return record


def wait_for_health(
    base_url: str,
    *,
    timeout_s: float = 90.0,
    poll_interval_s: float = 2.0,
    allowed_statuses: tuple[str, ...] = ("healthy",),
    allowed_degraded_reasons: tuple[str, ...] = (),
    target_channel: str | None = None,
) -> None:
    deadline = time.monotonic() + timeout_s
    last_http_status: int | None = None
    last_payload: dict[str, Any] | None = None
    last_violations: list[str] = []
    last_error: str | None = None
    observation = "none"
    while time.monotonic() < deadline:
        try:
            http_status, payload, _ = health_readiness.read_health(_read_api_json, base_url, allowed_degraded_reasons)
            observation = "readable"
            last_http_status = http_status
            if isinstance(payload, dict):
                last_payload = payload
                last_violations = _health_ready_violations(
                    payload,
                    allowed_statuses=allowed_statuses,
                    allowed_degraded_reasons=allowed_degraded_reasons,
                    target_channel=target_channel,
                )
                if 200 <= http_status < 300 and not last_violations:
                    return
            else:
                last_payload = None
                last_violations = [f"non-object health payload: {payload!r}"]
            last_error = None
        except Exception as error:  # noqa: BLE001 - preserve last transport/parse failure
            observation = "readable" if isinstance(error, assertions.AssertionError) and not isinstance(error, HarnessEvidenceError) else "unreadable"
            last_error = f"{type(error).__name__}: {error}"
        time.sleep(poll_interval_s)
    error_type = assertions.AssertionError if observation == "readable" else HarnessEvidenceError
    raise error_type(
        f"dcserver did not become healthy within {timeout_s}s; last="
        f"{_health_summary(http_status=last_http_status, payload=last_payload, violations=last_violations, last_error=last_error)}"
    )


def _guard_no_foreign_active_turns(
    base_url: str,
    channel_id: str,
    cell: str,
    *,
    finalizing_drain_timeout_s: float = RESTART_GUARD_FINALIZING_DRAIN_TIMEOUT_S,
    poll_interval_s: float = RESTART_GUARD_POLL_INTERVAL_S,
) -> None:
    """Refuse restart when a turn is active on a non-cell channel."""
    e2e_channel_ids = {channel_id} if channel_id else set()
    if not e2e_channel_ids:
        return
    current_provider = cell_provider(cell)
    deadline = time.monotonic() + max(finalizing_drain_timeout_s, 0.0)
    last_global_finalizing = 0
    while True:
        try:
            detail = _read_health_detail(base_url)
        except HarnessEvidenceError:
            raise
        except Exception as error:  # noqa: BLE001 - fail closed before destructive restart
            raise assertions.AssertionError(
                "refusing to restart dcserver: unable to read /api/health/detail "
                f"for foreign mailbox guard (cell={cell}, channel={channel_id}): "
                f"{type(error).__name__}: {error}"
            ) from error
        mailboxes = restart_guard.observed_mailboxes(detail)

        busy: list[str] = []
        for mailbox in mailboxes:
            if not isinstance(mailbox, dict):
                continue
            channel = _mailbox_channel_id(mailbox)
            provider = _mailbox_provider(mailbox)
            if channel in e2e_channel_ids and provider == current_provider:
                continue
            reasons = _mailbox_busy_reasons(mailbox)
            if reasons:
                busy.append(f"{_mailbox_label(mailbox)} [{', '.join(reasons)}]")

        if busy:
            raise assertions.AssertionError(
                f"refusing to restart dcserver: live mailbox state outside cell {cell} "
                f"(channel={channel_id}). Active: {busy}."
            )

        global_finalizing = _as_nonnegative_int(detail.get("global_finalizing"))
        last_global_finalizing = global_finalizing
        if global_finalizing <= 0:
            break
        if time.monotonic() >= deadline:
            raise assertions.AssertionError(
                f"refusing to restart dcserver: live mailbox state outside cell {cell} "
                f"(channel={channel_id}). Active: ['global_finalizing={global_finalizing}']."
            )
        time.sleep(poll_interval_s)

    try:
        with urllib.request.urlopen(f"{base_url}/api/sessions", timeout=5) as response:
            payload = json.loads(response.read())
    except Exception:  # noqa: BLE001
        return

    sessions = (
        payload.get("sessions")
        if isinstance(payload, dict)
        else payload
        if isinstance(payload, list)
        else []
    )
    workspace_substring = cell_workspace_substring(cell)
    for session in sessions or []:
        status = str(session.get("status", "")).lower()
        if status not in {"turn_active", "turn_busy", "active"}:
            continue
        session_key = str(session.get("session_key") or "")
        channel = str(session.get("channel_id") or session.get("channelId") or "")
        if channel in e2e_channel_ids:
            continue
        if workspace_substring in session_key:
            continue
        busy.append(session_key or channel or "<unknown>")
    if busy:
        raise assertions.AssertionError(
            f"refusing to restart dcserver: live turn(s) outside cell {cell} "
            f"(channel={channel_id}, global_finalizing={last_global_finalizing}). "
            f"Active: {busy}."
        )


def _boot_incarnation(base_url: str) -> str:
    """Per-process id from detail health; restart proof needs one before and after."""
    status, payload = _read_api_json(base_url, "/api/health/detail", timeout=5)
    value = payload.get("boot_incarnation") if isinstance(payload, dict) else None
    if not isinstance(value, str) or not value.strip():
        raise HarnessEvidenceError(
            f"/api/health/detail HTTP {status} has no boot_incarnation; a restart cannot be proven"
        )
    return value


def restart_dcserver_for_e2e(
    *,
    target: str,
    args: argparse.Namespace,
    base_url: str,
    cell: str,
    channel_id: str,
    require_status: tuple[str, ...] = ("healthy",),
    allowed_degraded_reasons: tuple[str, ...] = (),
) -> dict[str, str]:
    if target not in ("dev", "release"):
        raise assertions.AssertionError(f"unsupported restart target: {target!r}")
    _guard_no_foreign_active_turns(base_url, channel_id, cell)
    before = _boot_incarnation(base_url)

    if args.restart_script:
        script = Path(args.restart_script).expanduser()
        if not script.exists():
            raise assertions.AssertionError(f"restart script not found: {script}")
        proc = subprocess.run(
            [str(script), target],
            check=False,
            capture_output=True,
            text=True,
            timeout=600,
        )
        if proc.returncode != 0:
            raise assertions.AssertionError(
                f"restart script failed for {target} with exit {proc.returncode}\n"
                f"stdout:\n{proc.stdout[-4000:]}\n"
                f"stderr:\n{proc.stderr[-4000:]}"
            )
    else:
        label = "com.agentdesk." + ("release" if target == "release" else "dev")
        proc = subprocess.run(
            ["launchctl", "kickstart", "-k", f"gui/{os.getuid()}/{label}"],
            check=False,
            capture_output=True,
            text=True,
        )
        # A refused kickstart leaves the old server answering health; never pass on it.
        if proc.returncode != 0:
            raise assertions.AssertionError(
                f"launchctl kickstart failed for {label} with exit {proc.returncode}\n"
                f"stdout:\n{proc.stdout[-4000:]}\n"
                f"stderr:\n{proc.stderr[-4000:]}"
            )
    # Same status/reason semantics as assert_health; the default stays healthy-only.
    deadline = time.monotonic() + 90
    while True:
        wait_for_health(
            base_url,
            timeout_s=max(deadline - time.monotonic(), 1.0),
            allowed_statuses=require_status,
            allowed_degraded_reasons=allowed_degraded_reasons,
            target_channel=channel_id,
        )
        after = _boot_incarnation(base_url)
        if after != before:
            return {"target": target, "before": before, "after": after}
        # The old process can still answer health until the kill lands.
        if time.monotonic() >= deadline:
            raise assertions.AssertionError(
                f"dcserver boot_incarnation stayed {before} after the {target} restart; restart not observed"
            )
        time.sleep(2.0)


def _assert_provider_hold_marker_seen(
    record: dict[str, Any] | None,
    *,
    marker: str,
) -> None:
    if not record:
        raise assertions.AssertionError(
            f"provider_hold_marker_seen requires provider_hold_states for {marker!r}"
        )
    states = record.get("provider_hold_states")
    if not isinstance(states, list) or not states:
        raise assertions.AssertionError(
            f"provider_hold_marker_seen requires non-empty provider_hold_states for {marker!r}"
        )
    for state in states:
        if not isinstance(state, dict):
            continue
        if state.get("ok_marker_seen") is True and state.get("ok_marker") == marker:
            return
    raise assertions.AssertionError(
        f"expected provider hold state to observe {marker!r}; states={states!r}"
    )


_PANEL_COMPLETION_PATTERNS = assertions._COMPLETION_CHROME_PATTERNS


def completed_panel_in_place(window: assertions.Window) -> None:
    """Pass completion chrome above the body only as the turn's one panel, seen edited from a
    running state to completed under its own id, with no panel posted again or deleted."""
    def matches(content: Any, patterns: tuple[Any, ...]) -> bool:
        return any(pattern.search(str(content or "")) for pattern in patterns)

    rows = [row for row in window.raw_messages if not assertions.is_our_send(row)]
    completed = [str(row.get("id") or "") for row in rows
                 if matches(row.get("content"), _PANEL_COMPLETION_PATTERNS)]
    deleted = [str(row.get("id") or "") for row in rows
               if str(row.get("id") or "") in window.deleted_ids
               and matches(row.get("content"), assertions._STATUS_PATTERNS)]
    if len(completed) != 1 or deleted:
        raise assertions.AssertionError(
            f"completion panel posted again or deleted: completed={completed} deleted={deleted}"
        )
    if not any(
        str(update.get("id") or "") == completed[0]
        and matches(update.get("after"), _PANEL_COMPLETION_PATTERNS)
        and not matches(update.get("before"), _PANEL_COMPLETION_PATTERNS)
        for update in window.message_updates
    ):
        raise assertions.AssertionError(
            f"completion panel {completed[0]} above the body was not seen edited in place"
        )


def run_assertion(
    spec: dict[str, Any],
    *,
    window: assertions.Window,
    record: dict[str, Any] | None = None,
    enabled_features: frozenset[str] | None = None,
    run_id: str | None = None,
    pending_refetch: Callable[[], None] | None = None,
    observation_context: ObservationContext | None = None,
    provider: str | None = None,
) -> dict[str, Any]:
    def expand_marker(value: str) -> str:
        return value.replace("{run_id}", run_id) if run_id is not None else value

    if not isinstance(spec, dict):
        raise assertions.AssertionError(f"bad assertion spec: {spec!r}")
    gap_key = "no_duplicate_marker_with_known_gap"
    if gap_key in spec and set(spec) != {gap_key}:
        raise assertions.AssertionError(f"unknown known-gap assertion options: {spec!r}")
    required_feature = spec.get("requires_feature")
    if required_feature is not None:
        required_feature = str(required_feature)
        if enabled_features is None:
            raise HarnessEvidenceError(f"feature evidence unavailable: {required_feature}")
        if required_feature not in enabled_features:
            return feature_accounting.skipped_assertion(required_feature)
        spec = {key: value for key, value in spec.items() if key != "requires_feature"}
    if surface_assertions.owns(spec):
        try:
            return surface_assertions.run(spec, record=record, run_id=run_id, read_api=_read_api_json, window=window)
        except surface_assertions.Unevaluable as error:
            raise HarnessEvidenceError(str(error)) from error
    if clear_fresh_session.owns_assertion(spec):
        clear_fresh_session.run_assertion(spec, record=record)
    elif "message_count_between_markers" in spec:
        params = spec["message_count_between_markers"]
        assertions.message_count_between_markers(
            window, low=int(params.get("min", 0)), high=int(params.get("max", 99))
        )
    elif "raw_message_count_between_markers" in spec:
        params = spec["raw_message_count_between_markers"]
        assertions.raw_message_count_between_markers(
            window,
            low=int(params.get("min", 0)),
            high=int(params.get("max", 999)),
            include_our_send=bool(params.get("include_our_send", False)),
        )
    elif "deliver_result" in spec:
        params = spec["deliver_result"]
        rows = (record or {}).get("deliver_results")
        if not isinstance(params, dict) or not params or set(params) - {"delivery", "inject_veto"}:
            raise assertions.AssertionError("deliver_result requires delivery/inject_veto allowed-value lists")
        if not rows:
            raise assertions.AssertionError("deliver_result requires an observed deliver response")
        for key, allowed in params.items():
            if not isinstance(allowed, list) or not allowed or any(row.get(key) not in allowed for row in rows):
                raise assertions.AssertionError(f"deliver_result {key} not in {allowed!r}: {rows!r}")
    elif spec.get("no_placeholder_left"):
        if not hasattr(assertions, "no_placeholder_left"):
            raise assertions.AssertionError("assertion not available yet: no_placeholder_left")
        assertions.no_placeholder_left(window)
    elif spec.get("no_status_chrome"):
        assertions.no_status_chrome(window)
    elif "turn_summary_after_body" in spec:
        params = {key: expand_marker(value) for key, value in spec["turn_summary_after_body"].items()}
        owner = params.pop("output_owner", None)
        if owner is not None and (owner not in {"o", "legacy"} or (record or {}).get("durable_record_probe", {}).get("status") != "evaluated" or record["durable_record_probe"].get("output_owner") != owner):
            raise HarnessEvidenceError("turn summary output owner lacks matching evaluated durable receipt")
        assertions.turn_summary_after_body(window, **params)
    elif "completion_per_turn" in spec:
        if not hasattr(assertions, "completion_per_turn"):
            raise assertions.AssertionError("assertion not available yet: completion_per_turn")
        params = spec["completion_per_turn"]
        marker = params.get("marker")
        assertions.completion_per_turn(window, exact=params.get("exact", 1), marker=expand_marker(marker) if marker is not None else None)
    elif "autonomous_background_turn" in spec:
        params = spec["autonomous_background_turn"]
        if (not isinstance(params, dict) or set(params) != {"armed_marker", "auto_marker"}
                or any(not isinstance(value, str) or not value.strip() for value in params.values())):
            raise assertions.AssertionError("autonomous_background_turn requires armed_marker/auto_marker text")
        if observation_context is None or record is None:
            raise HarnessEvidenceError("autonomous_background_turn requires observation context and result record")
        try:
            binding = source_compare.resolve_binding(
                observation_context.api_base, channel_id=observation_context.channel_id,
                transcript_root=observation_context.transcript_root,
            )
            if binding["provider"] != observation_context.provider or binding["provider"] != "claude":
                raise ValueError("autonomous background evidence requires the exercised Claude binding")
            evidence = source_compare.autonomous_background_turn(
                Path(binding["transcript_path"]), armed_marker=expand_marker(params["armed_marker"]),
                auto_marker=expand_marker(params["auto_marker"]),
            )
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise HarnessEvidenceError(f"autonomous background native evidence failed: {error}") from error
        record["autonomous_background_turn"] = {"binding": binding, **evidence}
    elif "run_marker_counts" in spec:
        run_marker_evidence.check(spec["run_marker_counts"], window=window, record=record, context=observation_context, run_id=run_id, expand=expand_marker, evidence_error=HarnessEvidenceError)
    elif spec.get("no_duplicate_content"):
        assertions.no_duplicate_content(window)
    elif "utf16_chunk_integrity" in spec:
        params = spec["utf16_chunk_integrity"]
        assertions.utf16_chunk_integrity(window, max_units=int(params.get("max_units", 2000)),
                                         min_chunks=int(params.get("min_chunks", 2)))
    elif "text_present" in spec:
        assertions.text_present(window, needle=expand_marker(spec["text_present"]))
    elif "provider_text_present" in spec:
        if provider is None:
            raise assertions.AssertionError("provider_text_present needs the exercised cell provider")
        assertions.provider_text_present(window, needle=expand_marker(spec["provider_text_present"]),
                                         author_id=assertions.provider_bot_id(provider))
    elif "provider_hold_marker_seen" in spec:
        marker = spec["provider_hold_marker_seen"]
        if isinstance(marker, dict):
            marker = marker.get("marker") or marker.get("ok_marker")
        if marker is None:
            raise assertions.AssertionError(
                f"provider_hold_marker_seen requires marker: {spec!r}"
            )
        _assert_provider_hold_marker_seen(record, marker=str(marker))
    elif "raw_text_present" in spec:
        assertions.raw_text_present(window, needle=spec["raw_text_present"])
    elif "raw_text_absent" in spec:
        params = spec["raw_text_absent"]
        if isinstance(params, dict):
            needle = params.get("needle") or params.get("text")
            if needle is None:
                raise assertions.AssertionError(
                    f"raw_text_absent requires needle/text: {spec!r}"
                )
            assertions.raw_text_absent(
                window,
                needle=str(needle),
                include_our_send=bool(params.get("include_our_send", False)),
            )
        else:
            assertions.raw_text_absent(window, needle=str(params))
    elif "marker_absent" in spec:
        params = spec["marker_absent"]
        if isinstance(params, dict):
            marker = params.get("marker")
            if marker is None:
                raise assertions.AssertionError(
                    f"marker_absent requires marker: {spec!r}"
                )
            assertions.marker_absent(
                window,
                marker=str(marker),
                surface=str(params.get("surface", "relay")),
                include_our_send=bool(params.get("include_our_send", False)),
            )
        else:
            assertions.marker_absent(window, marker=str(params))
    elif "relay_bodies_after_local_control" in spec:
        params = spec["relay_bodies_after_local_control"] or {}
        control_id = ((record or {}).get("local_control") or {}).get("control_message_id")
        if not control_id:
            raise assertions.AssertionError("relay_bodies_after_local_control needs a local_control_then_prompt step")
        assertions.relay_bodies_limited_to(
            window,
            after_id=int(control_id),
            containing=[str(n) for n in params.get("containing") or []],
            exact=[str(n) for n in params.get("exact") or []],
        )
    elif "ordered_text_present" in spec:
        # #2838 (P0-2): completeness + ordering of multiple expected fragments.
        needles = spec["ordered_text_present"]
        if not isinstance(needles, list):
            raise assertions.AssertionError(
                f"ordered_text_present must be a list of needles: {spec!r}"
            )
        assertions.ordered_text_present(window, needles=[expand_marker(str(n)) for n in needles])
    elif gap_key in spec:
        params = spec[gap_key]
        if not isinstance(params, dict) or params != {"marker": known_gap.PRE, "known_gap": known_gap.PROFILE}:
            raise assertions.AssertionError(f"unknown known-gap profile/options: {spec!r}")
        try:
            assertions.no_duplicate_marker(window, marker=known_gap.PRE)
        except assertions.AssertionError:
            captures = (record or {}).get("_known_gap_captures")
            binding = (record or {}).get("_known_gap_binding") or {}
            def classify_gap() -> dict[str, Any]:
                decision = known_gap.evaluate_e22_known_gap(
                    captures, run_id=run_id, **{key: binding.get(key) for key in
                        ("scenario", "cell", "channel_id", "expected_channel_id", "bot_id", "after_id")})
                if decision["classification"] in {"KNOWN_GAP", "PENDING"}:
                    current = {m["id"]: m for m in window.raw_messages if known_gap.PRE in m.get("content", "")}
                    captured = {m["id"]: m for m in captures[-1]["pages"][0]["messages"] if m["id"] in decision["message_ids"]}
                    if window.setup_marker_id != decision["setup_id"] or current != captured:
                        raise assertions.AssertionError("E22 duplicate capture/window mismatch")
                return decision
            decision = classify_gap()
            if decision["classification"] == "PENDING":
                deadline, started = decision["deadline_at"], time.monotonic()
                trace = {"refetches": 0, "decisions": [decision], "deadline_at": deadline, "outcome": "FAIL"}
                record.setdefault("known_gap_rechecks", []).append(trace)
                for attempt in (1, 2):
                    if decision["classification"] != "PENDING" or pending_refetch is None:
                        break
                    delay = max(0.0, started + attempt - time.monotonic())
                    if time.time() + delay >= deadline:
                        decision = {"classification": "FAIL", "reason": "pending_expired"}
                        trace["decisions"].append(decision)
                        break
                    time.sleep(delay)
                    if time.time() >= deadline:
                        decision = {"classification": "FAIL", "reason": "pending_expired"}
                        trace["decisions"].append(decision)
                        break
                    trace["refetches"] += 1
                    pending_refetch()
                    # The existing transport is not a total-read deadline. A
                    # late response cannot retroactively resolve this grace.
                    decision = ({"classification": "FAIL", "reason": "pending_expired"}
                                if time.time() >= deadline else classify_gap())
                    trace["decisions"].append(decision)
                trace["outcome"] = "KNOWN_GAP" if decision["classification"] == "KNOWN_GAP" else "FAIL"
            if decision["classification"] != "KNOWN_GAP":
                raise assertions.AssertionError(f"E22 duplicate refused: {decision}") from None
            record.setdefault("known_gaps", []).append(decision)
    elif "no_duplicate_marker" in spec:
        # #2838 (P0-2): catches duplicate-with-differing-header re-emit (e.g.
        # restart-induced or ACK-timeout re-relay) that no_duplicate_content misses.
        assertions.no_duplicate_marker(window, marker=expand_marker(spec["no_duplicate_marker"]))
    elif "body_complete" in spec:
        # #2838 (P0-2): catches a truncated-tail relay on long responses.
        params = spec["body_complete"]
        if not isinstance(params, dict) or "head" not in params or "tail" not in params:
            raise assertions.AssertionError(f"body_complete requires {{head, tail}}: {spec!r}")
        assertions.body_complete(window, head=params["head"], tail=params["tail"])
    elif "relay_latency_within" in spec:
        # #2838 (P0-2): bounds the first→last relay span (catches stalls).
        params = spec["relay_latency_within"]
        max_seconds = params.get("max_seconds") if isinstance(params, dict) else params
        assertions.relay_latency_within(window, max_seconds=float(max_seconds))
    elif "chrome_count" in spec:
        params = spec["chrome_count"]
        if not isinstance(params, dict):
            raise assertions.AssertionError(f"chrome_count requires a mapping: {spec!r}")
        assertions.chrome_count(
            window,
            text=params.get("text"),
            regex=params.get("regex"),
            min_count=int(params.get("min", 0)),
            max_count=(
                int(params["max"])
                if "max" in params and params.get("max") is not None
                else None
            ),
            exact=(
                int(params["exact"])
                if "exact" in params and params.get("exact") is not None
                else None
            ),
            include_our_send=bool(params.get("include_our_send", False)),
        )
    elif "status_panel_after_body" in spec:
        params = spec["status_panel_after_body"]
        if not isinstance(params, dict) or "body_marker" not in params:
            raise assertions.AssertionError(
                f"status_panel_after_body requires body_marker: {spec!r}"
            )
        assertions.status_panel_after_body(
            window,
            body_marker=str(params["body_marker"]),
            panel_regex=str(
                params.get("panel_regex", r"Processing\.\.\.|진행 중|응답 완료|^🟢|^✅|^🔴|^📦")
            ),
        )
    elif "single_status_panel" in spec:
        params = spec["single_status_panel"]
        panel_regex = (
            params.get("panel_regex", r"Processing\.\.\.|진행 중|응답 완료|^🟢|^✅|^🔴|^📦")
            if isinstance(params, dict)
            else r"Processing\.\.\.|진행 중|응답 완료|^🟢|^✅|^🔴|^📦"
        )
        assertions.single_status_panel(window, panel_regex=str(panel_regex))
    elif "completion_chrome_after_body" in spec:
        params = spec["completion_chrome_after_body"]
        body_marker = params.get("body_marker") if isinstance(params, dict) else params
        required = bool(params.get("required", False)) if isinstance(params, dict) else False
        body_marker = expand_marker(str(body_marker))
        trace, bound, last_attempt = None, 10.0, 3
        for attempt in range(last_attempt + 1):
            try:
                assertions.completion_chrome_after_body(
                    window,
                    body_marker=body_marker,
                    required=required,
                )
                break
            except assertions.CompletionOrderError:
                # A panel opened before the body stays above it; it passes only completed in place.
                completed_panel_in_place(window)
                break
            except assertions.AssertionError:
                first = min((at for body, at in (record or {}).get("_body_observations", {}).items()
                             if body_marker in body), default=None)
                if pending_refetch is None or first is None:
                    raise
                if trace is None:
                    trace = {"refetches": 0, "deadline_at": first + bound,
                             "elapsed_s": time.monotonic() - first, "outcome": "FAIL"}
                    record.setdefault("completion_rechecks", []).append(trace)
                if attempt >= last_attempt:
                    trace["outcome"] = "EXHAUSTED"
                    raise
                time.sleep(min(2.0, max(0.0, first + bound - time.monotonic())))
                trace["elapsed_s"] = time.monotonic() - first
                if trace["elapsed_s"] >= bound:
                    trace["outcome"] = "EXHAUSTED"
                    raise
                trace["refetches"] += 1
                try:
                    pending_refetch()
                finally:
                    trace["elapsed_s"] = time.monotonic() - first
                if trace["elapsed_s"] >= bound:
                    trace["outcome"] = "EXHAUSTED"
                    raise
        if trace is not None:
            trace["outcome"] = "PASS"
    elif "body_not_overwritten" in spec:
        assertions.body_not_overwritten(window, marker=str(spec["body_not_overwritten"]))
    elif spec.get("no_suppressed_label_chrome"):
        assertions.no_suppressed_label_chrome(window)
    elif spec.get("no_control_chars"):
        assertions.no_control_chars(window)
    elif spec.get("no_resume_prompt_chrome"):
        assertions.no_resume_prompt_chrome(window)
    elif "fixture_state" in spec:
        fixtures.assert_fixture_state(record, spec["fixture_state"])
    elif "fixture_task_notification" in spec:
        params = spec["fixture_task_notification"]
        if not isinstance(params, dict):
            raise assertions.AssertionError(
                f"fixture_task_notification requires mapping: {spec!r}"
            )
        fixtures.assert_fixture_task_notification(record, params)
    elif "fixture_finalized" in spec:
        fixtures.assert_fixture_finalized(record, spec["fixture_finalized"])
    elif spec.get("fixture_followup_ready"):
        fixtures.assert_fixture_followup_ready(record)
    elif spec.get("fixture_no_health_degradation"):
        fixtures.assert_fixture_no_health_degradation(record)
    elif "fixture_task_complete_finalized" in spec:
        fixtures.assert_fixture_task_complete_finalized(
            record,
            spec["fixture_task_complete_finalized"],
        )
    else:
        raise assertions.AssertionError(f"unknown assertion: {spec!r}")
    return {"status": "pass", "passed": True}


def agent_mode_totals(results: list[dict[str, Any]]) -> dict[str, int]:
    totals = {mode: 0 for mode in AGENT_MODES}
    for result in results:
        mode = str(result.get("agent_mode") or "")
        if mode in totals:
            totals[mode] += 1
    return totals


def coverage_class_totals(results: list[dict[str, Any]]) -> dict[str, int]:
    totals = {coverage: 0 for coverage in COVERAGE_CLASSES}
    for result in results:
        coverage = str(result.get("coverage_class") or "")
        if coverage in totals:
            totals[coverage] += 1
    return totals


def coverage_class_violations(results: list[dict[str, Any]]) -> list[dict[str, Any]]:
    violations: list[dict[str, Any]] = []
    for result in results:
        attribution = result.get("failure_attribution")
        if not isinstance(attribution, dict):
            continue
        if attribution.get("source") != "coverage_class_gate":
            continue
        violations.append(
            {
                "id": result.get("id"),
                "cell": result.get("cell"),
                "provider": result.get("provider"),
                "runtime": result.get("runtime"),
                "coverage_class": result.get("coverage_class"),
                "coverage_class_actual": result.get("coverage_class_actual"),
                "reason": result.get("reason"),
            }
        )
    return violations


def main() -> int:
    if sys.argv[1:2] == ["cell-release"]:
        from tui_relay import cell_release

        return cell_release.main(sys.argv[2:])
    args = parse_args()
    if getattr(args, "herdr_restart_observe_only", None):
        return herdr_restart.run(sys.modules[__name__], args)
    cell = args.cell
    scenarios_dir = Path(args.scenarios)
    if not scenarios_dir.is_dir():
        print(f"[e2e] scenarios dir not found: {scenarios_dir}", file=sys.stderr)
        return 2
    try:
        wanted = validate_scenario_filter(args.filter, scenarios_dir)
    except ValueError as error:
        print(f"[e2e] invalid --filter: {error}", file=sys.stderr)
        return 2
    handoff_to = args.handoff_to_agent or cell_default_agent(cell)
    output_dir = resolve_output_dir(args.output, cell)
    run_id = getattr(args, "run_id", output_dir.name)
    print(f"[e2e] cell={cell} run_id={run_id} output={output_dir}")

    # The SIGKILL scenario never comes from YAML, so no default or filtered sweep can select it.
    scenarios = [midturn_kill.scenario(run_id, cell)] if getattr(args, "midturn_kill", False) else load_scenarios(scenarios_dir, cell=cell)
    if not wanted:
        # E36 claims the whole phase (3540s, exclusive single scenario, a 20s provider hold)
        # and needs --e36-intake-log, so a default sweep cannot carry it. Run it as its own
        # lane: --cell claude-tui --filter E-36 --phase-deadline-s 3540 --e36-intake-log <log>.
        scenarios = [s for s in scenarios if not s.get("e36_normal_intake")]
    if wanted:
        scenarios = [s for s in scenarios if str(s.get("id")) in wanted]
        # An explicit id this cell does not run would otherwise pass as an empty green sweep.
        unmatched = sorted(wanted - {str(s.get("id")) for s in scenarios})
        if unmatched and not args.filter_skip_other_cells:
            print(f"[e2e] --filter id(s) not applicable to {cell}: {', '.join(unmatched)}", file=sys.stderr)
            return 2
    if getattr(args, "phase_deadline_per_turn_s", None):
        args.phase_deadline_s = args.phase_deadline_per_turn_s * sum(
            "send_discord_prompt" in step for scenario in scenarios for step in scenario.get("steps") or []
        )
        print(f"[e2e] phase deadline {args.phase_deadline_s:g}s")
    print(f"[e2e] {len(scenarios)} scenarios applicable to {cell}")
    if not scenarios:
        print(f"[e2e] WARNING: no scenarios matched cell {cell}", file=sys.stderr)

    client = discord.DiscordClient(
        base_url=args.base_url,
        timeout_s=args.turn_start_timeout_s,
        handoff_to_agent=handoff_to,
        handoff_from_agent=args.handoff_from_agent,
    )

    lease_token = f"{cell}-{run_id}"
    if any(s.get("e36_normal_intake") for s in scenarios):
        args._e36_phase_started = time.monotonic()
        if len(scenarios) != 1:
            raise ValueError("E36 requires an exclusive single-scenario phase")
        if cell_runtime(cell) != "herdr":
            normal_intake_evidence.validate(scenarios[0], args)
    results: list[dict[str, Any]] = []
    partial_result_sink: dict[str, Any] = {}
    active_scenario: dict[str, Any] | None = None
    deferred_failure: dict[str, Any] | None = None
    selected_scenario = scenarios[0] if scenarios else {}

    def phase_scenario_id() -> str:
        return str((active_scenario or {}).get("id") or selected_scenario.get("id") or "E-35")

    previous_alarm = _arm_phase_deadline(args.phase_deadline_s, phase_scenario_id) if args.phase_deadline_s else None
    try:
        with lease.acquire(lease_token, cell=cell.replace("-herdr", "-tui")) if not args.dry_run else _null_lease(run_id):
            for scenario in scenarios:
                active_scenario, partial_result_sink = scenario, {}
                print(f"[e2e] running {scenario.get('id')} cell={cell}")
                result = run_scenario(scenario, args=args, run_id=run_id, client=client, partial_result_sink=partial_result_sink)
                results.append(result)
                if (result.get("failure_attribution") or {}).get("classification") == "unevaluable":
                    deferred_failure = result
                    break
                print(f"[e2e]   → {result['status']} {result.get('reason') or ''}")
                if result.get("step_timings"):
                    print(f"[e2e]   steps: {format_step_timings(result['step_timings'])}")
                active_scenario, partial_result_sink = None, {}
    except PhaseDeadlineExpired as error:
        partial = partial_result_sink.get("result")
        result = partial if isinstance(partial, dict) and not any(partial is row for row in results) else {
            "id": phase_scenario_id(), "cell": cell, "provider": cell_provider(cell),
            "runtime": cell_runtime(cell), "status": "fail", "reason": str(error),
            "durable_record_probe": {"status": "unevaluable", "reason": str(error)},
            "dirty_active_residue": {"possible": True, "cleanup_attempted": False},
        }
        result["status"] = "fail"
        result["reason"] = result.get("reason") or str(error)
        if (result.get("failure_attribution") or {}).get("classification") != "unevaluable":
            result["failure_attribution"] = _failure_attribution("harness", result["reason"])
        result.setdefault("completed_at", dt.datetime.now().isoformat(timespec="seconds"))
        results.append(result)
        deferred_failure = result
    except Exception as error:  # lease/safety setup failed before an artifact existed
        if not args.phase_deadline_s:
            raise
        partial = partial_result_sink.get("result") or {}
        scenario_id = str(partial.get("id") or phase_scenario_id())
        reason = f"{scenario_id} phase unevaluable: {type(error).__name__}: {error}"
        results.append({
            **partial,
            "id": scenario_id, "cell": partial.get("cell", cell), "provider": partial.get("provider", cell_provider(cell)),
            "runtime": partial.get("runtime", cell_runtime(cell)), "status": "fail", "reason": reason,
            "durable_record_probe": {"status": "unevaluable", "reason": reason},
            "failure_attribution": _failure_attribution("harness", reason, record=partial),
            "dirty_active_residue": {"possible": True, "cleanup_attempted": False},
        })
    finally:
        if previous_alarm is not None:
            _disarm_phase_deadline(previous_alarm)

    # Always cell-tag the report filename so an orchestrator that passes a
    # shared --output dir for all 4 cells never overwrites a sibling report.
    summary_path = output_dir / f"report.{cell}.json"
    summary = {
        "schema_version": feature_accounting.SCHEMA_VERSION,
        "run_id": run_id,
        "cell": cell,
        "provider": cell_provider(cell),
        "runtime": cell_runtime(cell),
        "channel_id": args.channel_id,
        "provider_identity": provider_identity(cell, args.channel_id),
        "agent_mode_totals": agent_mode_totals(results),
        "coverage_class_totals": coverage_class_totals(results),
        "coverage_class_violations": coverage_class_violations(results),
        "real_provider_contacted": any(
            result.get("real_provider_contacted") is True for result in results
        ),
        "scenarios": results,
        "totals": feature_accounting.totals(results),
    }
    summary_path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
    if deferred_failure is not None:
        print(f"[e2e]   → fail {deferred_failure.get('reason') or ''}")
    print(f"[e2e] report → {summary_path}")
    return 0 if summary["totals"]["fail"] == 0 else 1


class _null_lease:
    def __init__(self, run_id: str):
        self.run_id = run_id

    def __enter__(self):
        return None

    def __exit__(self, *exc):
        return False


if __name__ == "__main__":
    sys.exit(main())
