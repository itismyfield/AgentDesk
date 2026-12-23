"""Herdr cells: Discord stimuli, health/status observations, no tmux or runtime files."""

from __future__ import annotations

import copy
import datetime as dt
import json
import os
import re
import subprocess
import time
import urllib.error

from . import assertions, channel_reset, clear_fresh_session, discord, health_readiness, herdr_stop, http_auth, known_gap, preflight_evidence, restart_guard

TMUX_STEPS = {
    "kill_pane", "capture_session_identity", "assert_session_preserved",
    "poison_claude_tui_relay_offset", "send_keys", "send_keys_no_enter",
    "send_keys_sequence", "local_control_then_prompt",
}
# Server reasons name a channel only as its raw Discord id; provider and counter aggregates never do.
AGGREGATE_REASON_PREFIXES = ("provider:", "global_active_counter_", "no_providers_registered")
CHANNEL_ID = re.compile(r"\d{17,}")
# Legacy text !clear refusal prefix.
CLEAR_REFUSAL_PREFIXES = ("세션을 초기화하지 못했어요:",)
PARTIAL_CLEAR_PREFIX = "대기 메시지 수를 확인하지 못했어요.\n"
# Incomplete outcomes from clear_report.rs can appear together on one warning line.
CLEAR_INCOMPLETE_WARNINGS = (
    "이전 세션 프로세스의 종료를 확인하지 못했어요.",
    "실행 중이던 턴의 종료를 확인하지 못했어요.",
    "일부 정리를 완료하지 못했어요.",
    "일부 저장을 한 번 재시도했지만 완료하지 못했어요.",
    "진행 중인 세션 작업의 완료를 확인하지 못했어요.",
    "입력 보관 파일은 읽기 전용이라 비우지 않았어요.",
)
HERDR_BIN = "/opt/homebrew/bin/herdr"
# tmux key names a scenario may use, as Herdr names them (session_host/herdr_gate.rs herdr_key).
HERDR_KEYS = {"C-m": "enter", "Enter": "enter", "Escape": "esc", "Esc": "esc", "Space": "space", "C-c": "ctrl+c", "C-u": "ctrl+u",
              "C-e": "ctrl+e", "C-s": "ctrl+s", "Left": "left", "Right": "right", "BSpace": "backspace"}
TMUX_KEY_NAME = re.compile(r"^(?:[CMS]-\S+|BTab|DC|Delete|Down|End|Home|IC|NEnter|PageDown|PageUp|Space|Tab|Up)$")
# send-text hands bytes to the PTY verbatim, so a raw CR/ESC/Ctrl-C in text would act as a key.
CONTROL_CHAR = re.compile(r"[\x00-\x1f\x7f]")


def hosts_channel(health, channel_id):
    """True when detail health lists the channel as Herdr-hosted; a missing Herdr block means tmux."""
    block = health.get("herdr") if isinstance(health, dict) else None
    if block is None:
        return False
    configured = block.get("configured_channels") if isinstance(block, dict) else None
    return channel_reset.preserve_herdr_session(channel_id=channel_id, configured_channels=configured,
                                                log=lambda _action: None)


def agent_pane(panes, *, agent_workspace, agent):
    """The one pane running `agent` whose cwd is `.../workspaces/<agent_workspace>`; zero or several fail."""
    matches = [p.get("pane_id") for p in panes if isinstance(p, dict) and p.get("agent") == agent
               and isinstance(p.get("cwd"), str) and p["cwd"].rstrip("/").split("/")[-2:] == ["workspaces", agent_workspace]]
    if len(matches) != 1 or not isinstance(matches[0], str) or not matches[0]:
        raise assertions.AssertionError(
            f"Herdr pane for workspaces/{agent_workspace} agent={agent} missing or ambiguous: {matches}")
    return matches[0]


def key_argv(pane_id, key, *, herdr_bin=HERDR_BIN):
    """One Herdr call per scenario key: known key names as keys, other control-free text as literal text."""
    if key in HERDR_KEYS:
        return [herdr_bin, "pane", "send-keys", pane_id, HERDR_KEYS[key]]
    if TMUX_KEY_NAME.match(key):
        raise assertions.AssertionError(f"tmux key {key!r} has no Herdr mapping")
    if CONTROL_CHAR.search(key):
        raise assertions.AssertionError(f"text {key!r} carries a control character; send it as a key name")
    return [herdr_bin, "pane", "send-text", pane_id, key]


def send_key_sequence(keys, *, agent_workspace, agent, key_interval_s=0.0, herdr_bin=HERDR_BIN, run=subprocess.run):
    """Type `keys` into the cell's Herdr pane; every key is validated before the first write."""
    listed = run([herdr_bin, "pane", "list"], capture_output=True, text=True, check=True, timeout=30)
    panes = (json.loads(listed.stdout).get("result") or {}).get("panes")
    if not isinstance(panes, list):
        raise assertions.AssertionError("herdr pane list returned no pane array")
    pane_id = agent_pane(panes, agent_workspace=agent_workspace, agent=agent)
    calls = [key_argv(pane_id, str(key), herdr_bin=herdr_bin) for key in keys]
    for index, argv in enumerate(calls):
        run(argv, capture_output=True, text=True, check=True, timeout=30)
        if key_interval_s > 0 and index < len(calls) - 1:
            time.sleep(key_interval_s)
    return {"host": "herdr", "pane": pane_id, "count": len(calls), "calls": [argv[2] for argv in calls],
            "key_interval_s": key_interval_s}


def add_degraded_reason_arguments(parser):
    parser.add_argument(
        "--herdr-allowed-degraded-reason", action="append", metavar="PATTERN",
        help="Waive a Herdr detail degraded reason (exact or trailing-* prefix). Repeatable. "
             "Herdr and target-channel reasons are never waived.")
    parser.add_argument(
        "--herdr-foreign-degraded-only", action="store_true",
        help="Require same-response evidence that each waived reason belongs to another channel.")


def validate_arguments(parser, args):
    allowed = args.herdr_allowed_degraded_reason or []
    if (allowed or getattr(args, "herdr_foreign_degraded_only", False)) and not args.cell.endswith("-herdr"):
        parser.error("--herdr-allowed-degraded-reason applies only to Herdr cells")
    if any(pattern.strip() in ("", "*") for pattern in allowed):
        parser.error("--herdr-allowed-degraded-reason must name a reason or prefix; empty or bare '*' waives everything")


