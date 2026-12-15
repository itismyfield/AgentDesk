import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import uuid


def metadata(path):
    try:
        return path.lstat()
    except FileNotFoundError:
        return None


def directory(path):
    attributes = metadata(path)
    if attributes is None:
        return False
    if not stat.S_ISDIR(attributes.st_mode):
        raise ValueError("recorded ACP evidence directory is not a directory")
    return True


def children(path):
    return path.iterdir() if directory(path) else ()


def number(value, maximum=2**64 - 1):
    return type(value) is int and 0 < value <= maximum


def file_id(value):
    return value.isascii() and value.isdecimal() and not value.startswith("0") and len(value) <= 20


def nonce(value):
    result = uuid.UUID(value)
    if not result.int:
        raise ValueError("recorded ACP nonce is empty")
    return result


def regular(path):
    source = os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb")
    attributes = os.fstat(source.fileno())
    if not stat.S_ISREG(attributes.st_mode) or attributes.st_uid != os.geteuid():
        source.close()
        raise ValueError("recorded ACP evidence is not an owned file")
    return source


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("recorded ACP evidence has duplicate fields")
        result[key] = value
    return result


def document(path, limit=16 << 20):
    with regular(path) as source:
        raw = source.read(limit + 1)
    if len(raw) > limit:
        raise ValueError("recorded ACP evidence exceeds its bound")
    value = json.loads(raw, object_pairs_hook=unique_object)
    if not isinstance(value, dict):
        raise ValueError("recorded ACP evidence is not an object")
    return value


def relay_header(path, execution, destination=None):
    frontier = document(path / "durable-end", 4096)
    with regular(path / "relay.log") as source:
        frame = source.read(8)
        size = int.from_bytes(frame, "big")
        end = 8 + size + 32
        if (len(frame) != 8 or not 0 < size <= 65536 or not number(frontier["end"])
                or not end <= frontier["end"] <= os.fstat(source.fileno()).st_size):
            raise ValueError("recorded ACP relay header is not durable")
        value = json.loads(source.read(size), object_pairs_hook=unique_object)
        digest = source.read(32)
    if (value["kind"] != "header" or len(digest) != 32
            or not isinstance(frontier["digest"], list) or len(frontier["digest"]) != 32
            or any(type(byte) is not int or not 0 <= byte <= 255 for byte in frontier["digest"])
            or (end == frontier["end"] and digest != bytes(frontier["digest"]))):
        raise ValueError("recorded ACP relay header/frontier is invalid")
    header = value["header"]
    if (nonce(header["log_id"]) != nonce(frontier["log_id"])
            or nonce(header["execution_nonce"]) != execution or not number(header["destination"])
            or (destination is not None and header["destination"] != destination)
            or not isinstance(header["config_id"], str) or not header["config_id"]):
        raise ValueError("recorded ACP relay header identity differs")
    versions = tuple(header[key] for key in ("wire_version", "log_version", "procedure_version"))
    if not all(number(version, 65535) for version in versions):
        raise ValueError("recorded ACP relay versions are not attested")
    return header, end, frontier


def relay_is_listening(path):
    attributes = metadata(path)
    if attributes is None:
        return None
    if not stat.S_ISSOCK(attributes.st_mode) or attributes.st_uid != os.geteuid():
        raise ValueError("recorded ACP relay endpoint is not an owned socket")
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    cwd = os.open(".", flags)
    try:
        parent = os.open(path.parent, flags)
        try:
            os.fchdir(parent)
            endpoint = Path(path.name)
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
                probe.settimeout(0.25)
                if metadata(endpoint) != attributes:
                    raise ValueError("recorded ACP relay endpoint changed")
                try:
                    probe.connect(path.name)
                except ConnectionRefusedError:
                    if metadata(endpoint) != attributes:
                        raise ValueError("recorded ACP relay endpoint changed")
                    return False
        finally:
            try:
                os.fchdir(cwd)
            finally:
                os.close(parent)
    finally:
        os.close(cwd)
    return True


