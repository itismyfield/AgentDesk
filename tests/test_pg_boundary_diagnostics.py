"""Executable boundary-diagnostics contracts and regressions for the N1 review findings."""
from __future__ import annotations

import contextlib
import copy
import functools
import inspect
import io
import json
import os
from pathlib import Path
import select
import selectors
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

import yaml
from tests.test_nightly_repair import ROOT, NIGHTLY, PG_STEP, PG_CARGO
from tests.test_nightly_repair import load_module, step_of, workflow_triggers

HELPER = ROOT / "scripts/ci/pg-resource-diagnostics.py"
M = load_module("pg_boundary_diagnostics", HELPER)
GATE = "github.event_name == 'workflow_dispatch' && inputs.resource_diagnostics == true"
VERIFY = "Verify PostgreSQL resource diagnostics"
ARGV = PG_CARGO.removeprefix("cargo ")
MEM = dict(zip(M.MEMORY_KEYS, (16000, 9000, 4000, 3900)))
META = {"run_id": "9001", "run_attempt": "1", "commit_sha": "c" * 40, "container": "agentdesk-postgres"}
IDENTITY = ["--run-id", "9001", "--run-attempt", "1", "--commit-sha", "c" * 40]
STATE = {"Status": "running", "ExitCode": 0, "OOMKilled": False, "Error": "", "scope": "postgres-container-only"}
SENTINEL = "import threading; threading.Event().wait(600)"


def valid_records(status=0):
    records = []
    for index, phase in enumerate(("before", "exit"), 1):
        disk = {"requested_path": "/w/target", "measured_path": "/w", "total_mib": 20000, "free_mib": 10000}
        records.append({"kind": "snapshot", "coverage": "boundary-only", "phase": phase,
                        "sequence": index, "owner_status": None if index == 1 else status,
                        "metadata": copy.deepcopy(META), "memory": dict(MEM),
                        "filesystems": {"workspace_target": dict(disk), "runner_temp": dict(disk)},
                        "pg_container": {"name": META["container"], "mem_usage": "64MiB / 15.6GiB;0.40%"},
                        "pg_container_state": dict(STATE) if index == 2 and status not in (0, 130, 143) else None,
                        "monotonic": float(index), "utc": f"2026-09-22T00:00:0{index}+00:00"})
    return records


@functools.cache
def scalar():
    return step_of(yaml.safe_load(NIGHTLY.read_text())["jobs"], "postgres_full", PG_STEP)["run"]


def wiring_problems(text):
    document = yaml.safe_load(text)
    jobs, problems = document["jobs"], []
    def need(condition, message):
        if not condition:
            problems.append(message)
    declared = ((workflow_triggers(document).get("workflow_dispatch") or {}).get("inputs") or {}).get("resource_diagnostics", {})
    need(declared.get("type") == "boolean", "boolean input")
    need(declared.get("default") is False, "default off")
    need(declared.get("required") is False, "optional input")
    pg = step_of(jobs, "postgres_full", PG_STEP) or {}
    check = step_of(jobs, "postgres_full", VERIFY) or {}
    need(pg.get("id") == "pg_cargo_test", "output producer")
    need((pg.get("env") or {}).get("PG_DIAG_ENABLED") == "${{ " + GATE + " }}", "exact enable gate")
    need(not pg.get("continue-on-error"), "non-advisory cargo")
    need(check.get("if") == "always() && " + GATE, "exact verification gate")
    need(check.get("timeout-minutes") == 1, "bounded verification")
    need(check.get("shell") == "bash", "verification shell")
    need(not check.get("continue-on-error"), "non-advisory verification")
    need((check.get("env") or {}).get("PG_DIAG_DIR") == "${{ steps.pg_cargo_test.outputs.diagnostics-dir }}", "output consumer")
    expected = ["python3", "-B", "scripts/ci/pg-resource-diagnostics.py", "verify", "--directory", "${PG_DIAG_DIR:-}",
                "--run-id", "${GITHUB_RUN_ID:-}", "--run-attempt", "${GITHUB_RUN_ATTEMPT:-}", "--commit-sha", "${GITHUB_SHA:-}"]
    need(shlex.split(check.get("run", "").replace("\\\n", "")) == expected, "executable verifier")
    names = [s.get("name") for s in jobs["postgres_full"]["steps"]]
    need(VERIFY in names and names.index(PG_STEP) < names.index(VERIFY) < names.index("Stop PostgreSQL service"), "verification order")
    return problems


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def read_lines(path):
    return path.read_text().splitlines() if path.is_file() else []


