#!/usr/bin/env python3
"""Post-deploy smoke verdicts for the ``!clear`` transition + continuous-turn scenarios.

``cell-reset`` clears configured TUI cells once, before the smoke's first preflight.
``cell-path`` names the session host the configured cell channel really runs on.
``gateway-ready`` waits, up to a deadline, until the gateway can take Discord input.
``quota`` names the cell provider's quota bucket that ``/api/rate-limits`` reports exhausted.
``preflight`` proves the E2E cell idle, with its O writer accepting, before the deploy smoke posts prompts.
``judge`` folds one ``run_tui_relay.py`` report and the dcserver log bytes
written during that run into one smoke line. Only a fully evidenced clean run
passes; missing or unreadable evidence is a FAIL, never a PASS.

Exit codes: 0 pass/idle/ready/quota exhausted, 1 fail/busy/not ready/quota available, 2 unreadable input, 3 foreign reset lease,
4 failed reset state, 5 confirmed log rotation eligible for one retry.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
from contextlib import ExitStack
from pathlib import Path
from typing import Any, Callable, Iterable

import yaml  # type: ignore[import-untyped]

sys.path.insert(0, str(Path(__file__).resolve().parent))

import provider_quota
import run_tui_relay as cell_driver  # noqa: E402
from post_deploy_relay_continuity import (  # noqa: E402
    SmokeConfigError, _channel_id_from_config, cell_herdr_endpoint, channel_is_herdr, load_channel_id_from_config,
)
from tui_relay import mailbox_evidence, preflight_evidence  # noqa: E402

ANSI_ESCAPE = re.compile(r"\x1b\[[0-9;]*m")
# codex_tui/input.rs readiness timeout detail, carried by the fallback WARN.
COMPOSER_NOT_DETECTED = "reason=composer_not_detected"
# codex_tui/warm_followup.rs log_fallback message.
COLD_RESUME_FALLBACK = "warm follow-up falling back to one cold resume launch"
# The same WARN names a launch-options mismatch kind and, when known, the changed fields.
LAUNCH_OPTIONS_MISMATCH = re.compile(r'launch_options_mismatch="(\w+)"')
CHANGED_FIELDS = re.compile(r'changed_fields="([^"]*)"')
AFTER_CLEAR_LABEL = "AFTER_CLEAR"
LOG_COUNTERS = ("composer_not_detected", "cold_resume")


def scan_log(
    lines: Iterable[str],
    *,
    session: str,
    channel_id: str,
    launch_options: list[str] | None = None,
) -> dict[str, int]:
    """Count warm follow-up failure evidence that names this cell's session or channel.

    Each launch-options fallback is appended to ``launch_options`` as ``kind`` or ``kind(fields)``.
    """

    # The cell session or one of its thread sessions, never a longer sibling name.
    own_session = re.compile(rf"(?<![\w-]){re.escape(session)}(?:-t\d+)?(?![\w-])")
    own_channel = re.compile(rf"(?<!\d){re.escape(channel_id)}(?!\d)")
    counts = dict.fromkeys(LOG_COUNTERS, 0)
    counts["cell_lines"] = 0
    for raw in lines:
        line = ANSI_ESCAPE.sub("", raw).rstrip("\n")
        if not own_session.search(line) and not own_channel.search(line):
            continue
        counts["cell_lines"] += 1
        if COMPOSER_NOT_DETECTED in line:
            counts["composer_not_detected"] += 1
        if COLD_RESUME_FALLBACK in line:
            counts["cold_resume"] += 1
            mismatch = LAUNCH_OPTIONS_MISMATCH.search(line)
            if mismatch and launch_options is not None:
                fields = CHANGED_FIELDS.search(line)
                fields_text = fields.group(1) if fields else ""
                kind = mismatch.group(1)
                launch_options.append(f"{kind}({fields_text})" if fields_text else kind)
    return counts


def _scenario_evidence(
    scenarios_dir: Path, scenario_id: str, run_id: str, cell: str | None = None,
) -> tuple[list[str], list[dict[str, Any]], list[str]]:
    for path in sorted(scenarios_dir.glob("*.yaml")):
        data = yaml.safe_load(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and str(data.get("id")) == scenario_id:
            expand = cell_driver.wait_timeout.expand_markers
            markers = [expand(str(marker), run_id).replace("{run_id}", run_id)
                       for marker in data.get("report_marker_counts") or []]
            planned = cell_driver.clear_fresh_session.plan(data, cell=cell) if cell else {}
            recall = ([data["fresh_session_after_clear"]["recall_marker"]]
                      if planned.get("_clear_fresh_session_planned") else [])
            return markers, expand(planned.get("assertions") or [], run_id), markers + expand(recall, run_id)
    return [], [], []


def expected_markers(scenarios_dir: Path, scenario_id: str, run_id: str) -> list[str]:
    return _scenario_evidence(scenarios_dir, scenario_id, run_id)[0]


def planned_prompts(scenarios_dir: Path, scenario_id: str, run_id: str, cell: str) -> list[str]:
    return _scenario_evidence(scenarios_dir, scenario_id, run_id, cell)[2]


def _label(marker: str) -> str:
    return marker.rstrip("]").rsplit(":", 1)[-1]


def _judge(
    *,
    report: dict[str, Any] | None,
    scenario_id: str,
    markers: list[str] | tuple[str, ...],
    log_counts: dict[str, int] | None,
    driver_rc: int,
    launch_options: Iterable[str] = (),
    cell: str | None = None,
    channel_id: str | None = None,
) -> tuple[str, str]:

    findings: list[str] = []
    result = None
    if report is None:
        findings.append("report unreadable")
    else:
        rows = [row for row in report.get("scenarios") or [] if isinstance(row, dict)]
        result = next((row for row in rows if str(row.get("id")) == scenario_id), None)
        if result is None:
            findings.append("scenario result missing from report")
    if not markers:
        findings.append("scenario declares no report_marker_counts")

    counts = (result or {}).get("marker_counts")
    counts = counts if isinstance(counts, dict) else {}
    # Lookups that kept failing until the deadline saw nothing; a zero count is not a non-delivery.
    unobserved = "fetch transport timeout" in str((result or {}).get("reason") or "")
    marker_parts = []
    for marker in markers:
        label = _label(marker)
        hits = counts.get(marker)
        if marker in counts and hits is None:
            marker_parts.append(f"{label}=not_run")
            findings.append(f"{label} prompt not run")
            continue
        if not isinstance(hits, int) or isinstance(hits, bool):
            marker_parts.append(f"{label}=?")
            findings.append(f"{label} delivery count unobserved")
            continue
        marker_parts.append(f"{label}={hits}")
        if hits == 0 and unobserved:
            findings.append(f"{label} delivery unobserved: fetch transport timeout")
        elif hits == 0 and label == AFTER_CLEAR_LABEL:
            findings.append(f"{label} body withheld after !clear (0 deliveries)")
        elif hits == 0:
            findings.append(f"{label} body not delivered")
        elif hits > 1:
            findings.append(f"{label} body duplicated ({hits} deliveries)")
        elif hits != 1:
            findings.append(f"{label} invalid delivery count ({hits})")

    observed_cell = cell or (result or {}).get("cell") or (report or {}).get("cell", "")
    missing_excerpt = False
    if observed_cell.endswith("-herdr"):
        log_part = "herdr=detail+CLI"
        if sorted(_label(marker) for marker in markers) != ["AFTER_CLEAR", "T1", "T2"]:
            findings.append("Herdr smoke requires T1, T2 and AFTER_CLEAR delivery counts")
        observations = (result or {}).get("herdr_observations")
        try:
            if not isinstance(observations, list) or len(observations) < 2:
                raise ValueError("preflight/post-turn observations missing")
            expected_channel = channel_id or (report or {}).get("channel_id") or (result or {}).get("channel_id")
            if not expected_channel:
                raise ValueError("target channel missing")
            for evidence in observations:
                if (evidence.get("surface") != "GET /api/health/detail" or evidence.get("validated") is not True
                        or evidence.get("status_surface") != "agentdesk herdr status"
                        or type(evidence.get("current_input_holds")) is not int
                        or evidence["current_input_holds"] != 0):
                    raise ValueError("detail/CLI evidence incomplete")
                cell_driver.herdr.clean_turn(evidence.get("herdr", {}))
            provider = cell_driver.cell_provider(observed_cell)
            cell_driver.herdr.execution_identity(observations[-1], channel=expected_channel, provider=provider)
            cell_driver.herdr.validate_warm_turn_lineage((result or {}).get("herdr_turn_lineage"),
                                                          channel=expected_channel, provider=provider)
        except (ValueError, TypeError, AttributeError, cell_driver.assertions.AssertionError) as error:
            findings.append(f"Herdr observation unavailable: {error}")
    elif log_counts is None:
        log_part = "log=unavailable"
        missing_excerpt = True
    else:
        log_part = " ".join(f"{key}={log_counts.get(key, 0)}" for key in LOG_COUNTERS)
        launch_option_parts = list(launch_options)
        if launch_option_parts:
            log_part += " launch_options=" + ";".join(launch_option_parts)
        if any(log_counts.get(key, 0) for key in LOG_COUNTERS):
            findings.append("warm follow-up readiness timeout/cold resume in dcserver log")
        # Every turn logs its channel; none means the excerpt is not this server's run.
        if not log_counts.get("cell_lines", 0):
            findings.append("dcserver log excerpt has no line for this cell")

    status = (result or {}).get("status")
    if status != "pass":
        reason = str((result or {}).get("reason") or "").replace("\n", " ")[:300]
        findings.append(f"scenario status={status or 'missing'}" + (f": {reason}" if reason else ""))
    if driver_rc != 0:
        findings.append(f"driver rc={driver_rc}")
    for refusal in (result or {}).get("input_refusals") or []:
        findings.append(f"input refusal: {str(refusal.get('content') or '')[:300]}")

    detail = f"deliveries {' '.join(marker_parts) or 'none'} {log_part}"
    steps = f"steps: {cell_driver.format_step_timings((result or {}).get('step_timings'))}"
    verdict = "FAIL" if findings else ("MISSING_LOG" if missing_excerpt else "PASS")
    if missing_excerpt:
        findings.append("dcserver log excerpt unavailable")
    if findings:
        detail += "; " + "; ".join(findings) + ";"
    return verdict, f"{detail} {steps}"


def judge(**evidence: Any) -> tuple[bool, str]:
    verdict, detail = _judge(**evidence)
    return verdict == "PASS", detail


def classify(
    *, report: dict[str, Any] | None, scenario_id: str, cell: str, channel_id: str,
    run_id: str, driver_rc: int, markers: list[str] | tuple[str, ...] = (),
    log_counts: dict[str, int] | None = None, launch_options: Iterable[str] = (), log_attempt: str | None = None,
    assertion_specs: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """Bind the report to this run, cell and channel, then judge what the user saw; unbound fails."""
    outcome = {"classification": "FAIL", "observed_reason": "evidence incomplete"}
    rows = report.get("scenarios") if isinstance(report, dict) else None
    if (not run_id or not isinstance(rows, list) or len(rows) != 1
            or report.get("run_id") != run_id or report.get("cell") != cell
            or str(report.get("channel_id")) != str(channel_id)):
        return outcome
    row = rows[0]
    if (not isinstance(row, dict) or row.get("id") != scenario_id
            or row.get("run_id") != run_id or row.get("cell") != cell
            or str(row.get("channel_id")) != str(channel_id)):
        return outcome
    violations = report.get("coverage_class_violations")
    if (not isinstance(violations, list) or violations or row.get("teardown_error")
            or row.get("dirty_active_residue")):
        return outcome
    verdict, detail = _judge(report=report, scenario_id=scenario_id, markers=markers, log_counts=log_counts,
                             driver_rc=driver_rc, cell=cell, channel_id=channel_id, launch_options=launch_options)
    if log_attempt and (verdict == "MISSING_LOG" or (log_attempt == "retry" and verdict == "PASS")):
        idle, checks = row.get("post_scenario_idle"), row.get("assertions")
        observed = ([check.get("spec") for check in checks if isinstance(check, dict) and check.get("passed") is True]
                    if isinstance(checks, list) else [])
        if (not isinstance(idle, dict) or idle.get("status") != "idle" or idle.get("queue_files_clear") is not True
                or str(idle.get("channel_id")) != str(channel_id) or idle.get("provider") != cell_driver.cell_provider(cell)
                or row.get("clear_refusal") or row.get("failure_attribution")
                or not assertion_specs or not observed or len(observed) != len(checks)
                or any(spec not in observed for spec in [*assertion_specs, {"post_scenario_cell_idle": True}])):
            return {"classification": "FAIL", "observed_reason": f"{detail}; assertions or cleanup unproven"}
        if verdict == "MISSING_LOG" and log_attempt == "rotated":
            return {"classification": "RETRY", "observed_reason": f"{detail}; log fingerprint changed"}
    outcome.update(classification="PASS" if verdict == "PASS" else "FAIL", observed_reason=detail)
    return outcome


def cell_path(config_path: Path, cell: str, channel_id: str) -> str:
    """The session host the configured cell channel runs on: ``herdr`` when Herdr owns it."""
    if channel_is_herdr(config_path, cell, channel_id):
        return "herdr"
    if cell_driver.cell_runtime(cell) == "herdr":
        raise SmokeConfigError("Herdr cell has no configured local endpoint binding")
    return cell_driver.cell_runtime(cell)


def cell_endpoint(config_path: Path, cell: str, channel_id: str) -> str:
    endpoint = cell_herdr_endpoint(config_path, cell, channel_id)
    if not endpoint:
        raise SmokeConfigError("Herdr cell endpoint is not configured")
    return endpoint


def gateway_observation(detail: Any, *, provider: str, channel_id: str) -> str | None:
    """Why /api/health/detail does not yet show a recovered, connected gateway; None when it does."""
    if not isinstance(detail, dict):
        return "health detail is not an object"
    if detail.get("fully_recovered") is not True:
        return "startup recovery not finished"
    providers = detail.get("providers")
    if not isinstance(providers, list):
        return "providers missing"
    gateways = [p for p in providers if isinstance(p, dict) and p.get("runtime_role") == "gateway"]
    if not any(p.get("name") == provider for p in gateways):
        return f"no {provider} gateway provider"
    waiting = sorted(str(p.get("name")) for p in gateways if p.get("connected") is not True)
    if waiting:
        return f"gateway not connected: {', '.join(waiting)}"
    return _target_writer_observation(detail, provider=provider, channel_id=channel_id)


def _target_writer_observation(detail: dict[str, Any], *, provider: str, channel_id: str) -> str | None:
    target = cell_driver._target_writer_rows(detail, provider=provider, channel_id=channel_id)  # noqa: SLF001
    if target is None:
        return "target writer readiness unavailable"
    if len(target) != 1:
        return f"target writer {provider}:{channel_id} missing or ambiguous"
    if target[0].get("accepts") is not True:
        return f"target writer {provider}:{channel_id} not accepting: {target[0].get('hold_reason') or 'unreported'}"
    return None


def writer_not_ready(detail: Any, *, provider: str, channel_id: str) -> str | None:
    """Why the target's O writer refuses input now; None when it accepts or no O writer owns it."""
    rows = cell_driver._target_writer_rows(detail, provider=provider, channel_id=channel_id)  # noqa: SLF001
    if rows is None:
        return "target writer readiness unavailable"
    if len(rows) > 1:
        return f"target writer {provider}:{channel_id} ambiguous"
    refusal = cell_driver.wait_timeout.writer_refusal(rows)
    return refusal and f"target writer {provider}:{channel_id} not accepting: {refusal}"