def detail_ready(driver, http_status, payload, *, allowed, channel, foreign_only=False):
    """Return the degraded reasons waived by the operator allowlist; raise unless detail health is ready."""
    if not allowed:
        if (http_status != 200 or payload.get("status") != "healthy"
                or payload.get("fully_recovered") is not True
                or ("ok" in payload and payload["ok"] is not True)
                or ("degraded" in payload and payload["degraded"] is not False)
                or payload.get("degraded_reasons") != []):
            raise assertions.AssertionError("Herdr detail health readiness failed or incomplete")
        return []
    state, reasons = payload.get("status"), payload.get("degraded_reasons")
    if not isinstance(reasons, list) or any(not isinstance(r, str) for r in reasons):
        raise assertions.AssertionError("Herdr detail degraded_reasons must be a list of strings")
    # Detail omits ok/degraded on the registry path; standalone sets ok only when healthy.
    healthy = state == "healthy"
    if (http_status != 200 or state not in ("healthy", "degraded")
            or payload.get("fully_recovered") is not True
            or ("ok" in payload and payload["ok"] is not healthy)
            or ("degraded" in payload and payload["degraded"] is not (state == "degraded"))
            or healthy == bool(reasons)):
        raise assertions.AssertionError("Herdr detail health readiness failed or incomplete")
    if foreign_only:
        patterns = tuple(allowed)
        # Cell alarms carry a channel directly, outside the node's degraded reason strings.
        blocked = sorted({
            (code, scope) for reason, code, scope in health_readiness.classify_degraded_reasons(payload, channel)
            if scope != "foreign" or (code != "e2e_cell_alarm"
                                      and (reason is None or not driver._health_reason_allowed(reason, patterns)))
        })
        if blocked:
            raise assertions.AssertionError(f"Herdr detail degraded_reasons not waived: {blocked}")
        return reasons
    error = health_readiness.unknown_error(payload, channel)
    if error:
        raise assertions.AssertionError(f"Herdr detail degraded_reasons never_waived: {error}")
    hard = [r for r in reasons if not health_readiness.unknown_family(r)
            and ("herdr" in r.lower() or str(channel) in r)]
    unmatched = [r for r in reasons if r not in hard and not driver._health_reason_allowed(r, tuple(allowed))]
    if hard or unmatched:
        raise assertions.AssertionError(
            f"Herdr detail degraded_reasons not waived: never_waived={hard} unmatched={unmatched}")
    return reasons


def unattributed(reasons):
    """Waived reasons whose text cannot show they are not the target's; the operator checks those."""
    return [r for r in reasons if r.startswith(AGGREGATE_REASON_PREFIXES) or not CHANNEL_ID.search(r)]


def waiver_summary(args, observations):
    allowed = list(getattr(args, "herdr_allowed_degraded_reason", None) or [])
    readiness = [o.get("readiness") or {} for o in observations if isinstance(o, dict)]
    ignored = sorted({r for item in readiness for r in item.get("ignored_degraded_reasons", [])})
    # Derived from the union, so observations recorded before the marker existed are still marked.
    return {"degraded_reason_waiver": "applied" if ignored else ("unused" if allowed else "none"),
            "allowed_degraded_reasons": allowed, "ignored_degraded_reasons": ignored,
            "ignored_degraded_reasons_unattributed": [] if getattr(args, "herdr_foreign_degraded_only", False)
            else unattributed(ignored)}


def report_waiver(args, result):
    result["herdr_readiness_waiver"] = summary = waiver_summary(args, result.get("herdr_observations", []))
    if summary["allowed_degraded_reasons"]:
        print(f"[e2e]   herdr readiness waiver: {json.dumps(summary, ensure_ascii=False)}")


def ready(payload, *, endpoint, channel):
    block = payload.get("herdr") if isinstance(payload, dict) else None
    if not isinstance(block, dict):
        raise assertions.AssertionError("health missing herdr block")
    if block.get("admission") != "open" or block.get("restart_required") is not False:
        raise assertions.AssertionError("Herdr admission closed or restart required/unknown")
    endpoints = block.get("endpoints")
    local = endpoints.get(endpoint) if isinstance(endpoints, dict) else None
    if not endpoint or not isinstance(local, dict) or local.get("local") is not True:
        raise assertions.AssertionError("Herdr channel endpoint must be explicitly selected and local")
    # Health does not expose the channel -> endpoint join. Fail closed unless every
    # configured endpoint is local; an arbitrary local key must not bless a remote channel.
    if any(not isinstance(e, dict) or e.get("local") is not True for e in endpoints.values()):
        raise assertions.AssertionError("mixed/remote Herdr endpoints cannot prove channel locality")
    channels = block.get("configured_channels")
    if not isinstance(channels, list) or str(channel) not in channels:
        raise assertions.AssertionError("Herdr channel absent from boot configuration")
    return block


def clean_turn(block):
    if type(block.get("input_holds")) is not int or block["input_holds"] != 0:
        raise assertions.AssertionError("Herdr input_holds must be measured zero")


def reconnect_counts(block):
    counts = block.get("reconnect")
    keys = ("channels", "published", "withheld", "unknown", "pending")
    if not isinstance(counts, dict) or any(type(counts.get(k)) is not int or counts[k] < 0 for k in keys):
        raise assertions.AssertionError("Herdr reconnect counts missing or invalid")
    return counts


def published_row(block, status, *, channel, provider):
    counts = reconnect_counts(block)
    if counts["withheld"] or counts["unknown"] or counts["pending"] or not counts["published"]:
        raise assertions.AssertionError("Herdr reconnect has unpublished rows")
    if counts["channels"] != counts["published"]:
        raise assertions.AssertionError("Herdr reconnect did not publish every row")
    return current_row(status, channel=channel, provider=provider)


def current_row(status, *, channel, provider, cold=False):
    rows = status.get("executions") if isinstance(status, dict) else None
    holds = status.get("other_input_holds") if isinstance(status, dict) else None
    if not isinstance(rows, list) or not isinstance(holds, list):
        raise assertions.AssertionError("Herdr status executions/other_input_holds missing")
    if holds:
        raise assertions.AssertionError("Herdr current CLI status has other input holds")
    for row in rows:
        if (not isinstance(row, dict) or row.get("record") == "unreadable"
                or any(key not in row for key in ("channel", "provider", "state", "input_hold"))
                or not isinstance(row.get("channel"), (str, int)) or isinstance(row.get("channel"), bool)
                or not str(row["channel"]) or not row.get("provider") or not row.get("state")):
            raise assertions.AssertionError("Herdr status row unreadable or incomplete")
        if row["input_hold"] is not None:
            raise assertions.AssertionError("Herdr current CLI status has an input hold")
    matches = [r for r in rows if str(r["channel"]) == str(channel) and r["state"] != "retired"]
    if not matches and cold:
        return None
    if len(matches) != 1:
        raise assertions.AssertionError("Herdr target row missing or ambiguous")
    row = matches[0]
    if (row["provider"] != provider or row["state"] != "bound" or row.get("pane") != "provider_running"
            or row.get("launch_evidence") != "recorded"
            or not isinstance(row.get("nonce"), str) or not row["nonce"]):
        raise assertions.AssertionError("Herdr target row is not a verified running execution")
    return row


