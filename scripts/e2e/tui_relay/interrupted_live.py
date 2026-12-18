from __future__ import annotations

import os
from pathlib import Path
import re
import signal as signals
import stat as statmod

from . import assertions, interrupted_tool_result

INCOMPLETE_NOTICE = "⚠️ 응답을 끝까지 전달하지 못했습니다. 답을 받지 못했다면 요청을 다시 보내 주세요."
EXIT_NOTICE = "⚠️ 공급자 프로세스가 종료되어 진행 중이던 응답을 이어붙이지 못했습니다."
ALIASES = ("channel", "channel_id")
MAX_LOG_WINDOW = 8 * 1024 * 1024
ANSI = re.compile(r"\x1b\[[0-9;]*m")
FIELD = re.compile(r'\b([a-z_]+)=(?:"([^"\r\n]*)"|([^\s",}]+))')
KNOWN_SIGNALS = {s.name for s in signals.Signals} | {str(s.value) for s in signals.Signals}
HERDR_END_EVENTS = {"execution_retired", "pane_missing", "root_replaced", "provider_exited"}


def _open_log(path):
    fd = os.open(Path(path), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        if not statmod.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError("dcserver log is not a regular file")
        return os.fdopen(fd, "rb")
    except BaseException:
        os.close(fd)
        raise


def log_cursor(path):
    with _open_log(path) as stream:
        stat = os.fstat(stream.fileno())
        anchor_at = max(0, stat.st_size - 4096)
        stream.seek(anchor_at)
        anchor = stream.read(stat.st_size - anchor_at)
        if len(anchor) != stat.st_size - anchor_at or (anchor and not anchor.endswith(b"\n")):
            raise ValueError("dcserver log cursor is not at a complete line boundary")
        return stat.st_dev, stat.st_ino, stat.st_size, anchor


def log_since(path, cursor):
    dev, ino, end, anchor = cursor
    with _open_log(path) as stream:
        stat = os.fstat(stream.fileno())
        if (stat.st_dev, stat.st_ino) != (dev, ino) or not 0 <= stat.st_size - end <= MAX_LOG_WINDOW:
            return None
        stream.seek(end - len(anchor))
        if stream.read(len(anchor)) != anchor:
            return None
        data = stream.read(stat.st_size - end)
    if len(data) != stat.st_size - end or (data and not data.endswith(b"\n")):
        return None
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return None


def _by_id(messages):
    return {str(m["id"]): m for m in messages if isinstance(m, dict) and str(m.get("id", "")).isdigit()}


def _provider_bodies(messages, bot_id):
    return {mid: body.strip() for mid, message in _by_id(messages).items()
            if str((message.get("author") or {}).get("id")) == str(bot_id)
            and (body := assertions.relay_body(message)) is not None}


def _notices(messages, bot_id):
    endings, restarts = [], []
    for mid, message in _by_id(messages).items():
        if not (message.get("author") or {}).get("bot") or assertions.is_our_send(message):
            continue
        body, _ = assertions.strip_operational_alert_origin(message.get("content") or "")
        body = assertions.diagnostic_text(body).removeprefix("-# ").strip()
        lines = [line.removeprefix("-# ").strip() for line in body.splitlines()]
        if body.startswith(EXIT_NOTICE) and str(message["author"].get("id")) == str(bot_id):
            endings.append(mid)
        if any(line == INCOMPLETE_NOTICE or "[Interrupted by restart]" in line
               or (line.startswith("⚠") and "재시작" in line) for line in lines):
            restarts.append(mid)
    return endings, restarts


def _fields(line):
    values = {}
    for key, quoted, bare in FIELD.findall(line):
        if key in values:
            values[key] = None
        else:
            values[key] = quoted or bare
    return values


def _log_evidence(log_text, identity):
    if log_text is None:
        return {"alarms": None, "unattributed_alarms": None, "cause": None}
    keys = ("channel_id", "execution_nonce", "provider_pid", "provider_start")
    channel = str(identity.get("channel_id") or "")
    alarms, unscoped, exits = 0, 0, []
    for line_no, raw in enumerate(log_text.splitlines(), 1):
        line = ANSI.sub("", raw)
        if not re.search(r"\b(?:SchemaBlocked|schema_blocked|herdr_provider_exit)\b|writer actor stopped", line):
            continue
        values = _fields(line)
        if "SchemaBlocked" in line or "schema_blocked" in line or "writer actor stopped" in line:
            channels = {values[key] for key in ALIASES if values.get(key)}
            if channels == {channel}:
                alarms += 1
            elif len(channels) != 1:
                unscoped += 1
        if (values.get("event") == "herdr_provider_exit" and values.get("provider") == "claude"
                and values.get("herdr_event") in HERDR_END_EVENTS
                and all(identity.get(key) is not None and values.get(key) == str(identity[key]) for key in keys)):
            exits.append((line_no, values))
    cause = None
    if len(exits) == 1:
        line_no, values = exits[0]
        exit_code, signal, event = (values.get(key) or "" for key in ("exit_code", "signal", "herdr_event"))
        observed = (re.fullmatch(r"[0-9]{1,3}", exit_code) and int(exit_code) <= 255) or signal in KNOWN_SIGNALS
        if observed and event in HERDR_END_EVENTS:
            cause = {"window_line": line_no, "event": event, "exit_code": exit_code or None, "signal": signal or None}
    return {"alarms": alarms, "unattributed_alarms": unscoped, "exit_events": len(exits), "cause": cause}


def matched_exit(log_text, exit_identity):
    return _log_evidence(log_text, exit_identity).get("exit_events") == 1


def _assistant_texts(rows, session_id, start):
    texts = []
    for line, row in rows:
        if line <= start or row.get("sessionId") != session_id or row.get("isSidechain") or row.get("type") != "assistant":
            continue
        content = (row.get("message") or {}).get("content")
        if isinstance(content, str):
            blocks = [content]
        elif isinstance(content, list) and all(isinstance(block, dict) and block.get("type") in
                {"text", "thinking", "redacted_thinking", "tool_use"} for block in content):
            blocks = [block.get("text") for block in content if block["type"] == "text"]
        else:
            return None
        if not all(isinstance(text, str) for text in blocks):
            return None
        texts.extend((line, text.strip()) for text in blocks if text.strip())
    return texts


def exit_delivery(before_rows, before_messages, post_signal_messages, exit_messages,
                  session_id, start, bot_id, relay_through_row, exit_rows):
    result = {"case": "unobserved", "verdict": "UNEVALUABLE"}
    if any(value is None for value in (before_rows, before_messages, exit_messages, start)):
        return result
    original_rows = [(line, row) for line, row in before_rows if row.get("sessionId") == session_id
                     and not row.get("isSidechain")]
    if not any(line == start for line, _ in original_rows):
        return result
    previous = _provider_bodies(before_messages, bot_id)
    following = _provider_bodies(exit_messages, bot_id)
    texts = _assistant_texts(original_rows, session_id, start)
    if (texts is None or exit_rows is None or texts != _assistant_texts(exit_rows, session_id, start)
            or len({text for _, text in texts}) != len(texts)):
        return result
    if relay_through_row is not None:
        if type(relay_through_row) is not int or not 0 <= relay_through_row <= original_rows[-1][0]:
            return result
        if any((line <= relay_through_row) != (text in previous.values()) for line, text in texts):
            return result
    residual = [(line, text) for line, text in texts if text not in previous.values()]
    endings, restarts = _notices(exit_messages, bot_id)
    prior_bodies = {text: [mid for mid, body in previous.items() if body == text] for _, text in texts}
    observed_frontier = None
    for line, text in texts:
        if len(prior_bodies[text]) != 1:
            break
        observed_frontier = line
    case = "residual" if residual else "no_residual"
    published = {line: [mid for mid, body in following.items() if body == text and previous.get(mid) != body]
                 for line, text in residual}
    post_signal = _provider_bodies(post_signal_messages, bot_id) if post_signal_messages is not None else {}
    early_residual = {line: [mid for mid, body in post_signal.items() if body == text]
                      for line, text in residual}
    ambiguous = bool(residual) and (post_signal_messages is None or any(early_residual.values()))
    failed = bool(restarts) or (bool(endings) or any(len(ids) != 1 for ids in published.values())
                               if residual else len(endings) != 1)
    verdict = "FAIL" if failed else "UNEVALUABLE" if ambiguous else "PASS"
    return {"case": case, "verdict": verdict,
            "residual_timing_ambiguous": ambiguous,
            "residual_present_in_first_post_signal_snapshot": early_residual,
            "unobserved_case": "no_residual" if residual else "residual",
            "relay_through_row": relay_through_row,
            "last_discord_confirmed_source_row": observed_frontier,
            "already_relayed": {line: prior_bodies[text] for line, text in texts if prior_bodies[text]},
            "residual_rows": sorted(published), "published_ids": published,
            "exit_notice_ids": endings, "restart_notice_ids": restarts}


def evaluate(*, run_id, session_id, after, rows, messages, writer_rows, log_text, exit_identity,
             server_before, server_after, before_rows, bot_id, before_messages=None,
             relay_through_row=None, exit_messages=None, resumed_session_id=None,
             post_signal_messages=None, exit_rows=None):
    rows = list(rows)
    result = interrupted_tool_result.witness(rows, run_id=run_id, session_id=session_id)
    result.update(run_id=run_id, session_id=session_id)
    location = result["rows"]
    if result["verdict"] == "WITNESSED":
        tool_line = location["tool_use"][0]
        tool_row = next(row for line, row in rows if line == tool_line)
        result["tool_use_id"] = next(block["id"] for block in interrupted_tool_result.blocks(tool_row, "tool_use")
                                     if block.get("name") == "Bash")
    bodies = _provider_bodies(messages, bot_id)
    after_ids = [mid for mid, body in bodies.items() if body == after]
    occurrences = sum(body.count(after) for body in bodies.values()) if after else 0
    channel = str(exit_identity.get("channel_id") or "")
    channel_writers = [r for r in writer_rows or () if isinstance(r, dict)
                       and str(r.get("channel_id")) == channel and r.get("provider") == "claude"]
    writers = (len(channel_writers) == 1 and channel_writers[0].get("accepts") is True
               and "hold_reason" in channel_writers[0] and channel_writers[0]["hold_reason"] is None)
    same_server = (isinstance(server_before, str) and bool(server_before) and server_before == server_after)
    logs = _log_evidence(log_text, exit_identity)
    ending = exit_delivery(before_rows, before_messages, post_signal_messages, exit_messages,
                            session_id, next(iter(location.get("start", [])), None), bot_id, relay_through_row, exit_rows)
    final_notices, restarts = _notices(messages, bot_id)
    old_notices, old_restarts = _notices(exit_messages or (), bot_id)
    ending["late_exit_notice_ids"] = [mid for mid in final_notices if mid not in old_notices]
    ending["late_restart_notice_ids"] = [mid for mid in restarts if mid not in old_restarts]
    if ending["late_exit_notice_ids"] or ending["late_restart_notice_ids"]:
        ending["verdict"] = "FAIL"
    reasons = []
    if len(after_ids) != 1 or occurrences != 1:
        reasons.append("after_provider_body_count")
    if not writers:
        reasons.append("writer_not_accepting")
    if logs["alarms"]:
        reasons.append("writer_alarm")
    if server_before and server_after and not same_server:
        reasons.append("dcserver_restarted")
    if resumed_session_id and resumed_session_id != session_id:
        reasons.append("provider_session_changed")
    if ending["verdict"] == "FAIL":
        reasons.append("provider_exit_delivery")
    missing = []
    if result["verdict"] != "WITNESSED":
        missing.append("interrupted_tool_result")
    if resumed_session_id != session_id:
        missing.append("resumed_session_identity")
    if not logs["cause"]:
        missing.append("provider_exit_cause")
    if logs["alarms"] is None or logs["unattributed_alarms"]:
        missing.append("unverified_writer_log_window")
    if not same_server:
        missing.append("dcserver_identity")
    if ending["verdict"] == "UNEVALUABLE":
        missing.append("exit_delivery_case")
    witness_inapplicable = result["verdict"] != "WITNESSED" or resumed_session_id != session_id
    return {"verdict": "UNEVALUABLE" if witness_inapplicable else "FAIL" if reasons else "UNEVALUABLE" if missing else "PASS",
            "failures": reasons, "unevaluable": missing, "witness": result,
            "after_ids": after_ids, "writer_accepts": writers, "same_dcserver": same_server,
            "logs": logs, "exit_delivery": ending}
