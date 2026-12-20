#!/usr/bin/env python3
"""Owners for the derived-signal build-token supervision (#5663).

Two earlier revisions hand-enumerated the terminating signals and shipped a
whitelist that missed eight signals, then missed SIGEMT. Each miss produced the
same failure: the wrapper died, its build stayed alive, and a second wrapper
took the token (`wrapper_rc=-7 / child_alive / second_rc=0`). These tests pin
the replacement contract -- the set is *derived* from `signal.Signals` -- and
reproduce the SIGEMT case end to end.

Canonical-token safety: every `run()` call passes `path=` a temporary token, and
subprocess drivers additionally rebind `build_token.run` to a
`functools.partial` bound to that temporary path so `main()` is covered too. The
drivers seal `os.open`, so any attempt to touch /tmp/adk-build-token.lock fails
the fixture itself rather than reaching the real file.
"""

from __future__ import annotations

import fcntl
import contextlib
import json
import functools
import os
import re
import select
import signal
import shutil
import subprocess
import sys
import tempfile
import time
import types
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPTS = REPO / "scripts"
CANONICAL = "/tmp/adk-build-token.lock"

sys.path.insert(0, str(SCRIPTS))
import build_token as bt  # noqa: E402

SUPERVISED_NAMES_UNDER_TEST = (
    "SIGHUP", "SIGINT", "SIGQUIT", "SIGEMT", "SIGALRM", "SIGTERM",
    "SIGXCPU", "SIGVTALRM", "SIGPROF", "SIGUSR1", "SIGUSR2",
)
# Outside the wrapper by design, as build_token.py says (install.sh matches its
# source install plus the two help texts that print the command for an operator).
UNWIRED_BY_DESIGN = ("scripts/install.sh",)

_SEAL = f"""
import functools, os, resource, signal, sys, time
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
sys.path.insert(0, {str(SCRIPTS)!r})
import build_token as bt
bt.CANONICAL_TOKEN_PATH = "/sealed/canonical/must-not-be-opened"
_real_open = os.open
def _guard(path, *a, **k):
    if "adk-build-token.lock" in str(path):
        raise AssertionError("fixture breach: canonical build token was opened")
    return _real_open(path, *a, **k)
os.open = _guard
TOKEN = sys.argv[1]
bt.run = functools.partial(bt.run, path=TOKEN)
run = bt.run
"""

_CHILD_SURVIVES_EMT = """
import os, signal, sys
signal.signal(signal.SIGEMT, lambda *_: print("SIGEMT", flush=True))
print(os.getpid(), flush=True)
sys.stdin.read()
"""

_CHILD_FD_SCAN = """
import os, sys
token = os.stat(sys.argv[2])
hits = []
for name in os.listdir("/dev/fd"):
    try:
        st = os.fstat(int(name))
    except (ValueError, OSError):
        continue
    if (st.st_dev, st.st_ino) == (token.st_dev, token.st_ino):
        hits.append(name)
open(sys.argv[1], "w").write(repr(hits))
"""


