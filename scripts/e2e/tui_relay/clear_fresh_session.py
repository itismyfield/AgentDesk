"""Provider identity and first-prompt evidence for clear scenarios; no session selection or mutation."""

from __future__ import annotations

import copy
import json
import os
import re
import socket
import time
import urllib.parse
import uuid
from pathlib import Path

from . import assertions, jsonl


AFTER_CLEAR_CAPTURE_TIMEOUT_S = 30.0
AFTER_CLEAR_CAPTURE_INTERVAL_S = 0.25


LOCAL_COMMAND_TAGS = ("<command-name>", "<command-message>", "<local-command-")
CELLS = {"E-50": ["claude-hc"], "E-51": ["codex-hc"]}
ASSERTION_OPS = ("provider_session_changed", "fresh_session_first_prompt", "restored_context_present",
                 "previous_session_reference", "restored_pairs_reported")
PAIR_COUNT = re.compile(r"\(최근 대화 [1-9]\d*개를 읽어들였습니다\)|최근 대화 [1-9]\d*개를 불러왔어요\.")


def terminal_identity(runtime_root, provider, channel_id):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(os.environ.get("HC_SOCKET") or str(Path(runtime_root).parent / "hc"))
        client.sendall(b'{"jsonrpc":"2.0","id":1,"method":"terminal.list","params":{}}\n')
        with client.makefile("rb") as stream:
            rows = json.loads(stream.readline())["result"]["terminals"]
    live = [row for row in rows if row.get("state") == "live"
            and row.get("labels", {}).get("adk_channel") == str(channel_id)
            and row["labels"].get("adk_provider") == provider]
    if len(live) != 1 or not live[0].get("address") or not live[0]["labels"].get("adk_op"):
        raise assertions.AssertionError("hc terminal identity missing or ambiguous")
    return {"address": live[0]["address"], "adk_op": live[0]["labels"]["adk_op"]}


def plan(scenario, *, cell):
    """Apply the YAML's explicit clear checks only to its named cells."""
    profile = scenario.get("fresh_session_after_clear")
    if profile is None or scenario.get("_clear_fresh_session_planned"):
        return scenario
    scenario_id = scenario.get("id")
    if (scenario_id not in CELLS or not isinstance(profile, dict)
            or set(profile) != {"cells", "secret", "remember_prompt", "assertions"}
            or profile["cells"] != CELLS[scenario_id]
            or not isinstance(profile["secret"], str) or not profile["secret"]
            or profile["secret"] not in profile["remember_prompt"]
            or any(profile["secret"] in step.get("send_discord_prompt", "") for step in scenario.get("steps") or [])
            or not isinstance(profile["assertions"], list)
            or tuple(next(iter(spec), None) for spec in profile["assertions"]) != ASSERTION_OPS
            or not isinstance(profile["assertions"][2]["restored_context_present"], dict)
            or profile["assertions"][2]["restored_context_present"].get("restored") != profile["secret"]):
        raise ValueError(f"{scenario_id} fresh checks require explicit cells, a T1-only secret and the clear assertions")
    if cell not in profile["cells"]:
        return scenario
    planned = copy.deepcopy(scenario)
    steps = planned["steps"]
    matches = [step for step in steps if ":T1]" in step.get("send_discord_prompt", "")]
    if len(matches) != 1:
        raise ValueError(f"{scenario_id} fresh checks require one T1 input")
    matches[0]["send_discord_prompt"] = profile["remember_prompt"]
    clear = [i for i, step in enumerate(steps) if step.get("send_discord_prompt", "").strip() == "!clear"]
    if len(clear) != 1:
        raise ValueError(f"{scenario_id} fresh checks require one text !clear")
    steps.insert(clear[0], {"capture_provider_session": {"label": "before_clear"}})
    if cell.endswith("-hc"):
        first = next(i for i, step in enumerate(steps) if ":T1]" in step.get("wait_for_discord_text", ""))
        steps.insert(first + 1, {"capture_provider_session": {"label": "first_turn"}})
    steps.append({"capture_provider_session": {"label": "after_clear"}})
    planned["assertions"].extend(copy.deepcopy(profile["assertions"]))
    planned["_clear_fresh_session_planned"] = True
    return planned


def owns(step):
    return "capture_provider_session" in step


def run_step(driver, step, *, base_url, channel_id, cell, record):
    return capture(driver._read_api_json, base_url=base_url, channel_id=channel_id,
                   provider=driver.cell_provider(cell), label=step["capture_provider_session"]["label"],
                   record=record)


