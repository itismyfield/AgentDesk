import json
import uuid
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
    if (state["version"] != 4 or not isinstance(key, dict) or not isinstance(key["nonce"], str)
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


def inflight_marker(manifest):
    root = Path(manifest["root"])
    channel = manifest["profile"]["channels"][0]
    try:
        return document(root / "runtime" / "discord_inflight" / "antigravity" / f"{channel}.json")
    except FileNotFoundError:
        return None


def pending(manifest, proof, *, after_stop=False):
    try:
        observed = turn_state(manifest, proof["id"], proof)
        if observed is None or observed[0]["ended"] is not None or "recorded" in observed[0]:
            return False
        if not after_stop:
            return True
        row = inflight_marker(manifest)
        return (row is not None and row["agy_recorded_output"] is True and row["version"] == 9
                and row["restart_mode"] == "drain_restart" and row["provider"] == "antigravity"
                and str(row["channel_id"]) == manifest["profile"]["channels"][0] and row["user_msg_id"] == proof["id"]
                and str(nonce(row["turn_nonce"])) == proof["nonce"]
                and str(nonce(row["hosted_execution_nonce"])) == proof["execution"])
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False


def steering_prefix(manifest, proof, message):
    root = Path(manifest["root"])
    channel = int(manifest["profile"]["channels"][0])
    execution = nonce(proof["execution"])
    relay = root / "ar" / execution.hex / "relay"
    header, position, frontier = relay_header(relay, execution, destination=channel)
    end = frontier["end"]
    if end > 64 << 20:
        raise InstanceError("ACP fixture relay observation is too large")
    input_body = {"kind": "steering_prompt", "destination": channel,
                  "id": proof["id"], "nonce": proof["nonce"], "message": message}
    key = f"steering-prompt:{proof['nonce']}:{message}"
    member = f"discord:{channel}:{message}"
    intents, accepted, writes = {}, set(), []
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
    return str(uuid.UUID(header["log_id"])), bool(writes)
