"""E-65/E-66 on an admitted agy instance: inputs T1 → L → T2, observation, verdict.

Nothing is sent before Driver admission; a busy or unreadable mailbox at the start sends nothing.
An agy-acp instance takes its inputs as authenticated human `/turn/deliver` requests from the profile's
`human_user`, never as Test-Announce bot posts (which take the non-ACP path). It sends nothing until the
instance publishes a ready Antigravity writer for the test channel, and each turn needs its recorded ACP delivery.
"""
import json
from pathlib import Path
import time
import urllib.error
import urllib.request
import uuid

import yaml

from scripts.dev_instance import agy_acp_evidence, discord_rest, identity
from scripts.dev_instance.driver_admission import IdentityRefused, admit
from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import read_json

from . import judge

SPEC = Path(__file__).with_name("E-65.yaml")
# Both agy test-instance profiles share the Test-Antigravity identity and the T1 → L → T2 contract.
AGY_PROFILES = ("agy-acp", "agy-headless")


def load_spec(path=SPEC):
    """E-65 or E-66: the spec id is its file name, and both drive the T1 → L → T2 turns."""
    spec = yaml.safe_load(Path(path).read_text())
    if (not isinstance(spec, dict) or spec.get("id") != Path(path).stem
            or [turn.get("name") for turn in spec.get("turns", [])] != ["T1", "L", "T2"]):
        raise ValueError(f"{Path(path).stem} spec must declare T1, L and T2")
    return spec


def local_json(url, deadline):
    if not url.startswith("http://127.0.0.1:"):
        raise InstanceError("instance request must stay on loopback")
    try:
        with identity._transport(deadline) as opener, opener.open(  # noqa: SLF001
                url, timeout=max(0.1, min(5, deadline - time.monotonic()))) as response:
            data = response.read(65537)
            if response.status != 200 or len(data) > 65536:
                raise InstanceError("instance response refused")
            return json.loads(data)
    except (urllib.error.URLError, OSError, ValueError):
        raise InstanceError("instance endpoint unavailable") from None


def deliver(base, agent, text, author, guid, deadline):
    """One loopback human input on the iMessage-origin `/turn/deliver` path that the ACP relay admits."""
    if not base.startswith("http://127.0.0.1:"):
        raise InstanceError("instance request must stay on loopback")
    body = json.dumps({"text": text, "author_discord_user_id": author, "source": "imessage", "origin_id": guid})
    request = urllib.request.Request(f"{base}/api/agents/{agent}/turn/deliver", data=body.encode(), method="POST",
                                     headers={"Content-Type": "application/json"})
    try:
        with identity._transport(deadline) as opener, opener.open(  # noqa: SLF001
                request, timeout=max(0.1, min(5, deadline - time.monotonic()))) as response:
            value = json.loads(response.read(65537))
    except (urllib.error.URLError, OSError, ValueError):
        raise InstanceError("turn deliver unavailable") from None
    if not isinstance(value, dict) or value.get("ok") is not True or value.get("delivery") not in ("started", "queued"):
        raise InstanceError("turn deliver refused")
    return value


def acp_writer_ready(detail, channel):
    """The instance's health detail lists an accepting Antigravity writer for this channel."""
    rows = detail.get("tui_o_writer_readiness") if isinstance(detail, dict) else None
    return isinstance(rows, list) and any(
        isinstance(row, dict) and row.get("provider") == "antigravity" and row.get("channel_id") == str(channel)
        and row.get("accepts") is True for row in rows)


def turn_message(reply, channel):
    """The server-issued input message id from a deliver reply's `discord:<channel>:<message>` turn id."""
    parts = str(reply.get("turn_id") or "").split(":")
    if len(parts) != 3 or parts[0] != "discord" or parts[1] != str(channel) or not parts[2].isdigit():
        raise InstanceError("turn deliver reply has no turn identity for this channel")
    return parts[2]


def snowflake_at(epoch_s):
    """A Discord ID no older than this moment, so only later replies are listed after it."""
    return str(max(0, int(epoch_s * 1000) - 1420070400000) << 22)