def wait_gateway_ready(
    *, base_url: str, cell: str, channel_id: str, deadline_s: float, interval_s: float = 2.0,
    clock: Callable[[], float] = time.monotonic, sleep: Callable[[float], None] = time.sleep,
) -> tuple[bool, str]:
    """Poll until the gateway and target writer accept input and a channel read answers in time.

    The read is the one every scenario wait polls, so a server that cannot answer it yet is not ready.
    """
    started = clock()
    observation = "not observed"
    while True:
        remaining = deadline_s - (clock() - started)
        if remaining <= 0:
            return False, f"not ready after {clock() - started:.1f}s: {observation}"
        request_s = max(0.1, min(10.0, remaining))
        try:
            _, detail = cell_driver._read_api_json(base_url, "/api/health/detail", timeout=request_s)  # noqa: SLF001
            observation = gateway_observation(detail, provider=cell_driver.cell_provider(cell), channel_id=channel_id)
            remaining = deadline_s - (clock() - started)
            if observation is None and remaining <= 0:
                observation = "health detail answered after the deadline"
            if observation is None and remaining > 0:
                read_started = clock()
                client = cell_driver.discord.DiscordClient(base_url=base_url, timeout_s=max(0.1, min(10.0, remaining)))
                client.fetch_messages(channel_id, limit=1)
                # A read that answers only after the deadline does not make the gateway ready in time.
                if clock() - started <= deadline_s:
                    return True, (f"ready after {clock() - started:.1f}s "
                                  f"(gateway connected; target writer accepts; Discord read {clock() - read_started:.1f}s)")
                observation = "Discord read answered after the deadline"
        except Exception as error:  # noqa: BLE001 - an unanswered probe is "not ready yet"
            observation = f"{type(error).__name__}: {error}"[:300]
        print(f"gateway-ready waiting {clock() - started:.1f}s: {observation}", flush=True)
        remaining = deadline_s - (clock() - started)
        if remaining <= 0:
            continue
        sleep(min(interval_s, remaining))


