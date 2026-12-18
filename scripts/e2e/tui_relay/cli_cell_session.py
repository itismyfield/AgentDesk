from __future__ import annotations

from time import monotonic, sleep
from urllib.parse import quote

from .cli_cell_posts import handoff_args
from uuid import uuid4


class SessionEvidenceError(RuntimeError):
    pass


def session_binding(context):
    channel, agent, provider = context.channel_id, context.to_agent, context.to_agent
    binding = context.get(f"/api/agents/{quote(channel, safe='')}/session-evidence")
    expected = {"channel_id": channel, "agent_id": agent, "provider": provider}
    if not isinstance(binding, dict) or any(binding.get(key) != value for key, value in expected.items()):
        raise SessionEvidenceError("cell session binding is unreadable or belongs to another agent/channel")
    if not {"session_key", "raw_provider_session_id"} <= binding.keys():
        raise SessionEvidenceError("cell session binding omits session identity")
    return binding


def observe_started(driver, context, cell, reply, *, early, late, timeout_s):
    channel, provider = context.channel_id, context.to_agent
    if (
        reply.get("ok") is not True or not reply.get("turn_id")
        or str(reply.get("channel_id")) != channel or reply.get("to_agent_id") != context.to_agent
        or reply.get("channel_kind") != context.channel_kind
        or reply.get("status") not in {"started", "accepted"}
    ):
        raise SessionEvidenceError("handoff did not admit a new turn on the exact cell binding")
    identity = driver.turn_identity_from_send_response(reply, channel_id=channel)
    root = context.root / "runtime"
    path = driver.provider_inflight_state_path(runtime_root=root, provider=provider, channel_id=channel)
    if not path.resolve().is_relative_to(root.resolve()):
        raise SessionEvidenceError("inflight proof resolves outside the verified instance")
    hold = driver.wait_for_provider_hold_state(
        runtime_root=root, provider=provider, channel_id=channel, expected_identity=identity,
        ok_marker=early, late_marker=late, timeout_s=timeout_s, poll_interval_s=0.2,
    )
    if hold.get("provider_hold_observed") is not True:
        raise SessionEvidenceError("handoff lacked the run's provider tool-hold proof")
    binding = session_binding(context)
    detail = context.get("/api/health/detail")
    driver._assert_target_turn_active(detail, channel_id=channel, cell=cell, allowed_ids={identity["user_msg_id"]})
    row = driver._read_provider_inflight(path)
    if (
        row is None or driver._provider_hold_identity_mismatch(row, identity)
        or row.get("provider") != provider or row.get("terminal_delivery_committed") is not False
        or row.get("any_tool_used") is not True or row.get("has_post_tool_text") is not False
        or early not in (row.get("full_response") or "") or late in (row.get("full_response") or "")
        or not row.get("session_key") or not row.get("session_id") or not row.get("turn_nonce")
        or row["session_key"] != binding["session_key"]
        or row["session_id"] != binding["raw_provider_session_id"]
    ):
        raise SessionEvidenceError("handoff lacks current matching provider, turn and session evidence")
    return {
        "channel_id": channel, "turn_id": identity["turn_id"], "turn_nonce": row["turn_nonce"],
        "session_key": row["session_key"], "session_id": row["session_id"],
        "provider_tool_hold": True, "provider_bot_id": context.provider_bot_id,
    }


def _thread_sessions(context, thread):
    payload = context.get("/api/dispatched-sessions?includeMerged=1")
    rows = payload.get("sessions")
    if type(rows) is not list or any(type(row) is not dict for row in rows):
        raise SessionEvidenceError("thread session snapshot is incomplete")
    return [
        row for row in rows
        if thread in (row.get("thread_channel_id"), row.get("resolved_thread_channel_id"))
        or str(row.get("session_key") or "").endswith(f"-t{thread}")
    ]


