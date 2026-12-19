from functools import partial
import json
from pathlib import Path
import time
import urllib.error
import urllib.request
import uuid

import yaml

from scripts.dev_instance import agy_acp_evidence, discord_rest, identity
from scripts.dev_instance.driver import acp_receipt_ids
from scripts.dev_instance.driver_admission import IdentityRefused, admit
from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import read_json

from . import judge

SPEC = Path(__file__).with_name("E-65.yaml")
AGY_PROFILES = ("agy-acp", "agy-headless")
STOPPING_RESPONSE = "중지하고 있어요..."
ACP_STEPS = ("stop_command", "stop_followup", "restart_resume", "restart_followup")
STARTUP_CONFLICT = "unique provider runtime unavailable"


class StartingRuntime(InstanceError):
    pass


def step_names(scenario, acp):
    return ("T1", "L", "T2") + (ACP_STEPS if scenario == "E-66" and acp else ())


def load_spec(path=SPEC):
    spec = yaml.safe_load(Path(path).read_text())
    if (not isinstance(spec, dict) or spec.get("id") != Path(path).stem
            or tuple(turn.get("name") for turn in spec.get("turns", [])) != step_names(spec["id"], True)
            or any(step["kind"] != {"L": "long", "stop_command": "stop_command", "restart_resume": "restart_resume"}.get(
                step["name"], "short") for step in spec["turns"])):
        raise ValueError(f"{Path(path).stem} turn sequence differs")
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


def deliver(base, agent, text, author, guid, deadline, *, channel=None):
    """One loopback human input on the iMessage-origin `/turn/deliver` path that the ACP relay admits."""
    if not base.startswith("http://127.0.0.1:"):
        raise InstanceError("instance request must stay on loopback")
    payload = {"text": text, "author_discord_user_id": author, "source": "imessage", "origin_id": guid}
    if channel is not None:
        payload["channel_id"] = channel
    body = json.dumps(payload)
    request = urllib.request.Request(f"{base}/api/agents/{agent}/turn/deliver", data=body.encode(), method="POST",
                                     headers={"Content-Type": "application/json"})
    try:
        with identity._transport(deadline) as opener, opener.open(  # noqa: SLF001
                request, timeout=max(0.1, min(5, deadline - time.monotonic()))) as response:
            value = json.loads(response.read(65537))
    except urllib.error.HTTPError as error:
        with error:
            if error.code == 409:
                payload = error.read(4097)
                try:
                    value = json.loads(payload)
                except ValueError:
                    value = None
                if (len(payload) <= 4096
                        and (payload.decode(errors="replace").strip() == STARTUP_CONFLICT
                             or isinstance(value, dict) and STARTUP_CONFLICT in (value.get("error"), value.get("detail")))):
                    raise StartingRuntime(STARTUP_CONFLICT) from None
        raise InstanceError(f"turn deliver HTTP {error.code}") from None
    except (urllib.error.URLError, OSError, ValueError):
        raise InstanceError("turn deliver unavailable") from None
    if not isinstance(value, dict) or value.get("ok") is not True or value.get("delivery") not in ("started", "queued", "injected"):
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


def channel_mailbox(detail, channel):
    boxes = detail.get("mailboxes") if isinstance(detail, dict) else None
    if not isinstance(boxes, list) or not all(isinstance(box, dict) for box in boxes):
        raise InstanceError("mailbox status unavailable")
    targets = [box for box in boxes if box.get("provider") == "antigravity" and str(box.get("channel_id")) == str(channel)]
    if len(targets) > 1:
        raise InstanceError("ambiguous mailbox")
    return targets[0] if targets else None


def mailbox_idle(box):
    return (box.get("has_cancel_token") is False and box.get("queue_depth") == 0
            and box.get("queue_holds_input") is False and box.get("agent_turn_status") == "idle")


def mailbox_busy(detail, channel):
    box = channel_mailbox(detail, channel)
    return box is not None and not mailbox_idle(box)


