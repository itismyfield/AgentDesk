"""Exercise Cargo observation at the release-script process boundary."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from scripts.check_release_token_wiring import (
    DEPLOY_MODULES, NATIVE_MATRIX, REPO, copy_helpers, native_reports, observe, prepare,
)
from scripts import build_token as bt

VARIANTS = {
    "invocation_arguments": 'dry_cmd=(cargo clean)\n"${dry_cmd[@]}" --profile release',
    "bare_array_append": 'dry_cmd=(cargo)\ndry_cmd+=(clean --release)\n"${dry_cmd[@]}"',
    "length_index_append": 'dry_cmd=(cargo clean)\ndry_cmd[${#dry_cmd[@]}]=--release\n"${dry_cmd[@]}"',
    "same_line": 'cargo clean --release && python3 "$SCRIPT_DIR/build_token.py" -- cargo clean --release',
    "function": 'run_cleanup() { cargo "$@"; }\nrun_cleanup clean --release',
    "eval": 'dry_command=cargo\neval "$dry_command clean --release"',
}


class ReleaseTokenWiringTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native_reports = {}

    def native_report(self, script, profile):
        key = (script, profile)
        if key not in self.native_reports:
            self.native_reports.update(native_reports(REPO, observe))
        return self.native_reports[key]

    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="release-wiring-input-")
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        scripts = self.repo / "scripts"
        scripts.mkdir()
        copy_helpers(REPO, scripts)
        for name in ("build-release.sh", "deploy-release.sh", "build_token.py", "release_source.py"):
            shutil.copy2(REPO / "scripts" / name, scripts / name)

    def inject(self, script, command, *, repo=None):
        source = (REPO / "scripts" / script).read_text()
        source = source.replace('. "$SCRIPT_DIR/_defaults.sh"',
                                '. "$SCRIPT_DIR/_defaults.sh"\n' + command, 1)
        ((repo or self.repo) / "scripts" / script).write_text(source)
        return source

    def test_deploy_modules_load_without_starting_deployment(self):
        probe = """set -euo pipefail