def _observe_thread_messages(context, thread, original, *, forbidden=None):
    rows = context.owned_threads.messages(thread, thread)
    if len(rows) >= 100:
        raise SessionEvidenceError("private thread observation is incomplete")
    provider_ids = []
    seen = 0
    for row in rows:
        author = row.get("author") or {}
        if author.get("bot") is not True:
            raise SessionEvidenceError("private thread has foreign input")
        if row.get("id") == original and author.get("id") == context.notify_bot_id:
            seen += 1
        elif author.get("id") == context.provider_bot_id:
            if forbidden and forbidden in (row.get("content") or ""):
                raise SessionEvidenceError("unfinished tool-hold turn emitted its late response")
            provider_ids.append(row["id"])
        else:
            raise SessionEvidenceError("private thread has foreign input")
    if seen != 1:
        raise SessionEvidenceError("private thread lacks one exact input receipt")
    return provider_ids


def _thread_runtime(driver, context, thread, original, early, late):
    from scripts.dev_instance.driver import admission_witness

    root, provider = context.root / "runtime", context.to_agent
    path = driver.provider_inflight_state_path(runtime_root=root, provider=provider, channel_id=thread)
    if not path.resolve().is_relative_to(root.resolve()):
        raise SessionEvidenceError("thread inflight proof resolves outside the verified instance")
    proof = admission_witness(context.root, provider, context.channel_id, thread, original, context.notify_bot_id)
    rows = _thread_sessions(context, thread)
    detail = context.get("/api/health/detail")
    driver._assert_target_turn_active(detail, channel_id=thread, cell=context.cell, allowed_ids={original})
    mailbox = driver._health_target_mailbox(detail, channel_id=thread, cell=context.cell)
    row = driver._read_provider_inflight(path)
    if (
        proof is None or row is None or len(rows) != 1
        or mailbox.get("queue_depth") != 0 or mailbox.get("queue_holds_input") is not False
        or mailbox.get("has_cancel_token") is not True
        or str(row.get("user_msg_id")) != original or str(row.get("thread_id")) != thread
        or str(row.get("logical_channel_id")) != context.channel_id or row.get("provider") != provider
        or str(row.get("request_owner_user_id")) != context.notify_bot_id
        or row.get("source_message_ids") not in ([], [int(original)])
        or row.get("session_id") != proof["session_id"] or row.get("turn_nonce") != proof["turn_nonce"]
        or row.get("terminal_delivery_committed") is not False
        or row.get("any_tool_used") is not True or row.get("has_post_tool_text") is not False
        or early not in (row.get("full_response") or "") or late in (row.get("full_response") or "")
    ):
        raise SessionEvidenceError("new private thread lacks unambiguous, live, exclusive turn proof")
    session, key = rows[0], row.get("session_key")
    if (
        not isinstance(key, str) or not key.startswith(f"{provider}/") or ":" not in key
        or not key.rsplit(":", 1)[1].startswith(f"AdkTest-{context.instance_id}-{provider}-")
        or not key.endswith(f"-t{thread}") or session.get("session_key") != key
        or session.get("resolved_thread_channel_id") != thread
        or session.get("thread_channel_id") != thread or session.get("provider") != provider
        or session.get("instance_id") != context.instance_id or session.get("agent_id") != context.to_agent
        or session.get("active_dispatch_id") is not None or not session.get("id")
        or session.get("status") in {"disconnected", "aborted"}
        or (row.get("hosted_record_id") is not None and str(row["hosted_record_id"]) != session["id"])
    ):
        raise SessionEvidenceError("force-kill target is not a distinct primary session scoped to this instance and thread")
    return {
        "session_key": key, "row_id": session["id"], "turn_nonce": proof["turn_nonce"],
        "session_id": proof["session_id"], "thread_id": thread, "input_message_id": original,
        "turn_id": f"discord:{thread}:{original}", "input_bot_id": context.notify_bot_id,
        "provider_bot_id": context.provider_bot_id,
        "hosted_execution_nonce": row.get("hosted_execution_nonce"),
    }


