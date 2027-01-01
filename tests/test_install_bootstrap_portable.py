import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import unittest
from pathlib import Path
from urllib.parse import quote

import yaml


ROOT = Path(__file__).resolve().parents[1]
INSTALL_SCRIPT = ROOT / "scripts" / "install.sh"
DASHBOARD_TOOLCHAIN_SCRIPT = ROOT / "scripts" / "check-dashboard-toolchain.sh"
DASHBOARD_INSTALL_STATE_SCRIPT = ROOT / "scripts" / "check-dashboard-install-state.mjs"
DASHBOARD_DEPENDENCY_INSTALL_SCRIPT = ROOT / "scripts" / "install-dashboard-dependencies.sh"


class InstallBootstrapPortableTests(unittest.TestCase):
    def read_script(self) -> str:
        return INSTALL_SCRIPT.read_text(encoding="utf-8")

    def test_install_support_local_and_pinned_paths_verify_the_same_contract(self):
        source = self.read_script()
        section = source[source.index("verify_install_support() {"):source.index("select_release_tag() {")]
        pins = "\n".join(line for line in source.splitlines() if line.startswith("INSTALL_SUPPORT_"))
        with tempfile.TemporaryDirectory(prefix="agentdesk-install-support-") as temp:
            root = Path(temp)
            pinned = root / "pinned"
            local = root / "local"
            for directory in (pinned, local):
                directory.mkdir()
                for name in ("install_runtime_assets.py", "runtime-assets.txt"):
                    shutil.copyfile(ROOT / "scripts" / name, directory / name)
            harness = pins + "\n" + section + r"""
set -eu
REPO=fixture/repo
INSTALL_SCRATCH="$1"
fail() { echo "$1" >&2; exit 1; }
curl() {
  while [ "$1" != '-o' ]; do
    url="$1"
    shift
  done
  [[ "$url" == "https://raw.githubusercontent.com/$REPO/$INSTALL_SUPPORT_REF/scripts/"* ]]
  echo "${url##*/}" >>"$INSTALL_SCRATCH/curl.calls"
  cp "$PINNED_DIR/${url##*/}" "$2"
}
prepare_install_support
cmp "$INSTALL_SUPPORT_DIR/runtime-assets.txt" "$PINNED_DIR/runtime-assets.txt"
cmp "$INSTALL_SUPPORT_DIR/install_runtime_assets.py" "$PINNED_DIR/install_runtime_assets.py"
"""
            env = {**os.environ, "PINNED_DIR": str(pinned)}
            for directory, expected_calls in ((local, []), (root, ["install_runtime_assets.py", "runtime-assets.txt"])):
                script = directory / "installer-fixture.sh"
                work = directory / "scratch"
                script.write_text(harness, encoding="utf-8")
                run = subprocess.run(["bash", str(script), str(work)], env=env, text=True, capture_output=True)
                self.assertEqual(run.returncode, 0, run.stderr)
                calls = work / "curl.calls"
                self.assertEqual(calls.read_text().splitlines() if calls.exists() else [], expected_calls)
            (pinned / "runtime-assets.txt").write_text("invalid contract\n", encoding="utf-8")
            run = subprocess.run(["bash", str(root / "installer-fixture.sh"), str(root / "tampered")],
                                 env=env, text=True, capture_output=True)
            self.assertEqual(run.returncode, 1)
            self.assertIn("Installer support checksum mismatch", run.stderr)

    def test_signed_install_and_rollback_keep_a_matching_source_record(self):
        with tempfile.TemporaryDirectory(prefix="agentdesk-install-source-") as temp:
            root = Path(temp)
            support = root / "support"
            support.mkdir()
            (support / "install_runtime_assets.py").write_text("pass\n")
            installer = INSTALL_SCRIPT.read_text()
            start = installer.index("render_database_config() {")
            end = installer.index("read_boot_incarnation() {", start)
            driver = root / "install-fixture.sh"
            driver.write_text(installer[start:end] + r"""
set -eu
INSTALL_DIR="$1/runtime"
CONFIG_PATH="$INSTALL_DIR/config/agentdesk.yaml"
DATABASE_URL_INPUT="postgres://fixture@127.0.0.1/fixture"
INSTALL_SUPPORT_DIR="$1/support"
INSTALL_STAGE=""
INSTALL_SCRATCH=""
INSTALL_COMMITTED=0
OLD_BINARY_PRESENT=0
OLD_BINARY_LOCKED=0
BINARY_REPLACED=0
sign_binary_with_fallback() { printf '\n# test signature\n' >> "$1"; }
chflags() { :; }
stat() { :; }
trap finish_install EXIT
install_runtime "$1" "$1/agentdesk"
if [ "$2" = rollback ]; then exit 7; fi
INSTALL_COMMITTED=1
""")
            binary = root / "agentdesk"
            binary.write_text("""#!/bin/sh
if [ "$1" = onboarding ]; then echo '{"state":"ready","field":"database"}'; fi
""")
            before_signing = hashlib.sha256(binary.read_bytes()).hexdigest()
            record = root / "agentdesk.source.json"
            installed = root / "runtime/bin/agentdesk"
            installed_record = installed.with_name(record.name)

            def write_record(source, sha):
                record.write_text(json.dumps({
                    "schema_version": 1, "source_sha": source,
                    "target": "aarch64-apple-darwin", "sha256": sha,
                }))

            def install(mode="success"):
                return subprocess.run(["bash", str(driver), str(root), mode],
                                      capture_output=True, text=True, timeout=10)

            def check(result, status):
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)

            write_record("a" * 40, before_signing)
            check(install(), 0)
            previous = json.loads(installed_record.read_text())
            self.assertEqual(previous["source_sha"], "a" * 40)
            self.assertEqual(previous["sha256"], hashlib.sha256(installed.read_bytes()).hexdigest())
            self.assertNotEqual(previous["sha256"], before_signing)

            write_record("b" * 40, before_signing)
            check(install("rollback"), 7)
            self.assertEqual(json.loads(installed_record.read_text()), previous)
            self.assertEqual(previous["sha256"], hashlib.sha256(installed.read_bytes()).hexdigest())

            write_record("b" * 40, "0" * 64)
            check(install(), 0)
            self.assertFalse(installed_record.exists())

            write_record("a" * 40, before_signing)
            check(install(), 0)
            record.unlink()
            check(install(), 0)
            self.assertFalse(installed_record.exists())

    def test_release_dispatch_build_targets(self):
        linux = "x86_64-unknown-linux-gnu"
        platforms = {linux, "aarch64-apple-darwin", "x86_64-pc-windows-msvc"}
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        jobs = yaml.safe_load(workflow)["jobs"]
        builds = [jobs[name] for name in jobs["publish"]["needs"] if "strategy" in jobs[name]]
        for job in builds:
            self.assertIsInstance(job["strategy"]["matrix"], dict, "release runners must be known before dispatch")
        mac = "aarch64-apple-darwin"
        deploy = jobs["deploy_mac"]
        for event, linux_only, mac_only, expected, deploy_expected in [
            ("workflow_dispatch", False, False, platforms, False),
            ("workflow_dispatch", True, False, {linux}, False),
            ("workflow_dispatch", False, True, set(), True),
            ("pull_request", False, False, platforms, True),
        ]:
            enabled = {"${{ !inputs.mac_only }}": not mac_only,
                       "${{ !inputs.linux_only && !inputs.mac_only }}": not linux_only and not mac_only,
                       "inputs.mac_only || github.event_name == 'pull_request'": mac_only or event == "pull_request"}
            targets = [row["target"] for job in builds if enabled[job["if"]]
                       for row in job["strategy"]["matrix"]["include"]]
            self.assertCountEqual(targets, expected)
            self.assertEqual(enabled[deploy["if"]], deploy_expected)
        native = next(step["with"] for step in deploy["steps"] if step.get("uses") == "./.github/actions/release-native")
        self.assertEqual((native["target"], native["profile"]), (mac, "release"))
        self.assertEqual(deploy["runs-on"], "macos-15")

    def test_dashboard_workflows_require_high_audit(self):
        command = re.compile(r"^(?:bash\s+)?(?:\./)?scripts/verify-dashboard\.sh(?:\s|$)", re.M)
        for filename in ("ci-pr.yml", "ci-nightly.yml", "release.yml"):
            with self.subTest(workflow=filename):
                path = ROOT / ".github" / "workflows" / filename
                workflow = yaml.safe_load(path.read_text(encoding="utf-8"))
                job = workflow["jobs"]["dashboard"]
                if filename == "ci-pr.yml":
                    verify_steps = [step for step in job["steps"] if step.get("name") == "dashboard build/test"]
                    with tempfile.TemporaryDirectory() as raw:
                        root = Path(raw)
                        (root / "scripts/ci/checks.d").mkdir(parents=True)
                        for source in ("scripts/ci-script-checks.sh", "scripts/ci/script_check_timing.sh",
                                       "scripts/ci/script_check_inputs.py", "scripts/ci/checks.d/0990-dashboard.sh"):
                            shutil.copy2(ROOT / source, root / source)
                        env = {key: value for key, value in os.environ.items() if not key.startswith("SCRIPT_CHECK_")}
                        env.pop("GITHUB_STEP_SUMMARY", None)
                        runner = ["bash", str(root / "scripts/ci-script-checks.sh")]
                        self.write_executable(root / "scripts/verify-dashboard.sh", 'test -z "${DASHBOARD_AUDIT_WAIVER:-}"\nexit 42')
                        for step in verify_steps:
                            result = subprocess.run(["bash", "-ec", step["run"]], cwd=root, capture_output=True)
                            self.assertEqual(result.returncode, 42, result.stderr)
                        full = subprocess.run(runner, cwd=root, env=env, capture_output=True, timeout=120)
                        self.assertEqual(full.returncode, 42, full.stderr)
                        shard = subprocess.run(
                            [*runner, "--shard", "guards"], cwd=root, env=env, capture_output=True, timeout=120)
                        self.assertEqual(shard.returncode, 0, shard.stderr)
                        (root / ".github/workflows").mkdir(parents=True)
                        shutil.copy2(path, root / ".github/workflows/ci-pr.yml")
                        env.update(GITHUB_EVENT_NAME="pull_request", SCRIPT_CHECK_CHANGES_RESULT="success")
                        for changed, expected in (("docs/example.md", 0), ("dashboard/src/app.ts", 42)):
                            env["SCRIPT_CHECK_CHANGED_FILES"] = json.dumps([changed])
                            result = subprocess.run(runner, cwd=root, env=env, capture_output=True, timeout=120)
                            self.assertEqual(result.returncode, expected, result.stderr)
                else:
                    verify_steps = [step for step in job["steps"] if command.search(step.get("run", ""))]
                self.assertTrue(verify_steps, "Dashboard verification step is required")
                for context in (workflow, job, *verify_steps):
                    self.assertNotIn("DASHBOARD_AUDIT_WAIVER", context.get("env", {}))

    def test_dashboard_filter_owns_all_toolchain_guard_inputs(self):
        from scripts.ci.script_check_inputs import COMMON_INPUTS

        workflow = (ROOT / ".github" / "workflows" / "ci-pr.yml").read_text(encoding="utf-8")
        dashboard_filter = workflow.split("            dashboard:\n", 1)[1].split(
            "            high_risk_recovery:\n", 1
        )[0]

        for path in (
            *COMMON_INPUTS,
            ".nvmrc",
            "defaults.json",
            "dashboard/**",
            "scripts/check-dashboard-install-state.mjs",
            "scripts/check-dashboard-toolchain.sh",
            "scripts/install-dashboard-dependencies.sh",
            "scripts/verify-dashboard.sh",
        ):
            self.assertIn(f"- '{path}'", dashboard_filter)

    @unittest.skipIf(os.name == "nt", "behavioral dashboard installer uses POSIX paths")
    def test_dashboard_dependency_installer_includes_dev_under_production_env(self):
        if shutil.which("bash") is None:
            self.skipTest("bash is not available")

        with tempfile.TemporaryDirectory() as tmp:
            temp = Path(tmp)
            dashboard = temp / "dashboard"
            fakebin = temp / "fakebin"
            dashboard.mkdir()
            fakebin.mkdir()
            (dashboard / "package.json").write_text("{}\n", encoding="utf-8")
            (dashboard / "package-lock.json").write_text("{}\n", encoding="utf-8")
            self.write_executable(
                fakebin / "npm",
                """
                if [[ " $* " != *" ci "* || " $* " != *" --include=dev "* ]]; then
                  printf 'missing deterministic dev dependency flags: %s\n' "$*" >&2
                  exit 9
                fi
                """,
            )

            env = os.environ.copy()
            env.update(
                {
                    "PATH": f"{fakebin}:{env['PATH']}",
                    "NODE_ENV": "production",
                    "NPM_CONFIG_OMIT": "dev",
                }
            )
            result = subprocess.run(
                ["bash", str(DASHBOARD_DEPENDENCY_INSTALL_SCRIPT), str(dashboard)],
                cwd=ROOT,
                env=env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    @unittest.skipIf(shutil.which("node") is None, "dashboard cache validation requires Node")
    def test_dashboard_install_state_requires_exact_lock_versions(self):
        with tempfile.TemporaryDirectory() as tmp:
            dashboard = Path(tmp) / "dashboard"
            package_dir = dashboard / "node_modules" / "example-package"
            package_dir.mkdir(parents=True)
            (dashboard / "package.json").write_text(
                '{"devDependencies":{"example-package":"1.0.0"}}\n', encoding="utf-8"
            )
            lock = {
                "lockfileVersion": 3,
                "packages": {
                    "": {"devDependencies": {"example-package": "1.0.0"}},
                    "node_modules/example-package": {
                        "version": "1.0.0",
                        "resolved": "https://registry.example/example-package.tgz",
                        "integrity": "sha512-test",
                    },
                },
            }
            (dashboard / "package-lock.json").write_text(json.dumps(lock), encoding="utf-8")
            installed_lock = {"lockfileVersion": 3, "packages": dict(lock["packages"])}
            installed_lock["packages"].pop("")
            (dashboard / "node_modules" / ".package-lock.json").write_text(
                json.dumps(installed_lock), encoding="utf-8"
            )
            (package_dir / "package.json").write_text(
                '{"name":"example-package","version":"1.0.0"}\n', encoding="utf-8"
            )

            exact = subprocess.run(
                ["node", str(DASHBOARD_INSTALL_STATE_SCRIPT), str(dashboard)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
            self.assertEqual(exact.returncode, 0, exact.stdout + exact.stderr)

            installed_lock["packages"]["node_modules/example-package"]["version"] = "0.9.0"
            (dashboard / "node_modules" / ".package-lock.json").write_text(
                json.dumps(installed_lock), encoding="utf-8"
            )
            stale = subprocess.run(
                ["node", str(DASHBOARD_INSTALL_STATE_SCRIPT), str(dashboard)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
            self.assertNotEqual(stale.returncode, 0)
            self.assertIn("version does not match package-lock.json", stale.stderr)

    @unittest.skipIf(os.name == "nt", "behavioral dashboard toolchain guard uses POSIX paths")
    def test_dashboard_toolchain_guard_rejects_an_old_node(self):
        if shutil.which("bash") is None:
            self.skipTest("bash is not available")

        with tempfile.TemporaryDirectory() as tmp:
            temp = Path(tmp)
            repo = temp / "repo"
            fakebin = temp / "fakebin"
            (repo / "dashboard").mkdir(parents=True)
            fakebin.mkdir()
            (repo / ".nvmrc").write_text("22.22.0\n", encoding="utf-8")
            (repo / "dashboard" / "package.json").write_text("{}\n", encoding="utf-8")
            (repo / "dashboard" / "package-lock.json").write_text("{}\n", encoding="utf-8")
            self.write_executable(
                fakebin / "node",
                """
                if [[ "${1:-}" == "-e" ]]; then
                  exit 1
                fi
                echo v22.21.0
                """,
            )
            self.write_executable(fakebin / "npm", "exit 0\n")

            env = os.environ.copy()
            env["PATH"] = f"{fakebin}:{env['PATH']}"
            scripts = repo / "scripts"
            scripts.mkdir()
            for path in (DASHBOARD_TOOLCHAIN_SCRIPT, ROOT / "scripts/verify-dashboard.sh"):
                shutil.copy2(path, scripts)
            marker = temp / "installed"
            self.write_executable(scripts / "install-dashboard-dependencies.sh", 'touch "$INSTALL_MARKER"; exit 82')
            env.update(REPO=str(repo), SCRIPT_DIR=str(scripts), INSTALL_MARKER=str(marker))
            install = self.read_script()
            step = install[install.index('  if [ -d "dashboard" ]; then'):
                           install.index('  install_runtime "$TMPDIR_BUILD"')]
            for entry in (
                ["bash", str(scripts / "verify-dashboard.sh")],
                ["bash", "-ec", '. "$1"; _ensure_dashboard_dependencies', "deploy", str(ROOT / "scripts/lib/deploy_source.sh")],
                ["bash", "-ec", "info() { :; }; fail() { exit 1; };\n" + step],
            ):
                with self.subTest(entry=entry[1:2]):
                    result = subprocess.run(entry, cwd=repo, env=env, text=True, capture_output=True)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("requires Node >=22.22.0", result.stderr)
                    self.assertIn("found v22.21.0", result.stderr)
                    self.assertFalse(marker.exists())

            real_node = shutil.which("node")
            if not real_node:
                self.skipTest("dashboard audit parser requires Node")
            (fakebin / "node").unlink()
            (repo / ".nvmrc").write_text("1.0.0\n", encoding="utf-8")
            (repo / "dashboard/audit-allowlist.json").write_text('{"advisories":[]}', encoding="utf-8")
            self.write_executable(scripts / "install-dashboard-dependencies.sh", 'echo install >> "$STEPS"')
            self.write_executable(fakebin / "npm", 'echo "$*" >> "$STEPS"; '
                                  'if [[ "$1" == audit ]]; then printf "%s\\n" "$REPORT"; fi')
            via = {"name": "fixture", "severity": "high", "url": "https://example.invalid/advisories/fixture",
                   "title": "blocked test advisory"}
            steps = temp / "steps"
            for advisories, expected, status in (([via], ["install", "audit --json"], 1),
                    ([], ["install", "audit --json", "run lint", "run build", "test"], 0)):
                steps.write_text("", encoding="utf-8")
                report = json.dumps({"vulnerabilities": {"fixture": {"via": advisories}}})
                result = subprocess.run(["bash", str(scripts / "verify-dashboard.sh")], cwd=repo, text=True,
                                        capture_output=True, env={**env, "STEPS": str(steps), "REPORT": report})
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual(steps.read_text().splitlines(), expected)
                if advisories:
                    self.assertIn("high fixture", result.stderr)

            (repo / "dashboard/dist").mkdir(parents=True)
            (repo / "dashboard/dist/index.html").write_text("fixture", encoding="utf-8")
            self.write_executable(fakebin / "npm", 'echo "$*" >> "$STEPS"; '
                                  'if [[ "$*" == "run lint" && "$FAIL_LINT" == 1 ]]; then exit 83; fi')
            for fail_lint, expected, status in ((0, ["install", "run lint", "run build"], 0),
                    (1, ["install", "run lint"], 83)):
                steps.write_text("", encoding="utf-8")
                result = subprocess.run(
                    ["bash", "-ec", "info() { :; }; fail() { exit 1; };\n" + step],
                    cwd=repo, env={**env, "STEPS": str(steps), "FAIL_LINT": str(fail_lint)},
                    text=True, capture_output=True,
                )
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual(steps.read_text().splitlines(), expected)

    def free_port(self):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            return sock.getsockname()[1]

    def installer_sandbox(self, mode, defaults=None):
        temporary = tempfile.TemporaryDirectory(prefix="agentdesk-installer-test-")
        temp = Path(temporary.name)
        runtime = temp / "fresh-home/.adk/sandbox-release"

        def cleanup():
            if sys.platform == "darwin":
                for path in temp.rglob("*"):
                    if path.is_file():
                        subprocess.run(["/usr/bin/chflags", "nouchg", str(path)], check=False,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            temporary.cleanup()

        self.addCleanup(cleanup)
        fakebin, home, tmpdir, fixture = (temp / name for name in ("fakebin", "fresh-home", "tmp", "fixture"))
        for path in (fakebin, home, tmpdir, fixture):
            path.mkdir(parents=True)
        manifest = ROOT / "scripts/runtime-assets.txt"
        pinned_support = temp / "pinned-support"
        pinned_support.mkdir()
        shutil.copyfile(ROOT / "scripts/install_runtime_assets.py", pinned_support / "install_runtime_assets.py")
        shutil.copyfile(manifest, pinned_support / "runtime-assets.txt")
        contract = manifest.read_text(encoding="utf-8").splitlines()
        for relative in contract:
            if not relative or relative.startswith("#"):
                continue
            path = fixture / relative
            if relative in ("routines", "skills"):
                path = path / "fixture.txt"
            path.parent.mkdir(parents=True, exist_ok=True)
            original = ROOT / relative
            if relative in ("scripts/runtime-assets.txt", "scripts/install_runtime_assets.py"):
                shutil.copyfile(original, path)
            else:
                content = json.dumps(defaults or {}) if relative == "defaults.json" else "# distributed asset\n"
                path.write_text(content, encoding="utf-8")
        for helper in ("runtime-assets.txt", "install_runtime_assets.py"):
            original = ROOT / "scripts" / helper
            if original.exists():
                shutil.copyfile(original, fixture / "scripts" / helper)
        for relative, content in {
            "routines/default.yaml": "name: fixture\n",
        }.items():
            path = fixture / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        (fixture / "dashboard/dist").mkdir(parents=True)
        (fixture / "dashboard/dist/index.html").write_text("<html>fixture</html>\n", encoding="utf-8")
        for helper in ("check-dashboard-toolchain.sh", "install-dashboard-dependencies.sh"):
            self.write_executable(fixture / "scripts" / helper, "exit 0\n")
        self.write_executable(fakebin / "npm", "exit 0\n")
        self.write_executable(fakebin / "uname", r"""
            case "${1:-}" in
              -s) echo "${FIXTURE_OS:-Darwin}" ;;
              -m) echo "${FIXTURE_ARCH:-arm64}" ;;
              *) /usr/bin/uname "$@" ;;
            esac
        """)
        self.write_executable(fakebin / "git", r"""
            if [[ "$1" == --no-replace-objects && "$2" == -C && ( "$4" == log || "$4" == cat-file ) ]]; then
              exec /usr/bin/git "$@"
            fi
            case "${1:-}:${3:-}" in
              init:*|-C:checkout|-C:ls-files) exec /usr/bin/git "$@" ;;
              -C:fetch)
                [[ "${@: -2:1}" == "https://github.com/example/AgentDesk.git" ]] || exit 91
                ref="${@: -1}"
                printf 'fetch %s\n' "$ref" >> "$FIXTURE_RELEASE_LOG"
                [[ "${FIXTURE_FAIL_SOURCE_FETCH:-0}" != 1 ]] || exit 92
                exec /usr/bin/git -c protocol.file.allow=always "${@:1:$#-2}" "file://$FIXTURE_ROOT" "$ref"
                ;;
              *) exit 93 ;;
            esac
        """)
        self.write_executable(fakebin / "tar", r"""
            printf '%s\n' tar >> "$FIXTURE_RELEASE_LOG"
            exec "$FIXTURE_REAL_TAR" "$@"
        """)
        self.write_executable(fakebin / "cargo", r"""
            if [[ "${1:-}" == "build" ]]; then
              mkdir -p target/release
              cp "$FIXTURE_ROOT/agentdesk" target/release/agentdesk
            fi
        """)
        self.write_executable(fakebin / "codesign", r"""
            target="${@: -1}"
            field() { sed -n "s/^: \"fixture-$1=\(.*\)\"$/\1/p" "$target" | tail -1; }
            case "$1" in
              -dvv)
                bundle=$(field identifier)
                signer=$(field signer)
                [ -n "$bundle" ] || exit 1
                printf 'Identifier=%s\n' "$bundle" >&2
                if [ "$signer" = "-" ]; then
                  printf 'Signature=adhoc\nflags=0x2(adhoc)\n' >&2
                else
                  printf 'Authority=%s\nflags=0x10000(%s)\n' "$signer" "$(field options)" >&2
                fi
                ;;
              -v)
                if [ "${FAIL_INSTALL_VERIFY:-0}" = 1 ]; then
                  echo verify > "$FIXTURE_FAILURE_LOG"
                  exit 73
                fi
                [ -n "$(field identifier)" ] || exit 1
                if [[ " $* " == *" -R "* ]]; then
                  [[ "$(field signer)" == "Developer ID Application: "* ]] &&
                    [ "$(field options)" = "runtime" ] || exit 1
                fi
                ;;
              -s)
                printf '%s\n' "$2" >> "$FIXTURE_SIGN_LOG"
                if [[ "${FAIL_INSTALL_SIGN:-0}" == 1 ||
                      ( "${FIXTURE_SIGNER_UNAVAILABLE:-0}" == 1 && "$2" != "-" ) ]]; then
                  echo sign > "$FIXTURE_FAILURE_LOG"
                  exit 71
                fi
                signer="$2"
                bundle=""
                options=""
                shift 2
                while [ "$#" -gt 0 ]; do
                  case "$1" in
                    --identifier) bundle="$2"; shift 2 ;;
                    --options) options="$2"; shift 2 ;;
                    *) shift ;;
                  esac
                done
                printf '\n: "fixture-identifier=%s"\n: "fixture-signer=%s"\n: "fixture-options=%s"\n' \
                  "$bundle" "$signer" "$options" >> "$target"
                ;;
              *) exit 2 ;;
            esac
        """)
        self.write_executable(fakebin / "mv", r"""
            args="$*"
            if [[ "${FAIL_INSTALL_RECOVERY:-0}" == 1 && "$args" == *"/bin/agentdesk" ]]; then
              if [[ "$args" == *"/previous "* ]]; then exit 75; fi
              /bin/mv "$@"
              exit 74
            fi
            if [[ "${FAIL_INSTALL_REPLACE:-0}" == 1 && "$args" == *".agentdesk-install."* && "$args" == *"/bin/agentdesk" ]]; then
              echo replace > "$FIXTURE_FAILURE_LOG"
              exit 72
            fi
            /bin/mv "$@"
        """)
        self.write_executable(fakebin / "launchctl", r"""
            if [[ "${1:-}" == "bootstrap" && "${KEEP_BOOT_INCARNATION:-0}" != 1 ]]; then
              count=0
              if [[ -f "$FIXTURE_LAUNCH_COUNT" ]]; then count="$(cat "$FIXTURE_LAUNCH_COUNT")"; fi
              echo "$((count + 1))" > "$FIXTURE_LAUNCH_COUNT"
            fi
        """)
        for command in ("sudo", "xattr", "sleep"):
            self.write_executable(fakebin / command, "exit 0\n")
        self.write_executable(fakebin / "open", 'echo "$1" >> "$TMPDIR/opened"\n')
        if sys.platform != "darwin":
            self.write_executable(fakebin / "chflags", "exit 0\n")
            self.write_executable(fakebin / "stat", "exit 0\n")
        curl_body = r"""
import json, os, pathlib, re, shutil, sys
args = sys.argv[1:]

def readiness_delayed(kind):
    delay = int(os.environ.get("FIXTURE_" + kind.upper() + "_DELAY", "0"))
    counter = pathlib.Path(os.environ["TMPDIR"]) / ("readiness-" + kind)
    count = int(counter.read_text()) + 1 if counter.exists() else 1
    counter.write_text(str(count))
    return count <= delay


def health_payload(detail=False):
    payload = {"status": "healthy"}
    if os.environ.get("FIXTURE_HEALTH_503"):
        payload = {"status": "unhealthy", "reason": "no_providers_registered"}
    if detail:
        payload["boot_incarnation"] = "fixture-boot-" + pathlib.Path(os.environ["FIXTURE_LAUNCH_COUNT"]).read_text().strip()
    print(json.dumps(payload, separators=(",", ":")))
    if os.environ.get("FIXTURE_HEALTH_503") and any(
            arg in ("--fail", "--fail-with-body") or arg.startswith("-") and not arg.startswith("--") and "f" in arg
            for arg in args):
        sys.exit(22)

request = " ".join(args)
if "raw.githubusercontent.com/" in request:
    url = next(arg for arg in args if arg.startswith("https://raw.githubusercontent.com/"))
    matched = re.fullmatch(r"https://raw[.]githubusercontent[.]com/example/AgentDesk/([0-9a-f]{40})/scripts/(install_runtime_assets[.]py|runtime-assets[.]txt)", url)
    if not matched:
        sys.stderr.write("support URL must use one immutable commit: " + url + "\n")
        sys.exit(90)
    with pathlib.Path(os.environ["FIXTURE_SUPPORT_LOG"]).open("a") as stream:
        stream.write(url + "\n")
    name = matched.group(2)
    if os.environ.get("FAIL_INSTALL_SUPPORT") == name:
        sys.exit(22)
    payload = (pathlib.Path(os.environ["FIXTURE_SUPPORT_ROOT"]) / name).read_bytes()
    if name == "runtime-assets.txt" and os.environ.get("TAMPER_INSTALL_SUPPORT"):
        payload += b"scripts/launchd-migrated\n"
    if "-o" in args:
        pathlib.Path(args[args.index("-o") + 1]).write_bytes(payload)
    else:
        sys.stdout.buffer.write(payload)
elif "releases/latest" in request:
    url = next(arg for arg in args if arg.startswith("https://api.github.com/"))
    with pathlib.Path(os.environ["FIXTURE_RELEASE_LOG"]).open("a") as log:
        log.write(url + "\n")
    if os.environ.get("FIXTURE_RELEASE_TRANSPORT_FAILURE"):
        sys.exit(7)
    status = os.environ.get("FIXTURE_RELEASE_STATUS",
                            "404" if os.environ["FIXTURE_MODE"] == "source" else "200")
    metadata = json.dumps({
        "tag_name": "v1.0.0",
        "assets": [{"name": os.environ["FIXTURE_FILENAME"]}, {"name": "checksums.txt"}],
    }, indent=2) if status == "200" else '{"message": "Not Found"}'
    payload = os.environ.get("FIXTURE_RELEASE_DATA", metadata)
    if "-o" in args:
        pathlib.Path(args[args.index("-o") + 1]).write_text(payload, encoding="utf-8")
    else:
        print(payload)
    if "-w" in args or "--write-out" in args:
        print(status, end="")
    elif status != "200":
        sys.exit(22)
elif "/api/health/detail" in request:
    with (pathlib.Path(os.environ["TMPDIR"]) / "probes").open("a") as log:
        print(next(arg for arg in args if "/api/health/detail" in arg), file=log)
    counter = pathlib.Path(os.environ["FIXTURE_LAUNCH_COUNT"])
    if not counter.exists():
        sys.exit(22)
    if readiness_delayed("boot"):
        sys.exit(22)
    health_payload(detail=True)
elif "/api/health" in request:
    health_payload()
elif "https://github.com/example/AgentDesk/releases/download/" in request:
    url = next(arg for arg in args if arg.startswith("https://github.com/"))
    with pathlib.Path(os.environ["FIXTURE_RELEASE_LOG"]).open("a") as log:
        log.write(url + "\n")
    prefix = "https://github.com/example/AgentDesk/releases/download/v1.0.0/"
    assets = {
        prefix + os.environ["FIXTURE_FILENAME"]: "FIXTURE_ARCHIVE",
        prefix + "checksums.txt": "FIXTURE_CHECKSUMS",
    }
    if url not in assets or url.rsplit("/", 1)[-1] == os.environ.get("FIXTURE_UNAVAILABLE_ASSET"):
        sys.exit(22)
    destination = pathlib.Path(args[args.index("-o") + 1])
    shutil.copyfile(os.environ[assets[url]], destination)
    if os.environ.get("FIXTURE_TAMPER_ARCHIVE") and url.endswith(".tar.gz"):
        with destination.open("ab") as archive:
            archive.write(b"changed in transit")
else:
    sys.exit(22)
"""
        (fakebin / "curl").write_text(f"#!{sys.executable}\n" + textwrap.dedent(curl_body).lstrip(), encoding="utf-8")
        (fakebin / "curl").chmod(0o755)
        for args in (["init", "-q"], ["symbolic-ref", "HEAD", "refs/heads/main"], ["add", "."],
                     ["-c", "user.name=Installer Test", "-c", "user.email=installer@example.invalid",
                      "commit", "-qm", "fixture"], ["tag", "v1.0.0"]):
            subprocess.run(["/usr/bin/git", "-C", str(fixture), *args], check=True, capture_output=True)
        env = os.environ.copy()
        env.update({
            "PATH": f"{fakebin}:{env['PATH']}", "HOME": str(home), "TMPDIR": str(tmpdir),
            "AGENTDESK_INSTALL_REPO": "example/AgentDesk", "AGENTDESK_INSTALL_DIR": str(runtime),
            "AGENTDESK_CODESIGN_IDENTITY": "-", "AGENTDESK_BUNDLE_ID": "org.example.agentdesk",
            "AGENTDESK_INSTALL_DATABASE_URL": "postgres://fixture@127.0.0.1/fixture",
            "FIXTURE_ROOT": str(fixture), "FIXTURE_MODE": mode,
            "FIXTURE_FILENAME": "agentdesk-darwin-aarch64.tar.gz",
            "FIXTURE_ARCHIVE": str(temp / "release.tar.gz"),
            "FIXTURE_CHECKSUMS": str(temp / "checksums.txt"),
            "FIXTURE_REAL_TAR": shutil.which("tar") or "/usr/bin/tar",
            "FIXTURE_RELEASE_LOG": str(temp / "release-requests"),
            "FIXTURE_LAUNCH_COUNT": str(temp / "launch-count"),
            "FIXTURE_FAILURE_LOG": str(temp / "injected-failure"),
            "FIXTURE_SIGN_LOG": str(temp / "sign-attempts"),
            "FIXTURE_SUPPORT_LOG": str(temp / "support-requests"),
            "FIXTURE_SUPPORT_ROOT": str(pinned_support),
        })
        return temp, runtime, fixture, env

    def install_fixture(self, fixture, env, version="one"):
        binary = fixture / "agentdesk"
        self.write_executable(binary, r"""
            if [[ "${1:-}" == "--version" ]]; then
              echo 'agentdesk VERSION'
              exit 0
            fi
            if [[ "$*" == "onboarding --input -" ]]; then
              echo '{"state":"ready","field":"database"}'
              exit 0
            fi
            if [[ "${1:-}" == "emit-launchd-plist" ]]; then
              if [[ "${2:-}" == "--help" ]]; then
                echo 'Usage: agentdesk emit-launchd-plist [--label <LABEL>]'
                exit 0
              fi
              output=""; label=""; root=""; home=""; bin=""
              while [[ "$#" -gt 0 ]]; do
                case "$1" in
                  --label) label="$2"; shift 2 ;;
                  --home) home="$2"; shift 2 ;;
                  --root-dir) root="$2"; shift 2 ;;
                  --agentdesk-bin) bin="$2"; shift 2 ;;
                  --output) output="$2"; shift 2 ;;
                  *) shift ;;
                esac
              done
              mkdir -p "$(dirname "$output")"
              cat > "$output" <<PLIST
            <plist><key>Label</key><string>${label}</string>
            <string>${home}</string><string>${root}</string><string>${bin}</string>
            <key>AGENTDESK_ROOT_DIR</key><key>AGENTDESK_DCSERVER_LABEL</key><string>${label}</string></plist>
            PLIST
            fi
        """.replace("VERSION", version))
        if signer := env.get("FIXTURE_BINARY_SIGNER"):
            with binary.open("a", encoding="utf-8") as stream:
                for field, value in (
                    ("identifier", env.get("FIXTURE_BINARY_IDENTIFIER", "org.example.agentdesk")),
                    ("signer", signer),
                    ("options", env.get("FIXTURE_BINARY_SIGN_OPTIONS", "runtime")),
                ):
                    stream.write(f'\n: "fixture-{field}={value}"\n')
        with tarfile.open(env["FIXTURE_ARCHIVE"], "w:gz") as archive:
            archive.add(fixture, arcname=env["FIXTURE_FILENAME"].removesuffix(".tar.gz"),
                        filter=lambda info: None if ".git" in Path(info.name).parts or (
                            env.get("FIXTURE_LEGACY_ARTIFACT") and Path(info.name).name in
                            ("install_runtime_assets.py", "runtime-assets.txt")) else info)
        digest = hashlib.sha256(Path(env["FIXTURE_ARCHIVE"]).read_bytes()).hexdigest()
        checksum_text = env.get("FIXTURE_CHECKSUM_TEMPLATE", "{digest}  {name}\n").format(
            digest=digest, name=env["FIXTURE_FILENAME"],
        )
        Path(env["FIXTURE_CHECKSUMS"]).write_text(checksum_text, encoding="utf-8")
        script = Path(env["TMPDIR"]) / "installer-snapshot.sh"
        script_text = INSTALL_SCRIPT.read_text(encoding="utf-8")
        if timeout := env.get("FIXTURE_READINESS_TIMEOUT"):
            script_text, overridden = re.subn(
                r"(?m)^READINESS_TIMEOUT_SECONDS=[0-9]+$",
                f"READINESS_TIMEOUT_SECONDS={timeout}\n"
                'unset SECONDS\nSECONDS=0\nsleep() { : "$((SECONDS += $1))"; }',
                script_text,
            )
            self.assertEqual(overridden, 1)
        script.write_text(script_text, encoding="utf-8")
        return subprocess.run(["/bin/bash", str(script)], cwd=ROOT, env=env, text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False, timeout=90)

    def assert_installed_fixture(self, runtime, result):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for relative in (
            "routines/default.yaml", "scripts/_defaults.sh",
        ):
            self.assertTrue((runtime / relative).is_file(), relative + "\n" + result.stdout)

    @unittest.skipIf(os.name == "nt", "POSIX installer")
    def test_installer_uses_release_and_source_defaults(self):
        port = self.free_port()
        defaults = {"host": "0.0.0.0", "loopback": "localhost", "port": port}
        for mode in ("release", "source"):
            with self.subTest(mode=mode):
                _, root, fixture, env = self.installer_sandbox(mode, defaults)
                env.update(AGENTDESK_ROOT_DIR=str(root), AGENTDESK_INSTALL_PORT="")
                self.assert_installed_fixture(root, self.install_fixture(fixture, env))
                ledger = json.loads((root / "runtime/install-assets.json").read_text())
                for relative in ("routines/default.yaml", "scripts/_defaults.sh"):
                    self.assertEqual(ledger[relative], hashlib.sha256((fixture / relative).read_bytes()).hexdigest())
                server = yaml.safe_load((root / "config/agentdesk.yaml").read_text())["server"]
                self.assertEqual(server, {"host": "localhost", "port": port})

    @unittest.skipIf(os.name == "nt", "POSIX installer")
    def test_reinstall_probes_and_opens_the_saved_server(self):
        port = self.free_port()
        _, root, fixture, env = self.installer_sandbox("release")
        first = self.install_fixture(fixture, {**env, "AGENTDESK_INSTALL_PORT": str(port)})
        self.assert_installed_fixture(root, first)
        config = root / "config/agentdesk.yaml"
        saved = config.read_bytes()
        self.assertEqual(yaml.safe_load(saved)["server"]["port"], port)
        tmp = Path(env["TMPDIR"])
        self.assert_installed_fixture(root, self.install_fixture(fixture, env, "two"))
        self.assertTrue(config.read_bytes() == saved)
        url = f"http://127.0.0.1:{port}"
        self.assertEqual(set((tmp / "probes").read_text().splitlines()), {url + "/api/health/detail"})
        self.assertEqual((tmp / "opened").read_text().splitlines(), [url, url])

    @unittest.skipIf(os.name == "nt" or shutil.which("node") is None, "POSIX installer fixture requires Node")
    def test_installer_stops_before_installing_over_a_legacy_config(self):
        _, runtime, fixture, env = self.installer_sandbox("source")
        runtime.mkdir(parents=True, exist_ok=True)
        old = runtime / "agentdesk.yaml"
        old.write_text("server: {}\n", encoding="utf-8")
        result = self.install_fixture(fixture, env)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((runtime / "bin/agentdesk").exists())
        self.assertFalse((runtime / "config/agentdesk.yaml").exists())
        self.assertEqual(old.read_text(encoding="utf-8"), "server: {}\n")

    @unittest.skipIf(os.name == "nt" or shutil.which("node") is None, "POSIX installer fixture requires Node")
    def test_source_build_fallback_installs_into_fresh_sandbox(self):
        temp, runtime, fixture, env = self.installer_sandbox("source")
        password = """p@s:s/w?o#r'd"\\$HOME é"""
        encoded = quote(password, safe="")
        base = f"postgres://desk%40user:{encoded}@db.example:6543"
        for case, url in (
            ("missing", ""), ("unsupported_option", f"{base}/desk?sslmode=require"),
            ("no_database", base), ("unencoded_password", f"postgres://desk:{password}@db.example/desk"),
            ("no_user", "postgres://db.example/desk"), ("other_scheme", "mysql://desk@db.example/desk"),
            ("malformed_percent", "postgres://desk:bad%ZZ@db.example/desk"),
            ("malformed_bracket_host", "postgres://desk@[::1]6543/desk"),
        ):
            with self.subTest(case=case):
                rejected = self.install_fixture(fixture, {**env, "AGENTDESK_INSTALL_DATABASE_URL": url})
                log = rejected.stdout + rejected.stderr
                self.assertNotEqual(rejected.returncode, 0, log)
                self.assertIn("AGENTDESK_INSTALL_DATABASE_URL", log)
                self.assertNotIn(password, log)
                self.assertNotIn(encoded, log)
                self.assertEqual(list((temp / "fresh-home").iterdir()), [])
                self.assertFalse(Path(env["FIXTURE_RELEASE_LOG"]).exists())
                self.assertFalse(Path(env["FIXTURE_LAUNCH_COUNT"]).exists())
        result = self.install_fixture(fixture, {
            **env, "AGENTDESK_CODESIGN_IDENTITY": "", "AGENTDESK_BUNDLE_ID": "",
            "AGENTDESK_INSTALL_DATABASE_URL": f"{base}/desk",
        })
        self.assert_installed_fixture(runtime, result)
        self.assertNotIn(password, result.stdout + result.stderr)
        self.assertNotIn(encoded, result.stdout + result.stderr)
        self.assertEqual(Path(env["FIXTURE_SIGN_LOG"]).read_text().splitlines(), ["-"])
        self.assertIn('fixture-identifier=org.agentdesk.cli', (runtime / "bin/agentdesk").read_text())
        home = temp / "fresh-home"
        config = runtime / "config/agentdesk.yaml"
        self.assertTrue(config.is_file(), result.stdout)
        self.assertEqual(yaml.safe_load(config.read_text(encoding="utf-8"))["database"], {
            "enabled": True, "host": "db.example", "port": 6543, "dbname": "desk",
            "user": "desk@user", "password": password,
        })
        self.assertEqual(config.stat().st_mode & 0o777, 0o600)
        self.assertFalse((runtime / "agentdesk.yaml").exists())
        self.assertFalse((home / "Library/LaunchAgents/com.agentdesk.release.plist").exists())
        plists = list((home / "Library/LaunchAgents").glob("com.agentdesk.release.sandbox-release.*.plist"))
        self.assertEqual(len(plists), 1, result.stdout)
        rendered = config.read_text() + plists[0].read_text()
        self.assertIn(str(runtime.resolve()), rendered)
        self.assertIn("<key>AGENTDESK_DCSERVER_LABEL</key>", rendered)
        self.assertNotIn("port: 8791", config.read_text())
        self.assertNotRegex(rendered.replace(str(temp.resolve()), "").replace(str(temp), ""), r"/(?:Users|home)/[^/]+/")
        self.assertEqual(Path(env["FIXTURE_RELEASE_LOG"]).read_text().splitlines(), [
            "https://api.github.com/repos/example/AgentDesk/releases/latest",
            "fetch refs/heads/main",
        ])
        _, runtime, fixture, env = self.installer_sandbox("source")
        existing = runtime / "config/agentdesk.yaml"
        existing.parent.mkdir(parents=True)
        existing.write_text("operator config\n", encoding="utf-8")
        self.assert_installed_fixture(runtime, self.install_fixture(
            fixture, {**env, "AGENTDESK_INSTALL_DATABASE_URL": ""},
        ))
        self.assertEqual(existing.read_text(encoding="utf-8"), "operator config\n")

    @unittest.skipIf(os.name == "nt" or shutil.which("node") is None, "POSIX installer fixture requires Node")
    def test_release_installs_all_assets_into_fresh_sandbox(self):
        latest = "https://api.github.com/repos/example/AgentDesk/releases/latest"
        release = "https://github.com/example/AgentDesk/releases/download/v1.0.0/"
        name = "agentdesk-darwin-aarch64.tar.gz"
        archive, checksums = release + name, release + "checksums.txt"
        downloads = (latest, archive, checksums)
        source = (latest, "fetch refs/tags/v1.0.0")

        def metadata(*names, tag="v1.0.0"):
            return {"FIXTURE_RELEASE_DATA": json.dumps({
                "tag_name": tag, "assets": [{"name": item} for item in names],
            })}

        cases = (
            ("arm64", {}, (*downloads, "tar"), None),
            ("intel_no_asset", {"FIXTURE_ARCH": "x86_64"}, source, None),
            ("intel_ignores_unpublished_target", {
                "FIXTURE_ARCH": "x86_64",
                **metadata(name, "agentdesk-darwin-x86_64.tar.gz", "checksums.txt"),
            }, source, None),
            ("unlisted_architecture", {"FIXTURE_ARCH": "armv7l"}, source, None),
            ("source_tag_unavailable", {"FIXTURE_ARCH": "x86_64", "FIXTURE_FAIL_SOURCE_FETCH": "1"}, source,
             "Cannot fetch source ref: refs/tags/v1.0.0"),
            ("unsafe_tag", {"FIXTURE_ARCH": "x86_64", **metadata(name, "checksums.txt", tag="refs/heads/main")},
             (latest,), "Invalid latest release metadata"),
            ("archive_not_listed", metadata("checksums.txt"), (latest,), "Release must list exactly one"),
            ("checksums_not_listed", metadata(name), (latest,), "Release must list exactly one"),
            ("archive_listed_twice", metadata(name, name, "checksums.txt"), (latest,), "Release must list exactly one"),
            ("other_filename", {"FIXTURE_CHECKSUM_TEMPLATE": "{digest}  {name}.bak\n"}, downloads,
             "Expected one checksum"),
            ("mismatch", {"FIXTURE_CHECKSUM_TEMPLATE": "0" * 64 + "  {name}\n"}, downloads,
             "Checksum mismatch"),
            ("archive_tampered", {"FIXTURE_TAMPER_ARCHIVE": "1"}, downloads, "Checksum mismatch"),
            ("path_in_manifest", {"FIXTURE_CHECKSUM_TEMPLATE": "{digest}  nested/{name}\n"}, downloads,
             "Malformed checksums.txt"),
            ("duplicate", {"FIXTURE_CHECKSUM_TEMPLATE": "{digest}  {name}\n" * 2}, downloads,
             "Expected one checksum"),
            ("malformed_checksum", {"FIXTURE_CHECKSUM_TEMPLATE": "not-a-hash  {name}\n"}, downloads,
             "Malformed checksums.txt"),
            ("checksum_download", {"FIXTURE_UNAVAILABLE_ASSET": "checksums.txt"}, downloads,
             "Checksum download failed"),
            ("archive_download", {"FIXTURE_UNAVAILABLE_ASSET": name}, (latest, archive),
             "Download failed"),
            ("malformed_json", {"FIXTURE_RELEASE_DATA": "{not-json"}, (latest,),
             "Invalid latest release metadata"),
            ("missing_assets", {"FIXTURE_RELEASE_DATA": '{"tag_name": "v1.0.0"}'}, (latest,),
             "Invalid latest release metadata"),
            ("http_failure", {"FIXTURE_RELEASE_STATUS": "503"}, (latest,), "HTTP 503"),
            ("invalid_missing_release", {"FIXTURE_RELEASE_STATUS": "404",
                                         "FIXTURE_RELEASE_DATA": "<html>proxy error</html>"}, (latest,),
             "Invalid latest release metadata"),
            ("transport_failure", {"FIXTURE_RELEASE_TRANSPORT_FAILURE": "1"}, (latest,),
             "Cannot query latest GitHub release"),
        )
        for case, overrides, expected_requests, error in cases:
            with self.subTest(case=case):
                _, runtime, fixture, env = self.installer_sandbox("release")
                previous = {
                    "bin/agentdesk": b"previous binary\n",
                    "bin/agentdesk.source.json": b"previous provenance\n",
                    "routines/retained.yaml": b"name: retained\n",
                }
                if error:
                    for relative, content in previous.items():
                        path = runtime / relative
                        path.parent.mkdir(parents=True, exist_ok=True)
                        path.write_bytes(content)
                result = self.install_fixture(fixture, {**env, **overrides})
                log = result.stdout + result.stderr
                if error:
                    self.assertNotEqual(result.returncode, 0, log)
                    self.assertIn(error, log)
                    self.assertNotIn("Installation Complete", log)
                    files = {p.relative_to(runtime).as_posix(): p.read_bytes()
                             for p in runtime.rglob("*") if p.is_file()}
                    self.assertEqual(files, previous)
                    self.assertFalse(Path(env["FIXTURE_LAUNCH_COUNT"]).exists())
                else:
                    self.assert_installed_fixture(runtime, result)
                requests = Path(env["FIXTURE_RELEASE_LOG"]).read_text().splitlines()
                self.assertEqual(requests, list(expected_requests), log)
                self.assertFalse(list(Path(env["TMPDIR"]).glob("agentdesk-install.*")), log)

    @unittest.skipUnless(sys.platform == "linux", "Linux release")
    def test_linux_release_installs_verified_bundle_only_into_fresh_root(self):
        _, root, fixture, env = self.installer_sandbox("release")
        env.update(FIXTURE_OS="Linux", FIXTURE_ARCH="x86_64", FIXTURE_FILENAME="agentdesk-linux-x86_64.tar.gz")
        del env["AGENTDESK_INSTALL_DATABASE_URL"]
        damaged = self.install_fixture(fixture, {**env, "FIXTURE_TAMPER_ARCHIVE": "1"})
        self.assertNotEqual(damaged.returncode, 0)
        self.assertIn("Checksum mismatch", damaged.stderr)
        self.assertFalse(root.exists())
        self.assert_installed_fixture(root, self.install_fixture(fixture, env))
        self.assertTrue((root / "dashboard/dist/index.html").is_file())
        self.assertFalse((root / "config/agentdesk.yaml").exists())
        self.assertNotEqual(self.install_fixture(fixture, env, "two").returncode, 0)
        self.assertEqual(subprocess.check_output([root / "agentdesk", "--version"], text=True).strip(), "agentdesk one")

    @unittest.skipIf(os.name == "nt" or shutil.which("sha256sum") is None, "POSIX checksum fallback")
    def test_archive_checksum_can_use_sha256sum_without_shasum(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            (bin_dir / "python3").symlink_to(sys.executable)
            (bin_dir / "sha256sum").symlink_to(shutil.which("sha256sum"))
            archive = root / "agentdesk-darwin-aarch64.tar.gz"
            archive.write_bytes(b"fixture release")
            checksums = root / "checksums.txt"
            checksums.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n")
            text = self.read_script()
            functions = text[text.index("release_archive_checksum() {"):text.index("finish_install() {")]
            result = subprocess.run(
                ["/bin/bash", "-euc", functions + '\nverify_release_archive "$1" "$2"', "fixture",
                 str(archive), str(checksums)], env={**os.environ, "PATH": str(bin_dir)},
                text=True, capture_output=True, timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "real macOS immutable flags and Node required")
    def test_real_chflags_reinstall_preserves_operator_files(self):
        for mode in ("source", "release"):
            with self.subTest(mode=mode):
                _, runtime, fixture, env = self.installer_sandbox(mode)
                self.assert_installed_fixture(runtime, self.install_fixture(fixture, env))
                binary = runtime / "bin/agentdesk"
                previous = hashlib.sha256(binary.read_bytes()).hexdigest()
                protected = {
                    "config/agentdesk.yaml": "operator config\n",
                    "credentials/token": "operator credential\n",
                    "workspaces/user/notes.txt": "operator workspace\n",
                    "routines/default.yaml": "operator routine\n",
                    "routines/operator.yaml": "operator authored routine\n",
                    "skills/operator/SKILL.md": "operator skill\n",
                }
                for relative, content in protected.items():
                    path = runtime / relative
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(content, encoding="utf-8")
                result = self.install_fixture(fixture, env, "two")
                self.assert_installed_fixture(runtime, result)
                self.assertNotEqual(hashlib.sha256(binary.read_bytes()).hexdigest(), previous)
                self.assertTrue(binary.stat().st_flags & 2, "second installation must restore uchg")
                print("REINSTALL", mode, "old_sha256=" + previous,
                      "new_sha256=" + hashlib.sha256(binary.read_bytes()).hexdigest(),
                      "version=agentdesk-two", "flags=" + str(binary.stat().st_flags))
                for relative, content in protected.items():
                    self.assertEqual((runtime / relative).read_text(), content, relative)

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS installer fixture required")
    def test_upgrade_refuses_an_unset_or_mismatching_signing_identifier(self):
        _, runtime, fixture, env = self.installer_sandbox("release")
        legacy_asset = "scripts/launchd-migrated/operator-owned.sh"
        new_copy = fixture / legacy_asset
        new_copy.parent.mkdir(parents=True, exist_ok=True)
        new_copy.write_text("unowned archive fixture")
        first = self.install_fixture(fixture, env)
        self.assert_installed_fixture(runtime, first)
        self.assertFalse((runtime / legacy_asset).exists())
        retained = runtime / legacy_asset
        retained.parent.mkdir(parents=True, exist_ok=True)
        retained.write_text("operator sentinel")
        previous = (runtime / "bin/agentdesk").read_bytes()
        for configured in ("", "org.example.another"):
            second = self.install_fixture(fixture, {**env, "AGENTDESK_BUNDLE_ID": configured}, "two")
            self.assertNotEqual(second.returncode, 0, second.stdout + second.stderr)
            self.assertIn("AGENTDESK_BUNDLE_ID", second.stdout + second.stderr)
            self.assertEqual((runtime / "bin/agentdesk").read_bytes(), previous)
        self.assert_installed_fixture(runtime, self.install_fixture(fixture, env, "two"))
        self.assertEqual(retained.read_text(), "operator sentinel")

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS installer fixture required")
    def test_compatible_developer_signature_is_kept_and_upgrade_never_downgrades(self):
        _, runtime, fixture, env = self.installer_sandbox("release")
        signer = "Developer ID Application: Fixture"
        env.update({
            "AGENTDESK_CODESIGN_IDENTITY": "",
            "AGENTDESK_BUNDLE_ID": "",
            "AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN": "1",
            "FIXTURE_BINARY_SIGNER": signer,
            "FIXTURE_SIGNER_UNAVAILABLE": "1",
        })
        first = self.install_fixture(fixture, env)
        self.assert_installed_fixture(runtime, first)
        target = runtime / "bin/agentdesk"
        previous = target.read_bytes()
        self.assertEqual(previous, (fixture / "agentdesk").read_bytes())
        sign_log = Path(env["FIXTURE_SIGN_LOG"])
        self.assertFalse(sign_log.exists())

        env["AGENTDESK_BUNDLE_ID"] = "org.example.agentdesk"
        for identity in ("", "-"):
            refused = self.install_fixture(fixture, {**env, "AGENTDESK_CODESIGN_IDENTITY": identity}, "two")
            self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
            self.assertIn("AGENTDESK_CODESIGN_IDENTITY", refused.stdout + refused.stderr)
            self.assertEqual(target.read_bytes(), previous)
            self.assertFalse(sign_log.exists())

        env["AGENTDESK_CODESIGN_IDENTITY"] = signer
        unsigned = self.install_fixture(fixture, {**env, "FIXTURE_BINARY_SIGNER": ""}, "two")
        self.assertNotEqual(unsigned.returncode, 0, unsigned.stdout + unsigned.stderr)
        self.assertIn("Configured Developer ID signing failed", unsigned.stdout + unsigned.stderr)
        self.assertEqual(target.read_bytes(), previous)
        self.assertEqual(sign_log.read_text().splitlines(), [signer])

        self.assert_installed_fixture(runtime, self.install_fixture(fixture, env, "two"))
        self.assertNotEqual(target.read_bytes(), previous)
        self.assertEqual(target.read_bytes(), (fixture / "agentdesk").read_bytes())
        self.assertEqual(sign_log.read_text().splitlines(), [signer])

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "real macOS immutable flags and Node required")
    def test_reinstall_sign_or_replace_failure_preserves_binary_and_flags(self):
        for mode in ("source", "release"):
            for failure in ("FAIL_INSTALL_SIGN", "FAIL_INSTALL_VERIFY", "FAIL_INSTALL_REPLACE"):
                for initially_locked in (False, True):
                    with self.subTest(mode=mode, failure=failure, initially_locked=initially_locked):
                        _, runtime, fixture, env = self.installer_sandbox(mode)
                        first = self.install_fixture(fixture, env)
                        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
                        binary = runtime / "bin/agentdesk"
                        subprocess.run(["/usr/bin/chflags", "uchg" if initially_locked else "nouchg", str(binary)], check=True)
                        old_bytes, old_flags = binary.read_bytes(), binary.stat().st_flags
                        failed = self.install_fixture(fixture, {**env, failure: "1"}, "two")
                        self.assertNotEqual(failed.returncode, 0, failed.stdout + failed.stderr)
                        self.assertTrue(Path(env["FIXTURE_FAILURE_LOG"]).is_file(), failed.stdout + failed.stderr)
                        self.assertEqual(binary.read_bytes(), old_bytes)
                        self.assertEqual(binary.stat().st_flags, old_flags)
                        self.assertNotIn("Installation Complete", failed.stdout)
                        print("RECOVERY", mode, failure, "sha256=" + hashlib.sha256(old_bytes).hexdigest(),
                              "flags=" + str(binary.stat().st_flags))

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "real macOS immutable flags and Node required")
    def test_failed_rollback_retains_protected_candidate_and_previous_binary(self):
        for mode in ("source", "release"):
            with self.subTest(mode=mode):
                _, runtime, fixture, env = self.installer_sandbox(mode)
                first = self.install_fixture(fixture, env)
                self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
                binary = runtime / "bin/agentdesk"
                old_bytes, old_flags = binary.read_bytes(), binary.stat().st_flags
                failed = self.install_fixture(fixture, {**env, "FAIL_INSTALL_RECOVERY": "1"}, "two")
                self.assertNotEqual(failed.returncode, 0, failed.stdout + failed.stderr)
                self.assertIn("Binary recovery failed; previous binary retained at", failed.stdout)
                self.assertNotIn("Installation Complete", failed.stdout)
                self.assertTrue(binary.stat().st_flags & 2)
                backups = list((runtime / "bin").glob(".agentdesk-install.*/previous"))
                self.assertEqual(len(backups), 1)
                self.assertEqual(backups[0].read_bytes(), old_bytes)
                self.assertEqual(backups[0].stat().st_flags, old_flags)

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS reinstall and Node required")
    def test_reinstall_requires_new_boot_incarnation(self):
        _, runtime, fixture, env = self.installer_sandbox("release")
        first = self.install_fixture(fixture, env)
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        binary = runtime / "bin/agentdesk"
        old_bytes, old_flags = binary.read_bytes(), binary.stat().st_flags
        failed = self.install_fixture(fixture, {**env, "KEEP_BOOT_INCARNATION": "1",
                                               "FIXTURE_READINESS_TIMEOUT": "1"}, "two")
        self.assertNotEqual(failed.returncode, 0, failed.stdout + failed.stderr)
        self.assertNotIn("Installation Complete", failed.stdout)
        self.assertEqual(binary.read_bytes(), old_bytes)
        self.assertEqual(binary.stat().st_flags, old_flags)

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS flags and Node required")
    def test_onboarding_503_is_ready_after_boot(self):
        for mode in ("source", "release"):
            with self.subTest(mode=mode):
                _, runtime, fixture, env = self.installer_sandbox(mode)
                result = self.install_fixture(fixture, {**env, "FIXTURE_HEALTH_503": "1"})
                self.assert_installed_fixture(runtime, result)
                self.assertTrue((runtime / "bin/agentdesk").stat().st_flags & 2)
                print("ONBOARDING_503", mode, "binary_exists=true flags=2")

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS flags and Node required")
    def test_readiness_waits_for_new_boot(self):
        for mode in ("source", "release"):
            with self.subTest(mode=mode):
                _, runtime, fixture, env = self.installer_sandbox(mode)
                result = self.install_fixture(fixture, {**env, "FIXTURE_HEALTH_503": "1",
                    "FIXTURE_BOOT_DELAY": "2",
                    "FIXTURE_READINESS_TIMEOUT": "8"})
                self.assert_installed_fixture(runtime, result)
                for kind, required in (("boot", 3),):
                    count = int((Path(env["TMPDIR"]) / ("readiness-" + kind)).read_text())
                    self.assertGreaterEqual(count, required, kind)
                self.assertTrue((runtime / "bin/agentdesk").stat().st_flags & 2)

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS flags and Node required")
    def test_readiness_timeout_retains_first_binary_and_restores_previous(self):
        for mode in ("source", "release"):
            with self.subTest(mode=mode):
                _, runtime, fixture, env = self.installer_sandbox(mode)
                timeout_env = {
                    **env, "FIXTURE_BINARY_SIGNER": "-", "FIXTURE_BINARY_SIGN_OPTIONS": "",
                    "FIXTURE_BOOT_DELAY": "99", "FIXTURE_READINESS_TIMEOUT": "1",
                }
                attempts = Path(env["TMPDIR"]) / "readiness-boot"
                failed = self.install_fixture(fixture, timeout_env)
                self.assertNotEqual(failed.returncode, 0, failed.stdout + failed.stderr)
                self.assertNotIn("Installation Complete", failed.stdout)
                self.assertIn("process within 1s", failed.stdout + failed.stderr)
                self.assertEqual(attempts.read_text(), "1")
                binary = runtime / "bin/agentdesk"
                self.assertTrue(binary.is_file(), failed.stdout + failed.stderr)
                previous = binary.read_bytes()
                self.assertEqual(previous, (fixture / "agentdesk").read_bytes())
                self.assertTrue(binary.stat().st_flags & 2)
                failed_again = self.install_fixture(fixture, timeout_env, "two")
                self.assertNotEqual(failed_again.returncode, 0, failed_again.stdout + failed_again.stderr)
                self.assertNotIn("Installation Complete", failed_again.stdout)
                self.assertIn("process within 1s", failed_again.stdout + failed_again.stderr)
                self.assertEqual(attempts.read_text(), "3")
                self.assertEqual(binary.read_bytes(), previous)
                self.assertTrue(binary.stat().st_flags & 2)
                print("READINESS_TIMEOUT", mode, "first_retained=true previous_restored=true flags=2")

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS flags and Node required")
    def test_legacy_release_uses_pinned_support_and_preserves_operator_files(self):
        _, runtime, fixture, env = self.installer_sandbox("release")
        env = {**env, "FIXTURE_LEGACY_ARTIFACT": "1", "FIXTURE_HEALTH_503": "1"}
        self.assert_installed_fixture(runtime, self.install_fixture(fixture, env))
        with tarfile.open(env["FIXTURE_ARCHIVE"]) as archive:
            names = archive.getnames()
        for name in ("install_runtime_assets.py", "runtime-assets.txt"):
            self.assertFalse(any(Path(path).name == name for path in names))
        protected = {
            "routines/default.yaml": "operator routine\n",
            "config/agentdesk.yaml": "operator config\n",
            "credentials/token": "operator credential\n",
            "workspaces/user/notes.txt": "operator workspace\n",
        }
        for relative, content in protected.items():
            path = runtime / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        before = (runtime / "bin/agentdesk").read_bytes()
        self.assert_installed_fixture(runtime, self.install_fixture(fixture, env, "two"))
        self.assertNotEqual((runtime / "bin/agentdesk").read_bytes(), before)
        self.assertTrue((runtime / "bin/agentdesk").stat().st_flags & 2)
        for relative, content in protected.items():
            self.assertEqual((runtime / relative).read_text(), content, relative)
        requests = Path(env["FIXTURE_SUPPORT_LOG"]).read_text().splitlines()
        self.assertEqual({url.rsplit("/", 1)[1] for url in requests},
                         {"runtime-assets.txt", "install_runtime_assets.py"})
        self.assertEqual(len({url.split("/")[-3] for url in requests}), 1)
        for template in (
            "prompts/review-rules.md",
            "prompts/lite-channel-rules.md",
            "prompts/shared-agent-rules.md",
            "prompts/channel-role-binding.md",
            "prompts/longterm-memory.md",
            "prompts/secretary-delegation.md",
        ):
            self.assertEqual((runtime / template).read_bytes(), (fixture / template).read_bytes())
        print("LEGACY_RELEASE", "first=true reinstall=true pinned_support=true flags=2")

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("node"), "macOS flags and Node required")
    def test_support_fetch_failure_preserves_existing_binary(self):
        for overrides, error in [
            ({"FAIL_INSTALL_SUPPORT": "install_runtime_assets.py"}, "Cannot fetch installer support"),
            ({"FAIL_INSTALL_SUPPORT": "runtime-assets.txt"}, "Cannot fetch installer support"),
            ({"TAMPER_INSTALL_SUPPORT": "1"}, "Installer support checksum mismatch"),
        ]:
            with self.subTest(overrides=overrides):
                _, runtime, fixture, env = self.installer_sandbox("release")
                self.assert_installed_fixture(runtime, self.install_fixture(fixture, env))
                binary = runtime / "bin/agentdesk"
                previous, previous_flags = binary.read_bytes(), binary.stat().st_flags
                failed = self.install_fixture(
                    fixture, {**env, **overrides, "FIXTURE_LEGACY_ARTIFACT": "1"}, "two",
                )
                self.assertNotEqual(failed.returncode, 0, failed.stdout + failed.stderr)
                self.assertIn(error, failed.stdout + failed.stderr)
                self.assertNotIn("Installation Complete", failed.stdout)
                self.assertEqual(binary.read_bytes(), previous)
                self.assertEqual(binary.stat().st_flags, previous_flags)

    def write_executable(self, path: Path, body: str) -> None:
        path.write_text("#!/usr/bin/env bash\nset -euo pipefail\n" + textwrap.dedent(body).lstrip(), encoding="utf-8")
        path.chmod(0o755)


if __name__ == "__main__":
    unittest.main()