set -o functrace
trap 'if [[ ${BASH_SOURCE[0]-} = "$1" ]]; then exit 72; fi' DEBUG
. "$1"
printf loaded
"""
        for name in DEPLOY_MODULES:
            with self.subTest(module=name):
                path = self.repo / "scripts" / name
                result = subprocess.run(["/bin/bash", "-c", probe, "probe", str(path)],
                                        cwd=self.repo, env={"PATH": ""}, text=True,
                                        capture_output=True, timeout=5)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "loaded", ""))

    def test_missing_or_broken_deploy_module_stops_before_lock_and_build(self):
        for name, missing in (("lib/deploy_pg_tunnel.sh", True), ("lib/deploy_assets.sh", False)):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temp:
                root = Path(temp).resolve()
                env = prepare(root, self.repo, "deploy-release.sh")
                module = root / "repo/scripts" / name
                if missing:
                    module.unlink()
                else:
                    module.write_text('broken() {\n')
                result = subprocess.run(["/bin/bash", "scripts/deploy-release.sh"], cwd=root / "repo",
                                        env=env, text=True, capture_output=True, timeout=10)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(name, result.stderr)
                self.assertNotIn("Release deploy lock acquired", result.stdout)
                self.assertFalse((root / "blocked").exists())
                commands = {json.loads(line)["command"] for line in (root / "events.jsonl").read_text().splitlines()}
                self.assertTrue(commands.isdisjoint({"launchctl", "cargo", "lockf", "flock", "ssh"}))

    def test_deploy_lock_reexec_preserves_cli_arguments(self):
        for backend, options in (("lockf", ["-k", "-t"]), ("flock", ["-w"])):
            with self.subTest(backend=backend), tempfile.TemporaryDirectory() as temp:
                root = Path(temp).resolve()
                env = prepare(root, self.repo, "deploy-release.sh")
                env.pop("AGENTDESK_DEPLOY_LOCK_HELD")
                if backend == "flock":
                    (root / "bin/lockf").unlink()
                capture = root / "bin/env"
                capture.unlink()
                capture.write_text('#!/bin/bash\nprintf "%s\\0" "${AGENTDESK_DEPLOY_PEERS:-}" '
                                   '"${AGENTDESK_DEPLOY_FAST:-0}" "${AGENTDESK_DEPLOY_ALL_NODES:-0}" '
                                   '"$@" > "$DRY_ROOT/lock-argv"\n')
                capture.chmod(0o700)
                script = str(root / "repo/scripts/deploy-release.sh")
                lock = str(root / "deploy lock")
                forward = ["--strict-prompts", "", "space 'quote'", "*"]
                for args, flags, rest in (
                    ([], ["", "0", "0"], []),
                    (["--fast", "--cluster", "--peer", "a", "--peer", "b", *forward], ["a,b", "1", "1"], forward),
                ):
                    result = subprocess.run(["/bin/bash", script, *args], cwd=root / "repo",
                                            env=dict(env, AGENTDESK_DEPLOY_LOCK_FILE=lock),
                                            capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    actual = (root / "lock-argv").read_bytes().decode().split("\0")
                    self.assertEqual(actual, [*flags, "AGENTDESK_DEPLOY_LOCK_HELD=1", backend,
                                              *options, "1800", lock, script, *rest, ""])

    def test_failed_dashboard_build_still_aborts_the_release_stage(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            env = prepare(root, self.repo, "deploy-release.sh")
            npm = root / "bin/npm"
            npm.unlink()
            npm.write_text('#!/bin/bash\nexit 39\n')
            npm.chmod(0o700)
            result = subprocess.run(["/bin/bash", "scripts/deploy-release.sh"], cwd=root / "repo",
                                    env=env, text=True, capture_output=True, timeout=30)
            self.assertEqual(result.returncode, 39, result.stdout + result.stderr)
            self.assertIn("Building dashboard...", result.stdout)
            self.assertEqual(result.stdout.count("═══ DEPLOY FAILED (exit=39) ═══"), 1)
            self.assertNotIn("Staging managed skills", result.stdout)
            self.assertFalse((root / "completed").exists())

    def test_current_scripts_complete_all_cargo_phases_under_the_token(self):
        for script, profile in NATIVE_MATRIX:
            with self.subTest(script=script, profile=profile):
                report = self.native_report(script, profile)
                self.assertEqual(report["errors"], [], report)
                self.assertNotIn("command not found", report["stderr"], report)
                calls = report["cargo"]
                self.assertTrue(all(c["held"] for c in calls if c["release"]), calls)
                self.assertEqual(report["builds"], 1, calls)
                phases = [c["argv"][0] for c in calls]
                self.assertEqual(phases.count("build"), 1, calls)
                if script == "deploy-release.sh":
                    self.assertIn("clean", phases)
                    metadata = next(c for c in calls if c["argv"][0] == "metadata")
                    self.assertFalse(metadata["held"])
                    events = report["events"]
                    verify = next(i for i, event in enumerate(events)
                                  if event["command"] == "codesign"
                                  and event["argv"][:2] == ["-v", "--strict"])
                    clean = next(i for i, event in enumerate(events)
                                 if event["command"] == "cargo" and event["argv"][:1] == ["clean"])
                    self.assertLess(verify, clean, report)
        for target in ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"):
            with self.subTest(target=target):
                self.assertEqual(observe(REPO, "build-release.sh", "release", target=target)["errors"], [])

    def test_release_source_is_checked_around_cargo_under_the_token(self):
        for script, profile in NATIVE_MATRIX:
            with self.subTest(script=script, profile=profile):
                report = self.native_report(script, profile)
                self.assertEqual(report["errors"], [], report)
                events = report["events"]
                build = next(i for i, event in enumerate(events)
                             if event["command"] == "cargo" and event["argv"][0] == "build")
                probes = [(i, event) for i, event in enumerate(events) if event.get("source_probe")]
                self.assertTrue(probes)
                self.assertLess(probes[0][0], build)
                self.assertGreater(probes[-1][0], build)
                self.assertTrue(all(event["held"] for _, event in probes), probes)
                self.assertFalse(events[build]["checkout_sha_in_cargo"])
                records = ([e["record"] for e in events if e["command"] == "package_witness"]
                           if script == "build-release.sh" else report["staged_records"])
                witness, = records
                self.assertEqual(witness["source_sha"], "a" * 40)
                self.assertEqual(witness["target"], "aarch64-apple-darwin")

    def test_native_matrix_consumers_share_one_dry_run_per_combination(self):
        reports = {key: self.native_report(*key) for key in NATIVE_MATRIX}

        def fake_observe(repo, script, profile, **options):
            return {"errors": []} if options else reports[(script, profile)]

        with mock.patch(f"{__name__}.observe", side_effect=fake_observe) as fake, \
                mock.patch.object(type(self), "native_reports", {}):
            self.test_current_scripts_complete_all_cargo_phases_under_the_token()
            self.test_release_source_is_checked_around_cargo_under_the_token()
        matrix_calls = [c.args[1:] for c in fake.call_args_list if not c.kwargs]
        self.assertEqual(sorted(matrix_calls), sorted(NATIVE_MATRIX))

    def test_current_deploy_tools_build_an_older_checkout(self):
        for profile in ("release", "release-fast"):
            with self.subTest(profile=profile):
                report = observe(REPO, "deploy-release.sh", profile, legacy_checkout=True)
                self.assertEqual(report["errors"], [], report)
                build, = [event for event in report["cargo"] if event["argv"][0] == "build"]
                self.assertTrue(build["held"] and build["in_target_checkout"], build)
                witness, = report["staged_records"]
                self.assertEqual(witness["source_sha"], "a" * 40)
                argv = build["argv"]
                built = "release" if "--release" in argv else argv[argv.index("--profile") + 1]
                self.assertEqual(built, profile)

    def test_linked_stubs_dispatch_by_invoked_name(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            env = prepare(root, REPO, "build-release.sh")
            bin_dir = root / "bin"
            for name, status, output in (("uname", 0, "Darwin\n"),
                                         ("rustc", 0, "host: aarch64-apple-darwin\n"),
                                         ("curl", 7, "")):
                with self.subTest(name=name):
                    stub = bin_dir / name
                    self.assertEqual(stub.lstat().st_ino, (bin_dir / "cargo").lstat().st_ino)
                    result = subprocess.run([str(stub)], env=env, capture_output=True,
                                            text=True, timeout=5)
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertEqual(result.stdout, output)

    def test_config_resolver_stub_accepts_only_its_fixture_path_and_root(self):
        with tempfile.TemporaryDirectory(prefix="release-resolver-stub-") as temp:
            root = Path(temp).resolve()
            env = prepare(root, REPO, "build-release.sh")
            resolver = str(root / "repo/scripts/resolve-config-path.sh")
            release = str(root / "release")
            command = [str(root / "bin/bash")]
            result = subprocess.run(command + [resolver, release], env=env,
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, str(root / "release/config/agentdesk.yaml") + "\n")
            for args in ([str(root / "other/resolve-config-path.sh"), release],
                         [str(root.parent / "resolve-config-path.sh"), release],
                         [resolver, str(root / "other-release")],
                         [resolver, release, "extra"], [resolver]):
                with self.subTest(args=args):
                    result = subprocess.run(command + args, env=env,
                                            capture_output=True, text=True, timeout=5)
                    self.assertEqual(result.returncode, 97, result.stdout + result.stderr)
                    self.assertIn("unexpected Bash call", (root / "blocked").read_text())

    def test_indirect_release_calls_fail_where_the_old_scanner_passed(self):
        def run(script, command):
            with tempfile.TemporaryDirectory() as temp:
                repo = Path(temp)
                shutil.copytree(self.repo / "scripts", repo / "scripts")
                self.inject(script, command, repo=repo)
                return observe(repo, script, "release")

        with ThreadPoolExecutor(max_workers=4) as pool:
            pending = {(script, name): pool.submit(run, script, command)
                       for script in ("build-release.sh", "deploy-release.sh") for name, command in VARIANTS.items()}
            for (script, name), future in pending.items():
                with self.subTest(script=script, variant=name):
                    report = future.result()
                    self.assertTrue(report["errors"], report)
                    self.assertTrue(all(e.startswith("release cargo outside build token:")
                                        for e in report["errors"]), report)
                    print(json.dumps({"script": script, "variant": name,
                                      "runtime": "FAIL", "reason": report["errors"]}))

    def test_extra_release_build_is_refused_even_when_serialized(self):
        for profile in ("release", "release-fast"):
            with self.subTest(profile=profile):
                self.inject(
                    "deploy-release.sh",
                    f'python3 "$SCRIPT_DIR/build_token.py" -- cargo build --profile {profile}',
                )
                report = observe(self.repo, "deploy-release.sh", profile)
                self.assertEqual(report["builds"], 2, report)
                self.assertEqual(
                    report["errors"], ["dry coverage: expected one Cargo build, observed 2"], report
                )

    def test_cleanup_soft_failure_and_forged_markers_cannot_hide_unheld_calls(self):
        path = self.repo / "scripts/deploy-release.sh"
        clean_call = 'ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS=60 python3 scripts/build_token.py -- "${clean_cmd[@]}"'
        self.assertEqual(path.read_text().count(clean_call), 1)
        source = path.read_text().replace(clean_call,
            'ADK_BUILD_TOKEN_HOLDER=forged "${clean_cmd[@]}"; false')
        path.write_text(source)
        report = observe(self.repo, "deploy-release.sh", "release-fast")
        self.assertEqual(len(report["errors"]), 1, report)
        self.assertIn("release cargo outside build token:", report["errors"][0])
        clean = next(c for c in report["cargo"] if c["argv"][0] == "clean")
        self.assertEqual(clean["holder"], "forged")
        self.assertFalse(clean["held"])
        self.assertIn("failed; continuing with staged release artifact", report["stdout"])

    def test_side_effect_stubs_refuse_escape_even_when_shell_ignores_errors(self):
        outside = self.repo / "must-not-be-created"
        self.inject("deploy-release.sh", f"""