def _wait_for_termination(driver, context, evidence, late, timeout):
    thread = evidence["thread_id"]
    provider = context.to_agent
    path = driver.provider_inflight_state_path(
        runtime_root=context.root / "runtime", provider=provider, channel_id=thread,
    )
    deadline = monotonic() + timeout
    while monotonic() < deadline:
        rows = _thread_sessions(context, thread)
        if len(rows) != 1 or rows[0].get("session_key") != evidence["session_key"] or rows[0].get("id") != evidence["row_id"]:
            raise SessionEvidenceError("force-kill proof lost the original thread session identity")
        if rows[0].get("status") in {"disconnected", "aborted"} and not (path.exists() or path.is_symlink()):
            detail = context.get("/api/health/detail")
            mailboxes = detail.get("mailboxes")
            if type(mailboxes) is not list or any(type(box) is not dict for box in mailboxes):
                raise SessionEvidenceError("force-kill mailbox observation unavailable")
            if any(driver._mailbox_channel_id(box) == thread for box in mailboxes):
                try:
                    driver._assert_health_target_idle(detail, channel_id=thread, cell=context.cell)
                except driver.assertions.AssertionError:
                    sleep(min(0.2, max(0, deadline - monotonic())))
                    continue
            message_ids = _observe_thread_messages(context, thread, evidence["input_message_id"], forbidden=late)
            return {**evidence, "status": rows[0]["status"], "response_ids": message_ids, "settled": True}
        sleep(min(0.2, max(0, deadline - monotonic())))
    raise SessionEvidenceError("force-kill left no matching terminal row plus settled mailbox evidence")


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


def owned_kill(driver, context, marker, cli, timeout):
    try:
        return _owned_kill(driver, context, marker, cli, timeout)
    except driver.assertions.AssertionError:
        raise SessionEvidenceError("private thread did not expose verified live or settled turn state") from None


def _owned_kill(driver, context, marker, cli, timeout):
    context.verify()
    thread = context.owned_threads.create_thread(context.channel_id, f"adk-cli-{uuid4().hex}")
    if _thread_sessions(context, thread) or context.owned_threads.messages(thread, thread):
        raise SessionEvidenceError("new private thread is not empty")
    early, late = f"{marker}_KILL_STARTED", f"{marker}_KILL_LATE"
    prompt = driver.build_provider_hold_prompt(
        {"ok_marker": early, "late_marker": late, "hold_seconds": 60}, scenario_id="cli-cell-smoke",
    )
    original = context.owned_threads.send_prompt(thread, f"DISPATCH:{context.instance_id}\n{prompt}")
    hold = driver.wait_for_provider_hold_state(
        runtime_root=context.root / "runtime", provider=context.to_agent, channel_id=thread,
        expected_identity={"channel_id": thread, "user_msg_id": original},
        ok_marker=early, late_marker=late, timeout_s=timeout, poll_interval_s=0.2,
    )
    if hold.get("provider_hold_observed") is not True:
        raise SessionEvidenceError("private thread ended before an owned provider work hold was observed")
    first = _thread_runtime(driver, context, thread, original, early, late)
    def confirm():
        context.owned_threads.verify_thread(thread)
        _observe_thread_messages(context, thread, original)
        if first != _thread_runtime(driver, context, thread, original, early, late):
            raise SessionEvidenceError("private thread execution changed before force-kill")

    result = cli(["force-kill", "--session-key", first["session_key"]], guard=confirm)
    termination = result.get("termination") or {}
    if (
        result.get("ok") is not True or result.get("inflight_cleared") is not True
        or result.get("queue_preserved") is not True
        or not (result.get("tmux_killed") is True or termination.get("result") == "retired")
    ):
        raise SessionEvidenceError("force-kill reply does not confirm termination of the owned session")
    return _wait_for_termination(driver, context, first, late, timeout)