class StuckTurn(ValueError):
    pass


def cell_session_busy_reasons(*, cell: str, channel_id: str, sessions_payload: Any,
                              base_url: str | None = None) -> list[str]:
    """Use E-1's session status and channel/workspace matching for both idle checks."""
    sessions = sessions_payload.get("sessions") if isinstance(sessions_payload, dict) else sessions_payload
    if not isinstance(sessions, list):
        raise ValueError("sessions payload is not a list")
    workspace = cell_driver.cell_workspace_substring(cell)
    busy = []
    for session in sessions:
        if not isinstance(session, dict):
            continue
        status = str(session.get("status") or "").lower()
        if status not in {"turn_active", "turn_busy", "active"}:
            continue
        key = str(session.get("session_key") or "")
        channel = str(session.get("channel_id") or session.get("channelId") or "")
        agent = cell_driver.cell_default_agent(cell)
        target = channel == str(channel_id) if channel else session.get("agent_id") == agent
        if target and status == "turn_active" and base_url and session.get("provider") in (None, cell_driver.cell_provider(cell)):
            code, turn = cell_driver._read_api_json(base_url, f"/api/agents/{agent}/turn")
            presence = turn.get("turn_presence") if code == 200 and isinstance(turn, dict) else None
            if isinstance(presence, dict) and presence.get("activity") == "idle":
                raise StuckTurn(f"{cell} channel={channel_id} status=turn_active turn_presence=idle")
        if target or workspace in key:
            busy.append(f"session {key or channel or '<unknown>'} status={status}")
    return busy