def run_verifier(directory, *, container=META["container"]):
    return subprocess.run(
        [sys.executable, "-B", str(HELPER), "verify", "--directory", str(directory), *IDENTITY],
        env={**os.environ, "POSTGRES_SERVICE_CONTAINER": container},
        capture_output=True, text=True, timeout=30,
    )


@contextlib.contextmanager
def launch(script=None, *, enabled=True, mode="ok", broken=None, container="", cargo_gate=None):
    with tempfile.TemporaryDirectory() as raw:
        d = Path(raw)
        (d / "bin").mkdir()
        (d / "temp").mkdir()
        (d / "not-directory").touch()
        bodies = {
            "cargo": '#!/bin/bash\nprintf "%s\\n" "$*" >> "$CASE/argv"\ntouch "$CASE/running"\n'
                     'case "$MODE" in\n fail) exit 101;;\n term) kill -TERM $$;;\n int) kill -INT $$;;\n'
                     ' hang) printf R >&"$CASE_CARGO_GATE"; read -r _ <&"$CASE_CARGO_GATE";;\nesac\n',
            "docker": '#!/bin/bash\nprintf "%s\\n" "$*" >> "$CASE/docker"\n'
                      f'if [ "$BROKEN" = docker ]; then exec {shlex.quote(sys.executable)} '
                      '-c "import threading; threading.Event().wait(600)"; fi\n'
                      'if [ "$BROKEN" = state ] && [ "$1" = inspect ]; then echo \'{"Status":"not-a-container-state","ExitCode":0,"OOMKilled":false,"Error":""}\'; exit 0; fi\n'
                      'if [ "$1" = inspect ]; then echo \'{"Status":"running","ExitCode":0,"OOMKilled":false,"Error":""}\'; '
                      'else echo "64MiB / 15.6GiB;0.40%"; fi\n',
            "python3": f'#!{sys.executable}\nimport importlib.util,json,os,sys\nfrom pathlib import Path\n'
                       'args=[a for a in sys.argv[1:] if a not in ("-u","-B")]\n'
                       'with (Path(os.environ["CASE"])/"python").open("a") as f: f.write(str(os.getpid())+" "+" ".join(args)+"\\n")\n'
                       'if os.environ.get("BROKEN") == "python": sys.exit(7)\n'
                       'spec=importlib.util.spec_from_file_location("fixture_snapshot",args.pop(0))\n'
                       'm=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)\n'
                       f'm.memory=lambda: {MEM!r}\nsys.exit(m.main(args))\n'}
        for name, body in bodies.items():
            path = d / "bin" / name
            path.write_text(body)
            path.chmod(0o755)
        env = {**os.environ, "PATH": str(d / "bin") + os.pathsep + os.environ["PATH"], "CASE": str(d),
               "MODE": mode, "BROKEN": broken or "", "PG_DIAG_ENABLED": "true" if enabled else "false",
               "GITHUB_OUTPUT": str(d if broken == "output" else d / "output"),
               "RUNNER_TEMP": str(d / ("not-directory" if broken == "temp" else "temp")),
               "GITHUB_WORKSPACE": str(ROOT), "GITHUB_RUN_ID": "9001", "GITHUB_RUN_ATTEMPT": "1",
               "GITHUB_SHA": "c" * 40, "POSTGRES_SERVICE_CONTAINER": container}
        fds = ()
        if cargo_gate is not None:
            fds = (cargo_gate.fileno(),)
            env["CASE_CARGO_GATE"] = str(fds[0])
        (d / "step.sh").write_text(script or scalar())
        with (d / "stdout").open("w") as out, (d / "stderr").open("w") as err:
            p = subprocess.Popen(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", str(d / "step.sh")],
                                 cwd=ROOT, env=env, stdout=out, stderr=err, start_new_session=True, pass_fds=fds)
            try:
                yield p, d
            finally:
                if p.poll() is None:
                    os.killpg(p.pid, signal.SIGTERM)
                    try:
                        p.wait(timeout=30)
                    except subprocess.TimeoutExpired:
                        os.killpg(p.pid, signal.SIGKILL)
                        p.wait(timeout=30)


@contextlib.contextmanager
def launch_hung_cargo():
    owner, cargo = socket.socketpair()
    with owner, cargo, launch(mode="hang", cargo_gate=cargo) as (p, d):
        cargo.close()
        owner.settimeout(30)
        if owner.recv(1) != b"R":
            raise AssertionError("Cargo fixture did not signal readiness")
        yield p, d, owner


def outcome(p, d):
    p.wait(timeout=60)
    paths = [Path(line.split("=", 1)[1]) for line in read_lines(d / "output") if line.startswith("diagnostics-dir=")]
    records = [json.loads(line) for line in read_lines(paths[0] / "samples.jsonl")] if paths else []
    return SimpleNamespace(status=p.returncode, directory=paths[0] if paths else None,
                           argv=read_lines(d / "argv"), records=records,
                           python=read_lines(d / "python"), docker=read_lines(d / "docker"), stderr=(d / "stderr").read_text())