mkdir {shlex.quote(str(outside))} || true
launchctl bootout dry-test || true
ssh dry-test invalid || true
kill -0 $$ || true
""")
        with mock.patch.dict(os.environ, {
                "HOME": str(self.repo), "AGENTDESK_ROOT_DIR": str(outside),
                "BASH_ENV": "/does-not-exist", "ADK_BUILD_TOKEN_HOLDER": "ambient-forgery"}):
            report = observe(self.repo, "deploy-release.sh", "release")
        self.assertFalse(outside.exists())
        self.assertEqual(len(report["errors"]), 1, report)
        reason = report["errors"][0]
        for diagnostic in ("dry safety:", "path outside dry root", "launchctl", "ssh", "builtin kill forbidden"):
            self.assertIn(diagnostic, reason)
        self.assertTrue(all(c["held"] for c in report["cargo"] if c["release"]))

    def test_early_success_exit_is_not_a_completed_observation(self):
        (self.repo / "scripts/build-release.sh").write_text("exit 0\n")
        report = observe(self.repo, "build-release.sh", "release")
        self.assertIn("dry execution incomplete: exit=0", report["errors"])
        self.assertIn("dry coverage: missing Cargo phases ['build']", report["errors"])


class SccacheConsumerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="sccache-consumer-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.brew = self.root / "late-brew"
        self.brew.mkdir()
        self.executable(self.brew / "sccache", "#!/bin/sh\nexit 0\n")
        self.executable(self.bin / "rustc", "#!/bin/sh\necho host: aarch64-apple-darwin\n")
        self.output = self.root / "env.json"
        self.env = {"HOME": str(self.root), "PATH": f"{self.bin}:/usr/bin:/bin",
                    "ENV_OUTPUT": str(self.output)}

    def executable(self, path, source):
        path.write_text(source)
        path.chmod(0o700)

    def test_campaign_inherits_the_ambient_environment_and_preserves_the_parent(self):
        command = [sys.executable, "-c",
                   "import json,os;json.dump(dict(os.environ),open(os.environ['ENV_OUTPUT'],'w'))"]
        with mock.patch.dict(os.environ, self.env, clear=True), \
                mock.patch.object(bt, "_HOMEBREW_BIN", str(self.brew)):
            before = dict(os.environ)
            self.assertEqual(bt.run(command, path=str(self.root / "token")), 0)
            self.assertEqual(dict(os.environ), before)
        seen = json.loads(self.output.read_text())
        self.assertEqual(seen["RUSTC_WRAPPER"], str(self.brew / "sccache"))
        self.assertEqual(seen["PATH"], f"{self.brew}:{self.env['PATH']}")
        self.assertEqual(seen["SCCACHE_DIR"], str(self.root / ".cache/sccache"))
        self.assertEqual(seen["SCCACHE_CACHE_SIZE"], "15G")
        self.assertEqual(seen["SCCACHE_IDLE_TIMEOUT"], "0")

    def test_release_consumers_preserve_shell_activation_or_the_empty_opt_out_pair(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        defaults = (REPO / "scripts/_defaults.sh").read_text()
        self.assertEqual(defaults.count('local homebrew_bin="/opt/homebrew/bin"'), 1)
        (scripts / "_defaults.sh").write_text(defaults.replace(
            'local homebrew_bin="/opt/homebrew/bin"',
            f'local homebrew_bin="{self.root}/missing-brew"') +
            '\n_preflight_resource_contention() { return 0; }\n')
        driver = self.root / "driver.py"
        driver.write_text(f"""