def _cell_guard(args: argparse.Namespace) -> int:
    """Preserve E-1's snapshot guard exit codes: 0 busy, 1 idle, 2 unreadable."""
    try:
        detail = json.loads(Path(args.health_detail).read_text(encoding="utf-8"))
        sessions = json.loads(Path(args.sessions).read_text(encoding="utf-8"))
        mailboxes = detail.get("mailboxes") if isinstance(detail, dict) else None
        if not isinstance(mailboxes, list):
            raise ValueError("health/detail mailboxes is not a list")
        provider = cell_driver.cell_provider(args.cell)
        busy = [f"mailbox {provider}:{args.channel_id} [{', '.join(reasons)}]"
                for box in mailboxes if isinstance(box, dict)
                and cell_driver._mailbox_channel_id(box) == str(args.channel_id)  # noqa: SLF001
                and cell_driver._mailbox_provider(box) == provider  # noqa: SLF001
                if (reasons := cell_driver._mailbox_busy_reasons(box))]  # noqa: SLF001
        busy.extend(cell_session_busy_reasons(cell=args.cell, channel_id=args.channel_id, sessions_payload=sessions,
                                              base_url=args.base_url))
    except StuckTurn as error:
        print(error)
        return 4
    except Exception as error:  # noqa: BLE001 - unreadable snapshots never prove idle
        print(f"{type(error).__name__}: {error}", file=sys.stderr)
        return 2
    if busy:
        print("; ".join(busy))
        return 0
    return 1