def preflight_reason(health_url, channel, deadline, *, acp, local, clock, sleep):
    while True:
        try:
            detail = local(health_url, deadline)
            if mailbox_busy(detail, channel):
                reason = "channel_busy"
            elif not acp or acp_writer_ready(detail, channel):
                return None
            else:
                reason = "acp_writer_unready"
        except InstanceError:
            reason = "mailbox_unreadable"
        remaining = deadline - clock()
        if not acp or remaining <= 0:
            return reason
        sleep(min(1, remaining))


def wait_starting(send, args, deadline, *, clock, sleep):
    while True:
        if clock() >= deadline:
            raise StartingRuntime(STARTUP_CONFLICT)
        try:
            return send(*args, deadline)
        except StartingRuntime:
            remaining = deadline - clock()
            if remaining <= 0:
                raise
            sleep(min(1, remaining))


def observe(turn, client, channel, bot, health_url, root, *, last, deadline, local, clock, sleep, poll):
    while True:
        now = clock()
        for row in client.channel_messages(channel, turn.after or turn.input_id):
            if str(row.get("author", {}).get("id")) == bot:
                turn.observe(row, now)
        try:
            detail = local(health_url, deadline)
            busy = mailbox_busy(detail, channel) or isinstance(turn, judge.RestartTurn) and channel_mailbox(detail, channel) is None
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


def observe_stop(turn, client, manifest, health_url, deadline, *, local, clock, sleep, poll):
    channel, bot = manifest["profile"]["channels"][0], manifest["profile"]["bots"]["antigravity"]
    while clock() < deadline:
        polled_at = clock()
        rows = client.channel_messages(channel, turn.after)
        if len(rows) >= 100:
            raise InstanceError("stop observation truncated")
        authored = [row for row in rows if str(row.get("author", {}).get("id")) == bot]
        for row in authored:
            content = row.get("content") or ""
            if any(line.startswith((turn.footer_prefix, "-# ✅", "-# 완료")) for line in content.splitlines()):
                turn.done_at = polled_at
            if (turn.command_id is not None and content != STOPPING_RESPONSE
                    and str((row.get("message_reference") or {}).get("message_id")) == turn.command_id):
                turn.rejected = True
        turn.failed_footer = None
        if turn.command_id and not turn.consumed:
            try:
                ids = read_json(Path(manifest["root"]) / "runtime/last_message/antigravity" / f"{channel}.consumed.json")
                turn.consumed = isinstance(ids, list) and any(type(item) is int and str(item) == turn.command_id for item in ids)
            except InstanceError:
                pass
        try:
            box = channel_mailbox(local(health_url, deadline), channel)
        except InstanceError:
            box = None
        turn.idle_at = clock() if box is not None and mailbox_idle(box) and turn.command_id is not None else None
        current = agy_acp_evidence.turn_state(manifest, int(turn.input_id), turn.proof)
        ready = turn.command_id is None and current is not None and agy_acp_evidence.pending(manifest, current[1])
        if current is not None:
            state, turn.proof = current
            try:
                log, session, turn.phase = agy_acp_evidence.cancel_evidence(manifest, turn.proof)
                if turn.log_id is not None and turn.log_id != log:
                    raise InstanceError("ACP cancel relay changed")
                turn.log_id, turn.session = log, session
            except FileNotFoundError:
                turn.phase = "pending"
            turn.acp = agy_acp_evidence.delivery_terminal(state)
            turn.settled = state["ended"] == "Complete"
            receipt = state.get("footer") or {}
            if str(receipt.get("bot")) == bot:
                for row in authored:
                    if (row["id"] == str(receipt.get("message"))
                            and (row.get("content") or "").splitlines()[:1] == ["-# Antigravity 실행 실패"]):
                        turn.failed_footer = row["id"]
        if current is not None:
            turn.identity = {"user_message_id": turn.input_id, "turn_nonce": turn.proof["nonce"]}
        if turn.done_at is not None or turn.phase == "other_terminal" or isinstance(turn.acp, dict) or turn.rejected:
            return
        if turn.command_id is None:
            if turn.phase in ("cancelling", "cancelled") or turn.acp is not None:
                return
            if (ready and box is not None and box.get("has_cancel_token") is True
                    and str(box.get("active_user_message_id")) == turn.input_id
                    and turn.phase == "writable" and clock() < deadline):
                turn.attempted = True
                turn.command_id = client.send_announce(channel, "!stop")
        now = clock()
        if now >= deadline:
            break
        turn.observed_until = polled_at
        if current is None or not turn.confirmed():
            turn.quiet_since = None
        elif turn.quiet_since is None:
            turn.quiet_since = now
        if turn.terminal():
            return
        sleep(min(poll, max(0, deadline - clock())))
    turn.timed_out = True