import os, sys
from pathlib import Path
sys.path.insert(0, {str(REPO / 'scripts')!r})
import build_token as bt
assert Path(sys.argv[1]).resolve() == Path.cwd() / 'scripts/build_token.py'
assert sys.argv[2] == '--release-source' and sys.argv[6] == '--'
assert 'cargo' in sys.argv[7:]
bt._HOMEBREW_BIN = {str(self.brew)!r}
real_open = os.open
def sealed_open(path, *args, **kwargs):
    assert 'adk-build-token.lock' not in str(path), 'canonical token forbidden'
    return real_open(path, *args, **kwargs)
os.open = sealed_open
raise SystemExit(bt.run(sys.argv[7:], path={str(self.root / 'token')!r}, release_source=tuple(sys.argv[3:6])))
""")
        self.executable(self.bin / "cargo", f"#!{sys.executable}\n" +
                        "import json,os;json.dump(dict(os.environ),open(os.environ['ENV_OUTPUT'],'w'))\n")
        for script, profile in (("build-release.sh", "release"),
                                ("deploy-release.sh", "release"),
                                ("deploy-release.sh", "release-fast")):
            source = (REPO / "scripts" / script).read_text()
            start = 'export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-15G}"'
            if script == "deploy-release.sh":
                start = 'if [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ "$PEER_BINARY_ACCEPTED" != 1 ]; then'
            end = ('echo "[2/3] Dashboard' if script == "build-release.sh" else
                   '# The binary itself reports its O ledger reader;')
            self.assertEqual(source.count(start), 1)
            self.assertEqual(source.count(end), 1)
            fragment = source.split(start)[1].split(end)[0]
            scenario = self.root / "scenario.sh"
            scenario.write_text(f"""set -euo pipefail
