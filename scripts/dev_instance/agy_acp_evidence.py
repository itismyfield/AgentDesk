import base64
import json
import os
import socket
import stat
import tempfile
import time
import uuid
from pathlib import Path

from ..agy_acp_rollback import document, nonce, number, regular, relay_header, unique_object
from .files import InstanceError, safe_absolute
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


def completed(manifest, proof):
    try:
        observed = turn_state(manifest, proof["id"], proof)
        return observed is not None and isinstance(delivery_terminal(observed[0]), dict)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False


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


def relay_records(relay, position, frontier):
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


def stopped_prompt(relay, start, frontier, key, conversation):
    active, foreground, exited, sealed = set(), None, False, False
    for _, record in relay_records(relay, start, frontier):
        if record["kind"] == "exit":
            exited = True
        elif record["kind"] == "seal":
            sealed = exited
        elif record["kind"] == "accepted":
            action = record["action"]
            if action["direction"] != "request":
                continue
            message = json.loads(base64.b64decode(action["raw_b64"], validate=True), object_pairs_hook=unique_object)
            if message.get("method") != "session/prompt" or not number(message.get("id")):
                continue
            identifier = message["id"]
            active.add(identifier)
            if action["key"].startswith("foreground-prompt:"):
                foreground = (action["key"], message["params"]["sessionId"], identifier)
        elif record["kind"] == "inbound":
            reply = json.loads(base64.b64decode(record["raw_b64"], validate=True), object_pairs_hook=unique_object)
            result, error = reply.get("result"), reply.get("error")
            exact = (isinstance(result, dict) and isinstance(result.get("stopReason"), str) and result["stopReason"]
                     and "error" not in reply or isinstance(error, dict) and type(error.get("code")) is int
                     and isinstance(error.get("message"), str) and "result" not in reply)
            if reply.get("jsonrpc") == "2.0" and number(reply.get("id")) and "method" not in reply and exact:
                active.discard(reply["id"])
    if active or foreground is None or foreground[:2] != (key, conversation):
        raise InstanceError("completed ACP prompt is not the exact idle foreground")
    return foreground[2], sealed


def relay_timeout(deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("ACP relay retirement deadline")
    return remaining


def relay_read(sock, amount, deadline):
    data = bytearray()
    while len(data) < amount:
        sock.settimeout(relay_timeout(deadline))
        fragment = sock.recv(amount - len(data))
        if not fragment:
            raise InstanceError("ACP relay closed before acknowledgement")
        data.extend(fragment)
    return data


def relay_rpc(sock, payload, deadline):
    data = json.dumps(payload, separators=(",", ":")).encode()
    sock.settimeout(relay_timeout(deadline))
    sock.sendall(len(data).to_bytes(4, "big") + data)
    length = int.from_bytes(relay_read(sock, 4, deadline), "big")
    if not 0 < length <= 65536:
        raise InstanceError("ACP relay acknowledgement is too large")
    return json.loads(relay_read(sock, length, deadline), object_pairs_hook=unique_object)


def retire_completed(manifest, proof, deadline):
    try:
        observed = turn_state(manifest, proof["id"], proof)
        terminal = delivery_terminal(observed[0]) if observed is not None else None
        if not isinstance(terminal, dict):
            return False
        root = safe_absolute(manifest["root"])
        if root.name != manifest["instance_id"] or root.parent.name != "instances" or root.parent.parent.name != "dev":
            return False
        execution = nonce(proof["execution"])
        relay = safe_absolute(root / "ar" / execution.hex / "relay")
        header, start, frontier = relay_header(relay, execution, destination=int(manifest["profile"]["channels"][0]))
        key = f"foreground-prompt:{proof['nonce']}"
        conversation = terminal["conversation"]
        identifier, sealed = stopped_prompt(relay, start, frontier, key, conversation)
        if sealed:
            return True
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as reader, socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as control:
            flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
            directory = os.open(relay, flags)
            try:
                relay_node = os.fstat(directory)
                socket_node = os.stat("control.sock", dir_fd=directory, follow_symlinks=False)
                if (not stat.S_ISDIR(relay_node.st_mode) or relay_node.st_uid != os.geteuid()
                        or stat.S_IMODE(relay_node.st_mode) != 0o700 or not stat.S_ISSOCK(socket_node.st_mode)
                        or socket_node.st_uid != os.geteuid() or stat.S_IMODE(socket_node.st_mode) != 0o600):
                    return False
                with tempfile.TemporaryDirectory(prefix="adk-ar-", dir="/tmp") as name:
                    private = Path(name)
                    alias = private / "r"
                    alias.symlink_to(relay, target_is_directory=True)
                    endpoint = alias / "control.sock"
                    private_node, alias_node = private.lstat(), alias.lstat()

                    def node(value):
                        return value.st_dev, value.st_ino, value.st_uid, value.st_mode

                    def same_endpoint():
                        return (node(private.lstat()) == node(private_node)
                                and node(alias.lstat()) == node(alias_node) and alias.readlink() == relay
                                and node(relay.lstat()) == node(relay_node)
                                and node(endpoint.lstat()) == node(socket_node)
                                and node(os.stat("control.sock", dir_fd=directory, follow_symlinks=False))
                                == node(socket_node))

                    if (not stat.S_ISDIR(private_node.st_mode) or stat.S_IMODE(private_node.st_mode) != 0o700
                            or private_node.st_uid != os.geteuid() or not stat.S_ISLNK(alias_node.st_mode)
                            or alias_node.st_uid != os.geteuid()):
                        return False
                    for channel in (reader, control):
                        channel.settimeout(relay_timeout(deadline))
                        if not same_endpoint():
                            return False
                        channel.connect(str(endpoint))
                        if not same_endpoint():
                            return False
            finally:
                os.close(directory)
            grant = relay_rpc(reader, {"op": "recover", "data": header}, deadline)
            if grant.get("result") != "attached":
                return False
            body = grant["data"]
            _, _, latest = relay_header(relay, execution, destination=header["destination"])
            if (body["barrier"]["log_id"] != header["log_id"] or latest["end"] != body["barrier"]["end"]
                    or latest["digest"] != body["digest"]
                    or stopped_prompt(relay, start, latest, key, conversation) != (identifier, False)):
                return False
            response = relay_rpc(control, {"op": "stop_prompt", "data": {
                "header": header, "epoch": body["epoch"], "key": key, "id": identifier, "force": True}}, deadline)
            if response != {"result": "cancelled", "data": True}:
                return False
            reader.settimeout(relay_timeout(deadline))
            if reader.recv(1):
                return False
        _, _, final = relay_header(relay, execution, destination=header["destination"])
        return stopped_prompt(relay, start, final, key, conversation) == (identifier, True)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False


def steering_prefix(manifest, proof, message):
    root = Path(manifest["root"])
    channel = int(manifest["profile"]["channels"][0])
    execution = nonce(proof["execution"])
    relay = root / "ar" / execution.hex / "relay"
    header, position, frontier = relay_header(relay, execution, destination=channel)
    input_body = {"kind": "steering_prompt", "destination": channel,
                  "id": proof["id"], "nonce": proof["nonce"], "message": message}
    key = f"steering-prompt:{proof['nonce']}:{message}"
    member = f"discord:{channel}:{message}"
    intents, accepted, writes = {}, set(), []
    for start, row in relay_records(relay, position, frontier):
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