def execution_identity(observation, *, channel, provider):
    if not isinstance(observation, dict) or observation.get("validated") is not True:
        raise assertions.AssertionError("Herdr execution observation missing or invalid")
    row = current_row({"executions": [observation.get("row")], "other_input_holds": []},
                      channel=channel, provider=provider)
    pane = row.get("pane_id")
    if not isinstance(pane, str) or not pane.strip():
        raise assertions.AssertionError("Herdr pane ID missing")
    if not row["nonce"].strip():
        raise assertions.AssertionError("Herdr execution nonce missing")
    return pane, row["nonce"]


def validate_warm_turn_lineage(evidence, *, channel, provider):
    if not isinstance(evidence, dict) or set(evidence) != {"T1", "T2", "AFTER_CLEAR"}:
        raise assertions.AssertionError("Herdr execution witnesses missing for T1/T2/AFTER_CLEAR")
    for observation in evidence.values():
        if (not isinstance(observation, dict) or observation.get("surface") != "GET /api/health/detail"
                or observation.get("status_surface") != "agentdesk herdr status"
                or type(observation.get("current_input_holds")) is not int or observation["current_input_holds"] != 0):
            raise assertions.AssertionError("Herdr turn observation lacks detail/CLI evidence")
        clean_turn(observation.get("herdr", {}))
    first, followup, fresh = (execution_identity(evidence[label], channel=channel, provider=provider)
                              for label in ("T1", "T2", "AFTER_CLEAR"))
    if first != followup:
        raise assertions.AssertionError("warm follow-up replaced the Herdr pane or execution nonce")
    if first[1] == fresh[1]:
        raise assertions.AssertionError("post-clear turn reused the pre-clear execution nonce")


def validate_restart_continuity(before, after, *, channel, provider):
    if not all(isinstance(observation, dict) and observation.get("validated") is True
               for observation in (before, after)):
        raise assertions.AssertionError("Herdr before/after observations missing or invalid")
    identities = []
    boots = []
    for observation in (before, after):
        identities.append(execution_identity(observation, channel=channel, provider=provider))
        boot = observation.get("server_values", {}).get("boot_incarnation")
        if not isinstance(boot, str) or not boot.strip():
            raise assertions.AssertionError("dcserver boot incarnation missing")
        boots.append(boot)
    if identities[0] != identities[1]:
        raise assertions.AssertionError("Herdr pane or execution nonce changed")
    if boots[0] == boots[1]:
        raise assertions.AssertionError("dcserver boot incarnation unchanged")
    block = after.get("herdr")
    if not isinstance(block, dict):
        raise assertions.AssertionError("Herdr reconnect evidence missing")
    clean_turn(block)
    published_row(block, {"executions": [after["row"]], "other_input_holds": []},
                  channel=channel, provider=provider)


def observe(driver, args, *, reconnected=False, cold=False, waivable=True):
    # Scenario-declared health steps keep their strict meaning; the waiver is withheld there.
    operator = list(getattr(args, "herdr_allowed_degraded_reason", None) or [])
    allowed = operator if waivable else []
    foreign_only = getattr(args, "herdr_foreign_degraded_only", False)
    # Waiver metadata precedes the request so refused or failed requests still record it.
    evidence = {"surface": "GET /api/health/detail", "status_surface": "agentdesk herdr status",
                "observed_at": dt.datetime.now(dt.timezone.utc).isoformat(),
                "readiness": {"degraded_reason_waiver": ("unused" if waivable else "withheld") if operator else "none",
                              "allowed_degraded_reasons": allowed, "ignored_degraded_reasons": [],
                              "ignored_degraded_reasons_unattributed": []}}
    stage, status, payload = "health_read", None, None
    try:
        if not http_auth.loopback_origin(args.base_url):
            raise assertions.AssertionError("Herdr observations require target-node loopback API and local CLI")
        status, payload = driver._read_api_json(args.base_url, "/api/health/detail", timeout=5)
        stage = "detail_readiness"
        evidence["http_status"] = status
        if not isinstance(payload, dict):
            raise assertions.AssertionError("Herdr detail health must be an object")
        evidence["readiness"].update({k: payload[k] for k in
                                      ("status", "ok", "fully_recovered", "degraded", "degraded_reasons") if k in payload})
        evidence["server_values"] = {k: payload[k] for k in
                                     ("uptime_secs", "started_at", "process_started_at_unix", "boot_incarnation") if k in payload}
        ignored = detail_ready(driver, status, payload, allowed=allowed, channel=args.channel_id,
                               foreign_only=foreign_only)
        if ignored:
            evidence["readiness"].update(degraded_reason_waiver="applied", ignored_degraded_reasons=list(ignored),
                                         ignored_degraded_reasons_unattributed=[] if foreign_only else unattributed(ignored))
            if any(health_readiness.unknown_family(r) for r in ignored):
                evidence["readiness"]["presence_unknown_waiver"] = "verified_foreign"
        if cold and foreign_only and allowed:
            stage = "busy"
            mailboxes = payload.get("mailboxes")
            target = health_readiness.channel_id(args.channel_id)
            if target is None or not isinstance(mailboxes, list):
                raise assertions.AssertionError("Herdr target mailbox state unavailable")
            for box in mailboxes:
                channel = health_readiness.channel_id(box.get("channel_id")) if isinstance(box, dict) else None
                if channel is None:
                    raise assertions.AssertionError("Herdr mailbox channel unavailable")
                if channel == target and driver._mailbox_busy_reasons(box):
                    raise assertions.AssertionError("Herdr target mailbox is busy")
        if getattr(args, "measure_target_mailbox", False):
            mailboxes = restart_guard.observed_mailboxes(payload)
            target = health_readiness.channel_id(args.channel_id)
            provider = driver.cell_provider(args.cell)
            boxes = [box for box in mailboxes if isinstance(box, dict)
                     and health_readiness.channel_id(box.get("channel_id")) == target
                     and driver._mailbox_provider(box) == provider]
            malformed = target is None or any(
                not isinstance(box, dict) or health_readiness.channel_id(box.get("channel_id")) is None
                for box in mailboxes
            )
            if malformed or len(boxes) > 1:
                raise assertions.AssertionError("target mailbox incomplete or ambiguous")
            if boxes and type(boxes[0].get("queue_holds_input")) is not bool:
                raise assertions.AssertionError("target mailbox queue_holds_input unavailable")
            evidence["target_mailbox_busy_reasons"] = (
                driver._mailbox_busy_reasons(boxes[0]) if boxes
                else driver._persisted_queue_violations(provider, args.channel_id, payload.get("persisted_queues"))
            )
        stage = "herdr_readiness"
        block = ready(payload, endpoint=getattr(args, "herdr_endpoint", None), channel=args.channel_id)
        evidence["herdr"] = {k: block[k] for k in
                             ("admission", "restart_required", "configured_channels", "endpoints", "input_holds", "reconnect") if k in block}
        clean_turn(block)
        reconnect_counts(block)
        stage = "herdr_status"
        proc = subprocess.run([getattr(args, "herdr_status_bin", "agentdesk"), "herdr", "status"],
                              capture_output=True, text=True, check=True, timeout=30)
        current = json.loads(proc.stdout)
        evidence["row"] = current_row(current, channel=args.channel_id,
                                      provider=driver.cell_provider(args.cell), cold=cold and not reconnected)
        evidence["current_input_holds"] = 0
        if reconnected:
            published_row(block, current, channel=args.channel_id, provider=driver.cell_provider(args.cell))
        evidence["validated"] = True
        return evidence
    except Exception as error:
        evidence["readiness"]["error"] = str(error)
        error.herdr_observation = evidence
        if getattr(args, "capture_preflight_failure", False):
            error.herdr_preflight_failure = preflight_evidence.capture(stage, payload, channel=args.channel_id,
                                                                      http_status=status)
        raise