def preflight_busy_reasons(
    *, base_url: str, cell: str, channel_id: str, runtime_root: Path | None = None,
    herdr_endpoint: str | None = None, herdr_status_bin: str = "agentdesk", capture_failure: bool = False,
    herdr_allowed_degraded_reason: list[str] | None = None, herdr_foreign_degraded_only: bool = False,
) -> list[str]:
    """Busy reasons for the cell; an absent mailbox is idle, as the E-1 guard treats it."""

    if cell_driver.cell_runtime(cell) == "herdr":
        args = argparse.Namespace(base_url=base_url, cell=cell, channel_id=channel_id,
                                  herdr_endpoint=herdr_endpoint, herdr_status_bin=herdr_status_bin,
                                  herdr_allowed_degraded_reason=herdr_allowed_degraded_reason,
                                  herdr_foreign_degraded_only=herdr_foreign_degraded_only,
                                  capture_preflight_failure=capture_failure, measure_target_mailbox=True)
        observed = cell_driver.herdr.observe(cell_driver, args, cold=True)
        return observed["target_mailbox_busy_reasons"]
    if runtime_root is None:
        raise ValueError("legacy preflight requires --queue-runtime-root")
    provider = cell_driver.cell_provider(cell)
    detail = cell_driver._read_health_detail(base_url)  # noqa: SLF001
    mailboxes = detail.get("mailboxes")
    if not isinstance(mailboxes, list):
        raise ValueError("/api/health/detail mailboxes is not a list")
    targets = [
        mailbox for mailbox in mailboxes
        if isinstance(mailbox, dict)
        and cell_driver._mailbox_channel_id(mailbox) == str(channel_id)  # noqa: SLF001
        and cell_driver._mailbox_provider(mailbox) == provider  # noqa: SLF001
    ]
    busy = [
        f"mailbox {provider}:{channel_id} {reason}"
        for mailbox in targets
        for reason in cell_driver._mailbox_busy_reasons(mailbox)  # noqa: SLF001
    ]
    busy.extend(
        cell_driver._runtime_queue_violations(  # noqa: SLF001
            runtime_root=runtime_root, provider=provider, channel_id=str(channel_id), mailboxes=targets,
            persisted_queues=detail.get("persisted_queues"),
        )
    )
    return busy


def _preflight_failed(args, rc, text, *, stage, detail=None, observation=None):
    if args.failure_json:
        observation = observation or preflight_evidence.capture(stage, detail, channel=args.channel_id)
        print(json.dumps(observation))
    else:
        print(text)
    return rc


def _load_report(path: Path) -> dict[str, Any] | None:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return payload if isinstance(payload, dict) else None


class CellResetBusy(RuntimeError):
    """Another E2E driver owns the cell; reset must yield without HTTP traffic."""


def cell_reset(*, base_url: str, cell: str, channel_id: str, config_path: Path,
               runtime_root: Path | None = None) -> None:
    """Reset only an idle dedicated cell and verify its acknowledgment."""
    target = f"cell={cell} channel={channel_id}"

    def log(action: str) -> None:
        print(f"cell-reset {target} {action}", flush=True)

    if cell not in {"claude-herdr", "codex-herdr"}:
        log("skipped: reset only supports dedicated Herdr smoke cells")
        return
    # The smoke resolver binds these fixed E2E agent IDs, never a caller-selected agent.
    config = yaml.safe_load(config_path.read_text(encoding="utf-8"))
    if _channel_id_from_config(config, cell, config_path) != str(channel_id):
        raise ValueError("channel outside configured E2E allowlist")
    if not channel_id.isdecimal() or int(channel_id) <= 0:
        raise ValueError("invalid channel in E2E allowlist")
    log("allowlist accepted: configured E2E cell channel")
    hosts = config.get("session_hosts", {})
    herdr = hosts.get("herdr", {}) if isinstance(hosts, dict) else None
    channels = herdr.get("channels", {}) if isinstance(herdr, dict) else None
    if not isinstance(channels, dict):
        raise ValueError("Herdr channels mapping unreadable")
    if not cell_driver.channel_reset.preserve_herdr_session(
            channel_id=channel_id, configured_channels=[str(key) for key in channels], log=lambda _action: None):
        raise ValueError("dedicated cell has no Herdr channel binding")
    with ExitStack() as held:
        try:
            held.enter_context(cell_driver.lease.acquire(f"cell-reset-{os.getpid()}", cell=cell))
        except RuntimeError as error:
            if str(error).startswith("existing lease at "):
                raise CellResetBusy(f"skipped: foreign active turn on cell ({error})") from error
            raise
        log("cell lease acquired: exclude concurrent E2E drivers through clear ACK")
        held.callback(log, "cell lease releasing: reset finished or refused")
        _reset_cell_turn(base_url=base_url, cell=cell, channel_id=channel_id, runtime_root=runtime_root, log=log)