def runtime_problems(o, expected, enabled=True):
    problems = []
    if o.status != expected:
        problems.append("status changed")
    if o.argv != [ARGV]:
        problems.append("Cargo argv/count changed")
    if enabled and [r["phase"] for r in o.records] != ["before", "exit"]:
        problems.append("missing boundaries")
    if not enabled and (o.directory or o.records or o.python or o.docker):
        problems.append("disabled resource work")
    return problems


class BoundaryWiringTests(unittest.TestCase):
    def test_actual_wiring_and_structural_mutants(self):
        text = NIGHTLY.read_text()
        self.assertEqual(wiring_problems(text), [])
        changes = (("default: false", "default: true"), ("type: boolean", "type: string"),
                   ("required: false", "required: true"), (GATE, GATE.replace(" && ", " || ")),
                   ("${{ " + GATE + " }}", '"true"'), ("always() && " + GATE, "always()"),
                   ("timeout-minutes: 1\n", "timeout-minutes: 1\n        continue-on-error: true\n"),
                   ("id: pg_cargo_test", "continue-on-error: true\n        id: pg_cargo_test"),
                   ("steps.pg_cargo_test.outputs", "steps.wrong.outputs"),
                   ("python3 -B scripts/ci/pg-resource-diagnostics.py verify", "echo skipped"),
                   ('--directory "${PG_DIAG_DIR:-}"', '--directory "${{ steps.pg_cargo_test.outputs.diagnostics-dir }}"'))
        for old, new in changes:
            with self.subTest(mutant=old):
                mutated = text.replace(old, new)
                self.assertNotEqual(mutated, text)
                self.assertIsInstance(yaml.safe_load(mutated), dict)
                self.assertNotEqual(wiring_problems(mutated), [])


