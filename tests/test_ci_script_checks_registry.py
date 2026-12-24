from __future__ import annotations

import contextlib
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts.ci import python_source_quality as quality
from scripts.ci.script_check_registry import CHECKS_DIR, RUNNER, check_files


ROOT = Path(__file__).resolve().parents[1]
SHARED_SOURCES = (Path("scripts/ci/script_check_timing.sh"), Path("scripts/ci/script_check_inputs.py"))
REGISTRATION = re.compile(r'if run_check ([a-z][a-z0-9]*) "([^"$`\\]*)"; then')
SPLIT_INVENTORY = (
    ('guards', 'Large file guard'),
    ('guards', 'Giant script line caps (#9110)'),
    ('guards', 'shellcheck scripts'),
    ('guards', 'Python source quality'),
    ('guards', 'User feature map static check'),
    ('guards', 'Rust dependency advisories'),
    ('guards', 'Isolated instance declaration tests'),
    ('guards', 'Claude login binding tests'),
    ('cargo', 'Isolated instance credential binary tests'),
    ('guards', 'PG audit guard'),
    ('guards', 'Writer namespace Windows exact-target runner fixtures (#5670)'),
    ('guards', 'Test wait cap source check'),
    ('guards', 'CI setup-node reads .nvmrc'),
    ('guards', 'GitHub Actions are pinned to commit SHAs'),
    ('guards', 'Postgres migration checksum guard'),
    ('guards', 'message_outbox validated-insert guard (#4424)'),
    ('guards', 'Directory fsync single-path guard'),
    ('guards', 'TUI output shadow write-zero census'),
    ('guards', 'Recorded settlement isolation (#9054)'),
    ('guards', 'Alert dedupe/authority/routing wiring contract (#4448/#4449)'),
    ('guards', 'State/lint hardening guard'),
    ('guards', 'Destructive call-site per-file ratchet (#5071 T3-A4)'),
    ('guards', 'Reachability row-independence + change-surface gate (#5071 T4-B1)'),
    ('guards', 'Reachability judgment-authority source lint'),
    ('guards', 'Operator routine scripts must stay out of git (docs/source-of-truth.md)'),
    ('guards', 'Repo agent contract files must stay out of git (docs/source-of-truth.md)'),
    ('guards', 'External toolchain draft/approval/smoke tests (#4555)'),
    ('windows', 'Windows GNU workspace compile'),
    ('guards', 'Crate split equivalence check tests'),
    ('guards', 'await_holding_lock ratchet guard'),
    ('guards', 'Durable frontier writer per-file call-site allowlist (#5071)'),
    ('contracts', 'Input thread mapping census'),
    ('guards', 'Discord REST admission (#10742)'),
    ('guards', 'Dependency crate test-only cfg ratchet'),
    ('guards', 'Production-only Rust cfg ratchet (#9106)'),
    ('guards', 'TUI O activation and retired panel boot wiring'),
    ('guards', 'Config snapshot disk-reader zero guard'),
    ('guards', 'Dormant boot retirement census'),
    ('guards', 'Intake-outbox done writer per-file call-site allowlist (#5071 T2)'),
    ('guards', 'Comment-only change checker self-tests'),
    ('guards', 'Hotfile LOC ratchet guard (#3565)'),
    ('guards', 'Dead-code suppression ratchet'),
    ('guards', 'Const bool switch ratchet'),
    ('guards', 'Rust try_get swallow ratchet (#9104)'),
    ('guards', 'Retired PostgreSQL bridge symbols'),
    ('guards', 'Retired pipe runtime symbols'),
    ('guards', 'Environment bool single parser'),
    ('guards', 'Discord log field-key drift guard (#4218)'),
    ('guards', 'Inflight blind-save ratchet guard (#4259)'),
    ('guards', 'CI runner hardening guard'),
    ('guards', 'CI Main wait and fallback contracts (#9807)'),
    ('guards', 'PR infrastructure failure rerun classifier (#4392/#5207)'),
    ('guards', 'Lib test build and clippy swap + memory probe contract'),
    ('guards', 'CI timeout wrapper tests (#4413)'),
    ('guards', 'Relay-authority fixed mutation gate (#5071)'),
    ('guards', 'Relay-authority mutation wiring digest (#5997)'),
    ('guards', 'TUI relay e2e harness unit tests (#5065/#5997)'),
    ('guards', 'Relay-authority named-target floor contract (#5071)'),
    ('contracts', 'User feature map source contract'),
    ('contracts', 'User feature map generation contract'),
    ('contracts', 'Fast compile check PR/main/nightly split contract (#4747)'),
    ('contracts', 'Script checks shard ownership + result mirror contract'),
    ('contracts', 'Union list merge guard and required CI contract'),
    ('contracts', 'Script checks input selection contract'),
    ('contracts', 'Statechart index source contract'),
    ('contracts', 'Statechart index generator tests'),
    ('contracts', 'Giant deadline warning reporter contract'),
    ('contracts', 'Nested libtest declarations'),
    ('contracts', 'Unfiltered cargo test in main, nightly and Windows warm'),
    ('cargo', 'Shared lib test artifact and PG15 lane gate'),
    ('contracts', 'Rust test source wiring and PG classification'),
    ('contracts', 'D4-B acceptance manifest (#5340)'),
    ('contracts', 'New production file comment-ratio gate'),
    ('cargo', 'Process-global Mutex<()> poison-recovery gate (#5185)'),
    ('contracts', 'Test ROOT file-reference policy'),
    ('contracts', 'High-risk recovery path-filter selection contract (#5232)'),
    ('contracts', 'Scratch file guard'),
    ('contracts', 'Path integrity check'),
    ('contracts', 'Portable deployable path lint'),
    ('contracts', 'PG tunnel supervisor tests'),
    ('contracts', 'Session anchor CLI tests'),
    ('contracts', 'Build token serialization tests (#5663)'),
    ('contracts', 'Build token fairness tests (#5968)'),
    ('cargo', 'vistool end-to-end on a cargo fixture'),
    ('cargo', 'Release Cargo witness cache parity'),
    ('guards', 'Generate inventory docs (refresh workspace; gate source-of-truth invariants, #3036)'),
    ('guards', 'Generate env + CLI reference docs (README source-of-truth tables)'),
    ('contracts', 'Inventory prod/test split regression tests (#4394)'),
    ('contracts', 'Structural Clippy allow occurrence ratchet (#4519)'),
    ('contracts', 'API docs coverage gate (#3719)'),
    ('guards', 'Contract symbol-ref doc<->code sync gate (#4268)'),
    ('guards', 'Agent maintenance freshness gate (warn, #1432; targeted hard gates)'),
    ('contracts', 'Repository source shell contracts'),
    ('cargo', 'Shell test suites (tests/*.sh)'),
    ('guards', 'Agent maintenance freshness tests'),
    ('contracts', 'Maintainability audit tests'),
    ('guards', 'Low-level accessor ratchet tests'),
    ('guards', 'Rust SQL inventory tests'),
    ('guards', 'Repeated condition advisory tests'),
    ('contracts', 'Maintainability audit'),
    ('contracts', 'Landing regeneration contracts'),
    ('guards', 'Error string ratchet (#9101)'),
    ('guards', 'Production PR cap'),
    ('contracts', 'Config example top-level keys (#9111)'),
    ('guards', 'Check generated documentation at PR head'),
    ('guards', 'Dashboard response parser ratchet (#9108)'),
    ('guards', 'dashboard build/test'),
    ('cargo', 'Prompt correction evaluation runner tests'),
    ('cargo', 'Decision ask recommendation helper tests (#8211)'),
    ('cargo', 'Remote agent mailbox sidecar contracts'),
    ('cargo', 'Tracker usage ingest adapter'),
)


