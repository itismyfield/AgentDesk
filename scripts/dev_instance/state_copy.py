import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile

from . import keeper
from .files import InstanceError, _open_dir, _socket_witnesses, instance_root, safe_absolute
from .lease import LeaseBusy, open_candidate
from .manifest import MANIFEST_NAME, PG_PORTS, read_json, reject_database_env


def _live_target(root, nonce=None):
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
    if nonce is not None and witness["nonce"] != nonce:
        raise InstanceError("state-copy lease changed")
    record = keeper.request(root, witness["nonce"], "witness", timeout=5)
    pg = read_json(root / MANIFEST_NAME)["postgres"]
    port = pg["port"]
    database = "adktest_" + root.name.replace("-", "")
    data = str(root / "postgres/data")
    expected = dict(port=port, database=database, user=database, data_directory=data)
    if (type(port) is not int or port not in PG_PORTS or record.get("state") != "RUNNING"
            or record.get("root") != str(root) or record.get("nonce") != witness["nonce"]
            or any(record.get("postgres", {}).get(key) != value for key, value in expected.items())):
        raise InstanceError("state-copy requires the keeper-owned test PostgreSQL")
    socket_name = f".s.PGSQL.{port}"
    paths = [str(root / socket_name), str(root / "postgres/socket" / socket_name)]
    sockets = {path: tuple(record["sockets"][path]) for path in paths}
    if sockets[paths[0]] != sockets[paths[1]]:
        raise InstanceError("state-copy PostgreSQL socket alias differs from the keeper witness")
    _socket_witnesses(root, sockets)
    return dict(host=str(root), port=port, database=database, role=database), data, witness["nonce"]


def _source_spec(path):
    source = read_json(safe_absolute(path))
    required = {"host", "port", "database", "role", "runtime"}
    if type(source) is not dict or not required <= source.keys() <= required | {"passfile", "sslrootcert"}:
        raise InstanceError("invalid state-copy source fields")
    if (type(source["port"]) is not int or not 1 <= source["port"] <= 65535
            or any(not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_-]*", source[key]) for key in ("database", "role"))):
        raise InstanceError("invalid state-copy source port, database or role")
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


def _psql(connection, cwd, sql, *, read_only=False, data_dir=None):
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
                              cwd=cwd, env=environment, check=True, timeout=120).stdout.splitlines()
    except (subprocess.SubprocessError, OSError):
        side = "source" if read_only else "destination"
        raise InstanceError(f"state-copy PostgreSQL {side} command failed") from None


def _copy_runtime(source, destination, *, queue=False):
    destination.mkdir(mode=0o700)
    fd = _open_dir(source)
    try:
        for name in os.listdir(fd) if queue else ("discord_pending_queue", "injected_frames.json"):
            metadata = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if name.casefold() in {"credential", "credentials", "settings.json", "o_store"}:
                raise InstanceError("state-copy runtime export contains a forbidden path")
            if stat.S_ISDIR(metadata.st_mode) and (queue or name == "discord_pending_queue"):
                _copy_runtime(source / name, destination / name, queue=True)
            elif stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1 and name.endswith(".json"):
                leaf = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
                with os.fdopen(leaf, "rb") as contents, (destination / name).open("xb") as output:
                    if os.fstat(contents.fileno()) != metadata:
                        raise InstanceError("state-copy runtime export changed while opening a file")
                    shutil.copyfileobj(contents, output)
            else:
                raise InstanceError("state-copy runtime export must contain only regular JSON files and directories")
    finally:
        os.close(fd)


def _copy_tables(source, target, data_dir, staging, publish):
    tables = read_json(Path(__file__).resolve().with_name("state_copy_tables.json"))
    export = ["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;",
              "SELECT to_char(transaction_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"');"]
    load = ["BEGIN;",
            "SELECT 1 / (inet_server_addr() IS NULL AND current_setting('data_directory') = :'data_dir'"
            " AND current_setting('port') = :'port' AND current_user = :'role' AND current_database() = :'database')::int;",
            "CREATE SCHEMA state_copy;"]
    for table, fields in tables.items():
        name = f"public.{table}"
        copy = f"state_copy.{table}"
        columns = ", ".join(fields)
        projection = ", ".join(expression or column for column, expression in fields.items())
        export.append(f"\\copy (SELECT {projection} FROM {name}) TO '{table}.csv' WITH (FORMAT csv)")
        load += [f"CREATE TABLE {copy} (LIKE {name} INCLUDING DEFAULTS INCLUDING INDEXES);",
                 f"\\copy {copy} ({columns}) FROM '{table}.csv' WITH (FORMAT csv)",
                 f"ANALYZE {copy};", f"SELECT count(*) FROM {copy};"]
    source_at, = _psql(source, staging, "\n".join([*export, "COMMIT;", ""]), read_only=True)
    publish()
    _, *counts = _psql(target, staging, "\n".join([*load, "COMMIT;", ""]), data_dir=data_dir)
    return f"STATE_COPY rows={sum(map(int, counts))} tables={len(counts)} source_at={source_at}"


def copy_state(base, instance_id, ambient, source_spec):
    reject_database_env(ambient)
    root = instance_root(base, instance_id)
    published = root / "state-copy"
    root_fd = _open_dir(root)
    try:
        try:
            fcntl.flock(root_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise LeaseBusy(error.errno) from None
        target, data_dir, nonce = _live_target(root)
        if published.exists():
            raise InstanceError("state-copy already exists for this instance")
        source = _source_spec(source_spec)
        client = shutil.which("psql", path=ambient.get("PATH", os.defpath))
        if client is None:
            raise InstanceError("state-copy requires psql on PATH")
        source["psql"] = target["psql"] = str(Path(client).absolute())
        with tempfile.TemporaryDirectory(prefix=".state-copy-", dir=root) as temporary:
            staging = Path(temporary)
            files = staging / "files"
            files.mkdir(mode=0o700)
            _copy_runtime(source["runtime"], files / "runtime")

            def publish():
                _live_target(root, nonce)
                files.rename(published)

            try:
                return _copy_tables(source, target, data_dir, staging, publish)
            except (InstanceError, ValueError):
                if not files.exists() and published.is_dir():
                    shutil.rmtree(published)
                raise
    except (KeyError, TypeError, AttributeError, EOFError, OSError, ValueError) as error:
        if isinstance(error, InstanceError):
            raise
        raise InstanceError("state-copy could not verify or copy the isolated state") from None
    finally:
        os.close(root_fd)
