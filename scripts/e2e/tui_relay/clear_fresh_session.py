"""Provider identity and first-prompt evidence for clear scenarios; no session selection or mutation."""

from __future__ import annotations

import copy
import json
import os
import time
import urllib.parse
import uuid
from pathlib import Path

from . import assertions


AFTER_CLEAR_CAPTURE_TIMEOUT_S = 30.0
AFTER_CLEAR_CAPTURE_INTERVAL_S = 0.25


LOCAL_COMMAND_TAGS = ("<command-name>", "<command-message>", "<local-command-")
# Assertion order is the clear contract: new native ID, born at the post-clear turn, prior turns restored.
ASSERTION_OPS = ("provider_session_changed", "fresh_session_first_prompt", "restored_context_present")


def plan(scenario, *, cell):
    """Apply the YAML's explicit clear checks only to its named TUI/Herdr cells."""
    profile = scenario.get("fresh_session_after_clear")
    if profile is None or scenario.get("_clear_fresh_session_planned"):
        return scenario
    if (scenario.get("id") != "E-50" or not isinstance(profile, dict)
            or set(profile) != {"cells", "secret", "remember_prompt", "assertions"}
            or profile["cells"] != ["claude-tui", "claude-herdr"]
            or not isinstance(profile["secret"], str) or not profile["secret"]
            or profile["secret"] not in profile["remember_prompt"]
            or any(profile["secret"] in step.get("send_discord_prompt", "") for step in scenario.get("steps") or [])
            or not isinstance(profile["assertions"], list)
            or tuple(next(iter(spec), None) for spec in profile["assertions"]) != ASSERTION_OPS
            or not isinstance(profile["assertions"][2]["restored_context_present"], dict)
            or profile["assertions"][2]["restored_context_present"].get("restored") != profile["secret"]):
        raise ValueError("E-50 fresh checks require explicit cells, a T1-only secret and the three clear assertions")
    if cell not in profile["cells"]:
        return scenario
    planned = copy.deepcopy(scenario)
    steps = planned["steps"]
    matches = [step for step in steps if ":T1]" in step.get("send_discord_prompt", "")]
    if len(matches) != 1:
        raise ValueError("E-50 fresh checks require one T1 input")
    matches[0]["send_discord_prompt"] = profile["remember_prompt"]
    clear = [i for i, step in enumerate(steps) if step.get("send_discord_prompt", "").startswith("!clear ")]
    if len(clear) != 1:
        raise ValueError("E-50 fresh checks require one text !clear")
    steps.insert(clear[0], {"capture_provider_session": {"label": "before_clear"}})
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
    if before["session_id"] == after["session_id"]:
        raise assertions.AssertionError("clear resumed the pre-clear native provider session")


def owns_assertion(spec):
    return any(op in spec for op in ASSERTION_OPS)


def run_assertion(spec, *, record):
    if "provider_session_changed" in spec:
        assert_changed(spec["provider_session_changed"], record=record)
    elif "fresh_session_first_prompt" in spec:
        params = spec["fresh_session_first_prompt"]
        if str(params.get("marker") or "") not in first_prompt(params, record=record):
            raise assertions.AssertionError(
                "clear session's first prompt is not the post-clear turn; the provider session was reused")
    else:
        params = spec["restored_context_present"]
        prompt = first_prompt(params, record=record)
        header, restored = str(params.get("header") or ""), str(params.get("restored") or "")
        if not header or not restored or header not in prompt:
            raise assertions.AssertionError("clear session's first prompt lacks the restored prior-conversation block")
        if restored not in prompt[prompt.index(header):]:
            raise assertions.AssertionError("restored prior-conversation block lacks the pre-clear turn")


def first_prompt(params, *, record):
    """Return the first user text in the captured session's local Claude JSONL."""
    identity = (record or {}).get("clear_provider_sessions", {}).get(params.get("session"))
    session_id = (identity or {}).get("session_id")
    if not session_id or (identity or {}).get("provider") != "claude":
        raise assertions.AssertionError("clear first-prompt check requires a captured Claude session")
    root = Path(os.environ.get("CLAUDE_CONFIG_DIR", str(Path.home() / ".claude"))) / "projects"
    paths = list(root.glob(f"*/{session_id}.jsonl"))
    if len(paths) != 1:
        raise assertions.AssertionError(f"expected one Claude transcript for {session_id}, found {len(paths)}")
    with paths[0].open(encoding="utf-8", errors="replace") as handle:
        for line in handle:
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                continue
            text = _user_text(entry)
            if text is not None:
                return text
    raise assertions.AssertionError(f"Claude transcript for {session_id} has no user prompt")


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