def wait_for(path: Path, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.exists():
            return
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {path}")


def alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def joined_lines(text: str) -> list[str]:
    """Drop backslash-newlines as bash does, so a wrapped command reads as one logical line."""
    out: list[str] = []
    for raw in text.splitlines():
        if out and out[-1].endswith("\\"):
            out[-1] = out[-1][:-1] + raw
        else:
            out.append(raw)
    return out


# The one wrapped form an array reference may take: the whole line, as deploy-release.sh writes it.
WRAPPED = (r'(?:if )?\(cd "\$REPO" && (?:[A-Z_]+=\w+ )?python3 scripts/build_token\.py'
           r' -- "\$\{{{name}\[@\]\}}"\)(?:; then)?')


# A cargo array declaration; one without its closing paren (e.g. `$(...)` inside) or later changed by
# `name+=`/`name[i]=` is unsupported, since its final arguments cannot be read from the declaration.
DECL = re.compile(r"(\w+)=\((\s*cargo\s[^()]*)(\)?)")


def cargo_sites(text: str) -> list[tuple[str, bool]]:
    """Release cargo sites as (line, wired): one-/multi-line `name=(cargo ...)` arrays, their refs (only WRAPPED is
    wired) and direct lines; unsupported declarations fail. A drift gate, blind to eval/source/function/alias calls."""
    logical = "\n".join(joined_lines(text))
    lines = [x.strip() for x in logical.splitlines()]
    hits = []
    for m in DECL.finditer(logical):
        name, body, decl = m.group(1), m.group(2), " ".join(m.group(0).split())
        supported = m.group(3) and not re.search(r"(?<![\w$])" + name + r"(?:\[[^]]*\]\+?|\+)=", logical)
        if supported and not (re.search(r"\b(?:build|clean)\b", body) and re.search("--release|--profile", body)):
            continue
        refs = [x for x in lines if supported and re.search(r"\$\{?" + name + r"(?!\w)", x)]
        # An unsupported or never-referenced array is reported where it is declared, unwired.
        hits += [(x, bool(re.fullmatch(WRAPPED.format(name=name), x))) for x in refs] or [(decl, False)]
    for s in map(str.strip, DECL.sub("", logical).splitlines()):
        if (re.search(r"cargo\s+(?:build|clean)\b", s) and not s.startswith(("#", "echo"))
                and ("--release" in s or "--profile" in s)):
            hits.append((s, "build_token.py" in re.split(r"(?:^|\s)#", s)[0]))
    return sorted(set(hits), key=hits.index)


def release_cargo_sites() -> dict[str, list[tuple[str, bool]]]:
    """`cargo_sites` for every tracked build script that has any."""
    tracked = subprocess.run(["git", "-C", str(REPO), "ls-files"], check=True,
                             capture_output=True, text=True).stdout.split()
    found: dict[str, list[tuple[str, bool]]] = {}
    for rel in tracked:
        if rel.endswith(".sh") or Path(rel).name == "Makefile":
            hits = cargo_sites((REPO / rel).read_text("utf-8"))
            if hits:
                found[rel] = hits
    return found


class TokenTestCase(unittest.TestCase):
    """Gives every test its own temporary token; the canonical path is untouched."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.token = self.tmp / "token.lock"
        self.token.touch()
        self.addCleanup(self._tmp.cleanup)
        self.assertNotEqual(str(self.token), CANONICAL)

    def open_token(self) -> int:
        fd = os.open(self.token, os.O_RDWR)
        self.addCleanup(os.close, fd)
        return fd

    def driver(self, body: str, *args: str, env: dict[str, str] | None = None, stdin=None):
        merged = dict(os.environ)
        merged.update(env or {})
        proc = subprocess.Popen(
            [sys.executable, "-c", _SEAL + body, str(self.token), *args],
            env=merged, stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        for pipe in (proc.stdout, proc.stderr):
            self.addCleanup(pipe.close)
        return proc

    def child_line(self, stream):
        ready, _, _ = select.select([stream], [], [], 30)
        self.assertTrue(ready, "child never sent its event")
        return stream.readline().strip()

    def isolated_cli(self, entered: Path | None = None, extra_seal: str = "") -> Path:
        source = (SCRIPTS / "build_token.py").read_text()
        constant = f'CANONICAL_TOKEN_PATH = "{CANONICAL}"'
        self.assertEqual(source.count(constant), 1)
        replacement = f"CANONICAL_TOKEN_PATH = {str(self.token)!r}"
        sealed = source.replace(constant, replacement)
        self.assertEqual(sealed.replace(replacement, constant), source)
        # Functions remain byte-identical; only the constant and entry seal differ.
        seal = """
_open_before_seal = os.open
def _sealed_open(path, *args, **kwargs):
    if "adk-build-token.lock" in str(path):
        raise AssertionError("fixture breach: canonical token open")
    return _open_before_seal(path, *args, **kwargs)
os.open = _sealed_open
""" + extra_seal
        if entered is not None:
            seal += (f"if LEASE_ENV in os.environ:\n    with open({str(entered)!r}, 'w') as out:\n"
                     "        out.write('%d %d' % (os.getpid(), os.getppid()))\n")
        wrapper = self.tmp / "build_token.py"
        wrapper.write_text(sealed.replace('if __name__ == "__main__":', seal + '\nif __name__ == "__main__":'))
        return wrapper


class DerivationTests(unittest.TestCase):
    """The supervised set must be derived, never re-enumerated by hand."""

    def test_the_set_is_recomputed_from_signal_signals(self) -> None:
        excluded = bt.excluded_signal_names()
        expected = sorted({num for num, name in bt.signal_domain(signal) if name not in excluded
                           and signal.getsignal(num) is not signal.SIG_IGN})
        self.assertEqual(list(bt.supervised_signals()), expected)
        self.assertTrue(expected, "platform reported no terminating signals")

    def test_the_domain_spans_the_realtime_range_not_just_named_members(self) -> None:
        # Linux names only the ends of its realtime range -- the numbers between
        # default to Term with no enum member -- and Darwin has none to skip on.
        realtime = type("Rt", (), {"Signals": (signal.SIGTERM,), "SIGRTMIN": 34, "SIGRTMAX": 38})
        self.assertEqual(bt.supervised_signals(source=realtime), (int(signal.SIGTERM), *range(34, 39)))
        enum_only = type("NoRt", (), {"Signals": (signal.SIGTERM,)})
        self.assertEqual(bt.signal_domain(enum_only), ((int(signal.SIGTERM), "SIGTERM"),))
        if hasattr(signal, "SIGRTMIN"):  # Linux CI: the same hole, for real
            self.assertIn(int(signal.SIGRTMIN) + 1, bt.supervised_signals())

    def test_the_darwin_discard_set_stays_platform_scoped(self) -> None:
        # Linux signal(7) gives SIGIO the Term default, so a wider scope here would
        # reintroduce the original class of miss.
        darwin_only = set(bt._DEFAULT_NOT_TERMINATE_DARWIN)
        self.assertEqual(darwin_only & bt.excluded_signal_names(),
                         darwin_only if sys.platform == "darwin" else set())

    def test_no_supervised_signal_is_named_as_a_literal_target(self) -> None:
        source = (SCRIPTS / "build_token.py").read_text(encoding="utf-8")
        for name in SUPERVISED_NAMES_UNDER_TEST:
            for literal in (f'"{name}"', f"'{name}'"):
                self.assertTrue(
                    literal not in source,
                    f"{name} is enumerated as a target; the set must stay derived",
                )
        self.assertNotIn("_SUPERVISED_SIGNAL_NAMES", source)

    def test_an_unnamed_platform_signal_defaults_to_supervised(self) -> None:
        class Unknown(int):
            name = "SIGPLATFORMSPECIFIC"

        self.assertEqual(bt.supervised_signals([Unknown(int(signal.SIGTERM))]),
                         (int(signal.SIGTERM),))

    def test_uncatchable_and_non_terminating_defaults_are_excluded(self) -> None:
        supervised = bt.supervised_signals()
        for name in ("SIGKILL", "SIGSTOP", "SIGSEGV", "SIGILL", "SIGFPE", "SIGBUS",
                     "SIGABRT", "SIGSYS", "SIGTRAP", "SIGCHLD", "SIGCONT",
                     "SIGURG", "SIGWINCH", "SIGTSTP", "SIGTTIN", "SIGTTOU"):
            sig = getattr(signal, name, None)
            if sig is not None:
                self.assertNotIn(int(sig), supervised, f"{name} must not be supervised")

    def test_already_ignored_signals_keep_the_callers_disposition(self) -> None:
        for name in ("SIGPIPE", "SIGXFSZ"):
            sig = getattr(signal, name, None)
            if sig is not None and signal.getsignal(sig) is signal.SIG_IGN:
                self.assertNotIn(int(sig), bt.supervised_signals())

    @unittest.skipUnless(sys.platform == "darwin", "SIGEMT default action is Darwin-specific")
    def test_darwin_sigemt_is_supervised_and_not_excluded(self) -> None:
        self.assertIn(int(signal.SIGEMT), bt.supervised_signals())
        self.assertNotIn("SIGEMT", bt.excluded_signal_names())


class WiringTests(unittest.TestCase):
    def test_every_release_cargo_site_in_the_tree_is_wired_or_declared_unwired(self) -> None:
        sites = release_cargo_sites()
        self.assertGreaterEqual(len(sites), 4, sites)
        doc = (SCRIPTS / "build_token.py").read_text(encoding="utf-8")
        for rel, lines in sites.items():
            for line, wired in lines:
                self.assertEqual(wired, rel not in UNWIRED_BY_DESIGN, f"{rel}: wiring: {line}: wrap it"
                                 " with build_token.py or rename/remove the reference")
                if wired and "| tail -" in line:
                    self.assertIn("3>&2", line, "a log pipe must not swallow the notices")
        for rel in UNWIRED_BY_DESIGN:
            self.assertIn(rel, sites, f"{rel} stopped building a release; fix the disclosure")
            self.assertIn(Path(rel).name, doc, f"{rel} builds a release undisclosed")

    def test_an_array_reference_is_wired_only_in_the_wrapped_form(self) -> None:
        # Fail-closed: a reference inside a comment or a quoted string is refused as well.
        wrapped = 'python3 scripts/build_token.py -- "${clean_cmd[@]}")'
        for line, wired in (
                ('2>/dev/null "${clean_cmd[@]}"', False), ('command -- "${clean_cmd[@]}"', False),
                ('env -u RUSTC_WRAPPER "${clean_cmd[@]}"', False), ('X="a b" "${clean_cmd[@]}"', False),
                ('(cd "$REPO" && ${clean_cmd[@]}) || true', False), ('"${clean_cmd[*]}"', False),
                ("X=1 $clean_cmd", False), ('if "${clean_cmd[@]}"; then :; fi', False),
                ("echo 'if ${clean_cmd[@]}'", False), ("true # if ${clean_cmd[@]}", False),
                ("# $clean_cmd", False), (f'(cd "$REPO" && {wrapped}; "${{clean_cmd[@]}}"', False),
                (f'(cd "$REPO" && {wrapped}', True),
                (f'if (cd "$REPO" && ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS=60 {wrapped}; then', True),
                ("", None)):
            with self.subTest(line):
                want = [(line, wired)] if line else [("clean_cmd=(cargo clean --release)", False)]
                self.assertEqual(cargo_sites(f"clean_cmd=(cargo clean --release)\n{line}\n"), want)
        # Multi-line, unclosed and appended declarations, a continuation inside a name, a wrapper named in a comment.
        ref, bare = f'(cd "$REPO" && {wrapped}', ("cargo clean --release # build_token.py", False)
        for text, want in (('clean_cmd=(cargo clean\n  --release)\n"${clean_cmd[@]}"', [('"${clean_cmd[@]}"', False)]),
                           (f'clean_cmd=(cargo clean $(flag))\n{ref}', [("clean_cmd=(cargo clean $", False)]),
                           (f'clean_cmd=(cargo clean)\nclean_cmd+=(--release)\n{ref}',
                            [("clean_cmd=(cargo clean)", False)]),
                           (f'clean_cmd=(cargo build x)\nclean_cmd[2]=--release\n{ref}',
                            [("clean_cmd=(cargo build x)", False)]),
                           (f'clean_cmd=(cargo clean --release)\n{ref}\n"${{clean_\\\ncmd[@]}}"',
                            [(ref, True), ('"${clean_cmd[@]}"', False)]), (bare[0], [bare])):
            with self.subTest(text):
                self.assertEqual(cargo_sites(text + "\n"), want)

    def test_the_win32_backend_has_a_production_caller(self) -> None:
        source = (SCRIPTS / "build_token.py").read_text(encoding="utf-8")
        self.assertIn("supervise_windows", source)
        self.assertIn('sys.platform == "win32"', source)


class DeployLockTimeoutTests(unittest.TestCase):
    def test_timeout_validation_matches_build_token_before_lock(self) -> None:
        deploy = (SCRIPTS / "deploy-release.sh").read_text()
        start = deploy.index('DEPLOY_LOCK_FILE=')
        end = deploy.index('DEPLOY_MKDIR_LOCK_DIR=', start)
        lock_import = deploy.index('. "$SCRIPT_DIR/lib/deploy_lock.sh"')
        self.assertLess(end, lock_import)
        self.assertLess(lock_import, deploy.index('\n_acquire_release_deploy_lock "$@"'))
        self.assertIn('_acquire_release_deploy_lock() {', (SCRIPTS / "lib/deploy_lock.sh").read_text())
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            locked = root / "lock-entered"
            script = root / "timeout.sh"
            script.write_text('set -euo pipefail\nSCRIPT_DIR="$1"\nADK_REL="$2"\n' + deploy[start:end]
                              + 'printf "%s" "$DEPLOY_LOCK_TIMEOUT_SECS" > "$2/lock-entered"\n')
            env = {key: value for key, value in os.environ.items()
                   if not key.startswith("AGENTDESK_DEPLOY_")}
            env[bt.WAIT_TIMEOUT_ENV] = "5"
            cases = (("0", None), ("-1", None), ("abc", None), ("nan", None), ("inf", None),
                     ("1.5", 1.5), ("1800", 1800.0), ("1e9999", None), ("1e-9999", None),
                     (" 1.5 ", 1.5), ("1_800", 1800.0), ("1e2", 100.0), ("+1", 1.0))
            for raw, expected in cases:
                with self.subTest(raw=raw):
                    result = subprocess.run(["/bin/bash", str(script), str(SCRIPTS), str(root)],
                                            env=dict(env, AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS=raw),
                                            capture_output=True, text=True, timeout=5)
                    self.assertEqual(bt.wait_timeout_secs({bt.WAIT_TIMEOUT_ENV: raw}),
                                     expected if expected is not None else bt.DEFAULT_WAIT_TIMEOUT_SECS)
                    if expected is None:
                        self.assertEqual(result.returncode, bt.EXIT_USAGE, result.stdout + result.stderr)
                        self.assertIn("AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS", result.stderr)
                        self.assertIn("finite number greater than 0", result.stderr)
                        self.assertFalse(locked.exists(), "invalid timeout reached deploy lock")
                    else:
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertEqual(locked.read_text(), raw)
                    locked.unlink(missing_ok=True)
            for raw in (None, ""):
                with self.subTest(default=raw):
                    default_env = dict(env)
                    if raw is not None:
                        default_env["AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS"] = raw
                    result = subprocess.run(["/bin/bash", str(script), str(SCRIPTS), str(root)],
                                            env=default_env, capture_output=True, text=True, timeout=5)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual(locked.read_text(), "1800")


class DeployPreflightTokenTests(unittest.TestCase):
    def test_source_build_queues_and_refuses_host_pressure(self) -> None:
        # Execute the actual preflight/build branches, never the full deployment.
        deploy = (SCRIPTS / "deploy-release.sh").read_text()
        build_start = 'if [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ "$PEER_BINARY_ACCEPTED" != 1 ]; then'
        self.assertEqual(deploy.count(build_start), 1)
        build_end = "# The binary itself reports its O ledger reader;"
        self.assertEqual(deploy.count(build_end), 1)
        build = build_start + deploy.split(build_start, 1)[1].split(build_end, 1)[0]
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            token = root / "token"
            driver = root / "driver.py"
            driver.write_text(_SEAL + """
assert os.path.isabs(sys.argv[2]) and sys.argv[2].endswith("/build_token.py")
assert sys.argv[3] == "--release-source" and sys.argv[7] == "--"
assert sys.argv[8:10] == ["bash", "-c"]
command = sys.argv[8:-1]
idx = command.index("cargo")
assert command[idx:idx + 2] == ["cargo", "build"]
command[idx:] = [sys.executable, "-c", "from pathlib import Path; Path(" + repr(sys.argv[-1]) + ").touch()"]
raise SystemExit(bt.main(sys.argv[2:8] + command))
""")
            script = root / "scenario.sh"
            script.write_text("""set -eu
. "$1/_defaults.sh"
REPO="$1/.."
ADK_REL="$6"
SCRIPT_DIR="$6"
SOURCE_BINARY="$4"
export TMPDIR="$6"
DEPLOY_BUILD_PROFILE="$5"
DEPLOY_LOCK_TIMEOUT_SECS="${TEST_LOCK_TIMEOUT:-1800}"
PEER_BINARY_ACCEPTED=0
setup_sccache_env() { return 1; }
_resolve_default_release_binary() { echo "$MARKER"; }
_binary_would_revert_o_ledger() { return 1; }
_preflight_builder_pids() { case "$1" in cargo|rustc) echo 55555;; esac; }
_preflight_cpu_count() { echo 8; }
_preflight_loadavg_1min() { echo "${TEST_LOAD:-1}"; }
_preflight_mem_pressure_level() { echo "${TEST_PRESSURE:-1}"; }
_preflight_high_cpu_processes() { :; }
_preflight_deploy_target_pids() { :; }
DRIVER="$2"; TOKEN="$3"; MARKER="$4"
python3() { command "$TEST_PYTHON" "$DRIVER" "$TOKEN" "$@" "$MARKER"; }
""" + build)
            # Real default guard and real high-CPU classifier, only OS data mocked.
            defaults = root / "_defaults.sh"
            defaults.write_text((SCRIPTS / "_defaults.sh").read_text() + """