class BoundaryRuntimeTests(unittest.TestCase):
    def test_enabled_run_keeps_one_exact_cargo_invocation(self):
        with launch() as (p, d):
            o = outcome(p, d)
            self.assertEqual(runtime_problems(o, 0), [])
            self.assertEqual(o.records[-1]["phase"], "exit")
            self.assertEqual(o.records[-1]["owner_status"], 0)
            self.assertEqual([r["sequence"] for r in o.records], [1, 2])

    def test_default_fixture_reads_nightly_step_once_and_explicit_script_runs_as_given(self):
        scalar.cache_clear()
        with mock.patch(f"{__name__}.step_of", wraps=step_of) as lookup:
            for _ in range(2):
                with launch() as (p, d):
                    o = outcome(p, d)
                    self.assertEqual(runtime_problems(o, 0), [])
                    self.assertEqual(o.records[-1]["owner_status"], 0)
            with launch('printf "%s\\n" explicit > "$CASE/argv"\n') as (p, d):
                o = outcome(p, d)
                self.assertEqual((o.status, o.argv, o.records), (0, ["explicit"], []))
        self.assertEqual(lookup.call_count, 1)

    def test_cargo_status_is_preserved(self):
        for mode, status in (("ok", 0), ("fail", 101), ("int", 130), ("term", 143)):
            with self.subTest(mode=mode), launch(mode=mode) as (p, d):
                o = outcome(p, d)
                self.assertEqual(runtime_problems(o, status), [])
                self.assertEqual(o.records[-1]["owner_status"], status)
                self.assertEqual(len(o.python), 2)
                self.assertEqual(BoundaryVerifierTests().check(o.records), 0)
                self.assertEqual(sum(line.startswith("inspect ") for line in o.docker), int(status == 101))

    def test_disabled_run_starts_no_sampler_or_probe(self):
        with launch(enabled=False) as (p, d):
            o = outcome(p, d)
            self.assertEqual(runtime_problems(o, 0, False), [])
            self.assertEqual(o.records, [])
            self.assertIsNone(o.directory)
            self.assertEqual(o.docker, [])
            self.assertEqual(o.python, [])

    def test_diagnostic_failures_do_not_suppress_cargo(self):
        for broken in ("output", "temp", "python"):
            with self.subTest(broken=broken), launch(mode="fail", broken=broken) as (p, d):
                o = outcome(p, d)
                self.assertEqual(o.status, 101)
                self.assertEqual(o.argv, [ARGV])
                self.assertEqual(o.records, [])
                self.assertIn("unavailable", o.stderr)

    def test_unsupported_container_state_only_fails_verification(self):
        with launch(mode="fail", broken="state") as (p, d):
            o = outcome(p, d)
            self.assertEqual(runtime_problems(o, 101), [])
            self.assertEqual(o.records[-1]["pg_container_state"]["Status"], "not-a-container-state")
            self.assertEqual(BoundaryVerifierTests().check(o.records), 1)

    def test_runtime_mutants_are_rejected(self):
        base = scalar()
        changes = (("exit \"$status\"", "exit 0", "fail", 101, True),
                   ('local status=$?', 'true\nlocal status=$?', "fail", 101, True),
                   ('exit "$status"', 'exit "${snapshot_status:-0}"', "fail", 101, True),
                   (PG_CARGO, "true", "ok", 0, True), (PG_CARGO, PG_CARGO + '\n' + PG_CARGO, "ok", 0, True),
                   (PG_CARGO, 'if false; then\n' + PG_CARGO + '\nfi', "ok", 0, True),
                   ("--test e2e", "--all-targets", "ok", 0, True),
                   ('if [ "${PG_DIAG_ENABLED:-false}" = "true" ]; then', 'if true; then', "ok", 0, False))
        for old, new, mode, status, enabled in changes:
            with self.subTest(mutant=old), launch(base.replace(old, new), mode=mode, enabled=enabled) as (p, d):
                self.assertNotEqual(base.replace(old, new), base)
                self.assertNotEqual(runtime_problems(outcome(p, d), status, enabled), [])

    def test_samples_are_visible_while_cargo_is_still_running(self):
        with launch_hung_cargo() as (p, d, gate):
            streamed = [json.loads(line) for line in read_lines(d / "stdout") if line.startswith("{")]
            self.assertTrue(streamed)
            self.assertEqual(streamed[0]["phase"], "before")
            self.assertTrue((d / "running").is_file())
            self.assertIsNone(p.poll())
            gate.sendall(b"release\n")
            self.assertEqual(outcome(p, d).status, 0)
            self.assertTrue(all(not alive(int(row.split()[0])) for row in read_lines(d / "python")))

    def test_group_signals_preserve_status_and_leave_no_sampler(self):
        for received, status in ((signal.SIGINT, 130), (signal.SIGTERM, 143)):
            with self.subTest(signal=received), launch_hung_cargo() as (p, d, _gate):
                sentinel = subprocess.Popen([sys.executable, "-c", SENTINEL])
                try:
                    self.assertIn('"phase": "before"', (d / "stdout").read_text())
                    self.assertIsNone(p.poll())
                    first = read_lines(d / "python")
                    self.assertEqual(len(first), 1)
                    self.assertFalse(alive(int(first[0].split()[0])), "no persistent snapshot child during Cargo")
                    os.killpg(p.pid, received)
                    o = outcome(p, d)
                    self.assertEqual(runtime_problems(o, status), [])
                    self.assertEqual(o.records[-1]["owner_status"], status)
                    self.assertIsNone(sentinel.poll())
                finally:
                    sentinel.terminate()
                    sentinel.wait(timeout=30)

    def test_blocking_fixture_exits_after_owner_sigkill(self, *, wait_override=0.01):
        child = """
import sys
import threading

original_wait = threading.Event.wait

def observe_wait(event, timeout=None):
    print(f"ready {timeout}", flush=True)
    if sys.stdin.buffer.read(1) != b"R":
        raise RuntimeError("fixture was not released")
    return original_wait(event, float(sys.argv[2]) if sys.argv[2] else timeout)

threading.Event.wait = observe_wait
exec(sys.argv[1])
print("exited", flush=True)
"""
        spawn = "import subprocess, sys; subprocess.Popen(sys.argv[1:]).wait(timeout=30)"
        override = "" if wait_override is None else str(wait_override)
        with subprocess.Popen(
            [sys.executable, "-c", spawn, sys.executable, "-c", child, SENTINEL, override],
            start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        ) as owner:
            exited = False
            try:
                self.assertTrue(select.select([owner.stdout], [], [], 30)[0], "fixture did not enter wait")
                ready = owner.stdout.readline()
                self.assertTrue(ready.startswith(b"ready "), ready)
                owner.kill()
                self.assertEqual(owner.wait(timeout=30), -signal.SIGKILL)
                output, _ = owner.communicate(input=b"R", timeout=630 if wait_override is None else 30)
                self.assertEqual(output, b"exited\n")
                exited = True
                self.assertEqual(ready, b"ready 600\n")
            finally:
                if not exited:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(owner.pid, signal.SIGKILL)

    def test_owner_sigkill_leaves_incomplete_evidence(self):
        with launch_hung_cargo() as (p, d, _gate):
            directory = read_lines(d / "output")[0].split("=", 1)[1]
            p.kill()
            p.wait(timeout=30)
            try:
                check = run_verifier(directory)
                self.assertEqual(check.returncode, 1)
                self.assertEqual(len(read_lines(Path(directory, "samples.jsonl"))), 1)
            finally:
                os.killpg(p.pid, signal.SIGKILL)

    def test_runtime_probe_hangs_are_bounded_without_changing_cargo(self):
        self.assertLessEqual(inspect.signature(M.bounded_probe).parameters["timeout"].default, 2)
        with launch(mode="fail", broken="docker") as (p, d):
            o = outcome(p, d)
            self.assertEqual(runtime_problems(o, 101), [])
            self.assertEqual(o.records[0]["pg_container"]["error"], "timeout")
            self.assertEqual(o.records[-1]["pg_container"]["error"], "timeout")
            self.assertEqual(o.records[-1]["pg_container_state"]["error"], "timeout")
            self.assertEqual(BoundaryVerifierTests().check(o.records), 1)

    def test_container_override_and_empty_fallback(self):
        for override in ("", "custom-pg"):
            with self.subTest(container=override), launch(mode="fail", container=override) as (p, d):
                o = outcome(p, d)
                self.assertEqual(o.status, 101)
                self.assertTrue(all(line.endswith(override or "agentdesk-postgres") for line in o.docker))
                self.assertEqual(sum(line.startswith("inspect ") for line in o.docker), 1)
                self.assertTrue(all("--no-stream --format" in line for line in o.docker if line.startswith("stats ")))
                self.assertNotIn("{{json .State}}", "\n".join(o.docker))
                self.assertEqual(BoundaryVerifierTests().check(o.records, container=override), 0)