def capture(read_json, *, base_url, channel_id, provider, label, record):
    """Capture the channel's observed native ID, refusing incomplete or foreign evidence."""
    selector = urllib.parse.quote(str(channel_id), safe="")
    sessions = record.get("clear_provider_sessions", {})
    before_id = sessions.get("before_clear", {}).get("session_id")
    deadline = time.monotonic() + AFTER_CLEAR_CAPTURE_TIMEOUT_S if label == "after_clear" else None
    read_options = {}
    while True:
        status, payload = read_json(base_url, f"/api/agents/{selector}/session-evidence", **read_options)
        if (status != 200 or not isinstance(payload, dict)
                or str(payload.get("channel_id")) != str(channel_id)
                or payload.get("provider") != provider):
            raise assertions.AssertionError("clear provider-session evidence unavailable or mismatched")
        session_id = payload.get("raw_provider_session_id")
        remaining = deadline - time.monotonic() if deadline is not None else 0
        same_as_before = before_id is not None and session_id == before_id
        if deadline is not None and (session_id is None or same_as_before):
            # The identity write can lag the Discord reply and leave the old ID visible.
            if remaining > 0:
                time.sleep(min(AFTER_CLEAR_CAPTURE_INTERVAL_S, remaining))
                remaining = deadline - time.monotonic()
                if remaining > 0:
                    read_options = {"timeout": min(5.0, remaining)}
                    continue
            if same_as_before:
                raise assertions.AssertionError("clear still reports the pre-clear native provider session at deadline")
        try:
            if (not isinstance(session_id, str) or str(uuid.UUID(session_id)) != session_id
                    or (deadline is not None and remaining < 0)):
                raise ValueError
        except ValueError:
            raise assertions.AssertionError("clear requires an observed native provider session ID") from None
        break
    identity = {"provider": provider, "session_id": session_id}
    record.setdefault("clear_provider_sessions", {})[label] = identity
    return identity


def assert_changed(params, *, record):
    """Both captures must exist and differ; an absent post-clear ID never proves fresh."""
    before_label, after_label = params.get("before"), params.get("after")
    sessions = (record or {}).get("clear_provider_sessions", {})
    before, after = sessions.get(before_label), sessions.get(after_label)
    if (not isinstance(before, dict) or not isinstance(after, dict)
            or not before.get("session_id") or not after.get("session_id")
            or before.get("provider") != after.get("provider")):
        raise assertions.AssertionError("clear requires matching before/after provider-session captures")
    if "first_turn" in sessions and sessions["first_turn"] != before:
        raise assertions.AssertionError("warm follow-up replaced the native provider session")
    if before["session_id"] == after["session_id"]:
        raise assertions.AssertionError("clear resumed the pre-clear native provider session")


def owns_assertion(spec):
    return any(op in spec for op in ASSERTION_OPS)


def provider_rows(window, provider):
    return [row for row in window.raw_messages if str(row.get("id") or "") not in window.deleted_ids
            and str((row.get("author") or {}).get("id")) == assertions.provider_bot_id(provider)]


def assert_pairs_reported(params, *, record, window):
    order = assertions._message_order_key
    rows = provider_rows(window, record["clear_provider_sessions"]["after_clear"]["provider"])
    first = next((row for row in rows if params["marker"] in (row.get("content") or "")), None)
    if first is None:
        raise assertions.AssertionError("restored pair count requires the first post-clear turn body")
    if not any(PAIR_COUNT.search(row.get("content") or "") for row in rows if order(first) <= order(row)):
        raise assertions.AssertionError("first post-clear turn does not report its restored pair count")


def run_assertion(spec, *, record, window=None):
    if "provider_session_changed" in spec:
        assert_changed(spec["provider_session_changed"], record=record)
    elif "fresh_session_first_prompt" in spec:
        params = spec["fresh_session_first_prompt"]
        if str(params.get("marker") or "") not in first_prompt(params, record=record):
            raise assertions.AssertionError(
                "clear session's first prompt is not the post-clear turn; the provider session was reused")
    elif "restored_pairs_reported" in spec:
        assert_pairs_reported(spec["restored_pairs_reported"], record=record, window=window)
    elif "previous_session_reference" in spec:
        params = spec["previous_session_reference"]
        before = (record or {}).get("clear_provider_sessions", {}).get(params.get("before"))
        prompt = first_prompt(params, record=record)
        line = next((s for s in prompt.splitlines() if s.startswith("[직전 세션 ")), "")
        prefix = f"[직전 세션 provider={before['provider']} session_id={before['session_id']} path=" if before else ""
        if not prefix or not line.startswith(prefix) or not line.endswith("]"):
            raise assertions.AssertionError("first prompt lacks the pre-clear provider session reference")
        try:
            path = json.loads(line[len(prefix):-1])
        except ValueError:
            path = None
        if not isinstance(path, str) or not Path(path).is_absolute() or not Path(path).is_file():
            raise assertions.AssertionError("pre-clear transcript path is not an existing file")
    else:
        params = spec["restored_context_present"]
        prompt = first_prompt(params, record=record)
        header, restored = str(params.get("header") or ""), str(params.get("restored") or "")
        if not header or not restored or header not in prompt:
            raise assertions.AssertionError("clear session's first prompt lacks the restored prior-conversation block")
        if restored not in prompt[prompt.index(header):]:
            raise assertions.AssertionError("restored prior-conversation block lacks the pre-clear turn")


