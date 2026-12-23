import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest
from unittest import mock

import yaml

from scripts.ci import windows_cross_check as check
from scripts.ci.script_check_registry import check_files


ROOT = Path(__file__).resolve().parents[1]


class WindowsCrossCheck(unittest.TestCase):
    def test_registry_owns_the_whole_windows_gnu_compile(self):
        entry = '"$PYTHON" scripts/ci/windows_cross_check.py'
        matching = [path for path in check_files(ROOT) if entry in path.read_text()]
        self.assertEqual(len(matching), 1)
        commands = [line for line in matching[0].read_text().splitlines() if not line.startswith("#")]
        self.assertEqual(commands, ['if run_check cargo "Windows GNU workspace compile"; then', entry, 'fi'])
        self.assertEqual(check.command(),
                         ["cargo", "check", "--workspace", "--all-targets", "--target", "x86_64-pc-windows-gnu"])

    def test_cross_headers_and_linker_use_the_selected_mingw_installation(self):
        with tempfile.TemporaryDirectory(prefix="mingw fixture ") as directory:
            root = Path(directory)
            include = root / "include"
            include.mkdir()
            (include / "windows.h").touch()
            with (mock.patch.object(check.shutil, "which", return_value="/mock/bin/gcc"),
                  mock.patch.object(check.subprocess, "check_output",
                                    return_value=str(root / "lib" / "libmingw32.a"))):
                env = check.cross_environment({"BINDGEN_EXTRA_CLANG_ARGS": "-DFIXTURE"})
            self.assertEqual(env["CC_x86_64_pc_windows_gnu"], "x86_64-w64-mingw32-gcc")
            self.assertEqual(env["CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"], env["CC_x86_64_pc_windows_gnu"])
            self.assertEqual(shlex.split(env["BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu"]),
                             ["-DFIXTURE", "-I", str(include.resolve())])

    def test_executable_workflow_jobs_have_time_limits(self):
        for path in (ROOT / ".github/workflows").glob("*.y*ml"):
            for name, job in yaml.safe_load(path.read_text())["jobs"].items():
                if "uses" not in job:
                    with self.subTest(workflow=path.name, job=name):
                        self.assertGreater(job.get("timeout-minutes", 0), 0)

    def test_windows_jobs_cache_hosted_debs_and_bound_cross_checks(self):
        for workflow in ("ci-main", "ci-pr", "ci-nightly"):
            jobs = yaml.safe_load((ROOT / ".github/workflows" / f"{workflow}.yml").read_text())["jobs"]
            job = jobs["scripts"]
            if workflow != "ci-nightly":
                self.assertLessEqual(job["timeout-minutes"], 35)
            if workflow == "ci-pr":
                for name, minimum in (("check_fast_cross_os", 33), ("check_fast_cross_os_targets", 75)):
                    with self.subTest(job=name):
                        native = jobs[name]
                        budget = sum(step.get("timeout-minutes", 0) for step in native["steps"])
                        self.assertGreaterEqual(native["timeout-minutes"], max(minimum, budget))
            cache = next(step for step in job["steps"] if step.get("name") == "Cache MinGW packages")
            self.assertTrue(cache["uses"].startswith("actions/cache@"))
            self.assertEqual(cache["if"], "runner.environment == 'github-hosted'")
            self.assertEqual(cache["with"]["path"], "${{ runner.temp }}/mingw-apt/*.deb")
            self.assertEqual(cache["with"]["restore-keys"], "mingw-ubuntu-24.04-")
            self.assertIn("hashFiles('scripts/ci/windows_cross_check.py')", cache["with"]["key"])
            with self.subTest(workflow=workflow), tempfile.TemporaryDirectory() as temp:
                export = next((step for step in job["steps"][:job["steps"].index(cache)]
                               if step.get("uses") == "./.github/actions/runner-image"), None)
                self.assertIsNotNone(export)
                self.assertEqual(export["if"], cache["if"])
                action = yaml.safe_load((ROOT / export["uses"] / "action.yml").read_text())
                step, = action["runs"]["steps"]
                keys = set()
                for version in ("20261201.1", "20261208.1"):
                    output = Path(temp) / version
                    subprocess.run([step["shell"], "-ec", step["run"]], check=True,
                                   env={**os.environ, "ImageVersion": version, "GITHUB_OUTPUT": str(output)})
                    name, value = output.read_text().strip().split("=", 1)
                    self.assertEqual(action["outputs"]["version"]["value"],
                                     "${{ steps." + step["id"] + ".outputs." + name + " }}")
                    keys.add(cache["with"]["key"].replace("${{ steps." + export["id"] + ".outputs.version }}", value))
                self.assertEqual(len(keys), 2)

    def test_hosted_install_reuses_cached_debs_for_one_mingw_variant(self):
        with (tempfile.TemporaryDirectory() as temp,
              mock.patch.dict(os.environ, {"RUNNER_TEMP": temp}),
              mock.patch.object(check.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, stdout="")) as run):
            check.prepare_hosted_runner()
            archives = Path(temp) / "mingw-apt"
            self.assertTrue(archives.is_dir())
            install = run.call_args.args[0]
            self.assertIn(f"Dir::Cache::archives={archives}", install)
            self.assertEqual([arg for arg in install if "mingw-w64" in arg], ["g++-mingw-w64-x86-64-win32"])

    def test_missing_compiler_or_headers_report_failure_before_cargo(self):
        for compiler, evidence in ((None, None), ("/mock/bin/gcc", "libmingw32.a")):
            with (
                self.subTest(compiler=compiler),
                mock.patch.dict(os.environ, {}, clear=True),
                mock.patch.object(check.shutil, "which", return_value=compiler),
                mock.patch.object(check.subprocess, "check_output", return_value=evidence),
                mock.patch.object(check.subprocess, "run") as run,
            ):
                self.assertEqual(check.main([]), 1)
                run.assert_not_called()

    @mock.patch.object(check.sys, "platform", "linux")
    def test_self_hosted_installs_missing_target_before_cargo_and_preserves_status(self):
        with (mock.patch.dict(os.environ, {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "self-hosted"}, clear=True),
              mock.patch.object(check, "prepare_hosted_runner") as setup,
              mock.patch.object(check, "cross_environment", return_value={"CROSS_COMPILER": "ready"}),
              mock.patch.object(check.subprocess, "run") as run):
            with mock.patch.object(check.subprocess, "check_output", side_effect=["", check.TARGET + "\n"]):
                run.side_effect = [subprocess.CompletedProcess([], status) for status in (0, 101, 0)]
                self.assertEqual(check.main([]), 101)
                self.assertEqual(check.main([]), 0)
            setup.assert_not_called()
            compile_call = mock.call(check.command(), env={"CROSS_COMPILER": "ready"})
            self.assertEqual(run.call_args_list, [
                mock.call(["rustup", "target", "add", check.TARGET]),
                compile_call, compile_call,
            ])

    @mock.patch.object(check.sys, "platform", "linux")
    def test_hosted_setup_installs_the_same_target_as_the_check(self):
        with (mock.patch.dict(os.environ, {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted"}),
              mock.patch.object(check, "cross_environment", return_value={}),
              mock.patch.object(check.subprocess, "check_output", return_value=""),
              mock.patch.object(check.subprocess, "run", side_effect=[
                  subprocess.CompletedProcess([], 0, stdout="install ok installed\n" * len(check.PACKAGES)),
                  subprocess.CompletedProcess([], 0),
                  subprocess.CompletedProcess([], 0),
              ]) as run):
            self.assertEqual(check.main([]), 0)
            run.assert_any_call(["rustup", "target", "add", check.command()[-1]])
