import json
import uuid
from base64 import b64decode
from pathlib import Path

from ..agy_acp_rollback import document, nonce, number, regular, relay_header, unique_object
from .files import InstanceError
from .profile import AGY_ACP_PROFILE


def delivery_state(root, channel, original):
    if not number(channel) or not number(original):
        raise InstanceError("recorded ACP fixture identity differs")
    path = Path(root) / "o_store" / str(channel) / "agy-delivery" / f"{original}.json"
    try:
        state = document(path)
    except FileNotFoundError:
        return None
    key = state["key"]
    if (state["version"] != 5 or not isinstance(key, dict) or not isinstance(key["nonce"], str)
            or not number(key["destination"]) or key["destination"] != channel
            or not number(key["id"]) or key["id"] != original):
        raise InstanceError("recorded ACP O turn custody differs")
    nonce(key["nonce"])
    return state


def delivery_terminal(state):
    recorded = state.get("recorded", {})
    if not isinstance(recorded, dict):
        raise InstanceError("recorded ACP terminal evidence is invalid")
    terminal = recorded.get("terminal")
    if terminal == "Failed":
        return terminal
    if state["ended"] != "Complete":
        return None
    if not isinstance(terminal, dict) or set(terminal) != {"Done"}:
        raise InstanceError("recorded ACP completion lacks terminal evidence")
    done = terminal["Done"]
    if (not isinstance(done, dict) or not isinstance(done.get("conversation"), str)
            or not isinstance(done.get("body"), str) or not done["body"].strip()):
        raise InstanceError("recorded ACP completion lacks body evidence")
    nonce(done["conversation"])
    return done


def turn_state(manifest, original, proof=None):
    profile = manifest["profile"]
    if profile["name"] != AGY_ACP_PROFILE:
        raise InstanceError("recorded ACP fixture identity differs")
    state = delivery_state(manifest["root"], int(profile["channels"][0]), original)
    if state is None:
        return None
    actual = {"id": original, "nonce": str(nonce(state["key"]["nonce"])),
              "execution": str(nonce(state["live"]["execution_nonce"]))}
    if proof is not None and proof != actual:
        raise InstanceError("recorded ACP O turn custody differs")
    return state, actual


def pending(manifest, proof, *, after_stop=False):
    try:
        observed = turn_state(manifest, proof["id"], proof)
        if observed is None or observed[0]["ended"] is not None or "recorded" in observed[0]:
            return False
        if not after_stop:
            return True
        execution = nonce(proof["execution"])
        relay = Path(manifest["root"]) / "ar" / execution.hex / "relay"
        relay_header(relay, execution, destination=int(manifest["profile"]["channels"][0]))
        return isinstance(observed[0]["live"]["cards"], list)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False


def _relay_records(relay, position, frontier):
    end = frontier["end"]
    if end > 64 << 20:
        raise InstanceError("ACP fixture relay observation is too large")
    with regular(relay / "relay.log") as source:
        source.seek(position)
        while position < end:
            start = position
            length = source.read(8)
            size = int.from_bytes(length, "big")
            position += 8 + size + 32
            if len(length) != 8 or not 0 < size or position > end:
                raise InstanceError("recorded ACP relay frame size differs")
            row = json.loads(source.read(size), object_pairs_hook=unique_object)
            digest = source.read(32)
            if len(digest) != 32 or (position == end and digest != bytes(frontier["digest"])):
                raise InstanceError("recorded ACP relay frame is not at its durable frontier")
            yield start, row


def _relay_prefix(manifest, proof, channel):
    execution = nonce(proof["execution"])
    relay = Path(manifest["root"]) / "ar" / execution.hex / "relay"
    header, position, frontier = relay_header(relay, execution, destination=channel)
    return str(uuid.UUID(header["log_id"])), _relay_records(relay, position, frontier), frontier["end"]


def _rpc_frame(row):
    raw = b64decode(row["raw_b64"], validate=True)
    return json.loads(raw, object_pairs_hook=unique_object)


