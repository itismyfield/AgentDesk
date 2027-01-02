#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import os
import sys
import time
from pathlib import Path
from typing import Any, Callable

import yaml  # type: ignore[import-untyped]

sys.path.insert(0, str(Path(__file__).resolve().parent))

import provider_quota
import run_tui_relay as cell_driver  # noqa: E402
from post_deploy_relay_continuity import (  # noqa: E402
    SmokeConfigError, load_channel_id_from_config,
)
from tui_relay import channel_reset, mailbox_evidence, preflight_evidence  # noqa: E402

DEPLOY_CELLS = (*cell_driver.SMOKE_CELLS, "antigravity-acp")
AFTER_CLEAR_LABEL = "AFTER_CLEAR"


def expected_markers(scenarios_dir: Path, scenario_id: str, run_id: str, cell: str | None = None) -> list[str]:
    for path in sorted(scenarios_dir.glob("*.yaml")):
        data = yaml.safe_load(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and str(data.get("id")) == scenario_id:
            expand = cell_driver.wait_timeout.expand_markers
            return [expand(str(marker), run_id).replace("{run_id}", run_id)
                    for marker in data.get("report_marker_counts") or []]
    return []


def _label(marker: str) -> str:
    return marker.rstrip("]").rsplit(":", 1)[-1]


def _judge(
    *,
    report: dict[str, Any] | None,
    scenario_id: str,
    markers: list[str] | tuple[str, ...],
    driver_rc: int,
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
    if (scenario_id in cell_driver.CLEAR_TURN_SCENARIOS
            and sorted(_label(marker) for marker in markers) != ["AFTER_CLEAR", "T1", "T2"]):
        findings.append("smoke requires T1, T2 and AFTER_CLEAR delivery counts")
    if observed_cell in cell_driver.SMOKE_CELLS:
        log_part = "session-evidence"
        captures = (result or {}).get("clear_provider_sessions") or {}
        try:
            provider = cell_driver.cell_provider(observed_cell)
            for label in ("first_turn", "before_clear", "after_clear"):
                if captures[label]["provider"] != provider or not captures[label]["session_id"]:
                    raise ValueError(f"{label} identity missing or mismatched")
            cell_driver.clear_fresh_session.assert_changed(
                {"before": "before_clear", "after": "after_clear"}, record=result)
        except (KeyError, TypeError, ValueError, cell_driver.assertions.AssertionError) as error:
            findings.append(f"session evidence invalid: {error}")
    else:
        log_part = "log=not_applicable"
        if observed_cell != "antigravity-acp":
            findings.append("unknown smoke cell")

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
    verdict = "FAIL" if findings else "PASS"
    if findings:
        detail += "; " + "; ".join(findings) + ";"
    return verdict, f"{detail} {steps}"


def judge(**evidence: Any) -> tuple[bool, str]:
    verdict, detail = _judge(**evidence)
    return verdict == "PASS", detail


def classify(
    *, report: dict[str, Any] | None, scenario_id: str, cell: str, channel_id: str,
    run_id: str, driver_rc: int, markers: list[str] | tuple[str, ...] = (),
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
    verdict, detail = _judge(report=report, scenario_id=scenario_id, markers=markers,
                             driver_rc=driver_rc, cell=cell, channel_id=channel_id)
    outcome.update(classification="PASS" if verdict == "PASS" else "FAIL", observed_reason=detail)
    return outcome


def check_channel(config_path: Path, cell: str, channel_id: str) -> None:
    if load_channel_id_from_config(config_path, cell) != str(channel_id):
        raise SmokeConfigError("cell channel changed during smoke: outside configured E2E allowlist")


def cell_path(args: argparse.Namespace) -> str:
    check_channel(Path(args.config), args.cell, args.channel_id)
    if args.cell in cell_driver.SMOKE_CELLS:
        detail = json.loads(Path(args.health_detail).read_text(encoding="utf-8"))
        channel_reset.hc_endpoint(detail, cell_driver.cell_provider(args.cell), args.channel_id)
    return cell_driver.cell_runtime(args.cell)


def gateway_observation(detail: Any, *, provider: str, channel_id: str) -> str | None:
    """Why /api/health/detail does not yet show a connected target gateway; None when it does."""
    if not isinstance(detail, dict):
        return "health detail is not an object"
    providers = detail.get("providers")
    if not isinstance(providers, list):
        return "providers missing"
    gateways = [p for p in providers if isinstance(p, dict) and p.get("runtime_role") == "gateway"
                and p.get("name") == provider]
    if len(gateways) != 1:
        return f"{provider} gateway provider missing or ambiguous"
    if gateways[0].get("connected") is not True:
        return f"gateway not connected: {provider}"
    return _target_writer_observation(detail, provider=provider, channel_id=channel_id)


def _target_writer_observation(detail: dict[str, Any], *, provider: str, channel_id: str) -> str | None:
    target = channel_reset.target_writer_rows(detail, provider=provider, channel_id=channel_id)
    if target is None:
        return "target writer readiness unavailable"
    if len(target) != 1:
        return f"target writer {provider}:{channel_id} missing or ambiguous"
    if target[0].get("accepts") is not True:
        return f"target writer {provider}:{channel_id} not accepting: {target[0].get('hold_reason') or 'unreported'}"
    return None


def writer_not_ready(detail: Any, *, provider: str, channel_id: str) -> str | None:
    """Why the target's O writer refuses input now; None when it accepts or no O writer owns it."""
    rows = channel_reset.target_writer_rows(detail, provider=provider, channel_id=channel_id)
    if rows is None:
        return "target writer readiness unavailable"
    if len(rows) > 1:
        return f"target writer {provider}:{channel_id} ambiguous"
    refusal = cell_driver.wait_timeout.writer_refusal(rows)
    return refusal and f"target writer {provider}:{channel_id} not accepting: {refusal}"


def wait_gateway_ready(
    *, base_url: str, cell: str, channel_id: str, deadline_s: float, interval_s: float = 2.0,
    clock: Callable[[], float] = time.monotonic, sleep: Callable[[float], None] = time.sleep,
    observe: Callable[..., str | None] = gateway_observation,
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
            status, detail = cell_driver._read_api_json(base_url, "/api/health/detail", timeout=request_s)
            observation = (observe(detail, provider=cell_driver.cell_provider(cell), channel_id=channel_id)
                           if status == 200 else f"health detail HTTP {status}")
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
    """Use the target channel and dedicated agent identities for both idle checks."""
    sessions = sessions_payload.get("sessions") if isinstance(sessions_payload, dict) else sessions_payload
    if not isinstance(sessions, list):
        raise ValueError("sessions payload is not a list")
    busy = []
    for session in sessions:
        if not isinstance(session, dict):
            continue
        status = str(session.get("status") or "").lower()
        key = str(session.get("session_key") or "")
        channel = str(session.get("channel_id") or session.get("channelId") or "")
        agent = cell_driver.cell_default_agent(cell)
        target = channel == str(channel_id) if channel else session.get("agent_id") == agent
        if session.get("provider") not in (None, cell_driver.cell_provider(cell)):
            continue
        if target and cell in cell_driver.SMOKE_CELLS and (session.get("owner") or {}).get("scope") == "foreign":
            raise channel_reset.ForeignOwner(f"channel={channel_id} session owned by another node")
        if status not in {"turn_active", "turn_busy", "active"}:
            continue
        if target and cell in cell_driver.SMOKE_CELLS and base_url and status != "turn_active":
            raise channel_reset.ForeignOwner(f"channel={channel_id} session in use")
        if target and status == "turn_active" and base_url:
            code, turn = cell_driver._read_api_json(base_url, f"/api/agents/{agent}/turn")
            presence = turn.get("turn_presence") if code == 200 and isinstance(turn, dict) else None
            activity = presence.get("activity") if isinstance(presence, dict) else None
            if activity == "busy" and cell in cell_driver.SMOKE_CELLS:
                raise channel_reset.ForeignOwner(f"channel={channel_id} active provider turn")
            if activity == "idle":
                raise StuckTurn(f"{cell} channel={channel_id} status=turn_active turn_presence=idle")
        if target:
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
    except channel_reset.ForeignOwner as error:
        print(error)
        return 3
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


def preflight_busy_reasons(*, detail: dict, cell: str, channel_id: str) -> list[str]:
    provider = cell_driver.cell_provider(cell)
    target = cell_driver.observed_target_mailbox(detail, channel_id, provider)
    busy = cell_driver.target_busy_reasons(provider=provider, channel_id=channel_id, mailbox=target,
                                           persisted_queues=detail.get("persisted_queues"))
    if target is None:
        return busy
    return [f"mailbox {provider}:{channel_id} {reason}" for reason in busy]


def _preflight_failed(args, rc, text, *, stage, detail=None, http_status=None):
    if args.failure_json:
        observation = preflight_evidence.capture(stage, detail, channel=args.channel_id, http_status=http_status)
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


def mailbox_observation(detail: Any, *, provider: str, channel_id: str) -> str | None:
    try:
        return None if cell_driver.observed_target_mailbox(detail, channel_id, provider) else "target mailbox not observed"
    except (AttributeError, cell_driver.assertions.AssertionError):
        return None


def cell_reset(*, base_url: str, cell: str, channel_id: str, config_path: Path,
               deadline_s: float) -> None:
    def log(action: str) -> None:
        print(f"cell-reset cell={cell} channel={channel_id} {action}", flush=True)

    check_channel(config_path, cell, channel_id)
    if cell not in cell_driver.SMOKE_CELLS:
        raise SmokeConfigError("채널의 엔진이 hc 가 아님")
    log("allowlist accepted: configured E2E cell channel")
    with cell_driver.lease.acquire(f"cell-reset-{os.getpid()}", cell=cell):
        _reset_cell_turn(base_url=base_url, cell=cell, channel_id=channel_id, log=log, deadline_s=deadline_s)


def _reset_cell_turn(*, base_url: str, cell: str, channel_id: str,
                     log: Callable[[str], None], deadline_s: float) -> None:
    provider = cell_driver.cell_provider(cell)
    status, detail = cell_driver._read_api_json(base_url, "/api/health/detail")
    if status == 503 or (status == 200 and mailbox_observation(detail, provider=provider, channel_id=channel_id)):
        wait_gateway_ready(base_url=base_url, cell=cell, channel_id=channel_id, deadline_s=deadline_s, observe=mailbox_observation)
        status, detail = cell_driver._read_api_json(base_url, "/api/health/detail")
    if status != 200 or not isinstance(detail, dict):
        raise ValueError(f"health detail unavailable HTTP {status}; !clear refused")
    channel_reset.hc_endpoint(detail, provider, channel_id)
    sessions = cell_driver._read_api_json(base_url, "/api/sessions")[1]
    active = cell_session_busy_reasons(cell=cell, channel_id=channel_id, sessions_payload=sessions, base_url=base_url)
    target = cell_driver.observed_target_mailbox(detail, channel_id, provider)
    if (not target or target.get("has_cancel_token") is not False
            or target.get("agent_turn_status") not in mailbox_evidence.IDLE_MAILBOX_STATUSES
            or target.get("queue_depth") != 0 or type(target.get("queue_holds_input")) is not bool):
        raise ValueError("active or unobserved mailbox; !clear refused")
    reasons = preflight_busy_reasons(detail=detail, cell=cell, channel_id=channel_id)
    if any(reason != f"mailbox {provider}:{channel_id} queue_holds_input=true" for reason in reasons):
        raise ValueError("live work or unreadable queue; !clear refused")
    if not reasons and not active:
        log("reset not needed: preserve warm session")
        return
    client = cell_driver.discord.DiscordClient(base_url=base_url)
    log("!clear requested: discard dedicated E2E session")
    sent = client.send(channel_id, "!clear")
    after = str(sent.get("message_id") or sent.get("id") or "")
    if not after.isdecimal() or int(after) <= 0:
        raise ValueError("!clear send identity unavailable")
    prefixes = ("대화 세션을 초기화했어요", "세션을 초기화했어요", *cell_driver.clear_fresh_session.CLEAR_REFUSAL_PREFIXES)
    reply, _ = client.wait_for_message(
        channel_id, after_id=after, timeout_s=30, poll_interval_s=1,
        predicate=lambda row: (not cell_driver.assertions.is_our_send(row)
                               and cell_driver.clear_fresh_session.clear_reply(row, prefixes, after=int(after), channel=channel_id)),
    )
    if reply is None:
        raise ValueError("!clear ack unavailable; reset unconfirmed")
    if cell_driver.clear_fresh_session.clear_refusal([reply], after=int(after), channel=channel_id):
        raise ValueError("!clear refused; reset unconfirmed")
    log("!clear ack confirmed: session reset completed")


def _reset_smoke_cells(args: argparse.Namespace) -> int:
    results: dict[str, Any] = {}
    for cell in dict.fromkeys(args.cell):
        channel = None
        try:
            if cell != "antigravity-acp":
                channel = load_channel_id_from_config(Path(args.config), cell)
                cell_reset(base_url=args.base_url, cell=cell, channel_id=channel, config_path=Path(args.config),
                           deadline_s=args.deadline_s)
            results[cell] = {"status": "ready", "channel_id": channel, "reason": "reset complete or unnecessary"}
        except StuckTurn as error:
            results[cell] = {"status": "failed", "channel_id": channel, "reason": str(error), "stuck": True}
        except (cell_driver.lease.LeaseBusy, channel_reset.ForeignOwner) as error:
            results[cell] = {"status": "skipped", "channel_id": channel, "reason": f"foreign active turn on cell ({error})"}
        except SmokeConfigError as error:
            status = "skipped" if channel is None and cell != args.cell[0] else "failed"
            reason = f"E2E allowlist unavailable: {error}" if channel is None else str(error)
            results[cell] = {"status": status, "channel_id": channel, "reason": reason}
        except Exception as error:  # noqa: BLE001 - isolate reset failures to their target cell
            results[cell] = {"status": "failed", "channel_id": channel, "reason": f"{type(error).__name__}: {error}"}
        results[cell]["relay"] = cell == args.cell[0]
        print(f"cell-reset cell={cell} {results[cell]['status']}: {results[cell]['reason']}", flush=True)
    relay = results[args.cell[0]]
    try:
        # E-1 must read observations made after !clear, rather than its earlier API probes.
        for output, path in ((args.health_detail_output, "/api/health/detail"), (args.sessions_output, "/api/sessions")):
            if output and relay["status"] == "ready":
                if path == "/api/health/detail":
                    payload = cell_driver._read_health_detail(args.base_url, ready_deadline_s=args.deadline_s)  # noqa: SLF001
                else:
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
        return {"ready": 0, "skipped": 3, "failed": 4}[status], f"cell-reset cell={cell} {status}: {reason}"
    except (OSError, ValueError, KeyError, TypeError) as error:
        return 4, f"cell-reset state unavailable for {cell}: {error}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)
    guard = sub.add_parser("cell-guard")
    guard.add_argument("--health-detail", required=True)
    guard.add_argument("--sessions", required=True)
    guard.add_argument("--base-url", required=True)
    guard.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    guard.add_argument("--channel-id", required=True)
    reset = sub.add_parser("cell-reset")
    reset.add_argument("--base-url", required=True)
    reset.add_argument("--config", required=True)
    reset.add_argument("--cell", required=True, action="append", choices=DEPLOY_CELLS)
    reset.add_argument("--health-detail-output")
    reset.add_argument("--sessions-output")
    reset.add_argument("--queue-runtime-root", required=True)
    reset.add_argument("--state-output")
    reset.add_argument("--deadline-s", type=float, required=True)
    status = sub.add_parser("reset-status")
    status.add_argument("--reset-state", required=True)
    status.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    status.add_argument("--channel-id", required=True)
    lookup = sub.add_parser("cell-path")
    lookup.add_argument("--config", required=True)
    lookup.add_argument("--sessions")
    lookup.add_argument("--health-detail", required=True)
    lookup.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    lookup.add_argument("--channel-id", required=True)
    quota = sub.add_parser("quota")
    quota.add_argument("--base-url", required=True)
    quota.add_argument("--channel-id", required=True)
    quota.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    ready = sub.add_parser("gateway-ready")
    ready.add_argument("--base-url", required=True)
    ready.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    ready.add_argument("--channel-id", required=True)
    ready.add_argument("--deadline-s", type=float, required=True)
    pre = sub.add_parser("preflight")
    pre.add_argument("--base-url", required=True)
    pre.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    pre.add_argument("--channel-id", required=True)
    pre.add_argument("--queue-runtime-root", required=True)
    pre.add_argument("--reset-state")
    pre.add_argument("--deadline-s", type=float, default=0.0)
    pre.add_argument("--require-writer-ready", action="store_true",
                     help="require exactly one accepting writer for the target channel")
    pre.add_argument("--failure-json", action="store_true")
    jud = sub.add_parser("judge")
    jud.add_argument("--config", required=True)
    jud.add_argument("--run-id", required=True)
    jud.add_argument("--report", required=True)
    jud.add_argument("--scenarios", required=True)
    jud.add_argument("--scenario", required=True)
    jud.add_argument("--cell", required=True, choices=DEPLOY_CELLS)
    jud.add_argument("--channel-id", required=True)
    jud.add_argument("--health-detail", required=True)
    jud.add_argument("--driver-rc", type=int, required=True)
    args = parser.parse_args(argv)
    if args.command == "cell-guard":
        return _cell_guard(args)

    if args.command == "cell-reset":
        return _reset_smoke_cells(args)

    if args.command == "cell-path":
        try:
            host = cell_path(args)
            if args.sessions:
                cell_session_busy_reasons(cell=args.cell, channel_id=args.channel_id,
                                          sessions_payload=json.loads(Path(args.sessions).read_text(encoding="utf-8")))
            print(host)
        except channel_reset.ForeignOwner as error:
            print(error, file=sys.stderr)
            return 3
        except (OSError, ValueError, KeyError, TypeError, yaml.YAMLError) as error:
            print(error, file=sys.stderr)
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
        http_status = None
        try:
            if args.deadline_s > 0:
                detail = cell_driver._read_health_detail(args.base_url, ready_deadline_s=args.deadline_s)  # noqa: SLF001
                http_status = 200
            else:
                http_status, detail = cell_driver._read_api_json(args.base_url, "/api/health/detail")
                if http_status != 200 or not isinstance(detail, dict):
                    return _preflight_failed(args, 2, f"health detail unavailable HTTP {http_status}",
                                             stage="detail_readiness", detail=detail, http_status=http_status)
            provider = cell_driver.cell_provider(args.cell)
            if args.cell in cell_driver.SMOKE_CELLS and channel_reset.target_writer_rows(
                    detail, provider=provider, channel_id=args.channel_id):
                channel_reset.hc_endpoint(detail, provider, args.channel_id)
            require_writer = args.require_writer_ready or args.cell in cell_driver.SMOKE_CELLS
            observe_writer = _target_writer_observation if require_writer else writer_not_ready
            writer = observe_writer(detail, provider=provider, channel_id=args.channel_id)
            active = cell_session_busy_reasons(
                cell=args.cell, channel_id=args.channel_id, base_url=args.base_url,
                sessions_payload=cell_driver._read_api_json(args.base_url, "/api/sessions")[1],
            )
            busy = []
            if writer is None or not require_writer:
                busy = preflight_busy_reasons(detail=detail, cell=args.cell, channel_id=args.channel_id)
                if not busy:
                    busy.extend(active)
        except channel_reset.ForeignOwner as error:
            return _preflight_failed(args, 3, str(error), stage="busy", detail=detail, http_status=http_status)
        except StuckTurn as error:
            return _preflight_failed(args, 4, str(error), stage="preflight", detail=detail, http_status=http_status)
        except cell_driver.HarnessEvidenceError as error:
            if detail is None and error.http_status == 503:
                return _preflight_failed(args, 2, f"health detail unavailable HTTP 503: {error}",
                                         stage="detail_readiness", detail=detail, http_status=503)
            return _preflight_failed(args, 4 if args.cell in cell_driver.SMOKE_CELLS else 2, f"unreadable: {type(error).__name__}: {error}",
                                     stage="health_read" if detail is None else "preflight", detail=detail,
                                     http_status=http_status)
        except Exception as error:  # noqa: BLE001 - any unreadable snapshot is "not proven idle"
            return _preflight_failed(args, 4 if args.cell in cell_driver.SMOKE_CELLS else 2, f"unreadable: {type(error).__name__}: {error}",
                                     stage="health_read" if detail is None else "preflight", detail=detail,
                                     http_status=http_status)
        # A refusing writer is the cause even when its held input also leaves the queue busy.
        if writer:
            return _preflight_failed(args, 1, "writer not ready: " + "; ".join([writer, *busy]),
                                     stage="writer_not_ready", detail=detail, http_status=http_status)
        if busy:
            return _preflight_failed(args, 1, "busy: " + "; ".join(busy), stage="busy", detail=detail, http_status=http_status)
        print("idle")
        return 0

    report = _load_report(Path(args.report))
    markers = expected_markers(Path(args.scenarios), args.scenario, args.run_id)
    outcome = classify(report=report, scenario_id=args.scenario, markers=markers, run_id=args.run_id,
                       driver_rc=args.driver_rc, cell=args.cell, channel_id=args.channel_id)
    verdict, detail = outcome["classification"], outcome["observed_reason"]
    try:
        path_part = f" path={cell_path(args)}"
    except (OSError, ValueError, KeyError, TypeError, channel_reset.ForeignOwner, yaml.YAMLError) as error:
        path_part, verdict = " path=unreadable", "FAIL"
        detail += f"; configured session host unreadable: {type(error).__name__}: {error}"
    print(f"relay {args.scenario} cell={args.cell} result={'pass' if verdict == 'PASS' else verdict}{path_part} {detail}")
    return int(verdict != "PASS")


if __name__ == "__main__":
    sys.exit(main())