_preflight_cpu_count() { echo 8; }
_preflight_loadavg_1min() { echo "${AFTER_LOAD:-1}"; }
_preflight_mem_pressure_level() { echo "${AFTER_PRESSURE:-1}"; }
_preflight_deploy_target_pids() { :; }
pgrep() { [ -n "${AFTER_BUILDER:-}" ] && [ "$2" = "$AFTER_BUILDER" ] && echo 55555; return 0; }
ps() {
 case "$1" in
  -o) echo 123;;
  *) printf '111 123 99 01:00:00 00:59:00 python\\n222 123 99 01:00:00 00:59:00 bash\\n'
     [ -z "${AFTER_HOT:-}" ] || printf '333 456 99 01:00:00 00:59:00 rustc\\n';;
 esac
}
""")
            watchdog = 120
            env = {**os.environ, "TEST_PYTHON": sys.executable,
                   bt.WAIT_TIMEOUT_ENV: str(watchdog), bt.DIAG_FD_ENV: ""}
            for key in list(env):
                if key.startswith("AGENTDESK_DEPLOY_") or key == bt.LEASE_ENV:
                    env.pop(key)
            command = ["/bin/bash", str(script), str(SCRIPTS), str(driver), str(token)]

            @contextlib.contextmanager
            def scenario(profile, environment):
                with tempfile.TemporaryDirectory(dir=root) as attempt:
                    marker = Path(attempt) / "built"
                    with subprocess.Popen(command + [str(marker), profile, str(root)], env=environment,
                                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                          start_new_session=True) as child:
                        try:
                            yield child, marker
                        finally:
                            if child.returncode is None:
                                with contextlib.suppress(ProcessLookupError):
                                    os.killpg(child.pid, signal.SIGKILL)
                                child.communicate()

            def wait_notice(child):
                ready, _, _ = select.select([child.stderr], [], [], watchdog)
                self.assertTrue(ready, "build token never reported a wait")
                notice = child.stderr.readline()
                self.assertIn("build token: waiting for", notice)
                return notice

            for profile in ("release", "dev"):
                with self.subTest(profile=profile), token.open("a+") as holder:
                    fcntl.flock(holder, fcntl.LOCK_EX)
                    with scenario(profile, env) as (child, marker):
                        try:
                            wait_notice(child)
                            self.assertFalse(marker.exists(), "build started before token release")
                            self.assertIsNone(child.poll(), "busy token must queue, not reject")
                        finally:
                            fcntl.flock(holder, fcntl.LOCK_UN)
                        out, err = child.communicate(timeout=watchdog)
                        self.assertEqual(child.returncode, 0, out + err)
                        self.assertNotIn("command not found", err)
                        self.assertTrue(marker.exists())
            for extra, reason in (({"TEST_LOAD": "99"}, "load average"),
                                  ({"TEST_PRESSURE": "4"}, "memory pressure"),
                                  ({"AFTER_BUILDER": "cargo"}, "concurrent build tool"),
                                  ({"AFTER_BUILDER": "rustc"}, "concurrent build tool"),
                                  ({"AFTER_HOT": "1"}, "SUSTAINED runaway"),
                                  ({"AFTER_BUILDER": "UnrealEditor"}, "concurrent build tool"),
                                  ({"AFTER_LOAD": "99"}, "load average"),
                                  ({"AFTER_PRESSURE": "4"}, "memory pressure")):
                with self.subTest(extra=extra), scenario("release", dict(env, **extra)) as (child, marker):
                    out, err = child.communicate(timeout=watchdog)
                    self.assertEqual(child.returncode, 1, out + err)
                    self.assertIn(reason, err)
                    self.assertNotIn("build token: waiting", err)
                    self.assertFalse(marker.exists())

            # Inspect the first notice so a missing bound fails before the default wait.
            bounded = dict(env, TEST_LOCK_TIMEOUT="1")
            bounded.pop(bt.WAIT_TIMEOUT_ENV, None)
            with self.subTest(bound="token wait duration"), token.open("a+") as holder:
                fcntl.flock(holder, fcntl.LOCK_EX)
                with scenario("release", bounded) as (child, marker):
                    self.assertIn("of 1s;", wait_notice(child))
                    out, err = child.communicate(timeout=watchdog)
                    self.assertEqual(child.returncode, bt.EXIT_TOKEN_TIMEOUT, out + err)
                    self.assertIn("still held after 1s", err)
                    self.assertFalse(marker.exists(), "the build must not start without the token")


class WaitTimeoutTests(TokenTestCase):
    def test_unusable_overrides_fall_back_to_the_default(self) -> None:
        for raw in ("", "nope", "0", "-5", "nan", "inf"):
            self.assertEqual(bt.wait_timeout_secs({bt.WAIT_TIMEOUT_ENV: raw}),
                             bt.DEFAULT_WAIT_TIMEOUT_SECS, raw)
        self.assertEqual(bt.wait_timeout_secs({}), bt.DEFAULT_WAIT_TIMEOUT_SECS)

    def test_a_usable_override_is_honored(self) -> None:
        self.assertEqual(bt.wait_timeout_secs({bt.WAIT_TIMEOUT_ENV: "1.5"}), 1.5)

    def test_the_first_blocked_wait_reports_and_the_timeout_names_its_override(self) -> None:
        # A stall that prints nothing is indistinguishable from a hung build.
        notes = self.tmp / "notes.txt"
        note_fd = os.open(notes, os.O_WRONLY | os.O_CREAT, 0o600)
        self.addCleanup(os.close, note_fd)
        os.environ[bt.DIAG_FD_ENV] = str(note_fd)
        self.addCleanup(os.environ.pop, bt.DIAG_FD_ENV, None)
        fcntl.flock(self.open_token(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        with self.assertRaises(bt.BuildTokenTimeout) as caught:
            bt.acquire(self.open_token(), str(self.token), 0.1)
        notice = notes.read_text()  # only the first-wait notice reaches this fd
        self.assertIn(str(self.token), notice, "the first wait must name the token")
        self.assertIn(bt.WAIT_TIMEOUT_ENV, notice, "the only escape hatch must be named")
        self.assertIn(bt.WAIT_TIMEOUT_ENV, str(caught.exception))
        self.assertIn("ancestor", str(caught.exception))


class FailClosedTests(TokenTestCase):
    def test_a_replaced_token_is_rejected(self) -> None:
        fd = os.open(self.token, os.O_RDWR)
        self.addCleanup(os.close, fd)
        bt.assert_live_token(fd, str(self.token))
        self.token.unlink()
        self.token.touch()
        with self.assertRaises(bt.BuildTokenError):
            bt.assert_live_token(fd, str(self.token))

    def test_a_removed_token_is_rejected(self) -> None:
        fd = os.open(self.token, os.O_RDWR)
        self.addCleanup(os.close, fd)
        self.token.unlink()
        with self.assertRaises(bt.BuildTokenError):
            bt.assert_live_token(fd, str(self.token))

    def test_a_timeout_is_classified_before_its_base_error(self) -> None:
        self.assertTrue(issubclass(bt.BuildTokenTimeout, bt.BuildTokenError))
        fcntl.flock(self.open_token(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        rc = bt.run([sys.executable, "-c", ""], env={bt.WAIT_TIMEOUT_ENV: "1"}, path=str(self.token))
        self.assertEqual(rc, bt.EXIT_TOKEN_TIMEOUT)


class ExitCodeTests(TokenTestCase):
    def test_child_exit_codes_propagate(self) -> None:
        for want in (0, 1, 42):
            rc = bt.run(["/bin/sh", "-c", f"exit {want}"], path=str(self.token))
            self.assertEqual(rc, want)

    def test_a_signalled_child_is_reported_as_128_minus_the_signal(self) -> None:
        rc = bt.run(["/bin/sh", "-c", "kill -TERM $$"], path=str(self.token))
        self.assertEqual(rc, 128 + int(signal.SIGTERM))


class HandlerRestorationTests(TokenTestCase):
    def test_prior_handlers_including_sig_ign_are_restored(self) -> None:
        def custom(_signum, _frame):  # pragma: no cover - never delivered
            raise AssertionError("unexpected delivery")

        before_usr1, before_pipe = signal.getsignal(signal.SIGUSR1), signal.getsignal(signal.SIGPIPE)
        signal.signal(signal.SIGUSR1, custom)
        self.addCleanup(signal.signal, signal.SIGUSR1, before_usr1)
        self.assertEqual(bt.run([sys.executable, "-c", ""], path=str(self.token)), 0)
        self.assertIs(signal.getsignal(signal.SIGUSR1), custom)
        self.assertIs(signal.getsignal(signal.SIGPIPE), before_pipe)


class SerializationTests(TokenTestCase):
    def test_the_protected_command_never_inherits_the_token(self) -> None:
        out = self.tmp / "fds.txt"
        rc = bt.run([sys.executable, "-c", _CHILD_FD_SCAN, str(out), str(self.token)],
                    path=str(self.token))
        self.assertEqual(rc, 0)
        self.assertEqual(out.read_text(), "[]")

    def test_a_second_wrapper_blocks_until_the_first_finishes(self) -> None:
        first = self.driver("raise SystemExit(run([sys.executable, '-c', 'import sys; print(\"held\", flush=True); sys.stdin.read()']))",
                            stdin=subprocess.PIPE)
        self.addCleanup(first.wait, timeout=30)
        self.addCleanup(first.stdin.close)
        self.assertEqual(self.child_line(first.stdout), "held")
        second = self.driver("raise SystemExit(run([sys.executable, '-c', '']))",
                             env={bt.WAIT_TIMEOUT_ENV: "60", bt.DIAG_FD_ENV: ""})
        self.addCleanup(second.wait, timeout=30)
        self.addCleanup(second.kill)
        self.assertIn("waiting for", self.child_line(second.stderr))
        first.stdin.close()
        self.assertEqual(first.wait(timeout=30), 0)
        self.assertEqual(second.wait(timeout=30), 0)


class ReentrantContractTests(TokenTestCase):
    """One-hop opt-in, using the real CLI with only its token path isolated."""

    @contextlib.contextmanager
    def offer(self, holder: int):
        with bt.delegated_spawn(holder, [sys.executable, str(SCRIPTS / "build_token.py")], {}) as offered:
            yield offered

    def receive(self, raw: str, command: list[str] | None = None, *, delegate: bool = False) -> int:
        real_open = os.open
        unexpected = self.tmp / "unexpected.command"
        def sealed_open(path, *args, **kwargs):
            self.assertNotIn("adk-build-token.lock", str(path), "fixture breach")
            return real_open(path, *args, **kwargs)
        with mock.patch.dict(os.environ, {bt.LEASE_ENV: raw}), mock.patch.object(os, "open", sealed_open):
            rc = bt.run(command or [sys.executable, "-c", f"open({str(unexpected)!r}, 'w').write('ran')"],
                        env={bt.WAIT_TIMEOUT_ENV: "1"}, path=str(self.token), delegate_lease=delegate)
        if command is None:
            self.assertFalse(unexpected.exists(), "rejected lease ran the protected command")
        return rc

    def test_nested_cli_completes_under_outer_lease_without_self_deadlock(self) -> None:
        entered, completed = self.tmp / "inner.entered", self.tmp / "command.completed"
        before = self.token.stat()
        # This is a Python sentinel, not Cargo or a deploy simulation. Its
        # independent open must still see a live lease when it finally runs.
        sentinel = """