def clean_env() -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith("SCRIPT_CHECK_")}
    env.pop("GITHUB_STEP_SUMMARY", None)
    return env


def run_runner(root: Path, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["bash", str(root / RUNNER), *args], cwd=root, env={**clean_env(), **extra},
                          capture_output=True, text=True, timeout=120)


def listed(root: Path) -> list[tuple[str, str]]:
    done = run_runner(root, SCRIPT_CHECK_LIST="1")
    if done.returncode:
        raise AssertionError(done.stdout + done.stderr)
    return [(shard, title) for shard, title in (line.split("\t", 1) for line in done.stdout.splitlines())]


def registration(path: Path) -> tuple[str, str]:
    lines = path.read_text(encoding="utf-8").splitlines()
    opened = [(match[1], match[2]) for line in lines if (match := REGISTRATION.fullmatch(line))]
    if len(opened) != 1 or not REGISTRATION.fullmatch(lines[0]) or lines[-1] != "fi":
        raise AssertionError(f"{path.name} must hold exactly one run_check block")
    return opened[0]


def runner_root(root: Path) -> Path:
    for relative in (RUNNER, *SHARED_SOURCES):
        (root / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, root / relative)
    (root / CHECKS_DIR).mkdir()
    return root / CHECKS_DIR


def ran(done: subprocess.CompletedProcess[str]) -> list[str]:
    if done.returncode:
        raise AssertionError(done.stdout + done.stderr)
    return [line for line in done.stdout.splitlines() if line.startswith("ran ")]