class BoundaryVerifierTests(unittest.TestCase):
    def check(self, records=None, *, raw=None, absent=False, container=META["container"]):
        with tempfile.TemporaryDirectory() as directory:
            if not absent:
                Path(directory, "samples.jsonl").write_text(raw if raw is not None else ''.join(json.dumps(r)+'\n' for r in records))
            target = str(Path(directory, "absent")) if absent == "directory" else directory
            p = run_verifier(target, container=container)
            self.assertNotIn("Traceback", p.stderr)
            return p.returncode

    def test_valid_boundaries_and_failure_postmortem(self):
        for status in (0, 101, 130, 143):
            self.assertEqual(self.check(valid_records(status)), 0)
        paths = (("/w/target", "/w"), ("/w/target", "/w/target"), ("./target", "."), (".", "."), ("/w/a/b/c", "/w"), ("/w", "/w"), ("/", "/"))
        for state, (requested, measured) in zip(M.SUPPORTED_STATES, paths):
            rows = valid_records(101)
            rows[-1]["pg_container_state"].update(Status=state, Error="OCI runtime error")
            for record in rows:
                record["filesystems"]["runner_temp"].update(requested_path=requested, measured_path=measured)
            self.assertEqual(self.check(rows), 0, (state, requested, measured))

    def test_missing_partial_stale_invalid_and_error_evidence(self):
        self.assertEqual(self.check(absent=True), 1)
        self.assertEqual(self.check(absent="directory"), 1)
        self.assertEqual(self.check(raw="{not json}\n"), 1)
        self.assertEqual(self.check(raw="x" * (M.FILE_CAP + 1)), 1)
        for records in ([], valid_records()[:1], valid_records()[1:], valid_records()[::-1], valid_records() * 2):
            self.assertEqual(self.check(records), 1)
        changes = [((1, "owner_status"), None), ((1, "owner_status"), -1), ((1, "owner_status"), True),
                   ((1, "phase"), "deadline"), ((1, "sequence"), 9), ((1, "kind"), "error"), ((1, "error"), "write-failed"),
                   ((1, "monotonic"), float("nan")), ((1, "monotonic"), -1), ((1, "monotonic"), True),
                   ((1, "utc"), "invalid"), ((1, "utc"), "2026-09-22T00:00:02"),
                   ((1, "monotonic"), 1799), ((1, "pg_container", "error"), "timeout"),
                   ((1, "pg_container", "mem_usage"), ""), ((1, "pg_container", "name"), "wrong"),
                   ((1, "filesystems"), {}), ((1, "memory", "error"), "unreadable"),
                   ((1, "pg_container_state"), {"error": "unexpected"})]
        for index in (0, 1):
            for key in ("run_id", "run_attempt", "commit_sha"):
                changes.append(((index, "metadata", key), "stale"))
            for key in M.MEMORY_KEYS:
                for invalid in (None, True, -1, "9000"):
                    changes.append(((index, "memory", key), invalid))
            for label in ("workspace_target", "runner_temp"):
                for key in ("requested_path", "measured_path", "free_mib", "total_mib"):
                    changes.append(((index, "filesystems", label, key), None))
                for key in ("requested_path", "measured_path"):
                    changes.append(((index, "filesystems", label, key), "/unrelated"))
        for path, value in changes:
            with self.subTest(field=path, value=value):
                rows = valid_records()
                target = rows
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value
                self.assertEqual(self.check(rows), 1)
        failed = valid_records(101)
        failed[-1]["pg_container_state"] = {"error": "timeout"}
        self.assertEqual(self.check(failed), 1)
        for bad in ("not-a-container-state", "", "Running", None):
            failed[-1]["pg_container_state"] = {**STATE, "Status": bad}
            self.assertEqual(self.check(failed), 1, bad)