def restart_active(turn, admitted, backing, health_url, deadline, *, local, clock, sleep, poll):
    manifest, before = admitted.manifest, admitted.run
    channel = manifest["profile"]["channels"][0]
    steer, restart, readmit = backing
    log_id = None
    while clock() < deadline:
        current = agy_acp_evidence.turn_state(manifest, int(turn.input_id), turn.proof)
        if current is not None:
            _, turn.proof = current
            if not agy_acp_evidence.pending(manifest, turn.proof):
                return
            box = channel_mailbox(local(health_url, deadline), channel)
            active = (box is not None and box.get("has_cancel_token") is True
                      and str(box.get("active_user_message_id")) == turn.input_id)
            if active:
                try:
                    log, _, phase = agy_acp_evidence.cancel_evidence(manifest, turn.proof)
                except FileNotFoundError:
                    phase = "pending"
                if phase == "writable" and clock() < deadline:
                    if turn.steering is None:
                        turn.steering = steer()
                        if turn.steering == turn.input_id:
                            raise InstanceError("steering collided with original input")
                    log_id, written = agy_acp_evidence.steering_prefix(manifest, turn.proof, int(turn.steering))
                    if log_id != log:
                        raise InstanceError("steering relay changed")
                    if written:
                        turn.steered = True
                        break
        sleep(min(poll, max(0, deadline - clock())))
    if not turn.steered or clock() >= deadline or not agy_acp_evidence.pending(manifest, turn.proof):
        return
    restart({"root": manifest["root"], "nonce": before["nonce"], "pid": before["pid"],
             "action": "agy-acp-restart", "turn": turn.proof})
    run_path = Path(manifest["root"]) / "runtime/instance-run.json"
    while clock() < deadline:
        try:
            receipt = read_json(run_path)
            if receipt.get("restarted_from") == before["pid"]:
                after = readmit(deadline)
                if (after.manifest != manifest or after.run["pid"] == before["pid"]
                        or after.run["restarted_from"] != before["pid"]
                        or after.run["restart_custody"] != turn.proof
                        or after.run["nonce"] != before["nonce"] or after.run["binary_sha256"] != before["binary_sha256"]):
                    raise ValueError("restarted instance differs from admitted turn")
                turn.restarted = {"from": before["pid"], "to": after.run["pid"], "relay_id": log_id}
                return
        except InstanceError:
            pass
        sleep(min(poll, max(0, deadline - clock())))


def verify_restart(turn, manifest, client):
    channel, bot = manifest["profile"]["channels"][0], manifest["profile"]["bots"]["antigravity"]
    current = agy_acp_evidence.turn_state(manifest, int(turn.input_id), turn.proof)
    if current is None or not isinstance(agy_acp_evidence.delivery_terminal(current[0]), dict):
        return False
    state, _ = current
    log, written = agy_acp_evidence.steering_prefix(manifest, turn.proof, int(turn.steering))
    if not written or log != turn.restarted["relay_id"] or state["recorded"].get("steered") != [int(turn.steering)]:
        return False
    if agy_acp_evidence.delivery_state(manifest["root"], int(channel), int(turn.steering)) is not None:
        return False
    if any(card["pending"] is not None for card in state["live"]["cards"]) or state["footer"] is None:
        return False
    body_ids, owned = acp_receipt_ids(state, bot)
    rows = client.channel_messages(channel, turn.after)
    posted = [row for row in rows if row.get("author", {}).get("id") == bot]
    responses = [row["id"] for row in posted if turn.expected in (row.get("content") or "")]
    footer = str(state["footer"]["message"])
    completed = any(row["id"] == footer and any(
        line.startswith((turn.footer_prefix, "-# ✅")) for line in (row.get("content") or "").splitlines())
                    for row in posted)
    return (len(rows) < 100 and owned is not None and len(responses) == 1 and responses[0] in body_ids and completed
            and len(posted) == len(owned) and {row["id"] for row in posted} == owned)