def first_prompt(params, *, record):
    identity = (record or {}).get("clear_provider_sessions", {}).get(params.get("session")) or {}
    provider, session_id = identity.get("provider"), identity.get("session_id")
    if not session_id or provider not in ("claude", "codex"):
        raise assertions.AssertionError("clear first-prompt check requires a captured provider session")
    if provider == "claude":
        root = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path.home() / ".claude")
        pattern, source, user_text = f"projects/*/{session_id}.jsonl", "Claude transcript", _user_text
    else:
        root = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
        pattern, source, user_text = f"sessions/**/rollout-*-{session_id}.jsonl", "Codex rollout", _codex_user_text
    paths = list(root.glob(pattern))
    if len(paths) != 1:
        raise assertions.AssertionError(f"expected one {source} for {session_id}, found {len(paths)}")
    for _, entry in jsonl.tail_jsonl_lines(paths[0]):
        text = user_text(entry)
        if text is not None:
            return text
    raise assertions.AssertionError(f"{source} for {session_id} has no user prompt")


def _codex_user_text(entry):
    payload = entry.get("payload") if isinstance(entry, dict) else None
    if not isinstance(payload, dict):
        return None
    kind = (entry.get("type"), payload.get("type"))
    if kind == ("event_msg", "user_message"):
        text = payload.get("message")
    elif kind == ("response_item", "message") and payload.get("role") == "user":
        text = "\n".join(part["text"].strip() for part in payload.get("content") or []
                         if isinstance(part, dict) and part.get("type") == "input_text"
                         and isinstance(part.get("text"), str) and part["text"].strip())
    else:
        return None
    if not isinstance(text, str) or not (text := text.strip()):
        return None
    if (text == "No response requested." or text.startswith(("[Shared Agent Knowledge]\n", "[Proactive Memory Guidance]\n"))
            or text.startswith("<environment_context>") and text.endswith("</environment_context>")):
        return None
    kinds = (payload.get("internal_chat_message_metadata_passthrough") or {}).get("content_item_kinds")
    if kinds:
        if (all(k in ("agents_md.instructions", "environments.environment_context") for k in kinds)
                or all(k == "shell.user_command" for k in kinds)):
            return None
    elif re.match(r"# AGENTS\.md instructions(?: for (?=[^\n]*\S)[^\n]+)?\n\n<INSTRUCTIONS>", text):
        _, end, tail = text.partition("</INSTRUCTIONS>")
        tail = tail.strip()
        if end and (not tail or tail.startswith("<environment_context>") and tail.endswith("</environment_context>")
                    and tail.count("<environment_context>") == 1):
            return None
    return text


def _user_text(entry):
    # Meta, sidechain, tool-result and local-command rows are not what the user turn submitted.
    if (not isinstance(entry, dict) or entry.get("type") != "user" or entry.get("isMeta")
            or entry.get("isSidechain") or not isinstance(entry.get("message"), dict)):
        return None
    content = entry["message"].get("content")
    if isinstance(content, list):
        if any(isinstance(part, dict) and part.get("type") == "tool_result" for part in content):
            return None
        content = "\n".join(part.get("text", "") for part in content
                            if isinstance(part, dict) and part.get("type") == "text")
    if not isinstance(content, str) or not content.strip() or content.lstrip().startswith(LOCAL_COMMAND_TAGS):
        return None
    return content


CLEAR_REFUSAL_PREFIXES = ("세션을 초기화하지 못했어요:",)
PARTIAL_CLEAR_PREFIX = ("대기 메시지 수를 확인하지 못했어요.\n", "대기 중인 글 수를 확인하지 못했어요.\n")
CLEAR_INCOMPLETE_WARNINGS = (
    "이전 세션 프로세스의 종료를 확인하지 못했어요.",
    "이전 세션 프로세스 종료를 확인하지 못했어요.",
    "실행 중이던 턴의 종료를 확인하지 못했어요.",
    "일부 정리를 완료하지 못했어요.",
    "일부 저장을 한 번 재시도했지만 완료하지 못했어요.",
    "일부 저장은 한 번 더 시도해도 실패했어요.",
    "진행 중인 세션 작업의 완료를 확인하지 못했어요.",
    "입력 보관 파일은 읽기 전용이라 비우지 않았어요.",
    "읽기 전용인 입력 보관 파일은 비우지 않았어요.",
)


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