REPO={shlex.quote(str(self.root))}
ADK_REL="$REPO"
SCRIPT_DIR="$REPO/scripts"
cd "$REPO"
. "$SCRIPT_DIR/_defaults.sh"
PYTHON=python3
python3() {{ {shlex.quote(sys.executable)} {shlex.quote(str(driver))} "$@"; }}
BUILD_PROFILE={profile}
DEPLOY_BUILD_PROFILE={profile}
DEPLOY_LOCK_TIMEOUT_SECS=5
DEPLOY_RUN_STARTED="$SECONDS"
TARGET=aarch64-apple-darwin
BINARY_DIR="$REPO"
BINARY_NAME=artifact
export TMPDIR="$REPO"
CARGO_TARGET_ARGS=(--target "$TARGET")
_ensure_dashboard_dependencies() {{ :; }}
_check_repo_remote_freshness() {{ :; }}
_external_artifact_would_skip_o_writer() {{ return 1; }}
_resolve_default_release_binary() {{ echo "$REPO/artifact"; }}
PEER_BINARY_ACCEPTED=0
# Exercise the source-build consumer without peers, transfers or a ledger floor.
_schema_order_peers() {{ :; }}
_peer_binary_platform() {{ return 1; }}
_select_peer_binary() {{ PEER_BINARY_ACCEPTED=0; }}
_binary_would_revert_o_ledger() {{ return 1; }}
""" + start + fragment + "\n:\n")
            for installed in (False, True):
                sccache = self.bin / "sccache"
                if installed:
                    self.executable(sccache, "#!/bin/sh\nexit 0\n")
                else:
                    sccache.unlink(missing_ok=True)
                self.output.unlink(missing_ok=True)
                with self.subTest(script=script, profile=profile, installed=installed):
                    result = subprocess.run(["/bin/bash", str(scenario)], env=self.env,
                                            text=True, capture_output=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertNotIn("command not found", result.stderr)
                    seen = json.loads(self.output.read_text())
                    self.assertNotIn("ADK_RELEASE_CHECKOUT_SHA", seen)
                    self.assertEqual(seen["PATH"], self.env["PATH"])
                    self.assertEqual(seen["SCCACHE_CACHE_SIZE"], "15G")
                    if installed:
                        self.assertEqual(seen["RUSTC_WRAPPER"], str(sccache))
                        self.assertEqual(seen["SCCACHE_DIR"], str(self.root / ".cache/sccache"))
                        self.assertEqual(seen["SCCACHE_IDLE_TIMEOUT"], "0")
                        self.assertNotIn("CARGO_BUILD_RUSTC_WRAPPER", seen)
                    else:
                        self.assertEqual(seen["RUSTC_WRAPPER"], "")
                        self.assertEqual(seen["CARGO_BUILD_RUSTC_WRAPPER"], "")
                        self.assertNotIn("SCCACHE_DIR", seen)
                        self.assertNotIn("SCCACHE_IDLE_TIMEOUT", seen)


if __name__ == "__main__":
    unittest.main()