def _reset_cell_turn(*, base_url: str, cell: str, channel_id: str, runtime_root: Path | None,
                     log: Callable[[str], None]) -> None:
    provider = cell_driver.cell_provider(cell)
    detail = cell_driver._read_health_detail(base_url)
    boxes = detail.get("mailboxes")
    if not isinstance(boxes, list):
        raise ValueError("mailbox evidence unavailable")
    targets = [box for box in boxes if isinstance(box, dict)
               and cell_driver._mailbox_channel_id(box) == str(channel_id)
               and cell_driver._mailbox_provider(box) == provider]
    if len(targets) != 1 or targets[0].get("has_cancel_token") is not False or (
            targets[0].get("agent_turn_status") not in mailbox_evidence.IDLE_MAILBOX_STATUSES
            or targets[0].get("queue_depth") != 0 or type(targets[0].get("queue_holds_input")) is not bool):
        raise ValueError("active or unobserved mailbox; !clear refused")
    reasons = cell_driver._mailbox_busy_reasons(targets[0])
    if runtime_root is not None:
        reasons.extend(cell_driver._runtime_queue_violations(
            runtime_root=runtime_root, provider=provider, channel_id=str(channel_id), mailboxes=targets,
            persisted_queues=detail.get("persisted_queues"),
        ))
    clearable = {"inflight_state_present=true", "queue_holds_input=true"}
    if any(reason.removeprefix(f"mailbox {provider}:{channel_id} ") not in clearable for reason in reasons):
        raise ValueError("live work or unreadable queue; !clear refused")
    sessions = cell_driver._read_api_json(base_url, "/api/sessions")[1]
    active = cell_session_busy_reasons(cell=cell, channel_id=channel_id, sessions_payload=sessions, base_url=base_url)
    if not reasons and not active:
        log("reset not needed: preserve warm session")
        return
    client = cell_driver.discord.DiscordClient(base_url=base_url)
    log("!clear requested: discard dedicated E2E session")
    sent = client.send(channel_id, "!clear")
    after = str(sent.get("message_id") or sent.get("id") or "")
    if not after.isdecimal() or int(after) <= 0:
        raise ValueError("!clear send identity unavailable")
    prefixes = ("세션을 초기화했어요", *cell_driver.herdr.CLEAR_REFUSAL_PREFIXES)
    reply, _ = client.wait_for_message(
        channel_id, after_id=after, timeout_s=30, poll_interval_s=1,
        predicate=lambda row: (not cell_driver.assertions.is_our_send(row)
                               and cell_driver.herdr.clear_reply(row, prefixes, after=int(after), channel=channel_id)),
    )
    if reply is None:
        raise ValueError("!clear ack unavailable; reset unconfirmed")
    if cell_driver.herdr.clear_refusal([reply], after=int(after), channel=channel_id):
        raise ValueError("!clear refused; reset unconfirmed")
    log("!clear ack confirmed: session reset completed")


def _reset_smoke_cells(args: argparse.Namespace) -> int:
    results: dict[str, Any] = {}
    for cell in dict.fromkeys(args.cell):
        channel = None
        try:
            if cell not in {"claude-herdr", "codex-herdr"}:
                print(f"cell-reset cell={cell} skipped: not a Herdr cell", flush=True)
            else:
                channel = load_channel_id_from_config(Path(args.config), cell)
                cell_reset(base_url=args.base_url, cell=cell, channel_id=channel, config_path=Path(args.config),
                           runtime_root=Path(args.queue_runtime_root) if args.queue_runtime_root else None)
            results[cell] = {"status": "ready", "channel_id": channel, "reason": "reset complete or unnecessary"}
        except StuckTurn as error:
            results[cell] = {"status": "failed", "channel_id": channel, "reason": str(error), "stuck": True}
        except CellResetBusy as error:
            results[cell] = {"status": "skipped", "channel_id": channel, "reason": str(error)}
        except SmokeConfigError as error:
            results[cell] = {"status": "failed" if cell == args.cell[0] else "skipped",
                             "channel_id": channel, "reason": f"E2E allowlist unavailable: {error}"}
        except Exception as error:  # noqa: BLE001 - isolate reset failures to their target cell
            results[cell] = {"status": "failed", "channel_id": channel, "reason": f"{type(error).__name__}: {error}"}
        results[cell]["relay"] = cell == args.cell[0]
        print(f"cell-reset cell={cell} {results[cell]['status']}: {results[cell]['reason']}", flush=True)
    relay = results[args.cell[0]]
    try:
        # E-1 must read observations made after !clear, rather than its earlier API probes.
        for output, path in ((args.health_detail_output, "/api/health/detail"), (args.sessions_output, "/api/sessions")):
            if output and relay["status"] == "ready":
                _, payload = cell_driver._read_api_json(args.base_url, path)  # noqa: SLF001
                Path(output).write_text(json.dumps(payload), encoding="utf-8")
                print(f"cell-reset snapshot refreshed: {path}", flush=True)
    except Exception as error:  # noqa: BLE001 - unreadable relay observations block only the relay cell
        relay.update(status="failed", reason=f"snapshot refresh failed: {error}")
        print(f"cell-reset cell={args.cell[0]} failed: {relay['reason']}", flush=True)
    if args.state_output:
        try:
            Path(args.state_output).write_text(json.dumps(results), encoding="utf-8")
        except OSError as error:
            print(f"cell-reset failed: state output unavailable: {error}", flush=True)
            return 2
    return {"ready": 0, "skipped": 3, "failed": 2}[relay["status"]]