def inflight_session(root, channel, input_id):
    """The provider session of the in-flight turn for this input, when its row is visible."""
    try:
        row = read_json(Path(root) / "runtime/discord_inflight/antigravity" / f"{channel}.json")
    except InstanceError:
        return None, None
    if str(row.get("user_msg_id")) == input_id and isinstance(row.get("session_id"), str) and row["session_id"]:
        return row["session_id"], row.get("turn_nonce")
    return None, None


def mailbox_busy(detail, channel):
    boxes = detail.get("mailboxes") if isinstance(detail, dict) else None
    if not isinstance(boxes, list) or not all(isinstance(box, dict) for box in boxes):
        raise InstanceError("mailbox status unavailable")
    targets = [box for box in boxes if box.get("provider") == "antigravity" and str(box.get("channel_id")) == str(channel)]
    if len(targets) > 1:
        raise InstanceError("ambiguous mailbox")
    return any(box.get("has_cancel_token") is not False or box.get("queue_depth") != 0
               or box.get("queue_holds_input") is not False or box.get("agent_turn_status") != "idle" for box in targets)


def observe(turn, client, channel, bot, health_url, root, *, last, deadline, local, clock, sleep, poll):
    while True:
        now = clock()
        for row in client.channel_messages(channel, turn.after or turn.input_id):
            if str(row.get("author", {}).get("id")) == bot:
                turn.observe(row, now)
        try:
            busy = mailbox_busy(local(health_url, deadline), channel)
        except InstanceError:
            busy = True
        if turn.guid is None:
            session, nonce = inflight_session(root, channel, turn.input_id)
            turn.session = turn.session or session
        else:
            state = agy_acp_evidence.delivery_state(root, int(channel), int(turn.input_id))
            nonce = state["key"]["nonce"] if state is not None else None
            turn.acp = agy_acp_evidence.delivery_terminal(state) if state is not None else None
            turn.session = turn.acp["conversation"] if isinstance(turn.acp, dict) else None
        if nonce:
            if turn.identity and turn.identity["turn_nonce"] != nonce:
                raise InstanceError("execution changed for the same original")
            turn.identity = {"user_message_id": turn.input_id, "turn_nonce": nonce}
        if busy:
            turn.idle_at = None
        elif turn.identity and turn.idle_at is None:
            turn.idle_at = now
        turn.observed_until = now
        if turn.acp == "Failed":
            return
        if turn.terminal() and (not last or now >= turn.done_at + judge.LATE_WINDOW_S):
            return
        if now >= deadline:
            turn.timed_out = not turn.terminal()
            return
        sleep(min(poll, max(0, deadline - now)))


