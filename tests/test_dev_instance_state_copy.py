import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import unittest
from unittest.mock import patch

from scripts.dev_instance import __main__ as cli, keeper, state_copy
from scripts.dev_instance.lease import acquire
from tests import test_dev_instance as fixture


MIGRATIONS = "0001 0026 0032 0042 0052 0071 0080 0094 0101 0105 0106 0107 0140".split()


class StateCopyTests(unittest.TestCase):
    def setUp(self):
        declaration = fixture.InstanceDeclarationTests()
        declaration.setUp()
        self.addCleanup(declaration.doCleanups)
        self.home = declaration.home
        self.manifest = declaration.prepare()
        self.root = Path(self.manifest["root"])
        self.spec = self.home / "source.json"

    def run_cli(self, action, *args):
        output = io.StringIO()
        with patch.object(Path, "home", return_value=self.home), patch.dict(os.environ, {}, clear=True):
            with contextlib.redirect_stdout(output):
                code = cli.main([action, "--instance", self.root.name, *args])
        return code, output.getvalue().strip()

    def postgres(self, data, sockets, port, database):
        env = {"PATH": os.defpath, "HOME": str(self.home), "LC_ALL": "C"}
        if not shutil.which("pg_config", path=env["PATH"]) or not shutil.which("psql", path=env["PATH"]):
            self.skipTest("PostgreSQL tools are required")
        binaries = Path(subprocess.check_output(["pg_config", "--bindir"], env=env, text=True).strip())
        if not (binaries / "initdb").is_file() or os.geteuid() == 0:
            self.skipTest("local PostgreSQL fixture requires server tools and a non-root user")
        subprocess.run([binaries / "initdb", "-D", data, "-U", database, "-A", "trust", "--no-locale"],
                       env=env, stdout=subprocess.DEVNULL, check=True)
        control = [binaries / "pg_ctl", "-D", data, "-w", "-t", "5"]
        logfile = self.home / f"postgres-{port}.log"
        subprocess.run([*control, "-l", logfile, "-o", f"-h '' -k {sockets} -p {port}", "start"],
                       env=env, stdout=subprocess.DEVNULL, check=True)

        def stop():
            if (data / "postmaster.pid").exists():
                subprocess.run([*control, "-m", "fast", "stop"], env=env, stdout=subprocess.DEVNULL, check=True)

        self.addCleanup(stop)
        connection = dict(host=str(sockets), port=port, role=database, database=database)
        state_copy._psql({**connection, "database": "postgres"}, self.home, f"CREATE DATABASE {database};")
        migrations = fixture.REPOSITORY / "migrations/postgres"
        sql = ["SET search_path = public;", *(next(migrations.glob(f"{number}_*.sql")).read_text()
                                             for number in MIGRATIONS)]
        state_copy._psql(connection, self.home, "\n".join(sql))
        return connection, stop

    def test_state_copy_refuses_without_held_lease(self):
        code, output = self.run_cli("state-copy", "--source", str(self.spec))
        self.assertEqual(code, 2)
        self.assertIn("requires a live instance lease", output)
        self.assertFalse((self.root / "state-copy").exists())

    def test_state_copy_source_blocks_writes_at_connect_and_in_snapshot(self):
        source, _ = self.postgres(self.home / "source-db", self.home, 25431, "source_db")
        sql = "\\set ON_ERROR_STOP off\nCREATE TABLE public.write_probe(i int);\n\\echo :SQLSTATE\n"
        self.assertEqual(state_copy._psql(source, self.home, sql, read_only=True), ["25006"])
        connect = state_copy._psql

        def attempt_write(connection, cwd, export, *, read_only):
            self.assertTrue(read_only)
            start, end = export.rsplit("COMMIT;", 1)
            injected = "SET default_transaction_read_only=off;\n" + start + sql + "ROLLBACK;" + end
            self.assertEqual(connect(connection, cwd, injected, read_only=True)[-1], "25006")
            raise state_copy.InstanceError("fixture stopped after write probe")

        with patch.object(state_copy, "_psql", side_effect=attempt_write):
            with self.assertRaisesRegex(state_copy.InstanceError, "fixture stopped after write probe"):
                state_copy._copy_tables(source, {}, "", self.home, lambda: self.fail("unexpected publish"))
        self.assertEqual(state_copy._psql(source, self.home, "SELECT to_regclass('public.write_probe') IS NULL;"), ["t"])

    def test_state_copy_redacts_rows_and_down_removes_files_and_database(self):
        source, _ = self.postgres(self.home / "source-db", self.home, 25431, "source_db")
        pg = self.manifest["postgres"]
        data, sockets = Path(pg["data_dir"]), Path(pg["socket_dir"])
        target, stop_target = self.postgres(data, sockets, pg["port"], pg["database"])
        state_copy._psql(source, self.home, """
            INSERT INTO sessions(id, tokens, discord_token_hash) VALUES (1, 42, 'fixture private value');
            INSERT INTO channel_recovery_custody(channel_id, token_hash, revision, provider, owner_node,
                process_incarnation, attempt_id, phase, canonical_seal, format_version)
            VALUES ('1001', 'fixture private value', 1, 'codex', 'node', 'process', 'attempt', 'open', '{}', 1);
            INSERT INTO intake_outbox(id, user_text, channel_id, user_msg_id, request_owner_id,
                target_instance_id, forwarded_by_instance_id, turn_kind, agent_id)
            VALUES (1, 'fixture private value', '1001', '2001', '3001', 'node', 'other', 'normal', 'agent');
            INSERT INTO message_outbox(id, target, content, status)
            VALUES (1, 'fixture private value', 'fixture private value', 'pending');
            INSERT INTO resource_locks(lock_key, holder_instance_id, holder_job_id, expires_at, metadata)
            VALUES ('fixture private value', 'node', 'job', now(), '{"private":"fixture private value"}');
        """)
        runtime = self.home / "runtime-export"
        queue = runtime / "discord_pending_queue" / "codex" / "fixture"
        queue.mkdir(parents=True)
        (queue / "1001.json").write_text('[{"text":"masked"}]')
        (runtime / "injected_frames.json").write_text('{"version":2,"live":[],"passive":[]}')
        self.spec.write_text(json.dumps({**source, "runtime": str(runtime)}))

        socket = sockets / f".s.PGSQL.{pg['port']}"
        alias = self.root / socket.name
        os.link(socket, alias)
        metadata = socket.stat()
        endpoint = {str(path): [metadata.st_dev, metadata.st_ino] for path in (socket, alias)}
        with acquire(self.root, self.root.name) as lease:
            record = dict(state="RUNNING", root=str(self.root), nonce=lease.nonce, sockets=endpoint,
                          postgres=dict(port=pg["port"], database=pg["database"], user=pg["role"], data_directory=str(data)))

            def witness(*args, **kwargs):
                code, output = self.run_cli("down")
                self.assertEqual((code, json.loads(output)["status"]), (5, "DEFERRED_BUSY"))
                return record

            with patch.object(keeper, "request", side_effect=witness):
                code, output = self.run_cli("state-copy", "--source", str(self.spec))
        self.assertEqual(code, 0, output)
        self.assertRegex(output, r"^STATE_COPY rows=5 tables=5 source_at=\d{4}-\d\d-\d\dT[^ ]+Z$")
        rows = state_copy._psql(target, self.home, """
            SELECT tokens, discord_token_hash IS NULL FROM state_copy.sessions;
            SELECT token_hash, canonical_seal FROM state_copy.channel_recovery_custody;
            SELECT user_text FROM state_copy.intake_outbox;
            SELECT target, content, status FROM state_copy.message_outbox;
            SELECT lock_key <> 'fixture private value', metadata FROM state_copy.resource_locks;
            SELECT count(*) FROM public.message_outbox;
        """)
        self.assertEqual(rows, ["42|t", "[redacted]|{}", "[redacted]", "[redacted]|[redacted]|pending", "t|{}", "0"])
        copied = self.root / "state-copy/runtime"
        for path in (queue / "1001.json", runtime / "injected_frames.json"):
            self.assertEqual((copied / path.relative_to(runtime)).read_bytes(), path.read_bytes())

        stop_target()
        alias.unlink()
        code, output = self.run_cli("down")
        self.assertEqual(code, 0, output)
        self.assertFalse(self.root.exists())
        self.assertTrue(queue.is_dir())
