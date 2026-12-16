from contextlib import contextmanager
import fcntl
import json
import hashlib
import os
import signal
import sys
import time
from pathlib import Path
import re
import stat
import subprocess
import tempfile
from urllib.parse import quote

from . import down, keeper
from .lifecycle import CleanupPending
from .files import InstanceError, _open_dir, _socket_witnesses, safe_absolute
from .lease import open_candidate
from .manifest import MANIFEST_NAME, PG_PORTS, read_json, validate


def remaining(deadline):
    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise TimeoutError
    return seconds


@contextmanager
def _copy_budget(deadline):
    def expired(*_):
        raise TimeoutError
    previous = signal.signal(signal.SIGALRM, expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, remaining(deadline))
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def _live_target(root, nonce, deadline):
    candidate = open_candidate(root, root.name)
    try:
        try:
            fcntl.flock(candidate.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            witness = json.loads(os.pread(candidate.fd, 4097, 0))
            expected = candidate.witness()
            if any(witness.get(key) != expected[key] for key in ("schema_version", "device", "inode", "root", "instance_id")):
                raise InstanceError("state-copy lease identity differs from the instance")
        else:
            raise InstanceError("state-copy requires a live instance lease")
    finally:
        candidate.close()
    if witness["nonce"] != nonce:
        raise InstanceError("state-copy lease changed")
    record = keeper.request(root, witness["nonce"], "witness", timeout=remaining(deadline))
    pg = read_json(root / MANIFEST_NAME)["postgres"]
    port = pg["port"]
    database = "adktest_" + root.name.replace("-", "")
    data = str(root / "postgres/data")
    expected = dict(port=port, database=database, user=database, data_directory=data)
    if (type(port) is not int or port not in PG_PORTS or record.get("state") != "RUNNING"
            or record.get("purpose") != "measure" or record.get("root") != str(root) or record.get("nonce") != witness["nonce"]
            or any(record.get("postgres", {}).get(key) != value for key, value in expected.items())):
        raise InstanceError("state-copy requires the keeper-owned test PostgreSQL")
    if not any(child["kind"] == "postgres" and child["pid"] == record["postgres"]["peer_pid"]
               and child["exitcode"] is None for child in record["resources"]):
        raise InstanceError("missing PostgreSQL handle")
    socket_name = f".s.PGSQL.{port}"
    paths = [str(root / socket_name), str(root / "postgres/socket" / socket_name)]
    sockets = {path: tuple(record["sockets"][path]) for path in paths}
    if sockets[paths[0]] != sockets[paths[1]]:
        raise InstanceError("state-copy PostgreSQL socket alias differs from the keeper witness")
    _socket_witnesses(root, sockets)
    return dict(host=str(root), port=port, database=database, role=database), data, record


def _source_spec(path):
    source = read_json(safe_absolute(path))
    required = {"host", "port", "database", "role", "runtime", "local_instance",
                "provider", "channel", "generation", "sessions", "origins"}
    if type(source) is not dict or not required <= source.keys() <= required | {"passfile", "sslrootcert"}:
        raise InstanceError("invalid state-copy source fields")
    if (type(source["port"]) is not int or not 1 <= source["port"] <= 65535
            or any(not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_-]*", source[key]) for key in ("database", "role"))):
        raise InstanceError("invalid state-copy source port, database or role")
    if (not re.fullmatch("[a-z][a-z0-9_-]*", source["provider"])
            or type(source["generation"]) is not int or source["generation"] < 0
            or any(type(source[k]) is not list or not source[k] for k in ("sessions", "origins"))
            or any(not isinstance(item, str) or not item.strip() for item in
                   (source["channel"], source["local_instance"], *source["sessions"], *source["origins"]))):
        raise InstanceError("invalid scenario")
    host = source["host"]
    if host.startswith("/"):
        safe_absolute(host)
    elif not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.:-]*|::1", host):
        raise InstanceError("state-copy requires one explicit PostgreSQL host")
    elif host not in {"127.0.0.1", "::1", "localhost"} and "sslrootcert" not in source:
        raise InstanceError("remote PostgreSQL state-copy requires sslrootcert")
    for key in ("passfile", "sslrootcert"):
        if key in source:
            source[key] = str(safe_absolute(source[key]))
    source["runtime"] = safe_absolute(source["runtime"])
    return source


def _psql(connection, cwd, sql, *, deadline, read_only=False, data_dir=None):
    environment = {"PATH": os.defpath, "HOME": str(cwd), "LC_ALL": "C", "PGCLIENTENCODING": "UTF8",
                   "PGCONNECT_TIMEOUT": "5", "PGPASSFILE": connection.get("passfile", os.devnull),
                   "PGOPTIONS": "-c search_path=pg_catalog,public -c lock_timeout=5000"}
    if read_only:
        environment["PGOPTIONS"] += " -c default_transaction_read_only=on"
    if "sslrootcert" in connection:
        environment.update(PGSSLMODE="verify-full", PGSSLROOTCERT=connection["sslrootcert"])
    command = [connection.get("psql", "psql"), "-XqwAt", "-v", "ON_ERROR_STOP=1", "-h", connection["host"],
               "-p", str(connection["port"]), "-U", connection["role"], "-d", connection["database"]]
    if data_dir is not None:
        command += ["-v", f"data_dir={data_dir}", "-v", f"role={connection['role']}",
                    "-v", f"database={connection['database']}", "-v", f"port={connection['port']}"]
    try:
        return subprocess.run(command, input=sql, text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              cwd=cwd, env=environment, check=True, timeout=remaining(deadline)).stdout.splitlines()
    except (subprocess.TimeoutExpired, TimeoutError):
        raise TimeoutError from None
    except (subprocess.SubprocessError, OSError):
        side = "source" if read_only else "destination"
        raise InstanceError(f"state-copy PostgreSQL {side} command failed") from None


CHECK_DATABASE = ("SELECT 1 / (inet_server_addr() IS NULL AND current_setting('listen_addresses') = ''"
                  " AND current_setting('data_directory') = :'data_dir'"
                  " AND current_setting('port') = :'port' AND current_user = :'role' AND current_database() = :'database')::int;")


class Measurement:
    def __init__(self, args, image, manifest, binary, environment, spec, lease, deadline, spawn):
        self.args, self.image, self.manifest = args, image, manifest
        self.binary, self.environment, self.spec = binary, environment, spec
        self.lease, self.deadline, self.spawn = lease, deadline, spawn
        self.root = Path(manifest["root"])
        self.probe_exit = None
        self.cancelled = self.interruptible = False
        self.stop_end = None
        self.result = dict(status="UNEVALUABLE", head=manifest["head"], live_ready=False, evidence=[],
                           phase="resources", max_gateway=0)

    def cancel(self, *_):
        self.cancelled = True
        if self.interruptible:
            self.interruptible = False
            raise KeyboardInterrupt

    @contextmanager
    def cancellable(self):
        try:
            self.interruptible = True
            if self.cancelled:
                raise KeyboardInterrupt
            yield
        finally:
            self.interruptible = False

    def verify(self):
        try:
            self.lease.verify()
            target, data, witness = _live_target(self.root, self.lease.nonce, self.deadline)
            sockets = {path: tuple(value) for path, value in witness["sockets"].items()}
            if (witness["keeper_pid"] != self.process.pid or self.process.poll() is not None
                    or witness["postgres"] != self.ready["postgres"]
                    or validate(self.root.parent, self.root.name, {}, check_ports=False,
                                live_sockets=sockets) != self.manifest
                    or not os.path.samestat(self.root_stat, self.root.lstat())):
                raise CleanupPending(self.process)
            target["psql"] = self.spec["psql_bin"]
            return target, data
        except TimeoutError:
            raise
        except (ValueError, TypeError, OSError, EOFError, KeyError, AttributeError):
            raise CleanupPending(self.process) from None

    def child(self, request=None):
        target, data = self.verify()
        self.image.seek(0)
        if (not os.path.samestat(self.binary.lstat(), os.fstat(self.image.fileno()))
                or hashlib.file_digest(self.image, "sha256").hexdigest() != self.args.binary_sha256):
            raise CleanupPending(self.process)
        env = self.environment.copy()
        probe = request is not None
        if probe:
            command = ["dev-instance", "state-measure"]
        else:
            if _psql(target, self.root, CHECK_DATABASE, data_dir=data, deadline=self.deadline) != ["1"]:
                raise CleanupPending(self.process)
            host = quote(str(self.root), safe="")
            env["DATABASE_URL"] = f"postgres://{target['role']}@{host}:{target['port']}/{target['database']}"
            command = ["release-migrate-postgres"]
        fd = self.image.fileno()
        remaining(self.deadline)
        if self.cancelled:
            raise KeyboardInterrupt
        try:
            child = self.spawn([str(self.binary), *command], cwd=self.root, env=env, close_fds=True,
                               executable=f"/proc/self/fd/{fd}" if sys.platform.startswith("linux") else str(self.binary),
                               pass_fds=(self.lease.fd, fd), text=True, stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE if probe else subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except (KeyboardInterrupt, Exception):
            raise CleanupPending(self.process) from None
        try:
            with self.cancellable():
                output, _ = child.communicate(json.dumps(request) if probe else "", timeout=remaining(self.deadline))
        finally:
            try:
                if child.poll() is None:
                    self.stop_end = time.monotonic() + self.spec["stop_grace"]
                    child.kill()
                    child.wait(timeout=remaining(self.stop_end))
                if type(child.returncode) is not int:
                    raise CleanupPending(child)
            except (KeyboardInterrupt, Exception):
                raise CleanupPending(child) from None
            if probe:
                self.probe_exit = child.returncode
        if self.cancelled:
            raise KeyboardInterrupt
        if child.returncode:
            raise InstanceError("measurement child failed")
        return json.loads(output) if probe else None

    def measure(self):
        args = self.args
        self.result["phase"] = "request"
        if (args.scenario != "activation-history-queue" or args.cache not in ("cold", "warm")
                or not re.fullmatch(r"[A-Za-z0-9_.-]{1,120}", args.key)):
            raise InstanceError("unsupported measurement")
        source = _source_spec(args.source)
        if source["runtime"].is_relative_to(self.root):
            raise InstanceError("source overlaps instance")
        source["psql"] = self.spec["psql_bin"]
        self.result["phase"] = "migration"
        self.child()
        self.result["phase"] = "copy"
        self.result.update(key=args.key, cache=args.cache, scenario=args.scenario)
        inputs = dict(channel=int(channel_alias(source["channel"])), local=alias(source["local_instance"]),
                      provider=source["provider"], generation=source["generation"],
                      sessions=list(map(alias, source["sessions"])), origins=list(map(_origin, source["origins"])))
        target, data = self.verify()
        with (tempfile.TemporaryDirectory(dir=self.root / "tmp") as temporary,
              _copy_budget(self.deadline), self.cancellable()):
            staging = Path(temporary)
            channels = {source["channel"]}
            _copy_runtime(source["runtime"], staging / "runtime", self.deadline, channels)

            def publish():
                if self.verify() != (target, data):
                    raise CleanupPending(self.process)
                return _install_runtime(self.root, staging)

            fingerprint = hashlib.sha256(json.dumps(inputs, sort_keys=True).encode())
            for item in sorted((staging / "runtime").rglob("*.json")):
                remaining(self.deadline)
                fingerprint.update(str(item.relative_to(staging)).encode())
                with item.open("rb") as handle:
                    fingerprint.update(hashlib.file_digest(handle, "sha256").digest())
            line = _copy_tables(source, target, data, staging, publish, self.deadline, channels)
            self.result["evidence"].append(line)
            for item in sorted(staging.glob("*.csv")):
                remaining(self.deadline)
                fingerprint.update(item.name.encode())
                with item.open("rb") as handle:
                    fingerprint.update(hashlib.file_digest(handle, "sha256").digest())
        self.result["input"] = fingerprint.hexdigest()
        self.result["phase"] = "comparison"
        fields = ("key", "scenario", "input", "cache")
        before = read_json(safe_absolute(args.before)) if args.before else None
        if args.before and (not isinstance(before, dict) or before.get("status") != "MEASURED"
                            or any(before.get(k) != self.result[k] for k in fields)
                            or not re.fullmatch("[0-9a-f]{40}", before.get("head", ""))):
            raise InstanceError("incompatible baseline")
        self.result["phase"] = "probe"
        sample = self.child(dict(inputs, cache=args.cache, nonce=self.lease.nonce,
                                 head=args.head, sha256=args.binary_sha256))
        self.verify()
        metrics = sample["metrics"]
        if (type(metrics) is not dict or set(metrics) != {"activation_ns", "decode_ns", "owned_ns", "append_ns", "notice_ns", "queue_ns"}
                or any(type(value) is not int or value < 0 for value in metrics.values())):
            raise InstanceError("invalid sample")
        lines = []
        if before:
            old = before["metrics"]
            if type(old) is not dict or set(old) != set(metrics) or any(type(v) is not int or v < 0 for v in old.values()):
                raise InstanceError("incomplete baseline")
            lines.append(f"SCENARIO {args.scenario} input={fingerprint.hexdigest()} cache={args.cache} before_head={before['head']}")
            for name, value in metrics.items():
                lines.append(f"DEV_VERIFY {args.key} {args.head[:10]} OBSERVED metric={name} "
                             f"before={old[name]} after={value} state=prod-copy")
        remaining(self.deadline)
        self.result.update(status="MEASURED", phase="complete", metrics=metrics, facts=sample["facts"])
        self.result["evidence"].extend(lines)

    def execute(self, process, control, ready):
        self.process, self.ready = process, ready
        handlers = {}
        try:
            for sig in (signal.SIGINT, signal.SIGTERM):
                handlers[sig] = signal.signal(sig, self.cancel)
            self.root_stat = self.root.lstat()
            try:
                if ready["state"] == "RUNNING":
                    self.measure()
            except CleanupPending:
                raise
            except (TimeoutError, subprocess.TimeoutExpired):
                self.result["status"] = "TIMEOUT"
            except KeyboardInterrupt:
                self.cancelled = True
            except (ValueError, KeyError, TypeError, OSError, AttributeError, RecursionError, OverflowError):
                self.result["status"] = "UNEVALUABLE"
            self.close(process, control, ready)
        finally:
            for sig, previous in handlers.items():
                signal.signal(sig, previous)
        if self.cancelled:
            self.result.update(status="UNEVALUABLE", cancelled=True)
            self.result["evidence"].clear()
        return self.result

    def close(self, process, control, ready):
        end = self.stop_end or time.monotonic() + self.spec["stop_grace"]
        try:
            self.lease.verify()
            if ready["nonce"] != self.lease.nonce or ready["keeper_pid"] != process.pid:
                raise CleanupPending(process)
            final = ready
            if ready["state"] == "RUNNING":
                control.settimeout(remaining(end))
                keeper.send(control, dict(nonce=self.lease.nonce, probe_exit=self.probe_exit, deadline=end))
                control.settimeout(remaining(end))
                final = keeper.receive(control)
            expected = "not_started" if self.probe_exit is None else "reaped"
            if (final.get("state") != "STOPPED" or final["probe"] != expected
                    or final["nonce"] != self.lease.nonce or final["keeper_pid"] != process.pid
                    or process.wait(timeout=remaining(end)) != 0
                    or not os.path.samestat(self.root_stat, self.root.lstat())):
                raise CleanupPending(process)
            down.remove(self.root.parent, self.root.name, {}, held=self.lease, until=end)
        except (ValueError, KeyError, OSError, EOFError, subprocess.TimeoutExpired):
            raise CleanupPending(process) from None
        fields = ("probe", "keeper_pid", "close_order", "known_resources_closed", "gateway_exit_confirmed")
        self.result.update({key: final[key] for key in fields})


def alias(value):
    return hashlib.sha256(value.encode()).hexdigest() if value is not None else None


def channel_alias(channel):
    return str(int(alias(channel)[:15], 16) + 1)


def _projection(column, expression):
    digest = lambda field: f"encode(sha256(convert_to({field},'UTF8')),'hex')"
    channel = lambda field: f"((('x'||left({digest(field)},15))::bit(60)::bigint+1)::text)"
    if expression == "@channel":
        return channel(column)
    if expression == "@target":
        return ("CASE WHEN target LIKE 'channel:%' THEN 'channel:'||" + channel("substr(target,9)")
                + " ELSE " + digest(column) + " END")
    if expression == "@alias":
        return digest(column)
    if expression == "@session_node":
        return "CASE WHEN btrim(instance_id)='' THEN '' ELSE " + digest("btrim(instance_id)") + " END"
    return expression or column


def _load_intake(columns):
    return [f"CREATE TEMP TABLE intake_stage AS SELECT {columns}, 0::bigint AS batch FROM public.intake_outbox WITH NO DATA;",
            "\\copy pg_temp.intake_stage FROM 'intake_outbox.csv' WITH (FORMAT csv)",
            "CREATE INDEX ON pg_temp.intake_stage(batch); ANALYZE pg_temp.intake_stage; COMMIT;",
            f"""DO $load$
                DECLARE part bigint;
                BEGIN
                    FOR part IN SELECT DISTINCT batch FROM pg_temp.intake_stage ORDER BY batch LOOP
                        INSERT INTO public.intake_outbox ({columns})
                            SELECT {columns} FROM pg_temp.intake_stage WHERE batch = part
                            ORDER BY replay_only DESC, id;
                        COMMIT;
                    END LOOP;
                END; $load$;""",
            "BEGIN; ANALYZE public.intake_outbox;",
            "SELECT count(*) FROM public.intake_outbox HAVING count(*) = (SELECT count(*) FROM pg_temp.intake_stage);"]


def _copy_tables(source, target, data_dir, staging, publish, deadline, channels):
    tables = read_json(Path(__file__).with_name("state_copy_tables.json"))
    export = ["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;",
              "SELECT to_char(transaction_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"');",
              """SELECT 1 / (current_setting('default_transaction_read_only')='on'
                  AND current_setting('transaction_read_only')='on'
                  AND current_setting('transaction_isolation')='repeatable read' AND NOT EXISTS (
                  SELECT 1 FROM public.intake_outbox d LEFT JOIN public.intake_outbox r ON r.id=d.routing_receipt_id
                  WHERE (d.replay_only AND (d.status <> 'unknown' OR d.attempt_no <> 1))
                     OR (d.routing_receipt_id IS NOT NULL AND (r.replay_only IS NOT TRUE
                         OR r.channel_id <> d.channel_id OR r.provider <> d.provider))))::int;""",
              """SELECT encode(sha256(convert_to(channel,'UTF8')),'hex') FROM (
                   SELECT channel_id AS channel FROM public.sessions UNION
                   SELECT channel_id FROM public.intake_outbox UNION
                   SELECT raw_channel_id FROM public.intake_session_owners UNION
                   SELECT substr(target,9) FROM public.message_outbox WHERE target LIKE 'channel:%'
                 ) channels WHERE channel IS NOT NULL;"""]
    load = ["BEGIN;", CHECK_DATABASE]
    for table, fields in tables.items():
        name = f"public.{table}"
        columns = ", ".join(fields)
        projection = ", ".join(_projection(k, v) for k, v in fields.items())
        if table == "intake_outbox":
            projection += ", (dense_rank() OVER (ORDER BY COALESCE(routing_receipt_id,id)) - 1) / 128"
        order = "lock_key" if table == "resource_locks" else "id"
        export.append(f"\\copy (SELECT {projection} FROM {name} ORDER BY {order}) TO '{table}.csv' WITH (FORMAT csv)")
        if table == "intake_outbox":
            load.extend(_load_intake(columns))
        else:
            load += [f"\\copy {name} ({columns}) FROM '{table}.csv' WITH (FORMAT csv)",
                     "\\echo :ROW_COUNT", f"ANALYZE {name};"]
    source_at, checked, *names = _psql(source, staging, "\n".join([*export, "COMMIT;", ""]),
                                       deadline=deadline, read_only=True)
    identities = set(names) | {alias(channel) for channel in channels}
    if (checked != "1" or len({key[:15] for key in identities}) != len(identities)
            or not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{6}Z", source_at)):
        raise InstanceError("ambiguous export")
    with publish():
        _, *counts = _psql(target, staging, "\n".join([*load, "COMMIT;", ""]),
                           deadline=deadline, data_dir=data_dir)
    if len(counts) != len(tables):
        raise InstanceError("incomplete copy")
    return f"STATE_COPY rows={sum(map(int, counts))} tables={len(counts)} source_at={source_at}"


def _origin(value):
    if value.startswith("dlg:ref:"):
        return "dlg:ref:" + alias(value)
    return alias(value)


def _queue_context(context):
    execution = context.get("execution") or {}
    metadata = execution.get("metadata") or {}
    human = metadata.get("human_input") or {}
    masked = {}
    if human.get("origin_id") is not None:
        origin = human["origin_id"].strip()
        masked["human_input"] = dict(origin_id=_origin(origin) if origin else "")
    if metadata.get("delegation_receipt_ref") is not None:
        reference = metadata["delegation_receipt_ref"]
        if not re.fullmatch("dlg:ref:[0-9a-f]{64}", reference):
            raise InstanceError("unsupported delegation reference")
        masked["delegation_receipt_ref"] = _origin(reference)
    return dict(execution=dict(metadata=masked))


def _queue_number(value):
    if type(value) is not int or not 0 <= value < 2**64:
        raise InstanceError("invalid queue number")
    return value


def _queue_id(value):
    return _number(_queue_number(value))


def _queue_item(item):
    projected = dict(author_id=_queue_id(item["author_id"]), message_id=_queue_id(item["message_id"]),
                     text=alias(item["text"]), queued_generation=_queue_number(item.get("queued_generation", 0)),
                     source_message_ids=[_queue_id(v) for v in item.get("source_message_ids", [])])
    for field in ("channel_id", "override_channel_id"):
        if item.get(field) is not None:
            projected[field] = _queue_id(item[field])
    projected["source_message_queued_generations"] = [
        dict(message_id=_queue_id(v["message_id"]), queued_generation=_queue_number(v["queued_generation"]))
        for v in item.get("source_message_queued_generations", [])]
    projected["source_text_segments"] = [
        dict(message_id=_queue_id(v["message_id"]), text=alias(v["text"]))
        for v in item.get("source_text_segments", [])]
    return projected


def _binding_source(value, *, pin=False):
    if value is None and not pin:
        return None
    file = value.get("file") if pin else value["file"]
    if file is not None or not pin:
        if not isinstance(file, list) or len(file) != 2:
            raise InstanceError("invalid source file identity")
        for number in file:
            _queue_number(number)
        file = [0, 0]
    if not all(isinstance(value[k], str) for k in ("session_id", "transcript", "owner_root" if pin else "provider")):
        raise InstanceError("invalid source binding")
    _queue_number(value["offset"])
    projected = dict(session_id=alias(value["session_id"]), transcript="", file=file, offset=0)
    if pin:
        return dict(projected, owner_root="", binding_seq=_queue_number(value["binding_seq"]))
    if not isinstance(value["target"], dict):
        raise InstanceError("invalid source target")
    return dict(projected, provider=alias(value["provider"]), target={},
                binding_watermark=alias(value.get("binding_watermark")))


def _binding(value):
    ticket = value["ticket"]
    identity = ticket["key"]["identity"]
    if not isinstance(identity["sources"], list) or not isinstance(ticket["key"]["attempt"]["nonce"], str):
        raise InstanceError("invalid source ticket key")
    primary = _queue_id(identity["primary"])
    sources = [dict(message_id=_queue_id(s["message_id"]), queued_generation=_queue_number(s["queued_generation"]))
               for s in identity["sources"]]
    key = dict(identity=dict(primary=primary, queued_generation=_queue_number(identity["queued_generation"]),
                             sources=sources), attempt=dict(nonce=alias(ticket["key"]["attempt"]["nonce"])))
    episode = ticket.get("owning_episode")
    if episode is not None:
        if not isinstance(episode["turn_nonce"], str):
            raise InstanceError("invalid source episode")
        episode = dict(user_message_id=_queue_id(episode["user_message_id"]), turn_nonce=alias(episode["turn_nonce"]),
                       generation=_queue_number(episode["generation"]))
    masked = dict(key=key, channel_id=_queue_id(ticket["channel_id"]), owning_episode=episode,
                  source=_binding_source(ticket.get("source")))
    return dict(ticket=masked, pin=_binding_source(value["pin"], pin=True),
                selected=_binding_source(value.get("selected")))


def _queue(value, path=()):
    if not path and (not isinstance(value, dict) or value.get("version") != 2):
        raise InstanceError("unsupported queue snapshot")
    if path == ("source_bindings",):
        if not isinstance(value, list):
            raise InstanceError("invalid source bindings")
        return [_binding(item) for item in value]
    if value is None:
        return None
    if path == ("admission_binds", "context"):
        return _queue_context(value)
    field = path[-1] if path else None
    if (field in ("attribution", "resolved_source", "preparation_hold", "metadata")
            or path in (("admission_binds", "at", "source"), ("unfinished_handoff", "pin"))):
        return None
    if isinstance(value, list):
        return [_queue(item, path) for item in value]
    if isinstance(value, dict):
        if path == ("items",) or field == "followers" or field == "original" and "author_id" in value:
            return _queue_item(value)
        if path == ("admission_binds", "at") and value.get("kind") == "opaque":
            raise InstanceError("unsupported opaque receipt")
        dynamic = field in ("scheduled_receipts", "routine_withdrawals", "unbound_admission_members")
        return {key if not dynamic and re.fullmatch("[a-z_][a-z_0-9]{0,63}", key) else alias(key):
                _queue(item, (*path, key)) for key, item in value.items()}
    if type(value) is int and (field.endswith("_id") or field in ("primary", "source_message_ids")):
        return _queue_id(value)
    if path == ("owed_drop_receipts", "origins"):
        return _origin(value)
    if not isinstance(value, str) or not value:
        return value
    if (path in (("admission_binds", "at", "kind"), ("owed_drop_receipts", "outcome"),
                 ("head_injection", "phase"), ("retained_inputs", "input", "phase"),
                 ("retained_inputs", "disposition")) or path[-2:] in (
                     ("source", "kind"), ("reason", "kind"), ("payload_window", "kind"), ("start_failure", "kind"))):
        if not re.fullmatch("[a-z_]{1,48}", value):
            raise InstanceError("unsupported discriminator")
        return value
    return alias(value)


def _journal_uint(value, *, positive=False):
    return type(value) is int and int(positive) <= value < (1 << 64)


def _journal_layout(pointer):
    partitions = pointer.get("partitions")
    next_ids = pointer.get("next")
    if (type(pointer.get("snapshot_version")) is not int or pointer["snapshot_version"] not in (2, 3)
            or not _journal_uint(pointer.get("sequence"), positive=True)
            or type(next_ids) is not list or len(next_ids) != 3
            or not all(_journal_uint(value) for value in next_ids)
            or type(partitions) is not dict or len(partitions) > 64):
        raise InstanceError("invalid frame journal manifest")
    for shard, extent in partitions.items():
        if (not re.fullmatch(r"0|[1-9][0-9]?", shard) or int(shard) >= 64
                or type(extent) is not dict or type(extent.get("generation")) is not str
                or not re.fullmatch(r"[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}", extent["generation"])
                or not all(_journal_uint(extent.get(key)) for key in ("bytes", "records", "checkpoint_bytes"))
                or extent["checkpoint_bytes"] > extent["bytes"] or not extent["records"]):
            raise InstanceError("invalid frame journal extent")
    return partitions


def _journal_block(line):
    digest, separator, raw = line.partition(b",")
    if (separator != b"," or not re.fullmatch(rb'\["[a-f0-9]{64}"', digest)
            or not raw.endswith(b"]\n") or hashlib.sha256(raw[:-2]).hexdigest().encode() != digest[2:-1]):
        raise InstanceError("invalid frame journal checksum")
    block = json.loads(raw[:-2])
    if (type(block) is not dict or not _journal_uint(block.get("sequence"), positive=True)
            or type(block.get("rows")) is not list or not block["rows"]):
        raise InstanceError("invalid frame journal block")
    return block


def _journal_partition(folder, shard, extent, pointer, slots, owners, deadline):
    generation = extent["generation"].replace("-", "")
    name = f"{int(shard):02x}-{generation}.jsonl"
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=folder)
    with os.fdopen(fd, "rb") as contents:
        before = os.fstat(fd)
        limit = extent["bytes"]
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_size < limit:
            raise InstanceError("invalid frame journal partition")
        offset = 0
        previous = None
        records = 0
        reached_checkpoint = extent["checkpoint_bytes"] == 0
        while offset < limit:
            remaining(deadline)
            line = contents.readline(min(limit - offset, 64 * 1024 * 1024))
            block = _journal_block(line)
            sequence = block["sequence"]
            if sequence > pointer["sequence"] or previous is not None and sequence < previous:
                raise InstanceError("out-of-order frame journal block")
            previous = sequence
            offset += len(line)
            records += 1
            reached_checkpoint |= offset == extent["checkpoint_bytes"]
            for row in block["rows"]:
                if type(row) is not dict or len(row) != 1:
                    raise InstanceError("invalid frame journal row")
                kind, change = next(iter(row.items()))
                if (kind not in slots or type(change) is not list or len(change) != 2
                        or not _journal_uint(change[0])
                        or change[0] >= pointer["next"][("live", "planned", "passive").index(kind)]):
                    raise InstanceError("invalid frame journal slot")
                key, value = change
                if owners.setdefault((kind, key), shard) != shard:
                    raise InstanceError("conflicting frame journal slot")
                if value is None:
                    if key not in slots[kind]:
                        raise InstanceError("frame journal deletes an unknown slot")
                    del slots[kind][key]
                elif type(value) is dict:
                    slots[kind][key] = value
                else:
                    raise InstanceError("invalid frame journal value")
        after = os.stat(name, dir_fd=folder, follow_symlinks=False)
        if (records != extent["records"] or not reached_checkpoint or not os.path.samestat(before, after)
                or after.st_nlink != 1 or after.st_size < limit):
            raise InstanceError("unstable frame journal partition")


def _journal_history(runtime, pointer, manifest, deadline):
    partitions = _journal_layout(pointer)
    slots = {kind: {} for kind in ("live", "planned", "passive")}
    owners = {}
    try:
        if partitions:
            folder = os.open("injected_frames", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=runtime)
            try:
                for shard, extent in partitions.items():
                    _journal_partition(folder, shard, extent, pointer, slots, owners, deadline)
                current = os.stat("injected_frames", dir_fd=runtime, follow_symlinks=False)
                if not os.path.samestat(os.fstat(folder), current):
                    raise InstanceError("replaced frame journal directory")
            finally:
                os.close(folder)
        after = os.stat("injected_frames.json", dir_fd=runtime, follow_symlinks=False)
    except (OSError, ValueError, OverflowError, RecursionError):
        raise InstanceError("invalid frame journal export") from None
    if (not os.path.samestat(manifest, after) or after.st_mtime_ns != manifest.st_mtime_ns
            or after.st_size != manifest.st_size or after.st_nlink != 1):
        raise InstanceError("frame journal committed during export")
    return dict(version=pointer["snapshot_version"],
                passive=[value for _, value in sorted(slots["passive"].items())])


def _copy_runtime(source, destination, deadline, channels, depth=0):
    destination.mkdir(mode=0o700)
    fd = _open_dir(source)
    try:
        for name in os.listdir(fd) if depth else ("discord_pending_queue", "injected_frames.json"):
            remaining(deadline)
            metadata = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if name.casefold() in {"credential", "credentials", "settings.json", "o_store"}:
                raise InstanceError("forbidden runtime subtree")
            if stat.S_ISDIR(metadata.st_mode):
                if (depth == 0 and name != "discord_pending_queue" or depth > 2
                        or depth == 1 and not re.fullmatch("[a-z][a-z0-9_-]*", name)):
                    raise InstanceError("unexpected queue layout")
                folder = destination / (alias(name) if depth == 2 else name)
                _copy_runtime(source / name, folder, deadline, channels, depth+1)
                continue
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
                raise InstanceError("invalid runtime file")
            leaf = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
            with os.fdopen(leaf, "rb") as contents:
                if not os.path.samestat(os.fstat(leaf), metadata):
                    raise InstanceError("replaced runtime export")
                value = json.load(contents)
                after = os.fstat(leaf)
                if after.st_mtime_ns != metadata.st_mtime_ns or after.st_size != metadata.st_size or after.st_nlink != 1:
                    raise InstanceError("unstable runtime export")
            if not depth and name == "injected_frames.json":
                if type(value) is dict and value.get("version") == 4:
                    value = _journal_history(fd, value, metadata, deadline)
                projected = _history(value, deadline)
            elif depth in (2, 3) and re.fullmatch(r"[1-9][0-9]{0,19}\.json", name):
                channel = name[:-5]
                channels.add(channel)
                name = channel_alias(channel) + ".json"
                projected = _queue(value)
            else:
                raise InstanceError("unexpected queue file")
            with (destination / name).open("x", encoding="utf-8") as output:
                json.dump(projected, output, separators=(",", ":"), ensure_ascii=False, allow_nan=False)
    finally:
        os.close(fd)


def _frame(value):
    result = {}
    for field in ("author", "hash", "body_hash", "class_hash", "header", "screen_prefix"):
        raw = value.get(field, "")
        result[field] = raw if not raw or field.endswith("hash") and re.fullmatch("[a-f0-9]{64}", raw) else alias(raw)
    return result


def _entry(value):
    if value is None:
        return None
    events = [dict(key=alias(event["key"]), row=alias(event.get("row")), kind=event["kind"])
              for event in value["events"]]
    entry = dict(_frame(value), id=alias(value["id"]), provider=value["provider"], session=alias(value["session"]),
                 path="", file=[0, 0], offset=0, events=events)
    item = value.get("append")
    if item is not None:
        receipt = item.get("receipt")
        if receipt is not None:
            receipt = dict(row=alias(receipt["row"]), start=receipt["start"],
                           prompt_hash=alias(receipt["prompt_hash"]), turn=alias(receipt.get("turn")))
        owner = item["incarnation"]
        entry["append"] = dict(frame_bytes=item["frame_bytes"], separator=item["separator"],
                               target_turn=alias(item["target_turn"]), admission=item["admission"],
                               decision=item.get("decision"), receipt=receipt,
                               message_id=_number(item.get("message_id")),
                               incarnation=dict(nonce=alias(owner.get("nonce")), session=alias(owner.get("session"))))
    return entry


def _number(value):
    return None if value is None else int(channel_alias(str(value)))


def _registration(value):
    if value is None:
        return None
    key = value["key"]
    attempt = key["attempt"]
    target = attempt["target"]
    owner = dict(owner=alias(target["owner"]), host=target.get("host"), root="",
                 execution_nonce=alias(target.get("execution_nonce")))
    expected = attempt["source"]
    if expected["kind"] == "existing":
        origin = dict(kind="existing", session_id=alias(expected["session_id"]), transcript="", file=[0, 0], offset=0)
    elif expected["kind"] == "pre_source":
        origin = dict(kind="pre_source", expected_session_id=alias(expected.get("expected_session_id")),
                      expected_transcript="" if expected.get("expected_transcript") is not None else None,
                      binding_watermark=alias(expected.get("binding_watermark")))
    else:
        raise InstanceError("unsupported history source")
    masked = dict(attempt=dict(provider=attempt["provider"], target=owner, nonce=alias(attempt["nonce"]), source=origin))
    if "identity" in key:
        identity = key["identity"]
        masked["identity"] = dict(primary=_number(identity["primary"]), queued_generation=identity.get("queued_generation"),
                                  sources=[dict(message_id=_number(s["message_id"]), queued_generation=s.get("queued_generation"))
                                           for s in identity["sources"]])
    source = value.get("source")
    if source is not None:
        if source["target"] != target:
            raise InstanceError("inconsistent registration")
        source = dict(provider=source["provider"], target=owner, session_id=alias(source["session_id"]),
                      transcript="", file=[0, 0], offset=0, binding_watermark=alias(source.get("binding_watermark")))
    return dict(namespace=alias(value["namespace"]), key=masked, frame=_frame(value["frame"]), source=source)


def _history(source, deadline):
    if source["version"] not in (2, 3) or type(source["passive"]) is not list:
        raise InstanceError("unsupported passive history")
    passive = []
    for item in source["passive"]:
        remaining(deadline)
        passive.append(dict(state=item["state"], entry=_entry(item.get("entry")),
                            registration=_registration(item.get("registration")), retired_at=item.get("retired_at")))
    return dict(version=source["version"], live=[], planned=[], passive=passive)


def _install_once(source, directory, name):
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    rename, flag = (libc.renameatx_np, 4) if sys.platform == "darwin" else (libc.renameat2, 1)
    parent = _open_dir(source.parent)
    try:
        if rename(parent, os.fsencode(source.name), directory, os.fsencode(name), flag):
            raise InstanceError("exclusive runtime installation failed")
    finally:
        os.close(parent)


@contextmanager
def _install_runtime(root, files):
    directory = _open_dir(root / "runtime")
    try:
        metadata = os.fstat(directory)
        if metadata.st_uid != os.geteuid() or metadata.st_mode & 0o022:
            raise InstanceError("runtime ownership changed")
        flags = os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK
        lock = os.open("injected_frames.lock", flags, 0o600, dir_fd=directory)
        with os.fdopen(lock, "rb+") as handle:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            leaf = os.stat("injected_frames.lock", dir_fd=directory, follow_symlinks=False)
            if not keeper._private(leaf) or not os.path.samestat(leaf, os.fstat(lock)):
                raise InstanceError("foreign history lock")
            for name in ("injected_frames.json", "discord_pending_queue"):
                if os.path.lexists(root / "runtime" / name):
                    raise InstanceError("runtime already populated")
            for name in ("injected_frames.json", "discord_pending_queue"):
                _install_once(files / "runtime" / name, directory, name)
            yield
    finally:
        os.close(directory)