class ScriptCheckRegistry(unittest.TestCase):
    def test_split_inventory_keeps_every_check_in_shard_order(self) -> None:
        self.assertEqual(listed(ROOT), list(SPLIT_INVENTORY))

    def test_each_file_registers_one_unique_check_in_file_name_order(self) -> None:
        rows = [registration(path) for path in check_files(ROOT)]
        titles = [title for _, title in rows]
        self.assertEqual(sorted(title for title in set(titles) if titles.count(title) > 1), [])
        self.assertEqual(listed(ROOT), rows)

    def test_quality_guard_failure_is_fatal_and_requires_candidate_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            block = "0015-python-source-quality.sh"
            shutil.copy2(ROOT / CHECKS_DIR / block, checks / block)
            (checks.parent / "python_source_quality.py").write_text("raise SystemExit(17)\n")
            result = run_runner(root, "--check", "Python source quality", PYTHONPATH="")
            self.assertEqual(result.returncode, 17, result.stdout + result.stderr)
        merge, parent, head = "1" * 40, "2" * 40, "3" * 40
        event = {"GFP_EVENT_NAME": "pull_request", "GFP_CANDIDATE_SHA": merge,
                 "GFP_HEAD_SHA": head, "GFP_BASE_SHA": parent}
        with patch.dict(os.environ, event), patch.object(
            quality, "git", side_effect=[merge, f"{merge} {parent} {head}", merge, f"{merge} {parent} {parent}"]
        ):
            self.assertEqual(quality.comparison_base(), parent)
            with self.assertRaises(RuntimeError):
                quality.comparison_base()

    def test_python_quality_rejects_missing_tools_or_invalid_reports(self) -> None:
        self.assertEqual(set(quality.TYPED), {
            "scripts/ci/python_source_quality.py", "scripts/ci/script_check_registry.py",
            "scripts/ci/script_check_inputs.py", "tests/test_ci_script_checks_registry.py",
        })
        with patch.object(quality, "TYPED", ()), self.assertRaises(ValueError):
            quality.check_types()
        with patch.object(subprocess, "check_output", side_effect=FileNotFoundError()), self.assertRaises(FileNotFoundError):
            quality.check_types()
        with self.assertRaises(ValueError):
            quality.scan([])
        for status, output in ((0, b""), (0, b"{}"), (1, b"[]"), (2, b"[]")):
            with self.subTest(status=status, output=output), patch.object(
                subprocess, "run", return_value=subprocess.CompletedProcess([], status, stdout=output)
            ), self.assertRaises(ValueError):
                quality.diagnostics(["tests/example.py"])

    def test_quality_baselines_allow_only_existing_diagnostics_with_multiplicity(self) -> None:
        key = "tests/example.py:F401:" + "a" * 64
        previous = json.dumps([key]).encode()
        for path in (quality.RUFF, quality.HOOKS):
            for rows in ([], [key], [key, key], [key[:-1] + "b"]):
                contents = {quality.RUFF: previous, quality.HOOKS: previous, path: json.dumps(rows).encode()}
                with self.subTest(path=path, rows=rows), patch.object(
                    quality, "git", return_value="\n".join(contents)
                ), patch.object(Path, "read_bytes", autospec=True, side_effect=lambda p: contents[str(p)]), patch.object(
                    subprocess, "check_output", return_value=previous
                ):
                    if rows in ([], [key]):
                        quality.approved("parent")
                    else:
                        with self.assertRaises(ValueError):
                            quality.approved("parent")
        with patch.object(quality, "git", return_value=""), patch.object(Path, "read_bytes", return_value=previous):
            with self.assertRaises(ValueError):
                quality.approved("parent")

    def test_adding_a_check_is_one_new_file(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-registry-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            self.assertNotEqual(run_runner(root, SCRIPT_CHECK_LIST="1").returncode, 0)
            for name, shard, title in (("0010-first.sh", "guards", "fixture first"),
                                       ("0030-other.sh", "census", "fixture other"),
                                       ("0020-added.sh", "guards", "fixture added")):
                (checks / name).write_text(f'if run_check {shard} "{title}"; then\necho "ran {title}"\nfi\n')
            self.assertEqual((root / RUNNER).read_bytes(), (ROOT / RUNNER).read_bytes())
            self.assertEqual(listed(root), [("guards", "fixture first"), ("guards", "fixture added"),
                                            ("census", "fixture other")])
            summary = root / "summary"
            summary.write_text("existing\n")
            done = run_runner(root, "--shard", "guards", GITHUB_STEP_SUMMARY=str(summary))
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(summary.read_text(), "existing\n")
            self.assertNotIn("FAILED_CHECKS:", done.stdout)
            self.assertEqual([line for line in done.stdout.splitlines() if line.startswith("ran ")],
                             ["ran fixture first", "ran fixture added"])
            timed = [line.split("\t")[4] for line in done.stdout.splitlines()
                     if line.startswith("SCRIPT_CHECK_TIME\t")]
            self.assertEqual(timed, ["fixture first", "fixture added"])
            (checks / "0040-fail.sh").write_text('if run_check guards "fixture fail"; then\n( exit 3 )\nfi\n')
            failed = run_runner(root, "--shard", "guards")
            self.assertEqual(failed.returncode, 3, failed.stderr)
            self.assertIn("::error title=fixture fail::FAIL: fixture fail", failed.stdout.splitlines())
            self.assertIn("SCRIPT_CHECK_TIME\tguards\tfail rc=3\t", failed.stdout)
            (checks / "0040-fail.sh").unlink()
            (checks / "0005-stray.sh").write_text('echo "stray fixture"\n')
            for shard in ("guards", "census"):
                with self.subTest(shard=shard):
                    stray = run_runner(root, "--shard", shard)
                    self.assertNotEqual(stray.returncode, 0)
                    self.assertIn("invalid script check registration", stray.stderr)
                    self.assertNotIn("stray fixture", stray.stdout)
                    self.assertNotIn("ran fixture first", stray.stdout)

    def test_checks_overlap_without_mixing_output_except_inside_one_serial_group(self) -> None:
        meet = {"one": 'echo here > meet-one\nread -r _ < meet-two\n',
                "two": 'read -r _ < meet-one\necho here > meet-two\n'}
        alone = '# serial-group: shared-port\nmkdir "$PWD/busy"\nsleep 0.3\nrmdir "$PWD/busy"\n'
        report = 'echo "ran {me}"\necho "error {me}" >&2\ntouch "$TMPDIR/own"\ntest "$(ls "$TMPDIR")" = own\nrm "$TMPDIR/own"\n'
        with tempfile.TemporaryDirectory(prefix="script-check-parallel-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            names = ("one", "two", "three", "four")
            for name in meet:
                os.mkfifo(root / f"meet-{name}")
            for index, me in enumerate(names):
                body = meet.get(me, alone)
                (checks / f"00{index}0-{me}.sh").write_text(
                    f'if run_check guards "{me}"; then\n{body}{report.format(me=me)}fi\n')
            done = run_runner(root, "--shard", "guards")
            self.assertEqual(ran(done), [f"ran {me}" for me in names])
            self.assertEqual(done.stderr.splitlines(), [f"error {me}" for me in names])
            invalid = run_runner(root, "--shard", "guards", SCRIPT_CHECK_JOBS="0")
            self.assertNotEqual(invalid.returncode, 0)
            self.assertNotIn("ran one", invalid.stdout)

    def test_killed_check_group_fails_without_hanging(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-killed-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            (checks / "0010-killed.sh").write_text(
                'if run_check guards "killed"; then\nkill -KILL 0\nfi\n')
            with subprocess.Popen(["bash", str(root / RUNNER), "--shard", "guards"], cwd=root,
                                  env=clean_env(), start_new_session=True, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True) as run:
                try:
                    stdout, stderr = run.communicate(timeout=8)
                except subprocess.TimeoutExpired:
                    os.killpg(run.pid, 15)
                    self.fail("runner hung after its worker group was killed")
            self.assertEqual(run.returncode, 137, stdout + stderr)

    def test_finished_check_does_not_wait_on_a_log_follower_that_missed_term(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-follower-") as tmp:
            root = Path(tmp)
            (runner_root(root) / "0010-one.sh").write_text(
                'if run_check guards "fixture one"; then\nsleep 1\necho "ran one"\nfi\n')
            tail, pids = root / "bin/tail", root / "pids"
            tail.parent.mkdir()
            tail.write_text(f"#!/bin/sh\ntrap '' TERM\necho $$ >> '{pids}'\nexec '{shutil.which('tail')}' \"$@\"\n")
            tail.chmod(0o755)
            with subprocess.Popen(["bash", str(root / RUNNER), "--shard", "guards"], cwd=root,
                                  env={**clean_env(), "PATH": f"{tail.parent}:{os.environ['PATH']}"},
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as run:
                try:
                    stdout, stderr = run.communicate(timeout=20)
                except subprocess.TimeoutExpired:
                    for pid in pids.read_text().split():
                        with contextlib.suppress(ProcessLookupError):
                            os.kill(int(pid), signal.SIGKILL)
                    self.fail("runner hung on a log follower after its check had finished")
            self.assertEqual((run.returncode, stderr), (0, ""))
            self.assertIn("ran one", stdout.splitlines())

    def test_contracts_classification_leaves_no_temporary_files(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-classify-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            shutil.copy2(next((ROOT / CHECKS_DIR).glob("0650-*.sh")), checks)
            (checks.parent / "rust_test_sources.py").write_text("")
            (checks.parent / "pg_test_classifier.py").write_text(
                'import pathlib, sys\npathlib.Path(sys.argv[sys.argv.index("--json-out") + 1]).write_text("{}")\n')
            scratch = root / "scratch"
            scratch.mkdir()
            done = run_runner(root, "--shard", "contracts", TMPDIR=str(scratch))
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            self.assertIn("Rust test source wiring and PG classification", done.stdout)
            self.assertEqual(list(scratch.iterdir()), [])

    def test_failure_is_logged_while_an_earlier_check_still_hangs(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-hang-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            os.mkfifo(root / "release")
            (checks / "0010-hang.sh").write_text(
                'if run_check guards "hang"; then\necho "hang waits" >&2\nread -r _ < release\necho "ran hang"\nfi\n')
            (checks / "0020-broken.sh").write_text(
                'if run_check guards "broken"; then\necho "ran broken"\n'
                'echo "FAIL: test_broken (fixture.Tests.test_broken)" >&2\nexit 5\nfi\n')
            with subprocess.Popen(["bash", str(root / RUNNER), "--shard", "guards"], cwd=root, env=clean_env(),
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as run:
                assert run.stderr is not None
                release = os.open(root / "release", os.O_RDWR)
                watchdog = threading.Timer(30, os.write, (release, b"go\n"))
                watchdog.start()
                wanted = {"hang waits", "FAIL: test_broken (fixture.Tests.test_broken)"}
                while wanted and (line := run.stderr.readline()):
                    wanted.discard(line.rstrip("\n"))
                logged_while_hanging = watchdog.is_alive()
                watchdog.cancel()
                os.write(release, b"go\n")
                stdout, _ = run.communicate(timeout=60)
                os.close(release)
            self.assertTrue(logged_while_hanging)
            self.assertEqual(run.returncode, 5, stdout)
            self.assertEqual([line for line in stdout.splitlines() if line.startswith("ran ")],
                             ["ran hang", "ran broken"])

    def test_shard_runs_all_checks_after_failure_and_reports_every_failure(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-failures-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            summary = root / "summary"
            for name, shard, title, body in (
                ("0010", "guards", "first", "(exit 3)\necho unreachable"),
                ("0020", "guards", "middle", "echo ran-middle"),
                ("0030", "guards", "last", "exit 7"),
                ("0040", "census", "other", "echo wrong-shard"),
            ):
                stderr = f"printf '%s\\n' '{'=' * 70}' 'FAIL: test_{title} (fixture.Tests.test_{title})' >&2"
                (checks / f"{name}.sh").write_text(f'if run_check {shard} "{title}"; then\n{stderr}\n{body}\nfi\n')
            done = run_runner(root, "--shard", "guards", GITHUB_STEP_SUMMARY=str(summary))
            self.assertEqual(done.returncode, 3, done.stdout + done.stderr)
            lines = done.stdout.splitlines()
            self.assertEqual([line for line in lines if line.startswith("::error")],
                             ["::error title=first::FAIL: first", "::error title=last::FAIL: last"])
            self.assertIn("ran-middle", lines)
            self.assertNotIn("unreachable", lines)
            self.assertNotIn("wrong-shard", lines)
            timings = [line.split("\t") for line in lines if line.startswith("SCRIPT_CHECK_TIME\t")]
            self.assertEqual([(row[1], row[2], row[4]) for row in timings],
                             [("guards", "fail rc=3", "first"), ("guards", "ok", "middle"),
                              ("guards", "fail rc=7", "last")])
            tests = [f"FAILED_TESTS: fixture.Tests.test_{name}" for name in ("first", "last")]
            self.assertEqual([line for line in lines if line.startswith("FAILED_TESTS:")], tests)
            self.assertEqual(lines[-1], "FAILED_CHECKS: first | last")
            self.assertEqual(summary.read_text().splitlines(),
                             ["FAIL: first", tests[0], "FAIL: last", tests[1], lines[-1]])
            middle = checks / "0020.sh"
            middle.write_text(middle.read_text() + "echo stray-outside\n")
            bad = run_runner(root, "--shard", "guards")
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("runs outside a run_check block", bad.stderr)
            self.assertNotIn("stray-outside", bad.stdout.splitlines())
            self.assertNotIn("=== last ===", bad.stdout.splitlines())

    def test_duplicate_titles_fail_before_listing_or_executing_any_check(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-duplicate-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            initial, other = checks / "0010-first.sh", checks / "0020-other.sh"
            initial.write_text('if run_check guards "same title"; then\necho "ran first"\nfi\n')
            for shard in ("guards", "contracts"):
                other.write_text(f'if run_check {shard} "same title"; then\necho "ran other"\nfi\n')
                for args, env in (((), {}), ((), {"SCRIPT_CHECK_LIST": "1"}),
                                  (("--check", "same title"), {}), (("--shard", "guards"), {})):
                    with self.subTest(shard=shard, args=args, env=env):
                        done = run_runner(root, *args, **env)
                        self.assertNotEqual(done.returncode, 0)
                        self.assertIn("duplicate script check title same title", done.stderr)
                        self.assertIn(initial.name, done.stderr)
                        self.assertIn(other.name, done.stderr)
                        self.assertEqual(done.stdout, "")

    def test_two_blocks_in_one_fragment_fail_before_dispatch(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-multiple-") as tmp:
            root = Path(tmp)
            path = runner_root(root) / "0010-two-checks.sh"
            path.write_text('if run_check guards "first"; then\necho "ran first"\nfi\n'
                            'if run_check guards "second"; then\necho "ran second"\nfi\n')
            done = run_runner(root, "--check", "first")
            self.assertNotEqual(done.returncode, 0)
            self.assertIn(f"multiple script check registrations in scripts/ci/checks.d/{path.name}", done.stderr)
            self.assertEqual(done.stdout, "")

    def test_adding_a_self_test_is_one_new_file(self) -> None:
        with tempfile.TemporaryDirectory(prefix="script-check-self-test-") as tmp:
            root = Path(tmp)
            checks = runner_root(root)
            (checks / "0010-source.sh").write_text('if run_check guards "fixture source"; then\necho "ran source"\nfi\n')
            (checks / "0020-self.sh").write_text('if run_check guards "fixture self-test"; then\n'
                                                 '# self-test-inputs: fixture/inputs/** @script-tests\n'
                                                 'echo "ran self-test"\nfi\n')
            for relative in (RUNNER, *SHARED_SOURCES):
                self.assertEqual((root / relative).read_bytes(), (ROOT / relative).read_bytes())

            def pull_request(*paths: str) -> dict[str, str]:
                return {"GITHUB_EVENT_NAME": "pull_request", "SCRIPT_CHECK_CHANGES_RESULT": "success",
                        "SCRIPT_CHECK_CHANGED_FILES": json.dumps(list(paths))}

            unrelated = run_runner(root, "--shard", "guards", **pull_request("src/unrelated.rs"))
            self.assertEqual(ran(unrelated), ["ran source"])
            order = [unrelated.stdout.index(text) for text in
                     ("ran source", "=== fixture self-test ===", "skipped: 입력 변경 없음 (")]
            self.assertEqual(order, sorted(order))
            for changed in ("fixture/inputs/nested/a.py", "scripts/helper.py"):
                with self.subTest(changed=changed):
                    selected = run_runner(root, "--shard", "guards", **pull_request(changed))
                    self.assertEqual(ran(selected), ["ran source", "ran self-test"])
            nightly = run_runner(root, "--shard", "guards", GITHUB_EVENT_NAME="schedule",
                                 SCRIPT_CHECK_SELF_TESTS_ONLY="1")
            self.assertEqual(ran(nightly), ["ran self-test"])


if __name__ == "__main__":
    unittest.main()