def run_e65(admitted, client, spec, *, local=local_json, clock=time.monotonic, sleep=time.sleep, run_id=None,
            acp=None, budget_until=None, send=None, wall=time.time, restart=None, readmit=None):
    """`acp` ({"agent", "author"}) routes inputs through `/turn/deliver`; `budget_until` stops new inputs at that clock."""
    manifest = admitted.manifest
    channel, bot = manifest["profile"]["channels"][0], manifest["profile"]["bots"]["antigravity"]
    base, root = manifest["api"]["self_url"], manifest["root"]
    health_url = f"{base}/api/health/detail"
    if send is None:
        send = partial(deliver, channel=channel)
    run_id = run_id or uuid.uuid4().hex[:12]
    steps = [step for step in spec["turns"] if step["name"] in step_names(spec["id"], acp is not None)]
    result = {"scenario": spec["id"], "run_id": run_id, "instance_id": manifest["instance_id"],
              "nonce": admitted.run["nonce"], "head": manifest["head"],
              "binary_sha256": admitted.run["binary_sha256"], "transmissions": 0, "inputs": {}}
    owns_restart = "restart_resume" in [step["name"] for step in steps]
    if owns_restart and (restart is None or readmit is None or "restarted_from" in admitted.run
                         or type(admitted.run.get("pid")) is not int or admitted.run["pid"] <= 1):
        return {**result, "status": "UNEVALUABLE(precondition)", "reasons": {"preflight": ["restart_control_missing"]}}
    preflight_until = clock() + spec["preflight_s"]
    if budget_until is not None:
        preflight_until = min(preflight_until, budget_until)
    reason = preflight_reason(health_url, channel, preflight_until, acp=acp is not None,
                              local=local, clock=clock, sleep=sleep)
    if reason is not None:
        return {**result, "status": "UNEVALUABLE(precondition)", "reasons": {"preflight": [reason]}}
    if owns_restart:
        result.update(stop_command=None, input_while_busy=None, restart_resume=None)
    turns = []
    for index, step in enumerate(steps):
        if turns and not turns[-1][1].terminal():
            break
        if budget_until is not None and clock() >= budget_until:
            result.setdefault("reasons", {}).setdefault("scenario", []).append("budget_exhausted")
            break
        is_stop = step["kind"] == "stop_command"
        is_restart = step["kind"] == "restart_resume"
        expected = (judge.long_lines(run_id) if step["kind"] == "long"
                    else None if is_stop else step["marker"].format(run=run_id))
        text, guid, after_id = step["prompt"].format(run=run_id), None, None
        result["transmissions"] += 1
        turn, failure = None, None
        try:
            if acp is None:
                input_id = client.send_announce(channel, text)
            else:
                guid, after_id = f"agy-e2e-{run_id}-{step['name']}", snowflake_at(wall())
                args = (base, acp["agent"], text, acp["author"], guid)
                response = (wait_starting(send, args, preflight_until, clock=clock, sleep=sleep) if index == 0
                            else send(*args, clock() + spec["preflight_s"]))
                input_id = turn_message(response, channel)
            result["inputs"][step["name"]] = input_id
            last = step["name"] in ("T2", "restart_resume") or index == len(steps) - 1
            turn_type = judge.StopTurn if is_stop else judge.RestartTurn if is_restart else judge.Turn
            turn = turn_type(step["kind"], expected, input_id, spec["footer_prefix"], guid=guid, after=after_id)
            deadline = clock() + step["timeout_s"] + (judge.LATE_WINDOW_S if last else 0)
            if (is_stop or is_restart) and budget_until is not None:
                deadline = min(deadline, budget_until)
            if is_stop:
                observe_stop(turn, client, manifest, health_url, deadline,
                             local=local, clock=clock, sleep=sleep, poll=spec["poll_s"])
            else:
                if is_restart:
                    def steer():
                        result["transmissions"] += 1
                        response = send(base, acp["agent"], step["steering"].format(run=run_id),
                                        acp["author"], f"{guid}-steer", deadline)
                        return turn_message(response, channel)
                    restart_active(turn, admitted, (steer, restart, readmit), health_url, deadline,
                                   local=local, clock=clock, sleep=sleep, poll=spec["poll_s"])
                if not is_restart or turn.restarted:
                    observe(turn, client, channel, bot, health_url, root, last=last, deadline=deadline,
                            local=local, clock=clock, sleep=sleep, poll=spec["poll_s"])
                    if is_restart and turn.terminal():
                        turn.verified_posts = verify_restart(turn, manifest, client)
        except StartingRuntime:
            failure = "startup_runtime_unavailable"
            result.setdefault("reasons", {}).setdefault(step["name"], []).append(failure)
        except (InstanceError, OSError, ValueError, KeyError, TypeError, AttributeError):
            failure = "observation_failed" if turn is not None else "send_unconfirmed"
            result.setdefault("reasons", {}).setdefault(step["name"], []).append(failure)
        if isinstance(turn, judge.StopTurn):
            result["transmissions"] += int(turn.attempted)
            result["stop_command"] = {"observed": turn.terminal(), "message_id": turn.command_id, "consumed": turn.consumed,
                                      "turn": turn.proof, "relay_id": turn.log_id,
                                      "cancel_phase": turn.phase, "terminal": "Failed" if turn.acp == "Failed" else None,
                                      "mailbox_idle": turn.idle_at is not None, "failed_footer": turn.failed_footer,
                                      "rejected": turn.rejected}
        if isinstance(turn, judge.RestartTurn):
            result["input_while_busy"] = {"observed": turn.steered, "message_id": turn.steering, "turn": turn.proof}
            result["restart_resume"] = {"observed": turn.terminal() and turn.verified_posts, "receipt": turn.restarted,
                                        "duplicate_posts": 0 if turn.verified_posts else None}
        if turn is not None:
            turns.append((step["name"], turn))
            result.setdefault("bodies", {})[step["name"]] = sorted(turn.bodies, key=int)
        if failure is not None or isinstance(turn, judge.RestartTurn) and not turn.verified_posts:
            break
    try:
        after = local(base + "/api/health", clock() + spec["judge_s"])["test_instance"]["nonce"]
    except (InstanceError, KeyError, TypeError):
        after = None
    outcome = judge.verdict(turns, admitted.run["nonce"], after)
    for name, items in (result.pop("reasons", None) or {}).items():
        outcome["status"] = "FAIL"
        outcome["reasons"].setdefault(name, []).extend(items)
    if len(turns) != len(steps):
        outcome["status"] = "FAIL"
        outcome["reasons"].setdefault("scenario", []).append("sequence_stopped_before_" + steps[len(turns)]["name"])
    return {**result, **outcome}


def execute(base, instance_id, spec, *, identity_request=None, rest_factory=None, profiles=("agy-headless",),
            **options):
    """Admit the instance Driver first; any refusal before the first send is input 0."""
    names = step_names(spec["id"], "agy-acp" in profiles)
    deadline = (time.monotonic() + spec["admission_s"] + spec["judge_s"]
                + sum(step["timeout_s"] for step in spec["turns"] if step["name"] in names))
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
    if "restart" in options:
        options["readmit"] = lambda end: admit(base, instance_id, end, request=identity_request)
    try:
        return run_e65(admitted, client, spec, **options)
    except (InstanceError, OSError, ValueError, KeyError, TypeError):
        return {"scenario": spec["id"], "status": "FAIL", "reasons": {"scenario": ["observation_failed"]},
                "instance_id": instance_id}