def _clear_reply_candidate(row, *, after, channel):
    """A bot message in this channel after the !clear message `after`."""
    return bool((row.get("author") or {}).get("bot") and str(row.get("id", "")).isdigit() and int(row["id"]) > after
                and str(row.get("channel_id", channel)) == str(channel))


def clear_reply(row, prefixes, *, after, channel):
    return _clear_reply_candidate(row, after=after, channel=channel) and (row.get("content") or "").startswith(prefixes)


def clear_refusal(rows, *, after, channel):
    """The bot reply refusing the pending text !clear; refusal and completion share one boundary."""
    for row in rows:
        if not _clear_reply_candidate(row, after=after, channel=channel):
            continue
        content = row.get("content") or ""
        if content.startswith(CLEAR_REFUSAL_PREFIXES):
            return content
        reference = row.get("message_reference") or {}
        if str(reference.get("message_id")) == str(after) and (
            content.startswith(PARTIAL_CLEAR_PREFIX) or any(warning in content for warning in CLEAR_INCOMPLETE_WARNINGS)
        ):
            return content
    return None


def expected_cancel_refusal(error):
    """Only the observed host guard conflict is a product gap; not generic HTTP failure."""
    cause = error.__cause__
    return (isinstance(cause, urllib.error.HTTPError) and cause.code == 409
            and "session host is not legacy tmux" in str(error))


def validate_restart_binding(scenario, args):
    restart_guard.validate_binding(scenario, args)


def omissions(scenario):
    items = []
    for step in scenario.get("steps", []):
        for key in TMUX_STEPS.intersection(step):
            items.append({"check": key, "status": "not_applicable", "reason": "tmux-only step; Herdr has no tmux session"})
        if "wait_for_provider_hold_state" in step:
            items.append({"check": "durable_provider_hold", "status": "not_applicable",
                          "reason": "Herdr observes provider output and host status"})
    if scenario.get("durable_delivery_probe"):
        items.append({"check": "durable_receipt_frontier", "status": "not_applicable",
                      "reason": "legacy disk receipt/frontier probe has no Herdr health/status equivalent"})
    if any("provider_hold_marker_seen" in a for a in scenario.get("assertions", [])):
        items.append({"check": "provider_hold_marker_seen", "status": "not_applicable",
                      "reason": "durable provider hold witness is not exposed by health/status"})
    if scenario.get("e36_normal_intake"):
        items.append({"check": "native_intake_queue_join", "status": "not_applicable",
                      "reason": "Claude JSONL, intake log and tmux watcher join is not a Herdr observation"})
        items.append({"check": "queued_followup_commit_order", "status": "not_applicable",
                      "reason": "Discord publication cannot prove queued intake commit/native execution order"})
    if scenario.get("id") not in {"E-8", "E-9", "E-19", "E-20"} and any("assert_health" in s for s in scenario.get("steps", [])):
        items.append({"check": "legacy_global_mailbox_idle", "status": "not_applicable",
                      "reason": "legacy global/detail mailbox counters are not Herdr row health"})
    return items


def merge_cases(driver, scenario, args, result, cases):
    result["subcases"] = cases
    for key in ("not_applicable", "known_gaps", "herdr_observations", "assertions", "prompt_sends"):
        result[key] = [item for case in cases for item in case.get(key, [])]
    result["real_provider_contacted"] = any(case.get("real_provider_contacted") for case in cases)
    driver._refresh_agent_mode_record(result, scenario=scenario, declared_agent_mode=result["agent_mode"], dry_run=args.dry_run)
    driver._refresh_coverage_class_record(result, scenario=scenario, declared_coverage_class=result["coverage_class"], dry_run=args.dry_run)


def run(driver, scenario, args, client, run_id, result):
    composite = (_run_text_stop if scenario.get("herdr_text_stop")
                 else _run_stop_cases if scenario.get("herdr_stop_cases") else None)
    cases = []
    try:
        result = (composite(driver, scenario, args, client, run_id, result, cases) if composite
                  else _run(driver, scenario, args, client, run_id, result))
    except driver.PhaseDeadlineExpired:
        # The phase handler reads only this dict, so carry the subcases' evidence up.
        merge_cases(driver, scenario, args, result, cases)
        raise
    # As on tmux, a skip or pass without the observed mode/class fails a required gate.
    if not args.dry_run and result["status"] != "fail":
        gate = {"scenario_id": str(scenario.get("id"))}
        # Both run in order, like the tmux early skips, so a class violation is still recorded.
        driver._apply_observed_required_agent_mode_gate(
            result, required=getattr(args, "required_agent_mode", None), declared=result["agent_mode"], **gate)
        driver._apply_observed_required_coverage_class_gate(
            result, required=getattr(args, "required_coverage_class", None), declared=result["coverage_class"], **gate)
    return result