def cancel_evidence(manifest, proof, *, after=None):
    channel = int(manifest["profile"]["channels"][0])
    turn = str(nonce(proof["nonce"]))
    log, frames, frontier_end = _relay_prefix(manifest, proof, channel)
    key = f"foreground-prompt:{turn}"
    prompt = {"kind": "foreground_prompt", "destination": channel, "id": proof["id"], "nonce": turn}
    prompt_intent = cancel_intent = prompt_start = cancel_start = rpc_id = session = response = None
    prompt_written = cancel_written = None
    exited = signalled = sealed = False
    for start, row in frames:
        kind = row["kind"]
        if kind == "intent":
            body = row["body"]
            if isinstance(body, dict) and {k: v for k, v in body.items() if k != "system_hash"} == prompt:
                if prompt_intent is not None or not number(row["epoch"]):
                    raise InstanceError("recorded ACP stop prompt intent differs")
                prompt_intent = (start, row["epoch"])
            elif rpc_id is not None and body == {"kind": "recorded_cancel", "prompt": rpc_id}:
                if cancel_intent is not None or not number(row["epoch"]):
                    raise InstanceError("recorded ACP stop cancel intent differs")
                cancel_intent = (start, row["epoch"])
        elif kind == "accepted":
            action = row["action"]
            if action["key"] not in (key, f"cancel:{key}"):
                continue
            frame = _rpc_frame(action)
            cause = (action["cause"], row["epoch"])
            if (action["members"] != [] or not isinstance(frame, dict)
                    or frame.get("jsonrpc") != "2.0"):
                raise InstanceError("recorded ACP stop action differs")
            if action["key"] == key:
                if (prompt_start is not None or cause != prompt_intent or action["direction"] != "Request"
                        or frame.get("method") != "session/prompt" or not number(frame.get("id"))
                        or frame["id"] != action["rpc_id"]):
                    raise InstanceError("recorded ACP stop prompt differs")
                prompt_start, rpc_id, session = start, frame["id"], frame["params"]["sessionId"]
                nonce(session)
            else:
                if (cancel_start is not None or cause != cancel_intent or action["direction"] != "Notification"
                        or action["rpc_id"] is not None or frame.get("method") != "session/cancel" or "id" in frame
                        or frame["params"] != {"sessionId": session} or response is not None or exited or sealed):
                    raise InstanceError("recorded ACP stop cancel differs")
                cancel_start = start
        elif kind == "write_result" and row["accepted_start"] in (prompt_start, cancel_start):
            if type(row["complete"]) is not bool:
                raise InstanceError("recorded ACP stop write result differs")
            if row["accepted_start"] == prompt_start and prompt_written is None:
                prompt_written = row["complete"]
            elif row["accepted_start"] == cancel_start and cancel_written is None:
                cancel_written = row["complete"]
            else:
                raise InstanceError("recorded ACP stop write result is duplicated")
        elif kind == "inbound" and rpc_id is not None:
            try:
                frame = _rpc_frame(row)
            except (ValueError, UnicodeError):
                continue
            if (isinstance(frame, dict) and number(frame.get("id")) and frame["id"] == rpc_id
                    and "method" not in frame and frame.get("jsonrpc") == "2.0"):
                if response is not None:
                    raise InstanceError("recorded ACP stop response is duplicated")
                result = frame.get("result")
                response = ("cancelled" if "error" not in frame and isinstance(result, dict)
                            and result.get("stopReason") == "cancelled" and cancel_start is not None else "other")
        elif kind == "exit":
            exited, signalled = True, row["code"] is None and row["signal"] in (15, 9)
        elif kind == "seal":
            sealed = True
    if after is not None and ((cancel_intent is not None and cancel_intent[0] < after)
                              or (cancel_start is not None and cancel_start < after)):
        phase = "other_terminal"
    elif prompt_written is True and cancel_written is True and (
            response == "cancelled" or (response is None and signalled and sealed)):
        phase = "cancelled"
    elif response == "other" or prompt_written is False or cancel_written is False or sealed:
        phase = "other_terminal"
    elif cancel_intent is not None or exited or response is not None:
        phase = "cancelling"
    else:
        phase = "writable" if prompt_written is True else "pending"
    return log, str(nonce(session)) if session is not None else None, phase, frontier_end


def steering_prefix(manifest, proof, message):
    channel = int(manifest["profile"]["channels"][0])
    log, frames, _ = _relay_prefix(manifest, proof, channel)
    input_body = {"kind": "steering_prompt", "destination": channel,
                  "id": proof["id"], "nonce": proof["nonce"], "message": message}
    key = f"steering-prompt:{proof['nonce']}:{message}"
    member = f"discord:{channel}:{message}"
    intents, accepted, writes = {}, set(), []
    for start, row in frames:
        kind = row["kind"]
        if kind == "intent" and row["body"] == input_body:
            intents[start] = row["epoch"]
        elif kind == "accepted" and row["action"]["key"] == key:
            action = row["action"]
            if (action["members"] != [member] or action["cause"] not in intents
                    or not number(row["epoch"]) or intents[action["cause"]] != row["epoch"]):
                raise InstanceError("recorded ACP steering action differs from its original input")
            accepted.add(start)
        elif kind == "write_result" and row["accepted_start"] in accepted and row["complete"] is True:
            writes.append(row["accepted_start"])
    if len(writes) > 1:
        raise InstanceError("recorded ACP steering was sent more than once")
    return log, bool(writes)
