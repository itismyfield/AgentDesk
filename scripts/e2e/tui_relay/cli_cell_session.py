from __future__ import annotations

from time import monotonic, sleep
from urllib.parse import quote

from .cli_cell_posts import handoff_args


class SessionEvidenceError(RuntimeError):
    pass


def session_binding(context):
    channel, agent, provider = context.channel_id, context.to_agent, context.to_agent
    binding = context.get(f"/api/agents/{quote(channel, safe='')}/session-evidence")
    expected = {"channel_id": channel, "agent_id": agent, "provider": provider}
    if not isinstance(binding, dict) or any(binding.get(key) != value for key, value in expected.items()):
        raise SessionEvidenceError("cell session binding is unreadable or belongs to another agent/channel")
    if "session_key" not in binding:
        raise SessionEvidenceError("cell session binding omits session identity")
    return binding


def observe_started(driver, context, cell, reply, *, early, late, timeout_s):
    from scripts.dev_instance.profile import snowflake
    from scripts.dev_instance.turn_evidence import provider_input

    channel, provider = context.channel_id, context.to_agent
    if (
        reply.get("ok") is not True or not reply.get("turn_id")
        or str(reply.get("channel_id")) != channel or reply.get("to_agent_id") != context.to_agent
        or reply.get("channel_kind") != context.channel_kind
        or reply.get("status") not in {"started", "accepted"}
    ):
        raise SessionEvidenceError("handoff did not admit a new turn on the exact cell binding")
    origin, card = reply.get("origin_id"), reply.get("accept_card")
    if not isinstance(origin, str) or not origin.strip():
        raise SessionEvidenceError("handoff has no delegation origin")
    snowflake(card.get("message_id") if isinstance(card, dict) else None)
    identity = driver.turn_identity_from_send_response(reply, channel_id=channel)
    root = context.root / "runtime"
    hold = driver.wait_for_provider_hold_state(
        runtime_root=root, provider=provider, channel_id=channel, expected_identity=identity,
        source=lambda: provider_input(context.root, provider, early), input_marker=early,
        ok_marker=early, late_marker=late, timeout_s=timeout_s, poll_interval_s=0.2,
    )
    if hold.get("provider_hold_observed") is not True:
        raise SessionEvidenceError("handoff lacked the run's provider tool-hold proof")
    binding = session_binding(context)
    detail = context.get("/api/health/detail")
    driver._assert_target_turn_active(detail, channel_id=channel, cell=cell, allowed_ids={identity["user_msg_id"]})
    if (not binding["session_key"] or binding.get("raw_provider_session_id") not in (None, hold["session_id"])
            or hold != driver.provider_hold.observe(provider_input(context.root, provider, early), provider,
                                                     identity, early, early, late)):
        raise SessionEvidenceError("handoff lacks current matching provider, turn and session evidence")
    _wait_until(
        lambda: _settled(driver, context, channel) and _names_session(context, binding["session_key"], hold["session_id"]),
        timeout_s, "ended handoff turn did not record its provider session",
    )
    return {
        "channel_id": channel, "turn_id": identity["turn_id"], "tool_id": hold["tool_id"],
        "session_key": binding["session_key"], "session_id": hold["session_id"],
        "provider_tool_hold": True, "provider_bot_id": context.provider_bot_id,
    }


def _names_session(context, session_key, session_id):
    binding = session_binding(context)
    named = binding.get("raw_provider_session_id")
    if binding["session_key"] != session_key or named not in (None, session_id):
        raise SessionEvidenceError("ended handoff turn recorded another session")
    return named == session_id


def _wait_until(probe, timeout, reason):
    deadline = monotonic() + timeout
    while not (found := probe()):
        if monotonic() >= deadline:
            raise SessionEvidenceError(reason)
        sleep(0.2)
    return found


def _settled(driver, context, channel):
    detail = context.get("/api/health/detail")
    mailboxes = detail.get("mailboxes")
    if type(mailboxes) is not list or any(type(box) is not dict for box in mailboxes):
        raise SessionEvidenceError("mailbox observation unavailable")
    if any(driver._mailbox_channel_id(box) == channel for box in mailboxes):
        try:
            driver._assert_health_target_idle(detail, channel_id=channel, cell=context.cell)
        except driver.assertions.AssertionError:
            return False
    return True


def observe_start(driver, context, marker, cli, timeout):
    early, late = f"{marker}_STARTED", f"{marker}_START_ENDED"
    prompt = driver.build_provider_hold_prompt(
        {"ok_marker": early, "late_marker": late, "hold_seconds": 20}, scenario_id="cli-cell-smoke",
    )
    reply = cli(handoff_args(context, prompt, False, start=True))
    try:
        return observe_started(driver, context, context.cell, reply, early=early, late=late, timeout_s=timeout)
    except driver.assertions.AssertionError:
        raise SessionEvidenceError("handoff did not produce a verified active provider tool hold") from None