def _run_text_stop(driver, scenario, args, client, run_id, result, cases):
    # Distinct setup windows and issue scopes: HTTP HostOwned is NOT the P10-3 command path.
    cases.append(copy.deepcopy(result))
    http = cases[-1] = _run(driver, scenario, args, client, run_id, cases[-1])
    if http["status"] in {"fail", "skipped"}:
        return http
    if not args.dry_run and http["status"] == "known_gap":
        time.sleep(70)  # Let the refused HTTP hold finish before the next independent prompt.
    text = {"id": "E-18-stop", "agent_mode": "real_live", "coverage_class": "live", "destructive": True,
            "steps": [
                {"send_provider_hold_prompt": {"ok_marker": "[E2E:E18S:OK]", "late_marker": "[E2E:E18S:LATE]", "hold_seconds": 60}},
                {"wait_for_provider_hold_state": {"ok_marker": "[E2E:E18S:OK]", "late_marker": "[E2E:E18S:LATE]"}},
                {"send_text_stop": True}, {"wait_idle_s": 70},
                {"send_prompt": "Reply with exactly [E2E:E18S:NEXT]"}, {"wait_for_discord_text": "[E2E:E18S:NEXT]"}],
            "assertions": [{"marker_absent": {"marker": "[E2E:E18S:LATE]", "surface": "relay"}},
                           {"no_duplicate_marker": "[E2E:E18S:OK]"}, {"no_duplicate_marker": "[E2E:E18S:NEXT]"},
                           {"text_present": "[E2E:E18S:NEXT]"}, {"no_duplicate_content": True}]}
    cases.append(copy.deepcopy(result))
    cases[-1]["id"] = text["id"]
    cases[-1] = _run(driver, text, args, client, run_id, cases[-1])
    return _finish(driver, scenario, args, result, cases)


def _run_stop_cases(driver, scenario, args, client, run_id, result, cases):
    for case in herdr_stop.cases():
        cases.append(copy.deepcopy(result))
        cases[-1]["id"] = case["id"]
        done = cases[-1] = _run(driver, case, args, client, run_id, cases[-1])
        if done["status"] == "skipped" or (done["status"] == "fail" and not done.get("real_provider_contacted")):
            break
        if not args.dry_run and done["status"] != "pass":
            time.sleep(case.get("settle_s", 0))  # A failed stop may leave the hold running into the next case.
    return _finish(driver, scenario, args, result, cases)


def _finish(driver, scenario, args, result, cases):
    merge_cases(driver, scenario, args, result, cases)
    result["herdr_readiness_waiver"] = waiver_summary(args, result["herdr_observations"])
    statuses = {case["status"] for case in cases}
    result["status"] = next((s for s in ("fail", "skipped", "unexpected_pass", "known_gap", "not_applicable", "dry_run")
                             if s in statuses), "pass")
    result["reason"] = "; ".join(f"{c['id']}: {c['status']} {c.get('reason') or ''}" for c in cases)
    return result


def _run(driver, scenario, args, client, run_id, result):
    """Every exit, early refusals and skips included, records the waiver summary."""
    try:
        return _run_checked(driver, scenario, args, client, run_id, result)
    finally:
        report_waiver(args, result)