class BoundaryProbeTests(unittest.TestCase):
    def test_probe_hang_descendants_and_output_allocation_bound(self):
        block = "import threading; threading.Event().wait(600)"
        child = (
            "import signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); "
            "print('R', end='', flush=True); " + block
        )
        real_popen = subprocess.Popen
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            for early in (False, True):
                with self.subTest(leader_exited=early), contextlib.ExitStack() as stack:
                    elapsed = 0.0
                    probe, lifetime = None, None
                    cleanup_waits = []
                    leader = f'import subprocess, sys; subprocess.Popen([sys.executable, "-c", {child!r}]); '
                    if not early:
                        leader += block
                    sentinel = real_popen([sys.executable, "-c", block])

                    class ClockedSelector(selectors.DefaultSelector):
                        def select(selector, timeout):
                            nonlocal elapsed
                            self.assertGreater(timeout, 0)
                            elapsed += timeout
                            self.assertLessEqual(elapsed, 0.5)
                            return []

                    def spawn(*args, **kwargs):
                        nonlocal probe, lifetime
                        probe = real_popen(*args, **kwargs)
                        lifetime = stack.enter_context(os.fdopen(os.dup(probe.stdout.fileno()), "rb", buffering=0))
                        self.assertTrue(select.select([lifetime], [], [], 30)[0], "descendant did not start")
                        self.assertEqual(lifetime.read(1), b"R")
                        if early:
                            probe.wait(timeout=30)
                        wait_for_leader = probe.wait

                        def wait(timeout):
                            cleanup_waits.append(timeout)
                            return wait_for_leader(timeout=30)

                        probe.wait = wait
                        return probe

                    try:
                        with mock.patch.object(M.subprocess, "Popen", side_effect=spawn), \
                             mock.patch.object(M.selectors, "DefaultSelector", ClockedSelector), \
                             mock.patch.object(M, "time", SimpleNamespace(monotonic=lambda: elapsed)):
                            result = M.bounded_probe([sys.executable, "-c", leader], timeout=.5)
                        self.assertEqual(result, {"error": "timeout"})
                        self.assertEqual(elapsed, 0.5)
                        self.assertEqual(cleanup_waits, [1.0])
                        self.assertTrue(select.select([lifetime], [], [], 30)[0], "descendant outlived probe")
                        self.assertEqual(lifetime.read(1), b"")
                        self.assertIsNone(sentinel.poll())
                    finally:
                        if probe is not None:
                            with contextlib.suppress(ProcessLookupError):
                                os.killpg(probe.pid, signal.SIGKILL)
                            probe.wait(timeout=30)
                            probe.stdout.close()
                            probe.stderr.close()
                        sentinel.terminate()
                        sentinel.wait(timeout=30)
            result = M.bounded_probe([sys.executable, "-c", 'import sys;sys.stdout.write("x"*(4*1024*1024))'])
            self.assertEqual(result, {"error": "output-limit"})
            self.assertIn("error", M.bounded_probe([str(d / "absent")]))

    def test_independent_sinks_and_resource_read_errors(self):
        class BrokenSink:
            def write(self, data):
                raise OSError("broken stdout")
            def flush(self):
                raise OSError("broken stdout")
        with tempfile.TemporaryDirectory() as raw:
            with contextlib.redirect_stdout(BrokenSink()):
                self.assertEqual(M.emit(valid_records()[0], raw), 1)
            self.assertEqual(len(read_lines(Path(raw, "samples.jsonl"))), 1)
            Path(raw, "samples.jsonl").unlink()
            Path(raw, "samples.jsonl").mkdir()
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(M.emit(valid_records()[0], raw), 1)
            self.assertEqual(json.loads(output.getvalue())["phase"], "before")
            meminfo = "\n".join(f"{key}: {value * 1024} kB" for key, value in zip(M.MEMINFO_KEYS, MEM.values()))
            with mock.patch.object(Path, "read_text", return_value=meminfo):
                self.assertEqual(M.memory(), MEM)
            with mock.patch.object(Path, "read_text", return_value="MemTotal: 1024 kB\n"):
                self.assertIn("error", M.memory())
            with mock.patch.object(Path, "read_text", side_effect=OSError("unreadable")):
                self.assertIn("error", M.memory())
            with mock.patch.dict(os.environ, {"GITHUB_WORKSPACE": raw, "RUNNER_TEMP": raw, "CARGO_TARGET_DIR": ""}):
                fields = M.filesystems()
                self.assertEqual(fields["workspace_target"]["measured_path"], raw)
                self.assertEqual(set(fields), {"workspace_target", "runner_temp"})
                with mock.patch.object(M.shutil, "disk_usage", side_effect=OSError("unreadable")):
                    self.assertIn("error", M.filesystems()["workspace_target"])