def inflight_versions(root, live):
    versions = set()
    runtime = root / "runtime"
    inflight = runtime / "discord_inflight"
    if not directory(runtime) or not directory(inflight):
        return versions
    for path in children(inflight / "antigravity"):
        if path.suffix != ".json":
            continue
        row = document(path)
        recorded = row.get("agy_recorded_output", False)
        if recorded is False:
            continue
        if (recorded is not True or row["provider"] != "antigravity"
                or not file_id(path.stem) or str(row["channel_id"]) != path.stem
                or not number(row["version"])):
            raise ValueError("recorded ACP marker identity or version differs")
        nonce(row["turn_nonce"])
        live.add(nonce(row["hosted_execution_nonce"]))
        versions.add(row["version"])
    return versions


def journal_versions(root, live):
    versions = set()
    for channel in children(root / "o_store"):
        if not file_id(channel.name):
            continue
        if not stat.S_ISDIR(channel.lstat().st_mode):
            raise ValueError("recorded ACP destination is not a directory")
        for path in children(channel / "agy-delivery"):
            if path.suffix != ".json":
                continue
            row = document(path)
            key, version, stage = row["key"], row["version"], row["ended"]
            if (not number(version) or str(key["id"]) != path.stem
                    or str(key["destination"]) != channel.name):
                raise ValueError("recorded ACP O journal identity or version differs")
            nonce(key["nonce"])
            custody = row.get("live")
            if custody is None and version not in (1, 2, 3):
                raise ValueError("recorded ACP execution custody is missing")
            execution = nonce(custody["execution_nonce"]) if custody is not None else None
            if stage == "Complete":
                footer = row["footer"]
                if ((version >= 3 and not isinstance(row.get("recorded"), dict))
                        or not number(footer["message"]) or not number(footer["bot"])
                        or row["attempt"] is not None):
                    raise ValueError("recorded ACP completion evidence is invalid")
                if custody is None or all(card["pending"] is None for card in custody["cards"]):
                    continue
            elif stage not in (None, "Footer", "Inflight", "Release", "Queue"):
                raise ValueError("recorded ACP O journal stage is unknown")
            if execution is not None:
                live.add(execution)
            versions.add(version)
    return versions


def relay_formats(root, live):
    formats = set()
    for base in children(root / "ar"):
        execution = nonce(base.name)
        if not stat.S_ISDIR(base.lstat().st_mode):
            raise ValueError("recorded ACP relay root is not a directory")
        path = base / "relay"
        if not directory(path):
            if execution in live:
                raise ValueError("recorded ACP launch evidence is incomplete")
            continue
        active = relay_is_listening(path / "control.sock")
        if active is not False or execution in live:
            header, _, _ = relay_header(path, execution)
            formats.add(tuple(header[key] for key in ("wire_version", "log_version", "procedure_version")))
    return formats


def reader(binary):
    process = subprocess.run([binary, "build-info"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                             check=True, timeout=30)
    data = json.loads(process.stdout, object_pairs_hook=unique_object)
    if type(data["schema"]) is not int or data["schema"] != 1:
        raise ValueError("rollback target build-info schema is unknown")
    return data.get("agy_acp_recorded_reader", {})


def incompatible(root, binary):
    if not root.is_absolute() or not stat.S_ISDIR(root.lstat().st_mode):
        raise ValueError("recorded ACP runtime root is not a directory")
    live = set()
    markers = inflight_versions(root, live)
    journals = journal_versions(root, live)
    relays = relay_formats(root, live)
    if not any((relays, journals, markers)):
        return None
    accepts = reader(binary)
    if (live or relays) and accepts.get("steering") is not True:
        return "rollback target cannot recover recorded ACP steering custody"
    for key, need in (("relay_formats", relays), ("journal_versions", journals), ("marker_versions", markers)):
        values = accepts.get(key, [])
        if not isinstance(values, list):
            raise ValueError("rollback target recorded ACP reader capability is invalid")
        if key == "relay_formats":
            if any(not isinstance(item, list) or len(item) != 3
                   or not all(number(version, 65535) for version in item) for item in values):
                raise ValueError("rollback target recorded ACP relay capability is invalid")
            versions = set(map(tuple, values))
        else:
            if not all(number(version) for version in values):
                raise ValueError("rollback target recorded ACP reader versions are invalid")
            versions = set(values)
        if not need.issubset(versions):
            return f"rollback target cannot read recorded ACP {key.replace('_', ' ')}"
    return None


def main(root, binary):
    try:
        reason = incompatible(Path(root), binary)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError):
        reason = "recorded ACP evidence or rollback target reader is unverified"
    if reason:
        print(reason)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