def _run_checked(driver, scenario, args, client, run_id, result):
    result["not_applicable"] = omissions(scenario)
    result["coverage_scope"] = "Discord relay + Herdr health/status; not legacy disk/native evidence"
    profile = known_gap.herdr_profile(scenario["id"], args.cell)
    if profile:
        result["expected_gap"] = profile
    for gate in (driver.required_agent_mode_violation(declared=result["agent_mode"], required=getattr(args, "required_agent_mode", None), scenario_id=scenario["id"]),
                 driver.required_coverage_class_violation(declared=result["coverage_class"], required=getattr(args, "required_coverage_class", None), scenario_id=scenario["id"])):
        if gate:
            result.update(status="fail", reason=gate)
            return result
    if scenario.get("skip_reason"):
        result.update(status="skipped", reason=str(scenario["skip_reason"]),
                      acceptance_criteria=scenario.get("acceptance_criteria"))
        return result
    try:
        validate_restart_binding(scenario, args)
    except ValueError as error:
        result.update(status="fail", reason=str(error))
        return result
    if args.dry_run:
        print(f"[dry-run] {scenario['id']} ({args.cell}): GET /api/health/detail + local CLI status preflight; setup")
        for step in scenario.get("steps", []):
            state = "not_applicable" if TMUX_STEPS.intersection(step) else "planned"
            print(f"[dry-run] {state}: {json.dumps(step, ensure_ascii=False)}")
        if scenario["id"] == "E-12":
            print("[dry-run] planned: force cancel via turn API")
        if profile:
            print(f"[dry-run] expected-fail (execute, do not skip): {profile['issue']}")
        for item in result["not_applicable"]:
            print(f"[dry-run] not_applicable: {item['check']}: {item['reason']}")
        print("[dry-run] planned: assertions; input_holds=0; teardown (no actions executed)")
        if scenario["id"] == "E-18":
            print("[dry-run] Herdr override: HTTP cancel force=false (HostOwned follow-up, not P10-3); P11 force=true is E-12")
        if any("restart_dcserver" in step for step in scenario.get("steps", [])):
            print("[dry-run] restart: isolated-server attestation; boot_incarnation before != after; same nonce; all rows published")
        result.update(status="dry_run", reason="plan only; no observed passes")
        return result
    if args.hard_reset_session_each:
        result.update(status="fail", reason="Herdr forbids --hard-reset-session-each (tmux)")
        return result
    if driver.is_destructive(scenario) and not (
            args.allow_destructive and os.environ.get("AGENTDESK_E2E_ALLOW_DESTRUCTIVE") == "1"):
        result.update(status="skipped", reason="destructive: requires --allow-destructive AND AGENTDESK_E2E_ALLOW_DESTRUCTIVE=1")
        return result
    enabled = frozenset(filter(None, os.environ.get("AGENTDESK_E2E_FEATURES", "").split(",")))
    missing = set(scenario.get("requires_features", [])) - enabled
    if missing:
        result.update(status="skipped", reason=f"missing E2E features: {sorted(missing)}")
        return result
    if scenario.get("e36_normal_intake") and (args.reset_before_each or args.phase_deadline_s != 3540):
        result.update(status="fail", reason="Herdr E36 requires --no-reset-before-each --phase-deadline-s 3540")
        return result
    if scenario["id"] == "E-8322":
        from . import interrupted_run

        return interrupted_run.Run(driver, args, scenario, client, run_id, result).execute()
    window = assertions.Window("")
    gap_token = None
    gap_trials = []
    gap_failure = False
    prompt_count = 0
    first_response = False
    phase = "preflight"
    setup_id = None
    clear_after = None
    result["herdr_observations"] = []
    # Reset/cancel and queue truncation are deliberately never used as Herdr setup.
    result["reset_policy"] = "preserve Herdr session; reset-before-each not executed"
    try:
        result["herdr_observations"].append(observe(driver, args, cold=True))
        phase = "setup"
        sent = client.send_control(args.channel_id, f"### E2E SETUP {scenario['id']} cell={args.cell} run={run_id}")
        setup_id = str(sent.get("message_id") or sent.get("id") or "")
        if not setup_id.isdigit():
            raise ValueError("setup response missing numeric message id")
        window = assertions.Window(setup_id)
        after_id = setup_id

        def ingest(rows):
            for row in sorted(rows, key=lambda r: int(r["id"])):
                window.add(row)
            window.reconcile_snapshot(rows, after_id=after_id)

        def wait(marker, timeout, *, raw=False, author=None):
            nonlocal first_response, gap_failure, gap_token
            def body(row):
                if raw and (row.get("author") or {}).get("bot"):
                    return row.get("content", "")
                return assertions.relay_body(row) if author is None else assertions.author_relay_body(row, author)
            try:
                found, rows = client.wait_for_message(
                    args.channel_id, predicate=lambda row: marker in (body(row) or ""), after_id=after_id, timeout_s=timeout)
            except discord.FetchTransportTimeout as error:
                ingest(error.observed)
                raise
            ingest(rows)
            if not found:
                gap_failure = bool(gap_token and gap_token["marker"] == marker and scenario["id"] != "E-18")
                raise assertions.AssertionError(f"Herdr Discord marker timeout: {marker}")
            first_response = True
            if gap_token and gap_token["marker"] == marker:
                gap_token = None
            return found

        def provider_author(step):
            return assertions.provider_bot_id(driver.cell_provider(args.cell)) if (
                step.get("relay_author") == "provider" or "wait_for_provider_hold_state" in step) else None

        def require_absent(ended):
            nonlocal phase
            # Provider content, not relay_body: a streaming footer would hide the marker.
            ingest(client.fetch_messages(args.channel_id, after_id=after_id, limit=100))
            provider = assertions.provider_bot_id(driver.cell_provider(args.cell))
            if any(ended in r.get("content", "") for r in window.raw_messages
                   if str((r.get("author") or {}).get("id") or "") == provider):
                phase = "inconclusive"
                raise assertions.AssertionError(f"inconclusive: {ended} posted before or during the follow-up send")

        def open_gap(index, marker=None):
            nonlocal gap_token
            remaining = scenario.get("steps", [])[index + 1:]
            if marker is None:
                marker = next((str(s["wait_for_discord_text"]).replace("{run_id}", run_id)
                               for s in remaining if "wait_for_discord_text" in s), None)
            gap_token = {"request_index": index, "marker": marker}
            gap_trials.append(dict(gap_token))

        for step_index, step in enumerate(scenario.get("steps", [])):
            if "kill_pane" in step and scenario["id"] == "E-12" and not first_response:
                raise assertions.AssertionError("force termination requires observed running prompt")
            if TMUX_STEPS.intersection(step):
                if "kill_pane" in step and scenario["id"] == "E-12":
                    phase = "force_cancel"
                    open_gap(step_index)
                    try:
                        driver.cancel_turn(base_url=args.base_url, channel_id=args.channel_id, force=True)
                    except assertions.AssertionError as error:
                        gap_failure = expected_cancel_refusal(error)
                        raise
                continue
            phase = next(iter(step))
            if "deliver_prompt" in step:
                gap_token = None
                window.mark_prompt_sent()
                driver.deliver_step(client, step, cell=args.cell, run_id=run_id, channel_id=args.channel_id, record=result)
                result["real_provider_contacted"] = True
                prompt_count += 1
                driver.post_send_sleep(step)
            elif "send_prompts_concurrent" in step:
                if not (client.handoff_from_agent and client.handoff_to_agent):
                    raise assertions.AssertionError("concurrent turn/start requires configured handoff identity")
                params = step["send_prompts_concurrent"]
                spec = driver._normalize_concurrent_prompt_specs(params, channel_id=args.channel_id, cell=args.cell)
                channel_kind = driver.cell_channel_kind(args.cell)
                if len(spec) < 2 or any(row["channel_id"] != args.channel_id or row["channel_kind"] != channel_kind
                                       for row in spec):
                    raise assertions.AssertionError("concurrent turn/start must target the same Herdr channel/provider")
                try:
                    batch = driver.send_prompts_concurrent(client=client, channel_id=args.channel_id,
                                                           cell=args.cell, params=params)
                except driver.ConcurrentPromptSendError as error:
                    result.setdefault("concurrent_prompt_batches", []).append(error.partial_results)
                    result["real_provider_contacted"] = bool(error.partial_results)
                    raise
                result.setdefault("concurrent_prompt_batches", []).append(batch)
                for _ in batch:
                    window.mark_prompt_sent()
                prompt_count += len(batch)
                result["real_provider_contacted"] = True
                result["agent_mode_actual"] = "real_live"
            elif "send_prompt" in step or "send_discord_prompt" in step or "send_provider_hold_prompt" in step:
                if scenario["id"] == "E-12":
                    prompt = driver.build_provider_hold_prompt({"ok_marker": "[E2E:E12:OK]", "late_marker": "[E2E:E12:LATE]", "hold_seconds": 60}, scenario_id="E-12")
                elif "send_provider_hold_prompt" in step:
                    prompt = driver.build_provider_hold_prompt(step["send_provider_hold_prompt"], scenario_id=scenario["id"])
                else:
                    prompt = str(step.get("send_prompt", step.get("send_discord_prompt"))).replace("{run_id}", run_id)
                if step.get("requires_absent"):
                    # A follow-up after the hold already ended proves nothing about busy input.
                    require_absent(str(step["requires_absent"]).replace("{run_id}", run_id))
                gap_token = None
                is_clear = prompt.strip() == "!clear"
                if is_clear:
                    first_response, prompt_count = False, -1
                elif profile and profile["issue"] == herdr_stop.GAP and prompt_count and first_response:
                    marker = step.get("hold_marker") if step.get("request_key") == "QA" else step.get("body_marker")
                    open_gap(step_index, marker.replace("{run_id}", run_id) if marker else None)
                window.mark_prompt_sent()
                prompt_count += 1
                entry = driver._record_send(result, next(k for k in ("send_prompt", "send_discord_prompt", "send_provider_hold_prompt") if k in step), prompt)
                try:
                    sent = client.send(args.channel_id, prompt)
                    driver._ack_send(entry, sent)
                    result["real_provider_contacted"] = True
                    result["agent_mode_actual"] = "real_live"
                except Exception:
                    # Transport/auth errors are never an expected product gap.
                    gap_failure = False
                    raise
                if step.get("requires_absent"):
                    # The hold may have ended while the send was in flight.
                    require_absent(str(step["requires_absent"]).replace("{run_id}", run_id))
                driver.post_send_sleep(step)
                if is_clear:
                    # Replies to this clear follow its own message id; without one none can be attributed.
                    raw = (sent.get("message_id") or sent.get("id")) if isinstance(sent, dict) else None
                    clear_after = raw if type(raw) is int else int(raw) if isinstance(raw, str) and raw.isascii() and raw.isdigit() else 0
                    if clear_after <= 0:
                        raise assertions.AssertionError(f"text !clear send returned no message id; its replies cannot be attributed: {sent!r}")
                if scenario.get("e36_normal_intake"):
                    marker = step.get("hold_marker") if step.get("request_key") == "QA" else step["body_marker"]
                    wait(marker.replace("{run_id}", run_id), 240, author=provider_author(step))
                    if step.get("request_key") == "QA":
                        driver.run_assertion({"marker_absent": {"marker": step["body_marker"].replace("{run_id}", run_id), "surface": "relay"}}, window=window, record=result)
                    if step.get("request_key") == "QB":
                        qa = next(s for s in scenario["steps"] if s.get("request_key") == "QA")
                        wait(qa["body_marker"].replace("{run_id}", run_id), 240, author=provider_author(qa))
                    result["herdr_observations"].append(observe(driver, args))
            elif clear_fresh_session.owns(step):
                clear_fresh_session.run_step(driver, step, base_url=client.base_url,
                                             channel_id=args.channel_id, cell=args.cell, record=result)
            elif "wait_for_discord_text" in step:
                marker = str(step["wait_for_discord_text"]).replace("{run_id}", run_id)
                wait(marker, float(step.get("timeout_s", 240)),
                     raw=scenario["id"] == "E-12" and marker == "session ended",
                     author=provider_author(step))
                if scenario["id"] in {"E-50", "E-51"} and marker in result.get("marker_counts", {}):
                    label = marker.rstrip("]").rsplit(":", 1)[-1]
                    result.setdefault("herdr_turn_lineage", {})[label] = observe(driver, args)
            elif "wait_for_raw_discord_text" in step:
                marker = step["wait_for_raw_discord_text"]
                deadline = time.monotonic() + float(step.get("timeout_s", 30))
                retry = discord.TransportRetry()
                while True:
                    rows = retry.fetch(lambda: client.fetch_messages(args.channel_id, after_id=after_id, limit=100))
                    if rows is None:
                        if time.monotonic() >= deadline:
                            retry.raise_if_unobserved([])
                        time.sleep(1)
                        continue
                    ingest(rows)
                    refusal = clear_after is not None and clear_refusal(rows, after=clear_after, channel=args.channel_id)
                    if refusal:
                        raise assertions.AssertionError(f"text !clear refused by the server: {refusal}")
                    seen = any(clear_reply(r, marker, after=clear_after, channel=args.channel_id) if clear_after is not None
                               else marker in r.get("content", "") for r in rows)
                    optional = step.get("required", True) is False
                    if seen or (optional and time.monotonic() >= deadline):
                        if optional:
                            result.setdefault("observed_notices", []).append({"needle": marker, "observed": seen})
                        clear_after = None if seen else clear_after
                        break
                    if time.monotonic() >= deadline:
                        raise assertions.AssertionError(f"Herdr control acknowledgement missing: {marker}")
                    time.sleep(1)
            elif "wait_for_provider_hold_state" in step:
                params = step["wait_for_provider_hold_state"]
                author = provider_author(step)
                wait(params["ok_marker"], float(params.get("timeout_s", 180)), author=author)
                if any(params["late_marker"] in r.get("content", "") for r in window.raw_messages
                       if str((r.get("author") or {}).get("id") or "") == author):
                    raise assertions.AssertionError("Herdr hold already ended before operation")
                result["herdr_observations"].append(observe(driver, args))
            elif "send_text_stop" in step:
                if not first_response:
                    raise assertions.AssertionError("text stop requires running hold witness")
                entry = driver._record_send(result, "send_text_stop")
                driver._ack_send(entry, client.send(args.channel_id, "!stop"))  # The same normal Discord transport as prompts.
                driver.post_send_sleep(step)
                open_gap(step_index)
                options = step["send_text_stop"] if isinstance(step["send_text_stop"], dict) else {}
                ack = options.get("ack", "중지하고 있어요...")
                refused = "이 세션의 호스트를 확인하지 못해 중지하지 않았어요. 턴은 계속 진행돼요."
                found, rows = client.wait_for_message(args.channel_id,
                    predicate=lambda r: bool((r.get("author") or {}).get("bot")) and any(t in r.get("content", "") for t in (ack, refused)),
                    after_id=after_id, timeout_s=30)
                ingest(rows)
                if found and refused in found.get("content", ""):
                    gap_failure = True
                    raise assertions.AssertionError("text !stop explicitly refused by Herdr host guard")
                if not found:
                    raise assertions.AssertionError("text !stop acknowledgement missing (not a proven product gap)")
                result["text_stop_ack"] = ack
            elif "cancel_turn" in step:
                if not first_response:
                    raise assertions.AssertionError("cancellation requires observed prompt")
                phase = "cancel_turn"
                open_gap(step_index)
                try:
                    driver.cancel_turn(base_url=args.base_url, channel_id=args.channel_id,
                                       force=False if scenario["id"] == "E-18" else bool((step["cancel_turn"] or {}).get("force", True)))
                except assertions.AssertionError as error:
                    gap_failure = expected_cancel_refusal(error)
                    raise
            elif "wait_idle_s" in step:
                time.sleep(float(step["wait_idle_s"]))
            elif "restart_dcserver" in step:
                if not getattr(args, "herdr_isolated_server", False):
                    raise ValueError("Herdr restart requires --herdr-isolated-server; never use a shared production server")
                before = observe(driver, args, waivable=False)
                proc = subprocess.run([getattr(args, "herdr_status_bin", "agentdesk"), "herdr", "status"],
                                      capture_output=True, text=True, check=True, timeout=30)
                rows = json.loads(proc.stdout).get("executions")
                if not isinstance(rows, list) or not rows or any(
                        not isinstance(row, dict) or str(row.get("channel")) != str(args.channel_id)
                        for row in rows):
                    raise assertions.AssertionError("Herdr restart requires an isolated test server with only the target row")
                target = restart_guard.target(step["restart_dcserver"], args)
                running_restart = driver.restart_dcserver_for_e2e(target=target, args=args, cell=args.cell,
                                               base_url=args.base_url, channel_id=args.channel_id)
                after = observe(driver, args, reconnected=True, waivable=False)
                validate_restart_continuity(before, after, channel=args.channel_id,
                                            provider=driver.cell_provider(args.cell))
                if running_restart["before"] != before["server_values"]["boot_incarnation"]                         or running_restart["after"] != after["server_values"]["boot_incarnation"]:
                    raise assertions.AssertionError("restart observations did not bracket one boot change")
                result.setdefault("restart_incarnations", []).append(running_restart)
                result["herdr_restart_continuity"] = {"before": before, "after": after}
                result["herdr_observations"].extend((before, after))
            elif "assert_health" in step:
                result["herdr_observations"].append(observe(driver, args, waivable=False))
            else:
                raise ValueError(f"unsupported Herdr step: {step}")
        phase = "assertions"
        for attempt in range(int(getattr(args, "final_refetches", 2))):
            ingest(client.fetch_messages(args.channel_id, after_id=after_id, limit=100))
            if attempt + 1 < int(getattr(args, "final_refetches", 2)):
                time.sleep(float(getattr(args, "final_refetch_interval_s", 1)))
        for spec in scenario.get("assertions", []):
            if "provider_hold_marker_seen" in spec:
                result["assertions"].append({"spec": spec, "status": "not_applicable",
                                             "reason": "durable provider hold not exposed by health/status"})
                continue
            if "no_duplicate_marker_with_known_gap" in spec:
                spec = {"no_duplicate_marker": spec["no_duplicate_marker_with_known_gap"]["marker"]}
            try:
                if spec.get("requires_feature") and spec["requires_feature"] not in enabled:
                    result["assertions"].append({"spec": spec, "status": "skipped", "reason": "feature not enabled"})
                    continue
                driver.run_assertion(spec, window=window, record=result, enabled_features=enabled, run_id=run_id,
                                     provider=driver.cell_provider(args.cell))
            except assertions.AssertionError:
                gap_failure = bool(result.get("text_stop_ack")) and "marker_absent" in spec and scenario["id"] == "E-18-stop"
                raise
            result["assertions"].append({"spec": spec, "passed": True})
        if result.get("text_stop_ack"):
            count = sum(result["text_stop_ack"] in r.get("content", "") for r in window.raw_messages if (r.get("author") or {}).get("bot"))
            if count != 1:
                raise assertions.AssertionError(f"text !stop acknowledgement count={count}, expected one")
            result["assertions"].append({"check": "one_stop_ack_no_late_marker_next_turn", "passed": True})
        if scenario.get("e36_normal_intake"):
            for step in scenario["steps"]:
                marker = step["body_marker"].replace("{run_id}", run_id)
                driver.run_assertion({"no_duplicate_marker": marker}, window=window, record=result)
                driver.run_assertion({"text_present": marker}, window=window, record=result)
            result["e36_acceptance"] = {"discord_markers": "pass", "native_intake_queue_join": "not_applicable"}
        phase = "clean_turn"
        result["herdr_observations"].append(observe(driver, args))
        if scenario["id"] in {"E-50", "E-51"}:
            validate_warm_turn_lineage(result.get("herdr_turn_lineage"), channel=args.channel_id,
                                       provider=driver.cell_provider(args.cell))
        if scenario["id"] in {"E-8", "E-9", "E-19"}:
            provider = driver.cell_provider(args.cell)
            idle = driver._target_mailbox_idle_snapshot(base_url=args.base_url,
                                                        channel_id=args.channel_id, provider=provider)
            if not idle:
                raise assertions.AssertionError("Herdr target mailbox isn't idle after restart")
            continuity = result.get("herdr_restart_continuity", {})
            validate_restart_continuity(continuity.get("before"), result["herdr_observations"][-1],
                                        channel=args.channel_id, provider=provider)
            result["post_scenario_idle"] = idle
        if scenario["id"] == "E-20":
            idle = driver._target_mailbox_idle_snapshot(base_url=args.base_url, channel_id=args.channel_id,
                                                        provider=driver.cell_provider(args.cell))
            if not idle:
                raise assertions.AssertionError("Herdr target mailbox did not drain after concurrent requests")
            result["post_scenario_idle"] = idle
        result.update(status="not_applicable" if result["not_applicable"] else "pass",
                      reason="partial coverage: see not_applicable checks" if result["not_applicable"] else None)
        if profile and gap_trials:
            known_gap.apply_herdr_result(result, profile, passed=True)
    except Exception as error:
        if hasattr(error, "herdr_observation"):
            result["herdr_observations"].append(error.herdr_observation)
        result.update(status="fail", reason=f"{type(error).__name__}: {error}")
        result["failure_attribution"] = {"source": phase, "raw_reason": str(error)}
        if profile and gap_failure:
            known_gap.apply_herdr_result(result, profile, passed=False)
    finally:
        result["completed_at"] = driver.dt.datetime.now().isoformat(timespec="seconds")
        if setup_id:
            try:
                driver.send_teardown_marker(client=client, channel_id=args.channel_id, scenario_id=scenario["id"], cell=args.cell, run_id=run_id)
            except Exception as error:
                result.update(status="fail", reason=f"Herdr teardown failed: {error}")
        driver._update_record_window_snapshot(result, window)
        result["track_marker_prompts"] = scenario["id"] in {"E-50", "E-51"}
        driver._record_marker_counts(result, window, [m.replace("{run_id}", run_id) for m in scenario.get("report_marker_counts", [])])
        if scenario.get("report_raw_text_counts"):
            raw = assertions._raw_assertion_messages(window)
            result["raw_text_counts"] = {text: sum(text in (r.get("content") or "") for r in raw)
                                         for text in scenario["report_raw_text_counts"]}
        driver._refresh_agent_mode_record(result, scenario=scenario, declared_agent_mode=result["agent_mode"], dry_run=False)
        driver._refresh_coverage_class_record(result, scenario=scenario, declared_coverage_class=result["coverage_class"], dry_run=False)
    return result