class PostgresServiceIsolation(unittest.TestCase):
    def start_with_available_image(self, available):
        with tempfile.TemporaryDirectory() as raw:
            docker = Path(raw, "docker")
            docker.write_text('#!/bin/sh\ncase "$1" in\n'
                              '  pull) [ "$2" = "$AVAILABLE" ];;\n'
                              '  run) printf "%s\\n" "$@" > run.args;;\nesac\n')
            docker.chmod(0o755)
            env = {"PATH": raw, "AVAILABLE": available, "POSTGRES_SERVICE_IMAGE": "postgres:17", "POSTGRES_SERVICE_PULL_ATTEMPTS": "1"}
            result = subprocess.run([shutil.which("bash"), ROOT / "scripts/ci/postgres-service.sh", "start"],
                                    cwd=raw, env=env, capture_output=True, timeout=10)
            return result.returncode, read_lines(Path(raw, "run.args"))

    def test_service_runs_pulled_mirror_when_hub_fails(self):
        mirror = "mirror.gcr.io/library/postgres:17"
        status, args = self.start_with_available_image(mirror)
        self.assertEqual(status, 0)
        self.assertIn(mirror, args)

    def test_all_image_pulls_failed_return_infrastructure_error(self):
        self.assertEqual(self.start_with_available_image("")[0], 70)

    def test_self_hosted_start_and_stop_never_touch_docker_with_shared_defaults(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            docker = root / "docker"
            docker.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$DOCKER_LOG"\n')
            docker.chmod(0o755)
            log = root / "docker.log"
            service = ROOT / "scripts/ci/postgres-service.sh"
            env = {**os.environ, "PATH": f"{root}{os.pathsep}{os.environ['PATH']}",
                   "RUNNER_ENVIRONMENT": "self-hosted", "DOCKER_LOG": str(log)}
            for port, container in (("", "agentdesk-postgres-r3"), ("15433", "")):
                for action in ("start", "stop"):
                    with self.subTest(port=port, container=container, action=action):
                        result = subprocess.run(["bash", str(service), action], capture_output=True, text=True,
                                                env={**env, "POSTGRES_SERVICE_PORT": port,
                                                     "POSTGRES_SERVICE_CONTAINER": container})
                        self.assertEqual(result.returncode, 64, result.stdout + result.stderr)
                        self.assertFalse(log.exists())

            for runner, port, container in (("github-hosted", "", ""),
                                            ("self-hosted", "15433", "agentdesk-postgres-r3")):
                with self.subTest(runner=runner):
                    log.unlink(missing_ok=True)
                    configured = {**env, "RUNNER_ENVIRONMENT": runner, "POSTGRES_SERVICE_PORT": port,
                                  "POSTGRES_SERVICE_CONTAINER": container}
                    for action in ("start", "stop"):
                        subprocess.run(["bash", str(service), action], check=True, capture_output=True, env=configured)
                    expected_container = container or "agentdesk-postgres"
                    commands = read_lines(log)
                    self.assertEqual(commands.count(f"rm -fv {expected_container}"), 2)
                    self.assertTrue(any(f"--publish 127.0.0.1:{port or '5432'}:5432" in line for line in commands))
                    self.assertIn(f"exec {expected_container} pg_isready -h 127.0.0.1 -U postgres -d postgres", commands)
                    # #8464: test DB lives in RAM without durability so parallel CI jobs do not saturate disk IO.
                    run = next(line for line in commands if line.startswith("run "))
                    self.assertIn("--tmpfs /var/lib/postgresql/data:rw,size=4g", run)
                    self.assertTrue(run.endswith("-c fsync=off -c synchronous_commit=off -c full_page_writes=off"), run)

    def run_with_archive_mocks(self, *, available="postgres:17", archive_bytes=None, image="postgres:17"):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            log = root / "docker.log"
            archive = root / "cache" / "postgres.tar.zst"
            if archive_bytes is not None:
                archive.parent.mkdir(parents=True, exist_ok=True)
                archive.write_bytes(archive_bytes)

            docker = root / "docker"
            docker.write_text(
                '#!/bin/sh\n'
                'case "$1" in\n'
                '  info|rm|exec) printf "%s\\n" "$*" >> "$DOCKER_LOG"; exit 0;;\n'
                '  pull) printf "%s\\n" "$*" >> "$DOCKER_LOG"; [ "$2" = "$AVAILABLE" ];;\n'
                '  tag) printf "%s\\n" "$*" >> "$DOCKER_LOG"; exit 0;;\n'
                '  save) printf "%s\\n" "$*" >> "$DOCKER_LOG"; printf "IMAGE:%s\\n" "$2";;\n'
                '  load)\n'
                '    IFS= read -r payload || exit 1\n'
                '    case "$payload" in\n'
                '      IMAGE:*) printf "load %s\\n" "$payload" >> "$DOCKER_LOG"; exit 0;;\n'
                '      *) printf "load-failed\\n" >> "$DOCKER_LOG"; exit 1;;\n'
                '    esac;;\n'
                '  run) printf "%s\\n" "$*" >> "$DOCKER_LOG"; printf "%s\\n" "$@" > run.args;;\n'
                'esac\n'
            )
            docker.chmod(0o755)

            zstd = root / "zstd"
            zstd.write_text(
                '#!/bin/sh\n'
                'if [ "$1" = "-dc" ]; then\n'
                '  content="$(cat "$2")"\n'
                '  case "$content" in\n'
                '    ZSTD:*) printf "%s\\n" "${content#ZSTD:}"; exit 0;;\n'
                '    *) exit 1;;\n'
                '  esac\n'
                'fi\n'
                'out=""\n'
                'while [ $# -gt 0 ]; do\n'
                '  if [ "$1" = "-o" ]; then out="$2"; shift 2; continue; fi\n'
                '  shift\n'
                'done\n'
                'IFS= read -r line || exit 1\n'
                'printf "ZSTD:%s\\n" "$line" > "$out"\n'
            )
            zstd.chmod(0o755)

            env = {
                "PATH": f"{root}{os.pathsep}/usr/bin{os.pathsep}/bin",
                "AVAILABLE": available,
                "DOCKER_LOG": str(log),
                "POSTGRES_SERVICE_IMAGE": image,
                "POSTGRES_SERVICE_IMAGE_ARCHIVE": str(archive),
                "POSTGRES_SERVICE_PULL_ATTEMPTS": "1",
            }
            result = subprocess.run(
                [shutil.which("bash"), ROOT / "scripts/ci/postgres-service.sh", "start"],
                cwd=raw,
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            return (
                result.returncode,
                read_lines(log),
                read_lines(root / "run.args"),
                archive.read_bytes() if archive.exists() else None,
            )

    def test_image_archive_hit_loads_cached_image_without_pull(self):
        status, commands, args, saved = self.run_with_archive_mocks(
            available="",
            archive_bytes=b"ZSTD:IMAGE:postgres:17\n",
        )
        self.assertEqual(status, 0)
        self.assertIn("load IMAGE:postgres:17", commands)
        self.assertFalse(any(cmd.startswith("pull ") for cmd in commands), commands)
        self.assertIn("postgres:17", args)
        self.assertEqual(saved, b"ZSTD:IMAGE:postgres:17\n")

    def test_image_archive_miss_pulls_mirror_tags_and_saves_archive(self):
        mirror = "mirror.gcr.io/library/postgres:17"
        status, commands, args, saved = self.run_with_archive_mocks(
            available=mirror,
            archive_bytes=None,
        )
        self.assertEqual(status, 0)
        self.assertIn(f"pull {mirror}", commands)
        self.assertIn(f"tag {mirror} postgres:17", commands)
        self.assertIn("save postgres:17", commands)
        self.assertIn("postgres:17", args)
        self.assertEqual(saved, b"ZSTD:IMAGE:postgres:17\n")

    def test_corrupt_image_archive_is_deleted_and_rebuilt_from_pull(self):
        status, commands, args, saved = self.run_with_archive_mocks(
            available="postgres:17",
            archive_bytes=b"corrupt-archive-bytes",
        )
        self.assertEqual(status, 0)
        self.assertIn("pull postgres:17", commands)
        self.assertIn("save postgres:17", commands)
        self.assertIn("postgres:17", args)
        self.assertEqual(saved, b"ZSTD:IMAGE:postgres:17\n")

        failed_status, _, _, deleted = self.run_with_archive_mocks(
            available="",
            archive_bytes=b"corrupt-archive-bytes",
        )
        self.assertEqual(failed_status, 70)
        self.assertIsNone(deleted)


if __name__ == "__main__":
    unittest.main()