def run_e65(admitted, client, spec, *, local=local_json, clock=time.monotonic, sleep=time.sleep, run_id=None,
            acp=None, budget_until=None, send=deliver, wall=time.time):
    """`acp` ({"agent", "author"}) routes inputs through `/turn/deliver`; `budget_until` stops new inputs at that clock."""
    manifest = admitted.manifest
    channel, bot = manifest["profile"]["channels"][0], manifest["profile"]["bots"]["antigravity"]
    base, root = manifest["api"]["self_url"], manifest["root"]
    health_url = f"{base}/api/health/detail"
    run_id = run_id or uuid.uuid4().hex[:12]
    result = {"scenario": spec["id"], "run_id": run_id, "instance_id": manifest["instance_id"],
              "nonce": admitted.run["nonce"], "head": manifest["head"],
              "binary_sha256": admitted.run["binary_sha256"], "transmissions": 0, "inputs": {}}
    try:
        busy = mailbox_busy(local(health_url, clock() + spec["preflight_s"]), channel)
    except InstanceError:
        return {**result, "status": "UNEVALUABLE(precondition)", "reasons": {"preflight": ["mailbox_unreadable"]}}
    if busy:
        return {**result, "status": "UNEVALUABLE(precondition)", "reasons": {"preflight": ["channel_busy"]}}
    if acp is not None:
        try:
            ready = acp_writer_ready(local(base + "/api/health/detail", clock() + spec["preflight_s"]), channel)
        except InstanceError:
            ready = False
        if not ready:
            return {**result, "status": "UNEVALUABLE(precondition)", "reasons": {"preflight": ["acp_writer_unready"]}}
    turns = []
    for index, step in enumerate(spec["turns"]):
        if turns and not turns[-1][1].terminal():
            break
        if budget_until is not None and clock() >= budget_until:
            result.setdefault("reasons", {}).setdefault("scenario", []).append("budget_exhausted")
            break
        expected = (judge.long_lines(run_id) if step["kind"] == "long"
                    else step["marker"].format(run=run_id))
        text, guid, after_id = step["prompt"].format(run=run_id), None, None
        result["transmissions"] += 1
        turn, failure = None, None
        try:
            if acp is None:
                input_id = client.send_announce(channel, text)
            else:
                guid, after_id = f"agy-e2e-{run_id}-{step['name']}", snowflake_at(wall())
                input_id = turn_message(send(base, acp["agent"], text, acp["author"], guid,
                                             clock() + spec["preflight_s"]), channel)
            result["inputs"][step["name"]] = input_id
            turn = judge.Turn(step["kind"], expected, input_id, spec["footer_prefix"], guid=guid, after=after_id)
            observe(turn, client, channel, bot, health_url, root, last=index == len(spec["turns"]) - 1,
                    deadline=clock() + step["timeout_s"] + (judge.LATE_WINDOW_S if index == len(spec["turns"]) - 1 else 0),
                    local=local, clock=clock, sleep=sleep, poll=spec["poll_s"])
        except (InstanceError, OSError, ValueError, KeyError, TypeError):
            failure = "observation_failed" if turn is not None else "send_unconfirmed"
            result.setdefault("reasons", {}).setdefault(step["name"], []).append(failure)
        if turn is not None:
            turns.append((step["name"], turn))
            result.setdefault("bodies", {})[step["name"]] = sorted(turn.bodies, key=int)
        if failure is not None:
            break
    try:
        after = local(base + "/api/health", clock() + spec["judge_s"])["test_instance"]["nonce"]
    except (InstanceError, KeyError, TypeError):
        after = None
    outcome = judge.verdict(turns, admitted.run["nonce"], after)
    for name, items in (result.pop("reasons", None) or {}).items():
        outcome["status"] = "FAIL"
        outcome["reasons"].setdefault(name, []).extend(items)
    if len(turns) != len(spec["turns"]):
        outcome["status"] = "FAIL"
        outcome["reasons"].setdefault("scenario", []).append("sequence_stopped_before_" + spec["turns"][len(turns)]["name"])
    return {**result, **outcome}


def execute(base, instance_id, spec, *, identity_request=None, rest_factory=None, profiles=("agy-headless",),
            **options):
    """Admit the instance Driver first; any refusal before the first send is input 0."""
    deadline = time.monotonic() + spec["admission_s"] + sum(step["timeout_s"] for step in spec["turns"]) + spec["judge_s"]
    try:
        admitted = admit(base, instance_id, deadline, request=identity_request)
    except IdentityRefused:
        return {"scenario": spec["id"], "status": "UNEVALUABLE(identity)", "transmissions": 0}
    if admitted.manifest["profile"]["name"] not in profiles:
        return {"scenario": spec["id"], "status": "UNEVALUABLE(identity)", "transmissions": 0}
    if admitted.manifest["profile"]["name"] == "agy-acp":
        # The instance allows this user as a human author; without one, nothing can be delivered.
        author = admitted.manifest["profile"].get("human_user")
        if not author:
            return {"scenario": spec["id"], "status": "UNEVALUABLE(precondition)", "transmissions": 0,
                    "reasons": {"preflight": ["human_user_missing"]}}
        options["acp"] = {"agent": "antigravity", "author": author}
    client = (rest_factory or discord_rest.Client)(admitted, deadline)
    try:
        return run_e65(admitted, client, spec, **options)
    except (InstanceError, OSError, ValueError, KeyError, TypeError):
        return {"scenario": spec["id"], "status": "FAIL", "reasons": {"scenario": ["observation_failed"]},
                "instance_id": instance_id}