def reset_status(path: Path, cell: str, channel_id: str) -> tuple[int, str]:
    """A failed/foreign reset blocks only its cell, including after a partial cleanup."""
    try:
        record = json.loads(path.read_text(encoding="utf-8"))[cell]
        status, reason = record["status"], record["reason"]
        if status not in {"ready", "skipped", "failed"} or not isinstance(reason, str):
            raise ValueError("invalid reset outcome")
        if record["channel_id"] is not None and record["channel_id"] != channel_id:
            raise ValueError("reset channel changed")
        if status == "failed" and record.get("relay") is True and not record.get("stuck"):
            return 1, f"skipped: blocked by E-1 FAIL ({reason})"
        return {"ready": 0, "skipped": 1, "failed": 4}[status], f"cell-reset cell={cell} {status}: {reason}"
    except (OSError, ValueError, KeyError, TypeError) as error:
        return 4, f"cell-reset state unavailable for {cell}: {error}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    guard = sub.add_parser("cell-guard")
    guard.add_argument("--health-detail", required=True)
    guard.add_argument("--sessions", required=True)
    guard.add_argument("--base-url", required=True)
    guard.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
    guard.add_argument("--channel-id", required=True)
    reset = sub.add_parser("cell-reset")
    reset.add_argument("--base-url", required=True)
    reset.add_argument("--config", required=True)
    reset.add_argument("--cell", required=True, action="append", choices=cell_driver.SUPPORTED_CELLS)
    reset.add_argument("--health-detail-output")
    reset.add_argument("--sessions-output")
    reset.add_argument("--queue-runtime-root")
    reset.add_argument("--state-output")
    status = sub.add_parser("reset-status")
    status.add_argument("--reset-state", required=True)
    status.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
    status.add_argument("--channel-id", required=True)
    for name in ("cell-path", "cell-endpoint"):
        lookup = sub.add_parser(name)
        lookup.add_argument("--config", required=True)
        lookup.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
        lookup.add_argument("--channel-id", required=True)
    quota = sub.add_parser("quota")
    quota.add_argument("--base-url", required=True)
    quota.add_argument("--channel-id", required=True)
    quota.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
    ready = sub.add_parser("gateway-ready")
    ready.add_argument("--base-url", required=True)
    ready.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
    ready.add_argument("--channel-id", required=True)
    ready.add_argument("--deadline-s", type=float, required=True)
    pre = sub.add_parser("preflight")
    pre.add_argument("--base-url", required=True)
    pre.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
    pre.add_argument("--channel-id", required=True)
    pre.add_argument("--queue-runtime-root")
    pre.add_argument("--herdr-endpoint", default=os.environ.get("AGENTDESK_E2E_HERDR_ENDPOINT"))
    pre.add_argument("--herdr-status-bin", default=os.environ.get("AGENTDESK_E2E_HERDR_STATUS_BIN", "agentdesk"))
    pre.add_argument("--reset-state")
    pre.add_argument("--require-writer-ready", action="store_true",
                     help="require exactly one accepting writer for the target channel")
    pre.add_argument("--failure-json", action="store_true")
    cell_driver.herdr.add_degraded_reason_arguments(pre)
    jud = sub.add_parser("judge")
    jud.add_argument("--config")
    jud.add_argument("--run-id")
    jud.add_argument("--report", required=True)
    jud.add_argument("--scenarios", required=True)
    jud.add_argument("--scenario", required=True)
    jud.add_argument("--cell", required=True, choices=cell_driver.SUPPORTED_CELLS)
    jud.add_argument("--channel-id", required=True)
    jud.add_argument("--log-excerpt", default="")
    jud.add_argument("--log-attempt", choices=("rotated", "retry"))
    jud.add_argument("--driver-rc", type=int, required=True)
    args = parser.parse_args(argv)
    if args.command == "judge" and args.log_attempt and not args.config:
        jud.error("--log-attempt requires --config")
    if args.command == "preflight":
        cell_driver.herdr.validate_arguments(pre, args)

    if args.command == "cell-guard":
        return _cell_guard(args)

    if args.command == "cell-reset":
        return _reset_smoke_cells(args)

    if args.command in ("cell-path", "cell-endpoint"):
        lookup_cell = cell_path if args.command == "cell-path" else cell_endpoint
        try:
            print(lookup_cell(Path(args.config), args.cell, args.channel_id))
        except (OSError, ValueError, yaml.YAMLError) as error:
            print(f"{type(error).__name__}: {error}", file=sys.stderr)
            return 2
        return 0

    if args.command == "quota":
        exhausted = provider_quota.exhausted(
            args.base_url, cell_driver.cell_provider(args.cell), args.channel_id,
            format_reset=lambda reset: reset.strftime("%m-%d %H:%M KST")
        )
        print(exhausted or "available")
        return 0 if exhausted else 1

    if args.command == "gateway-ready":
        ready_now, detail = wait_gateway_ready(base_url=args.base_url, cell=args.cell,
                                               channel_id=args.channel_id, deadline_s=args.deadline_s)
        print(f"gateway-ready {'ok' if ready_now else 'FAIL'}: {detail}", flush=True)
        return 0 if ready_now else 1

    if args.command == "reset-status" or (args.command == "preflight" and args.reset_state):
        rc, detail = reset_status(Path(args.reset_state), args.cell, args.channel_id)
        if args.command == "reset-status":
            print(detail)
            return rc
        if rc:
            return _preflight_failed(args, rc, detail, stage="reset_state")

    if args.command == "preflight":
        detail = None
        try:
            detail = cell_driver._read_health_detail(args.base_url)  # noqa: SLF001
            observe_writer = _target_writer_observation if args.require_writer_ready else writer_not_ready
            writer = observe_writer(detail, provider=cell_driver.cell_provider(args.cell), channel_id=args.channel_id)
            active = cell_session_busy_reasons(
                cell=args.cell, channel_id=args.channel_id, base_url=args.base_url,
                sessions_payload=cell_driver._read_api_json(args.base_url, "/api/sessions")[1],
            )
            busy = []
            if writer is None or not args.require_writer_ready:
                busy = preflight_busy_reasons(
                    base_url=args.base_url,
                    cell=args.cell,
                    channel_id=args.channel_id,
                    runtime_root=Path(args.queue_runtime_root) if args.queue_runtime_root else None,
                    herdr_endpoint=args.herdr_endpoint, herdr_status_bin=args.herdr_status_bin,
                    capture_failure=args.failure_json,
                    herdr_allowed_degraded_reason=args.herdr_allowed_degraded_reason,
                    herdr_foreign_degraded_only=args.herdr_foreign_degraded_only,
                )
                if not busy:
                    busy.extend(active)
        except StuckTurn as error:
            return _preflight_failed(args, 4, str(error), stage="preflight", detail=detail)
        except Exception as error:  # noqa: BLE001 - any unreadable snapshot is "not proven idle"
            return _preflight_failed(args, 2, f"unreadable: {type(error).__name__}: {error}",
                                     stage="health_read" if detail is None else "preflight", detail=detail,
                                     observation=getattr(error, "herdr_preflight_failure", None))
        # A refusing writer is the cause even when its held input also leaves the queue busy.
        if writer:
            return _preflight_failed(args, 1, "writer not ready: " + "; ".join([writer, *busy]),
                                     stage="writer_not_ready", detail=detail)
        if busy:
            return _preflight_failed(args, 1, "busy: " + "; ".join(busy), stage="busy", detail=detail)
        print("idle")
        return 0

    report = _load_report(Path(args.report))
    run_id = str((report or {}).get("run_id") or "")
    markers, specs, _ = _scenario_evidence(Path(args.scenarios), args.scenario, run_id,
                                           args.cell if args.log_attempt else None) if run_id else ([], [], [])
    log_counts = None
    launch_options: list[str] = []
    if args.log_excerpt and cell_driver.cell_runtime(args.cell) != "herdr":
        try:
            with open(args.log_excerpt, encoding="utf-8", errors="replace") as handle:
                log_counts = scan_log(
                    handle,
                    session=cell_driver.cell_session_name(args.cell),
                    channel_id=str(args.channel_id),
                    launch_options=launch_options,
                )
        except OSError:
            log_counts = None
    evidence = dict(report=report, scenario_id=args.scenario, markers=markers, log_counts=log_counts,
                    driver_rc=args.driver_rc, launch_options=launch_options, cell=args.cell, channel_id=args.channel_id)
    path_part = ""
    if args.config:
        outcome = classify(**evidence, run_id=args.run_id or "", log_attempt=args.log_attempt, assertion_specs=specs)
        verdict, detail = outcome["classification"], outcome["observed_reason"]
        try:
            path_part = f" path={cell_path(Path(args.config), args.cell, args.channel_id)}"
        except (OSError, ValueError, yaml.YAMLError) as error:
            path_part, verdict = " path=unreadable", "FAIL"
            detail += f"; configured session host unreadable: {type(error).__name__}: {error}"
    else:
        passed, detail = judge(**evidence)
        verdict = "PASS" if passed else "FAIL"
    print(f"relay {args.scenario} cell={args.cell} result={'pass' if verdict == 'PASS' else verdict}{path_part} {detail}")
    return {"PASS": 0, "FAIL": 1, "RETRY": 5}[verdict]


if __name__ == "__main__":
    sys.exit(main())