import fcntl, os, sys
fd = os.open(sys.argv[1], os.O_RDWR)
try:
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        with open(sys.argv[2], "a") as completed:
            completed.write("ran\\n")
    else:
        raise AssertionError("nested command ran without a live outer lease")
finally:
    os.close(fd)
"""
        scan = self.tmp / "leaf.fds"
        leaf = (_CHILD_FD_SCAN + f"\nassert {bt.LEASE_ENV!r} not in os.environ\n"
                f"sys.argv = [sys.argv[0], sys.argv[2], {str(completed)!r}]\n" + sentinel)
        protected = [sys.executable, "-c", leaf, str(scan), str(self.token)]
        wrapper = self.isolated_cli(entered)
        inner = [sys.executable, str(wrapper), "--", *protected]
        outer = subprocess.Popen(
            [sys.executable, str(wrapper), "--delegate-lease", "--", *inner],
            env={**os.environ, bt.WAIT_TIMEOUT_ENV: "1", bt.DIAG_FD_ENV: ""},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        self.addCleanup(outer.stdout.close)
        self.addCleanup(outer.stderr.close)
        self.addCleanup(outer.wait, timeout=10)
        self.addCleanup(outer.terminate)
        _, err = outer.communicate(timeout=15)
        self.assertNotIn("fixture breach", err)
        self.assertTrue(entered.exists(), f"inner wrapper never started: {err}")
        inner_pid, parent_pid = map(int, entered.read_text().split())
        self.assertNotEqual(inner_pid, outer.pid)
        self.assertEqual(parent_pid, outer.pid, "inner must be the real protected child")
        after = self.token.stat()
        self.assertEqual((before.st_dev, before.st_ino), (after.st_dev, after.st_ino))
        self.assertEqual(
            outer.returncode, 0,
            "accepted nested invocation must finish while the outer wrapper owns "
            f"the same token, instead of timing out reacquiring it: {err}",
        )
        self.assertTrue(completed.exists(), "nested protected command was never run")
        self.assertEqual(completed.read_text(), "ran\n", "protected command must run once")
        self.assertEqual(scan.read_text(), "[]", "delegated leaf inherited a lease FD")

    def test_malformed_carriers_and_non_wrapper_delegation_are_refused(self) -> None:
        for raw in ("", "1", "1:1:3:11:0:0:" + "a" * 32,
                    "1:1:1000000:1000001:0:0:" + "a" * 32):
            with self.subTest(raw=raw):
                self.assertEqual(self.receive(raw), bt.EXIT_TOKEN_UNUSABLE)
        marker = self.tmp / "shell.ran"
        self.assertEqual(bt.run(["/bin/sh", "-c", f"touch {marker}"], path=str(self.token),
                                delegate_lease=True), bt.EXIT_TOKEN_UNUSABLE)
        self.assertFalse(marker.exists())

    def test_foreign_open_and_unlocked_leases_reject_genuine_tickets(self) -> None:
        for held in (True, False):
            with self.subTest(held=held):
                issuer = self.open_token()
                if held:
                    fcntl.flock(issuer, fcntl.LOCK_EX)
                with self.offer(issuer) as (env, _):
                    parts = env[bt.LEASE_ENV].split(":")
                    foreign = fcntl.fcntl(self.open_token(), fcntl.F_DUPFD_CLOEXEC, 10)
                    ticket = fcntl.fcntl(int(parts[3]), fcntl.F_DUPFD_CLOEXEC, 10)
                    parts[2:4] = [str(foreign), str(ticket)]
                    self.assertEqual(self.receive(":".join(parts)), bt.EXIT_TOKEN_UNUSABLE)
                fcntl.flock(issuer, fcntl.LOCK_UN)

    def test_ticket_nonce_generation_and_identity_rejections_close_received_fds(self) -> None:
        with bt.hold_token(str(self.token), {}) as issuer:
            for field, value in ((1, "2"), (4, "-1"), (6, "b" * 32), (6, "")):
                with self.subTest(field=field), self.offer(issuer) as (env, _):
                    parts = env[bt.LEASE_ENV].split(":")
                    owned = [fcntl.fcntl(int(parts[i]), fcntl.F_DUPFD_CLOEXEC, 10) for i in (2, 3)]
                    parts[2:4] = list(map(str, owned))
                    parts[field] = value
                    self.assertEqual(self.receive(":".join(parts)), bt.EXIT_TOKEN_UNUSABLE)
                    for fd in owned:
                        with self.assertRaises(OSError):
                            os.fstat(fd)

    def test_only_one_sibling_consumes_the_ticket_and_outer_lease_survives(self) -> None:
        wrapper, marker = self.isolated_cli(), self.tmp / "sibling.ran"
        leaf = [sys.executable, "-c", f"open({str(marker)!r}, 'a').write('ran\\n')"]
        with bt.hold_token(str(self.token), {}) as issuer, self.offer(issuer) as (env, fds):
            siblings = [subprocess.Popen([sys.executable, str(wrapper), "--", *leaf],
                        env={**os.environ, **env, bt.WAIT_TIMEOUT_ENV: "1"}, pass_fds=fds,
                        stdout=subprocess.PIPE, stderr=subprocess.PIPE) for _ in range(2)]
            for child in siblings:
                self.addCleanup(child.wait, timeout=10)
                self.addCleanup(child.terminate)
                self.addCleanup(child.stdout.close)
                self.addCleanup(child.stderr.close)
                child.communicate(timeout=15)
            self.assertEqual(sorted(child.returncode for child in siblings), [0, 69])
            self.assertEqual(marker.read_text(), "ran\n")
            probe = self.open_token()
            with self.assertRaises(BlockingIOError):
                fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_process_carrier_is_used_with_explicit_child_env_and_leaf_is_stripped(self) -> None:
        out = self.tmp / "leaf.env"
        command = [sys.executable, "-c", f"import os; open({str(out)!r}, 'w').write(str({bt.LEASE_ENV!r} in os.environ))"]
        with bt.hold_token(str(self.token), {}) as issuer, self.offer(issuer) as (env, _):
            parts = env[bt.LEASE_ENV].split(":")
            parts[2:4] = [str(fcntl.fcntl(int(parts[i]), fcntl.F_DUPFD_CLOEXEC, 10)) for i in (2, 3)]
            self.assertEqual(self.receive(":".join(parts), command), 0)
            self.assertEqual(out.read_text(), "False")

    def test_inherited_receiver_cannot_issue_a_second_generation(self) -> None:
        with bt.hold_token(str(self.token), {}) as issuer, self.offer(issuer) as (env, _):
            parts = env[bt.LEASE_ENV].split(":")
            owned = [fcntl.fcntl(int(parts[i]), fcntl.F_DUPFD_CLOEXEC, 10) for i in (2, 3)]
            parts[2:4] = list(map(str, owned))
            self.assertEqual(self.receive(":".join(parts), delegate=True), 69)
            for fd in owned:
                with self.assertRaises(OSError):
                    os.fstat(fd)

    def test_option_boundary_windows_refusal_and_spawn_failure_cleanup(self) -> None:
        with mock.patch.object(bt, "run", return_value=7) as run:
            self.assertEqual(bt.main(["build_token.py", "--", "--delegate-lease", "arg"]), 7)
            self.assertEqual(run.call_args.args[0], ["--delegate-lease", "arg"])
            self.assertFalse(run.call_args.kwargs["delegate_lease"])
        with mock.patch.object(sys, "platform", "win32"):
            self.assertEqual(bt.run(["unused"], delegate_lease=True), 69)
            with mock.patch.dict(os.environ, {bt.LEASE_ENV: "stale"}):
                self.assertEqual(bt.run(["unused"]), 69)
        with bt.hold_token(str(self.token), {}) as issuer:
            passed = []
            def fail_spawn(*args, **kwargs):
                passed.extend(kwargs["pass_fds"])
                raise OSError("spawn refused")
            with mock.patch.object(subprocess, "Popen", side_effect=fail_spawn), self.assertRaises(bt.BuildTokenError):
                bt.run_protected([sys.executable, bt.__file__], {}, bt._Supervisor(), issuer)
            self.assertEqual(len(passed), 2)
            for fd in passed:
                with self.assertRaises(OSError):
                    os.fstat(fd)


@unittest.skipUnless(sys.platform == "darwin", "SIGEMT is Darwin-specific here")
class SigemtLifetimeTests(TokenTestCase):
    """The exact regression: SIGEMT to the wrapper must not free a live build."""

    def test_sigemt_never_frees_the_token_while_the_direct_child_lives(self) -> None:
        first = self.driver(f"run([sys.executable, '-c', {_CHILD_SURVIVES_EMT!r}])", stdin=subprocess.PIPE)
        self.addCleanup(first.wait, timeout=30)
        self.addCleanup(first.stdin.close)
        c1 = int(self.child_line(first.stdout))
        self.assertTrue(alive(c1), "protected child should be running")

        first.send_signal(signal.SIGEMT)
        self.assertEqual(self.child_line(first.stdout), "SIGEMT")

        self.assertTrue(alive(c1), "the protected child must outlive the signal")
        second = bt.run([sys.executable, "-c", ""], env={bt.WAIT_TIMEOUT_ENV: "2"},
                        path=str(self.token))
        self.assertEqual(
            second, bt.EXIT_TOKEN_TIMEOUT,
            "a second wrapper acquired the token while the first build was alive",
        )
        self.assertTrue(alive(c1), "child died before the serialization check ended")

        first.stdin.close()
        first.wait(timeout=30)
        self.assertEqual(first.returncode, -int(signal.SIGEMT),
                         "wrapper must die from SIGEMT only after reaping its child")
        self.assertFalse(alive(c1), "child must be reaped before the token is released")
        self.assertEqual(bt.run([sys.executable, "-c", ""], env={bt.WAIT_TIMEOUT_ENV: "10"},
                                path=str(self.token)), 0,
                         "token must be released once the build is done")


class MutationOwnerTests(TokenTestCase):
    # Each of these fails if one specific production line is dropped or inverted.
    def test_the_win32_branch_delegates_to_its_backend(self) -> None:
        noop = [sys.executable, "-c", ""]
        backend = types.ModuleType("build_token_win32")
        backend.BuildTokenWindowsError = RuntimeError
        backend.supervise_windows = lambda command, env: 21 if command == noop else 0
        with mock.patch.dict(sys.modules, {"build_token_win32": backend}), \
                mock.patch.object(sys, "platform", "win32"):
            rc = bt.run(noop, env={}, path=str(self.token))
        self.assertEqual(rc, 21, "the win32 branch must delegate and return its result")

    def test_a_token_replaced_while_a_wrapper_waits_is_refused(self) -> None:
        holder = self.open_token()
        fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
        waiter = self.driver("raise SystemExit(run([sys.executable, '-c', '']))",
                             env={bt.WAIT_TIMEOUT_ENV: "30", bt.DIAG_FD_ENV: ""})
        self.addCleanup(waiter.kill)
        self.assertIn("waiting for", waiter.stderr.readline())  # blocked, its fd open
        self.token.unlink()
        self.token.touch()
        fcntl.flock(holder, fcntl.LOCK_UN)
        _, err = waiter.communicate(timeout=60)
        self.assertEqual(waiter.returncode, bt.EXIT_TOKEN_UNUSABLE, err)
        self.assertIn("was replaced while held", err)

    def test_the_wrapper_forwards_the_signal_to_a_child_that_never_self_signals(self) -> None:
        pid_file, forwarded = self.tmp / "child.pid", self.tmp / "forwarded"
        # The child neither ignores the signal nor sends it to itself: only a real
        # forward from the wrapper can run its trap.
        script = (f"trap 'printf TERM > {forwarded}; exit 29' TERM;"
                  f" echo $$ > {pid_file}; sleep 6 & wait")
        proc = self.driver(f"raise SystemExit(run(['/bin/sh', '-c', {script!r}]))")
        self.addCleanup(proc.kill)
        wait_for(pid_file)
        os.kill(proc.pid, signal.SIGTERM)  # the wrapper only, never the child
        _, err = proc.communicate(timeout=60)
        self.assertEqual(forwarded.read_text() if forwarded.exists() else "(nothing)",
                         "TERM", f"the wrapper never forwarded the signal: {err}")
        self.assertNotEqual(int(pid_file.read_text()), proc.pid, "the child must be a child")
        self.assertEqual(proc.returncode, -int(signal.SIGTERM), err)


# The status deploy-release.sh and callers match literally, so tests that must also run
# against a base without bt.EXIT_NESTED compare with it.
NESTED_STATUS = 73

# Stands in for the deploy lock wait that follows detach in deploy-release.sh.
_DEPLOY_LOCK_WAIT = """
import fcntl, os, sys, time
fd = os.open(sys.argv[1], os.O_RDWR)
deadline = time.monotonic() + float(sys.argv[2])
open(sys.argv[3], "w").write("waiting")
while True:
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        break
    except BlockingIOError:
        if time.monotonic() >= deadline:
            raise SystemExit(75)
        time.sleep(0.05)
open(sys.argv[4], "w").write("reached")
"""


class NestedHolderTests(TokenTestCase):
    """A wrapper under a live holder is refused at once; the marker grants nothing."""

    def marker(self, pid: int, token: Path | None = None, start: str | None = None) -> str:
        st = (token or self.token).stat()
        return f"{st.st_dev}:{st.st_ino}:{pid}:{bt.process_start(pid) if start is None else start}"

    def dead_pid(self) -> int:
        return int(subprocess.run([sys.executable, "-c", "import os; print(os.getpid())"],
                                  check=True, capture_output=True, text=True).stdout)

    def run_marked(self, marker: str, wait: str = "5") -> tuple[int, bool]:
        ran = self.tmp / "marked.ran"
        ran.unlink(missing_ok=True)
        with mock.patch.dict(os.environ, {bt.HOLDER_ENV: marker}):
            rc = bt.run([sys.executable, "-c", f"open({str(ran)!r}, 'w')"],
                        env={bt.WAIT_TIMEOUT_ENV: wait}, path=str(self.token))
        return rc, ran.exists()

    def deploy_head(self, before_guard: str = "") -> str:
        """deploy-release.sh up to its detach block, i.e. all that runs before the deploy lock."""
        head, detach, _ = (SCRIPTS / "deploy-release.sh").read_text().partition(
            "# --- macOS: always run detached")
        self.assertTrue(detach, "detach block not found")
        prologue, strict, rest = head.partition("set -euo pipefail\n")
        self.assertTrue(strict)
        return prologue + strict + before_guard + rest

    def test_a_nested_wrapper_is_refused_at_once_instead_of_waiting_on_its_ancestor(self) -> None:
        wrapper, ran = self.isolated_cli(), self.tmp / "inner.ran"
        inner = [sys.executable, str(wrapper), "--", sys.executable, "-c", f"open({str(ran)!r}, 'w')"]
        outer = subprocess.run([sys.executable, str(wrapper), "--", *inner], capture_output=True,
                               text=True, timeout=60,
                               env={**os.environ, bt.WAIT_TIMEOUT_ENV: "5", bt.DIAG_FD_ENV: ""})
        self.assertNotIn("fixture breach", outer.stderr)
        self.assertEqual(outer.returncode, NESTED_STATUS, outer.stderr)
        self.assertNotIn("waiting for", outer.stderr, "the nested wrapper queued behind its ancestor")
        self.assertIn("ancestor pid", outer.stderr)
        self.assertFalse(ran.exists(), "a refused wrapper ran its command")

    def test_only_a_live_ancestor_holding_this_inode_refuses(self) -> None:
        sibling = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE)
        self.addCleanup(sibling.wait)
        self.addCleanup(sibling.stdin.close)
        other = self.tmp / "other.lock"
        other.touch()
        ppid, some_start = os.getppid(), bt.process_start(os.getpid())
        self.assertTrue(some_start, "ps lstart unreadable here")
        for label, marker, want in (
                ("live ancestor", self.marker(ppid), (bt.EXIT_NESTED, False)),
                ("dead pid", self.marker(self.dead_pid(), start=some_start), (0, True)),
                ("live non-ancestor", self.marker(sibling.pid), (0, True)),
                ("this process", self.marker(os.getpid()), (0, True)),
                ("other inode", self.marker(ppid, other), (0, True)),
                # The pid now names another process: an ancestor that reused the holder's pid.
                ("reused pid", self.marker(ppid, start="Thu Jan  1 00:00:00 1970"), (0, True)),
                ("no start time", self.marker(ppid, start=""), (0, True)),
                ("pid-only marker", self.marker(ppid, start="").rstrip(":"), (0, True)),
                ("malformed", "not:a:marker", (0, True))):
            with self.subTest(label):
                self.assertEqual(self.run_marked(marker), want)
        with self.subTest("ps unreadable"), mock.patch.object(bt, "_ps", return_value=""):
            self.assertEqual(self.run_marked(self.marker(ppid)), (0, True))

    def test_the_verdict_does_not_depend_on_the_callers_timezone(self) -> None:
        ppid = str(os.getppid())
        printed = {tz: subprocess.run(["ps", "-o", "lstart=", "-p", ppid], capture_output=True, text=True,
                                      env={**os.environ, "LC_ALL": "C", "TZ": tz}) for tz in ("UTC0", "EST5")}
        for tz, raw in printed.items():
            self.assertEqual((raw.returncode, bool(raw.stdout.strip())), (0, True), f"ps under {tz}: {raw.stderr}")
        self.assertEqual(len({raw.stdout for raw in printed.values()}), 2,
                         "ps ignores TZ here, so this case proves nothing")
        with mock.patch.dict(os.environ, {"TZ": "UTC0"}):
            marker = self.marker(os.getppid())
        with mock.patch.dict(os.environ, {"TZ": "EST5"}):
            self.assertEqual(self.run_marked(marker), (bt.EXIT_NESTED, False))

    def test_a_forged_marker_never_stands_in_for_the_lock(self) -> None:
        fcntl.flock(self.open_token(), fcntl.LOCK_EX | fcntl.LOCK_NB)  # held by someone else
        for label, pid, rc in (("stale", self.dead_pid(), bt.EXIT_TOKEN_TIMEOUT),
                               ("ancestor", os.getppid(), bt.EXIT_NESTED)):
            with self.subTest(label):
                self.assertEqual(self.run_marked(self.marker(pid), wait="0.5"), (rc, False))

    def test_a_token_holder_cannot_starve_a_deploy_that_holds_the_deploy_lock(self) -> None:
        # A (`build_token.py -- deploy-release.sh`) is held before its guard until B, a deploy
        # holding the deploy lock, queues for A's token; unguarded, A then waits on B's lock.
        wrapper = self.isolated_cli()
        lock, started, go, waiting, reached, built = (self.tmp / name for name in (
            "deploy.lock", "a.started", "a.go", "a.waiting", "a.reached", "b.built"))
        lock.touch()
        scenario = self.tmp / "deploy-release.sh"  # beside the isolated build_token.py
        (scenario.parent / "lib").mkdir(exist_ok=True)
        shutil.copy2(SCRIPTS / "lib/deploy_allow_degraded.sh", scenario.parent / "lib")
        shutil.copy2(SCRIPTS / "lib/deploy_preexisting_degraded.sh", scenario.parent / "lib")
        shutil.copy2(SCRIPTS / "lib/deploy_peer_verdict.sh", scenario.parent / "lib")
        scenario.write_text(
            self.deploy_head('touch "$A_STARTED"\nuntil [ -e "$A_GO" ]; do sleep 0.05; done\n')
            + '"$TEST_PY" -c "$LOCK_WAIT" "$DEPLOY_LOCK" 20 "$A_WAITING" "$A_REACHED"\n')
        deploy_lock = os.open(lock, os.O_RDWR)
        self.addCleanup(os.close, deploy_lock)
        fcntl.flock(deploy_lock, fcntl.LOCK_EX | fcntl.LOCK_NB)  # held on B's behalf
        a = subprocess.Popen(
            [sys.executable, str(wrapper), "--", "bash", str(scenario)],
            env={**os.environ, bt.WAIT_TIMEOUT_ENV: "60", bt.DIAG_FD_ENV: "", "A_STARTED": str(started),
                 "A_GO": str(go), "TEST_PY": sys.executable, "LOCK_WAIT": _DEPLOY_LOCK_WAIT,
                 "DEPLOY_LOCK": str(lock), "A_WAITING": str(waiting), "A_REACHED": str(reached)},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(a.kill)
        wait_for(started)  # A's wrapper holds the token and stays paused before the guard
        b = subprocess.Popen([sys.executable, str(wrapper), "--", sys.executable, "-c",
                              f"open({str(built)!r}, 'w')"], stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, text=True,
                             env={**os.environ, bt.WAIT_TIMEOUT_ENV: "60", bt.DIAG_FD_ENV: ""})
        self.addCleanup(b.kill)
        self.assertIn("waiting for", b.stderr.readline(), "B never queued behind A's token")
        go.touch()
        deadline = time.monotonic() + 30  # well past the guard's 5 s ps allowance
        while not (built.exists() or waiting.exists()) and time.monotonic() < deadline:
            time.sleep(0.02)
        deadlocked = waiting.exists()
        fcntl.flock(deploy_lock, fcntl.LOCK_UN)
        _, b_err = b.communicate(timeout=60)
        _, a_err = a.communicate(timeout=60)
        self.assertNotIn("fixture breach", a_err + b_err)
        self.assertFalse(deadlocked, "A went for the deploy lock while B waited for A's token")
        self.assertEqual(b.returncode, 0, f"the lock-holding deploy starved for the token: {b_err}")
        self.assertTrue(built.exists())
        self.assertEqual(a.returncode, NESTED_STATUS, a_err)
        self.assertIn("Refusing release deploy", a_err)
        self.assertFalse(reached.exists(), "the refused deploy still went for the deploy lock")

    def test_the_guard_refuses_only_on_the_helpers_nested_verdict(self) -> None:
        guard_dir = self.tmp / "guard"
        guard_dir.mkdir()
        invoked, passed = guard_dir / "invoked", guard_dir / "passed"
        script = guard_dir / "deploy-release.sh"
        (script.parent / "lib").mkdir()
        shutil.copy2(SCRIPTS / "lib/deploy_allow_degraded.sh", script.parent / "lib")
        shutil.copy2(SCRIPTS / "lib/deploy_preexisting_degraded.sh", script.parent / "lib")
        shutil.copy2(SCRIPTS / "lib/deploy_peer_verdict.sh", script.parent / "lib")
        script.write_text(self.deploy_head() + f'touch "{passed}"\n')
        self.assertEqual(bt.EXIT_NESTED, NESTED_STATUS, "the guard below matches the literal")
        for verdict, marked, want in ((73, True, 73), (1, True, 0), (0, True, 0), (73, False, 0)):
            with self.subTest(verdict=verdict, marked=marked):
                invoked.unlink(missing_ok=True)
                passed.unlink(missing_ok=True)
                (guard_dir / "build_token.py").write_text(
                    f"open({str(invoked)!r}, 'w')\nraise SystemExit({verdict})\n")
                env = {k: v for k, v in os.environ.items() if k != bt.HOLDER_ENV}
                if marked:
                    env[bt.HOLDER_ENV] = "1:2:3"
                proc = subprocess.run(["bash", str(script)], env=env, capture_output=True,
                                      text=True, timeout=60)
                self.assertEqual(proc.returncode, want, proc.stderr)
                self.assertEqual(invoked.exists(), marked, "helper runs only when marked")
                self.assertEqual(passed.exists(), want == 0)


class DeployCleanupTokenTests(TokenTestCase):
    def test_a_busy_token_costs_the_deploy_cleanup_a_60s_wait_and_a_skip(self) -> None:
        # Only the copy's clock runs 120x fast, so the fixed 60 s bound passes in half a second.
        (self.tmp / "scripts").mkdir()
        self.isolated_cli(extra_seal="_mono = time.monotonic\ntime.monotonic = lambda: _mono() * 120\n").rename(
            self.tmp / "scripts" / "build_token.py")
        cleaned, cargo = self.tmp / "cleaned", self.tmp / "bin" / "cargo"
        cargo.parent.mkdir()
        cargo.write_text(f"#!/bin/sh\ntouch '{cleaned}'\n")
        cargo.chmod(0o755)
        name = "_clean_release_build_cache_after_staging"
        body = (SCRIPTS / "deploy-release.sh").read_text().split(f"\n{name}() {{", 1)[1].split("\n}\n", 1)[0]
        fcntl.flock(self.open_token(), fcntl.LOCK_EX | fcntl.LOCK_NB)  # held by a running build
        env = {k: v for k, v in os.environ.items() if k not in (
            bt.HOLDER_ENV, "AGENTDESK_DEPLOY_BINARY", "AGENTDESK_DEPLOY_SKIP_BUILD_CACHE_CLEANUP")}
        proc = subprocess.run(["bash", "-c", f"set -euo pipefail\n{name}() {{{body}\n}}\n{name}"],
                              capture_output=True, text=True, timeout=30,
                              env={**env, "PATH": f"{cargo.parent}:{env['PATH']}", "REPO": str(self.tmp),
                                   "DEPLOY_BUILD_PROFILE": "release", bt.DIAG_FD_ENV: ""})
        self.assertNotIn("fixture breach", proc.stderr)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("still held after 60s", proc.stderr)
        self.assertIn("cargo clean for release failed; continuing", proc.stdout)
        self.assertFalse(cleaned.exists(), "cargo clean ran without the token")


class CancelWhileWaitingTests(TokenTestCase):
    def test_a_signal_while_waiting_spawns_nothing_and_leaves_the_token_alone(self) -> None:
        for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            with self.subTest(sig=sig.name):
                spawned = self.tmp / f"{sig.name}.spawned"
                holder = self.open_token()
                fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
                before = self.token.stat()
                # SIG_DFL first: an inherited SIG_IGN is the caller's choice and unsupervised.
                waiter = self.driver(f"signal.signal({int(sig)}, signal.SIG_DFL)\n"
                                     f"run([sys.executable, '-c', \"open({str(spawned)!r}, 'w')\"])",
                                     env={bt.WAIT_TIMEOUT_ENV: "10", bt.DIAG_FD_ENV: ""})
                self.addCleanup(waiter.kill)
                self.assertIn("waiting for", waiter.stderr.readline())
                os.kill(waiter.pid, sig)
                with contextlib.suppress(subprocess.TimeoutExpired):
                    waiter.wait(timeout=1)
                fcntl.flock(holder, fcntl.LOCK_UN)  # a waiter that survived would now spawn
                _, err = waiter.communicate(timeout=30)
                self.assertEqual(waiter.returncode, -int(sig), err)
                self.assertFalse(spawned.exists(), "a cancelled waiter spawned its command")
                after = self.token.stat()
                self.assertEqual((before.st_dev, before.st_ino), (after.st_dev, after.st_ino))
                queue = os.listdir(bt.queue_dir(str(self.token)))
                self.assertEqual([n for n in queue if not n.startswith(".")], [], "ticket left behind")


class CliTests(TokenTestCase):
    def test_the_cli_requires_a_command(self) -> None:
        self.assertEqual(bt.main(["build_token.py"]), bt.EXIT_USAGE)
        self.assertEqual(bt.main(["build_token.py", "--"]), bt.EXIT_USAGE)

    def test_the_cli_runs_through_the_bound_temporary_token(self) -> None:
        proc = self.driver("raise SystemExit(bt.main(['build_token.py', '--',"
                           " '/bin/sh', '-c', 'exit 7']))")
        out, err = proc.communicate(timeout=60)
        self.assertEqual(proc.returncode, 7, err)
        self.assertNotIn("fixture breach", err)


class SccacheEnvTests(TokenTestCase):
    """sccache activation lives in the wrapper; fidelity target _defaults.sh:25."""

    DUMP = "import json,os,sys;json.dump(dict(os.environ),open(sys.argv[1],'w'))"

    def child_env(self, *, sccache: bool = True,
                  env: dict[str, str] | None = None) -> dict[str, str]:
        """Run one real command through `run()` and return the env the child saw."""
        brew = self.tmp / "brew"  # A fake dir: never the machine's own sccache.
        brew.mkdir(exist_ok=True)
        if sccache:
            (brew / "sccache").write_text("#!/bin/sh\nexit 0\n")
            (brew / "sccache").chmod(0o755)
        out = self.tmp / "env.json"
        base = {"PATH": "/usr/bin:/bin", "HOME": str(self.tmp)}
        base.update(env or {})
        with mock.patch.object(bt, "_HOMEBREW_BIN", str(brew)):
            rc = bt.run([sys.executable, "-c", self.DUMP, str(out)],
                        env=base, path=str(self.token))
        self.assertEqual(rc, 0)
        return json.loads(out.read_text(encoding="utf-8"))

    def test_a_resolvable_sccache_reaches_the_child_as_an_absolute_wrapper(self) -> None:
        seen = self.child_env()
        self.assertEqual(seen["RUSTC_WRAPPER"], str(self.tmp / "brew" / "sccache"))
        self.assertEqual(seen["SCCACHE_CACHE_SIZE"], "15G")
        # 0, not the 600s default: a daemon reaped between two token waits loses
        # the hit counters that say whether the cache is worth anything.
        self.assertEqual(seen["SCCACHE_IDLE_TIMEOUT"], "0")
        self.assertIn(str(self.tmp / "brew"), seen["PATH"].split(os.pathsep))

    def test_an_unset_cache_dir_defaults_to_the_dir_the_shell_exports(self) -> None:
        # Unset, sccache uses a platform default and splits the cache away from
        # the $HOME/.cache/sccache that _defaults.sh gives the release scripts.
        shared = self.tmp / ".cache" / "sccache"
        self.assertEqual(self.child_env().get("SCCACHE_DIR"), str(shared))
        self.assertTrue(shared.is_dir(), "the child needs the dir to exist")

    def test_without_sccache_the_child_environment_is_untouched(self) -> None:
        seen = self.child_env(sccache=False)
        for key in ("RUSTC_WRAPPER", "SCCACHE_DIR", "SCCACHE_CACHE_SIZE",
                    "SCCACHE_IDLE_TIMEOUT"):
            self.assertNotIn(key, seen, f"{key} leaked with no sccache to run")
        self.assertEqual(seen["PATH"], "/usr/bin:/bin")

    def test_caller_supplied_values_are_respected_including_an_empty_wrapper(self) -> None:
        self.assertEqual(self.child_env(env={"RUSTC_WRAPPER": ""})["RUSTC_WRAPPER"], "")
        kept = self.child_env(env={"SCCACHE_DIR": str(self.tmp / "own"),
                                   "SCCACHE_CACHE_SIZE": "2G",
                                   "SCCACHE_IDLE_TIMEOUT": "900"})
        self.assertEqual(kept["SCCACHE_DIR"], str(self.tmp / "own"))
        self.assertEqual(kept["SCCACHE_CACHE_SIZE"], "2G")
        self.assertEqual(kept["SCCACHE_IDLE_TIMEOUT"], "900")
        self.assertEqual(kept["RUSTC_WRAPPER"], str(self.tmp / "brew" / "sccache"))

    def test_the_opt_out_skips_activation_entirely(self) -> None:
        # Trimmed and case-folded, so every spelling a caller reaches for lands.
        for value in ("0", "false", "NO", " off "):
            with self.subTest(value=value):
                seen = self.child_env(env={bt.SCCACHE_OPT_OUT_ENV: value})
                self.assertNotIn("RUSTC_WRAPPER", seen)
                self.assertNotIn("SCCACHE_DIR", seen)

    def test_a_caller_supplied_cargo_build_wrapper_stands_on_its_own(self) -> None:
        # docs/ci/sccache-setup.md 2.2: the release scripts clear Cargo's two wrapper
        # switches as a pair, so either one alone is still the caller's decision.
        seen = self.child_env(env={"CARGO_BUILD_RUSTC_WRAPPER": ""})
        self.assertNotIn("RUSTC_WRAPPER", seen, "the pair's other half was ignored")
        self.assertNotIn("SCCACHE_DIR", seen)
        self.assertEqual(seen["PATH"], "/usr/bin:/bin")

    def test_an_uncreatable_cache_dir_drops_the_cache_not_the_build(self) -> None:
        # A regular file as the parent makes makedirs raise NotADirectoryError, an
        # OSError, without depending on permission bits (root ignores those).
        blocked = self.tmp / "not-a-dir"
        blocked.write_text("")
        wanted = blocked / "sccache"
        seen = self.child_env(env={"SCCACHE_DIR": str(wanted)})
        for key in ("RUSTC_WRAPPER", "SCCACHE_CACHE_SIZE", "SCCACHE_IDLE_TIMEOUT"):
            self.assertNotIn(key, seen, f"{key} was written before the dir failed")
        self.assertEqual(seen["PATH"], "/usr/bin:/bin")
        self.assertEqual(seen["SCCACHE_DIR"], str(wanted), "the caller's value stands")


# Linux Script checks provides PyYAML; the native Windows job tests the Win32 API.
from tests.test_build_token_win32_5663 import Win32BuildTokenWorkflowContractTests


if __name__ == "__main__":
    unittest.main()
