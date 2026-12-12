"""Exercise shared libtest and fallback without compiling or running Rust."""

import importlib.util
from io import StringIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import call, patch
import sys


SPEC = importlib.util.spec_from_file_location(
    "lib_test_artifact", Path(__file__).resolve().parents[1]
    / "scripts/ci/lib-test-artifact.py")
artifact = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(artifact)
sys.path.insert(0, str(Path(SPEC.origin).parent))
import nextest_ci
PLAIN = "alpha::test: test\nbeta::ignored: test\n\n2 tests, 0 benchmarks\n"
IGNORED = "beta::ignored: test\n\n1 test, 0 benchmarks\n"


class LibTestArtifactTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.directory = self.root / "artifact"
        self.executable = self.root / "target/lib-tests"
        self.executable.parent.mkdir()
        self.executable.write_text("fake compiled executable\n")
        self.executable.chmod(0o755)
        self.builds = 0
        self.executed = []
        self.cwds = []
        self.member = None
        self.live_plain = PLAIN
        self.live_ignored = IGNORED
        self.exit_code = 0
        self.profile = {"test": True, "debuginfo": 0}
        for mocked in (
            patch.dict(os.environ, {"GITHUB_RUN_ID": "1234", "GITHUB_RUN_ATTEMPT": "2",
                                    "CARGO_PROFILE_DEV_DEBUG": "0",
                                    "CARGO_PROFILE_TEST_DEBUG": "0"}, clear=True),
            patch.object(artifact.sys, "platform", "linux"),
            patch.object(artifact, "_capture", side_effect=self.capture),
            patch.object(artifact.subprocess, "call", side_effect=self.execute),
        ):
            mocked.start()
            self.addCleanup(mocked.stop)

    def capture(self, argv, root, env=None):
        if argv == ["rustc", "-vV"]:
            return "rustc 1.94.1\nhost: x86_64-unknown-linux-gnu\nrelease: 1.94.1\n"
        if argv == ["git", "rev-parse", "HEAD"]:
            return "a" * 40 + "\n"
        if argv == artifact.BUILD:
            self.builds += 1
            self.assertEqual(env["CARGO_PROFILE_DEV_DEBUG"], "0")
            self.assertEqual(env["CARGO_PROFILE_TEST_DEBUG"], "0")
            return json.dumps({"reason": "compiler-artifact", "profile": self.profile,
                               "target": {"kind": ["lib"]},
                               "executable": str(self.executable)}) + "\n"
        if self.member and "adk-runtime" in argv[0]:
            return self.member[argv[-1] == "--ignored"]
        if argv[-2:] == ["--list", "--ignored"]:
            return self.live_ignored
        if argv[-1:] == ["--list"]:
            return self.live_plain
        self.fail(f"unexpected captured command: {argv}")

    def execute(self, argv, cwd):
        self.executed.append(argv)
        self.cwds.append(cwd)
        return self.exit_code

    def prepare(self):
        artifact.prepare(self.directory, self.root)
        os.environ["ADK_LIB_TEST_ARTIFACT"] = str(self.directory)

    def mutate_metadata(self, key, value):
        path = self.directory / "metadata.json"
        metadata = json.loads(path.read_text())
        metadata[key] = value
        path.write_text(json.dumps(metadata))

    def test_one_build_serves_all_consumers_and_inventory(self):
        self.prepare()
        commands = [
            ["cargo", "test", "--lib", "--", "--exact", "alpha::test"],
            ["cargo", "test", "--lib", "--", "--skip", "alpha::test"],
            ["cargo", "test", "--lib", "recovery", "--", "--test-threads=1"],
            ["cargo", "test", "--lib", "relay", "--", "--exact"],
            ["cargo", "test", "--lib", "--", "--skip", "pg", "--nocapture"],
        ]
        for command in commands:
            self.assertEqual(artifact.run(command, self.root), 0)
        self.assertEqual(artifact.validated_inventory(self.root), PLAIN)
        self.assertEqual(artifact.validated_inventory(self.root, ignored=True), IGNORED)
        self.assertEqual(self.builds, 1)
        self.assertEqual(len(self.executed), 5)
        self.assertTrue(all(argv[0] == str(self.directory / "lib-tests")
                            for argv in self.executed))
        self.assertEqual(self.executed[2][1:], ["recovery", "--test-threads=1"])

    def test_previous_attempt_serves_binary_and_inventory_without_fallback(self):
        self.prepare()
        os.environ["GITHUB_RUN_ATTEMPT"] = "3"
        self.assertEqual(artifact.run(["cargo", "test", "--lib", "alpha"], self.root), 0)
        self.assertEqual(artifact.validated_inventory(self.root), PLAIN)
        self.assertEqual(artifact.validated_inventory(self.root, ignored=True), IGNORED)
        self.assertEqual(self.executed, [[str(self.directory / "lib-tests"), "alpha"]])
        self.assertEqual(self.builds, 1)
        metadata = json.loads((self.directory / "metadata.json").read_text())
        self.assertEqual(metadata["run_attempt"], "2")

    def test_missing_producer_or_download_falls_back(self):
        command = ["cargo", "test", "--lib", "--", "--list"]
        for directory in (None, str(self.directory)):
            with self.subTest(directory=directory):
                if directory:
                    os.environ["ADK_LIB_TEST_ARTIFACT"] = directory
                else:
                    os.environ.pop("ADK_LIB_TEST_ARTIFACT", None)
                self.assertEqual(artifact.run(command, self.root), 0)
                self.assertEqual(self.executed[-1], command)
                self.assertIsNone(artifact.validated_inventory(self.root))

    def test_contract_mismatches_fall_back(self):
        self.prepare()
        os.environ["GITHUB_RUN_ATTEMPT"] = "3"
        original = (self.directory / "metadata.json").read_text()
        mutants = {"sha": "b" * 40, "root": "/other/checkout", "host": "other-host",
                   "rust": "1.94.0", "profile": "release", "features": "all",
                   "run_id": "other-run", "flags": {},
                   "build": ["cargo", "test", "--all-features"]}
        command = ["cargo", "test", "--lib"]
        for key, value in mutants.items():
            with self.subTest(key=key):
                (self.directory / "metadata.json").write_text(original)
                self.mutate_metadata(key, value)
                self.assertEqual(artifact.run(command, self.root), 0)
                self.assertEqual(self.executed[-1], command)
                self.assertIsNone(artifact.validated_inventory(self.root))

    def test_each_corrupt_file_falls_back(self):
        self.prepare()
        command = ["cargo", "test", "--lib"]
        for name in artifact.FILES:
            with self.subTest(name=name):
                path = self.directory / name
                saved = path.read_bytes()
                path.write_bytes(saved + b"damage")
                self.assertEqual(artifact.run(command, self.root), 0)
                self.assertEqual(self.executed[-1], command)
                path.write_bytes(saved)

    def test_compiler_and_target_flag_drift_falls_back(self):
        self.prepare()
        command = ["cargo", "test", "--lib"]
        for key in ("CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_TARGET",
                    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
                    "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"):
            with self.subTest(key=key), patch.dict(os.environ, {key: "changed"}):
                self.assertEqual(artifact.run(command, self.root), 0)
                self.assertEqual(self.executed[-1], command)
                self.assertIsNone(artifact.validated_inventory(self.root))

    def test_live_inventory_mismatch_and_nonexecutable_fall_back(self):
        self.prepare()
        command = ["cargo", "test", "--lib"]
        self.live_plain = "different: test\n\n1 test, 0 benchmarks\n"
        self.assertEqual(artifact.run(command, self.root), 0)
        self.assertEqual(self.executed[-1], command)
        self.live_plain = PLAIN
        (self.directory / "lib-tests").chmod(0o644)
        self.assertEqual(artifact.run(command, self.root), 0)
        self.assertEqual(self.executed[-1], command)

    def test_failed_shared_test_never_retries_cargo(self):
        self.prepare()
        self.exit_code = 101
        self.assertEqual(artifact.run(["cargo", "test", "--lib", "alpha"], self.root), 101)
        self.assertEqual(self.executed, [[str(self.directory / "lib-tests"), "alpha"]])
        self.assertEqual(self.builds, 1)

    def test_failed_cargo_fallback_stays_red(self):
        self.exit_code = 101
        self.assertEqual(artifact.run(["cargo", "test", "--lib"], self.root), 101)
        self.assertEqual(self.executed, [["cargo", "test", "--lib"]])

    def test_unsupported_build_option_uses_original_cargo(self):
        self.prepare()
        for option in ("--release", "--all-features", "--workspace"):
            command = ["cargo", "test", "--lib", option]
            self.assertEqual(artifact.run(command, self.root), 0)
            self.assertEqual(self.executed[-1], command)

    def test_manifest_locked_and_default_libtest_translation(self):
        self.prepare()
        command = ["cargo", "test", "--locked", "--manifest-path",
                   str(self.root / "Cargo.toml"), "--lib"]
        self.assertEqual(artifact.run(command, self.root), 0)
        self.assertEqual(self.executed[-1], [str(self.directory / "lib-tests")])

    def test_malformed_inventory_is_rejected(self):
        for value in ("", "a: test\n", "a: test\n1 test, 1 benchmark\n",
                      "a: test\na: test\n2 tests, 0 benchmarks\n",
                      "a: invalid\n0 tests, 0 benchmarks\n",
                      "0 tests, 0 benchmarks\na: test\n"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                artifact._inventory(value)

    def test_rehashed_malformed_inventory_cannot_be_used(self):
        self.prepare()
        path = self.directory / "plain.list"
        path.write_text("malformed but rehashed\n")
        metadata = json.loads((self.directory / "metadata.json").read_text())
        metadata["checksums"]["plain.list"] = artifact._checksum(path)
        self.mutate_metadata("checksums", metadata["checksums"])
        self.assertIsNone(artifact.validated_inventory(self.root))

    def test_producer_rejects_profile_and_empty_inventory(self):
        self.profile["debuginfo"] = 2
        with self.assertRaisesRegex(ValueError, "debuginfo"):
            artifact.prepare(self.directory, self.root)
        self.profile["debuginfo"] = 0
        self.live_plain = "0 tests, 0 benchmarks\n"
        with self.assertRaisesRegex(ValueError, "empty"):
            artifact.prepare(self.directory, self.root)

    def test_execution_start_failure_stays_red(self):
        self.prepare()
        with patch.object(artifact.subprocess, "call", side_effect=OSError("gone")) as call:
            self.assertEqual(artifact.run(["cargo", "test", "--lib"], self.root), 1)
        self.assertEqual(call.call_count, 1)
        self.assertEqual(call.call_args.args[0], [str(self.directory / "lib-tests")])

    def nextest_source(self):
        source = self.root / "nextest"
        (source / "plan").mkdir(parents=True, exist_ok=True)
        archive = source / "lib-tests.tar.zst"
        archive.write_bytes(b"nextest archive fixture")
        tests = [["agentdesk", "alpha::test"]]
        plan = {
            "kind": nextest_ci.PLAN_KIND, "version": nextest_ci.PLAN_VERSION,
            "identity": {"sha": "a" * 40, "run_id": "1234", "scope": "linux-lib",
                         "archive_sha256": artifact._checksum(archive), "rust": "1.94.1",
                         "build": {"target": "x86_64-unknown-linux-gnu", "features": ["default"],
                                   "cargo_profile": "test", "nextest_profile": "ci",
                                   "options": ["CARGO_PROFILE_DEV_DEBUG=0", "CARGO_PROFILE_TEST_DEBUG=0"]}},
            "workers": [{"index": 0, "tests": tests}], "universe_count": 1,
            "universe_digest": nextest_ci._digest(tests),
            "ignored": [["agentdesk", "beta::ignored"]],
        }
        self.save_plan(source, plan)
        return source, plan

    def save_plan(self, source, plan):
        plan["plan_digest"] = nextest_ci._plan_digest(plan)
        (source / "plan/plan.json").write_text(json.dumps(plan))

    def nextest_list(self, source):
        binary = source / "extract/target/debug/deps/agentdesk-fixture"
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_bytes(self.executable.read_bytes())
        binary.chmod(0o755)
        return {"rust-suites": {"agentdesk": {"binary-id": "agentdesk", "kind": "lib",
                                                "binary-path": str(binary), "testcases": {
                                                    "alpha::test": {"ignored": False},
                                                    "beta::ignored": {"ignored": True},
                                                }}}}

    def import_nextest(self, source, listing):
        def capture(argv, root, env=None):
            if argv[:3] == ["cargo", "nextest", "list"]:
                self.assertIn("--archive-file", argv)
                self.assertIn("--ignore-default-filter", argv)
                return json.dumps(listing)
            return self.capture(argv, root, env)
        with patch.object(artifact, "_capture", side_effect=capture):
            artifact.prepare_nextest(self.directory, source, self.root)
        os.environ["ADK_LIB_TEST_ARTIFACT"] = str(self.directory)

    def test_nextest_archive_reuses_one_binary_without_cargo_build(self):
        source, _ = self.nextest_source()
        self.import_nextest(source, self.nextest_list(source))
        command = ["cargo", "test", "--lib", "--", "--exact", "alpha::test"]
        self.assertEqual(artifact.run(command, self.root, require_artifact=True), 0)
        self.assertEqual(self.executed, [[str(self.directory / "lib-tests"), "--exact", "alpha::test"]])
        self.assertEqual(self.builds, 0)
        os.environ["GITHUB_RUN_ATTEMPT"] = "3"
        self.assertEqual(artifact.validate(self.directory, self.root), self.directory / "lib-tests")

    def test_prepare_nextest_parses_each_inventory_once_and_preserves_bytes(self):
        source, _ = self.nextest_source()
        with patch.object(artifact, "_inventory", wraps=artifact._inventory) as inventory:
            self.import_nextest(source, self.nextest_list(source))
        self.assertEqual((self.directory / "plain.list").read_bytes(), PLAIN.encode())
        self.assertEqual((self.directory / "ignored.list").read_bytes(), IGNORED.encode())
        self.assertCountEqual([call.args[0] for call in inventory.call_args_list], [PLAIN, IGNORED])

    def workspace_nextest_source(self):
        (self.root / "crates/adk-runtime").mkdir(parents=True)
        (self.root / "Cargo.toml").write_text('[package]\nname = "agentdesk"\n[workspace]\nmembers = ["crates/adk-runtime"]\n')
        (self.root / "crates/adk-runtime/Cargo.toml").write_text('[package]\nname = "adk-runtime"\n[lib]\npath = "lib.rs"\n')
        (self.root / "crates/adk-runtime/lib.rs").write_text("")
        source, plan = self.nextest_source()
        plan["workers"][0]["tests"].append(["adk-runtime", "gamma::pg"])
        plan["ignored"].append(["adk-runtime", "alpha::test"])
        plan["universe_count"] = 2
        plan["universe_digest"] = nextest_ci._digest(sorted(plan["workers"][0]["tests"]))
        self.save_plan(source, plan)
        listing = self.nextest_list(source)
        child = source / "extract/target/debug/deps/adk-runtime-fixture"
        child.write_bytes(b"fake member executable\n")
        child.chmod(0o755)
        listing["rust-suites"]["adk-runtime"] = {
            "binary-id": "adk-runtime", "kind": "lib", "binary-path": str(child),
            "testcases": {"gamma::pg": {"ignored": False}, "alpha::test": {"ignored": True}},
        }
        self.member = ("alpha::test: test\ngamma::pg: test\n\n2 tests, 0 benchmarks\n",
                       "alpha::test: test\n\n1 test, 0 benchmarks\n")
        return source, listing

    def test_workspace_producer_parses_each_package_inventory_once(self):
        source, listing = self.workspace_nextest_source()
        with patch.object(artifact, "_inventory", wraps=artifact._inventory) as parse:
            self.import_nextest(source, listing)
        for target, (plain, ignored) in ((self.directory, (PLAIN, IGNORED)),
                                         (self.directory / "packages/adk-runtime", self.member)):
            self.assertEqual((target / "plain.list").read_text(), plain)
            self.assertEqual((target / "ignored.list").read_text(), ignored)
        self.assertCountEqual(parse.call_args_list, [call(text) for text in (PLAIN, IGNORED, *self.member)])

    def test_consumers_reuse_the_root_list_only_after_workspace_validation(self):
        self.import_nextest(*self.workspace_nextest_source())
        self.mutate_metadata("root", str(artifact.ROOT))
        args = ["list", "--directory", str(self.directory)]
        paths = [folder / name for folder in (self.directory, self.directory / "packages/adk-runtime")
                 for name in ("plain.list", "ignored.list")]
        for cli in (False, True):
            for ignored, expected in ((False, PLAIN), (True, IGNORED)):
                with (
                    self.subTest(cli=cli, ignored=ignored),
                    patch.object(Path, "read_text", autospec=True, side_effect=Path.read_text) as reads,
                    patch.object(Path, "open", autospec=True, side_effect=Path.open) as opens,
                ):
                    if cli:
                        with patch.object(sys, "stdout", StringIO()) as output:
                            self.assertEqual(artifact.main(args + (["--ignored"] if ignored else [])), 0)
                        self.assertEqual(output.getvalue(), expected)
                    else:
                        self.assertEqual(artifact.validated_inventory(artifact.ROOT, ignored), expected)
                    self.assertCountEqual([c.args[0] for c in opens.call_args_list
                                           if c.args[0] in paths and c.args[1:] == ("rb",)], paths)
                    self.assertCountEqual([c.args[0] for c in reads.call_args_list if c.args[0] in paths], paths)

        member = self.member
        self.member = (member[0], IGNORED)
        with patch.object(sys, "stderr", StringIO()) as errors, patch.object(sys, "stdout", StringIO()) as output:
            self.assertIsNone(artifact.validated_inventory(artifact.ROOT))
            self.assertIn("inventory fallback: live binary inventory differs", errors.getvalue())
            self.assertEqual(artifact.main(args + ["--ignored"]), 1)
            self.assertEqual(output.getvalue(), "")
        self.member = member
        (self.directory / "plain.list").write_text(PLAIN + "\n")
        with patch.object(sys, "stderr", StringIO()) as errors:
            self.assertIsNone(artifact.validated_inventory(artifact.ROOT))
            self.assertIn("inventory fallback: artifact checksum mismatch", errors.getvalue())

    def test_member_artifact_run_resolves_package_dir_once(self):
        source, listing = self.workspace_nextest_source()
        self.import_nextest(source, listing)
        member = self.directory / "packages/adk-runtime/lib-tests"
        command = ["cargo", "test", "-p", "adk-runtime", "--lib", "--", "--exact", "gamma::pg"]
        with patch.object(artifact, "_package_dir", wraps=artifact._package_dir) as lookup:
            self.assertEqual(artifact.run(command, self.root, require_artifact=True), 0)
        self.assertEqual(lookup.call_count, 1)
        self.assertEqual(self.executed, [[str(member), "--exact", "gamma::pg"]])
        self.assertEqual(self.cwds, [self.root / "crates/adk-runtime"])

    def test_workspace_archive_runs_each_package_from_its_own_binary(self):
        source, listing = self.workspace_nextest_source()
        member_suite = listing["rust-suites"].pop("adk-runtime")
        with self.assertRaisesRegex(ValueError, "workspace plan"):
            self.import_nextest(source, listing)
        listing["rust-suites"]["adk-runtime"] = member_suite
        self.import_nextest(source, listing)
        member = self.directory / "packages/adk-runtime/lib-tests"
        for command, binary in ((["-p", "adk-runtime", "--lib", "--", "--exact", "gamma::pg"], member),
                                (["--lib", "--", "--exact", "alpha::test"], self.directory / "lib-tests")):
            self.assertEqual(artifact.run(["cargo", "test", *command], self.root, require_artifact=True), 0)
            self.assertEqual(self.executed[-1], [str(binary), "--exact", command[-1]])
        self.assertEqual(self.cwds, [self.root / "crates/adk-runtime", self.root])
        self.assertEqual(artifact.run(["cargo", "test", "-p", "adk-store", "--lib"], self.root, require_artifact=True), 1)
        member.write_bytes(b"swapped\n")
        self.assertEqual(artifact.run(["cargo", "test", "--lib"], self.root, require_artifact=True), 1)
        self.assertEqual(len(self.executed), 2)
        listing["rust-suites"]["adk-runtime"]["testcases"]["gamma::pg"]["ignored"] = True
        with self.assertRaisesRegex(ValueError, "workspace plan"):
            self.import_nextest(source, listing)

    def test_nextest_rejects_foreign_run_sha_build_and_archive_before_listing(self):
        source, original = self.nextest_source()
        mutants = {"sha": "b" * 40, "run_id": "other-run", "scope": "windows-lib",
                   "archive_sha256": "0" * 64, "rust": "1.94.0", "build": {}}
        for key, value in mutants.items():
            with self.subTest(key=key):
                plan = json.loads(json.dumps(original))
                plan["identity"][key] = value
                self.save_plan(source, plan)
                with self.assertRaises(ValueError):
                    artifact.prepare_nextest(self.directory, source, self.root)
        self.assertEqual(self.builds, 0)
        self.assertEqual(self.executed, [])

    def test_nextest_rejects_wrong_binary_and_inventory(self):
        source, _ = self.nextest_source()
        good = self.nextest_list(source)
        for field, value in (("kind", "bin"), ("binary-path", str(self.executable))):
            bad = json.loads(json.dumps(good))
            bad["rust-suites"]["agentdesk"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.import_nextest(source, bad)
        for plain, ignored in (("different: test\n\n1 test, 0 benchmarks\n", IGNORED),
                               (PLAIN, "0 tests, 0 benchmarks\n")):
            self.live_plain, self.live_ignored = plain, ignored
            with self.assertRaises(ValueError):
                self.import_nextest(source, good)

    def test_required_artifact_never_falls_back_to_cargo(self):
        command = ["cargo", "test", "--lib"]
        self.assertEqual(artifact.run(command, self.root, require_artifact=True), 1)
        self.prepare()
        self.mutate_metadata("run_id", "other-run")
        self.assertEqual(artifact.run(command, self.root, require_artifact=True), 1)
        self.assertEqual(self.executed, [])

    def test_required_artifact_retains_all_provenance_and_checksum_checks(self):
        source, _ = self.nextest_source()
        self.import_nextest(source, self.nextest_list(source))
        original = (self.directory / "metadata.json").read_text()
        command = ["cargo", "test", "--lib"]
        for key, value in {"sha": "b" * 40, "run_id": "foreign", "checksums": {},
                           "flags": {}, "root": "/foreign", "build": ["cargo", "test", "--release"]}.items():
            (self.directory / "metadata.json").write_text(original)
            self.mutate_metadata(key, value)
            with self.subTest(key=key):
                self.assertEqual(artifact.run(command, self.root, require_artifact=True), 1)
        self.assertEqual(self.executed, [])

    def test_required_gate_table_sync_preserves_prose_and_exact_dependencies(self):
        spec = importlib.util.spec_from_file_location("sync_gate", Path(SPEC.origin).parent / "sync-required-gate-wiring.py")
        sync = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sync)
        with tempfile.TemporaryDirectory() as temp:
            workflow, doc = Path(temp) / "workflow.yml", Path(temp) / "doc.md"
            workflow.write_text("jobs:\n  required_contexts:\n    needs: proof\n    if: always()\n"
                                "  proof:\n    needs: changes\n  changes: {}\n")
            before = "before\n  <!-- required-gate-wiring -->\n  stale\n  <!-- /required-gate-wiring -->\nafter\n"
            doc.write_text(before)
            self.assertEqual(sync.synchronize(workflow, doc, check=True), 1)
            self.assertEqual(doc.read_text(), before)
            self.assertEqual(sync.synchronize(workflow, doc), 0)
            self.assertEqual(doc.read_text(), "before\n  <!-- required-gate-wiring -->\n"
                             "  | job | needs | job-level `if` |\n  |---|---|---|\n"
                             "  | `changes` | none | none |\n  | `proof` | `changes` | none |\n"
                             "  | `required_contexts` | `proof` | `always()` |\n"
                             "  <!-- /required-gate-wiring -->\nafter\n")
            self.assertEqual(sync.synchronize(workflow, doc, check=True), 0)
            doc.write_text(before + before)
            with self.assertRaises(ValueError):
                sync.synchronize(workflow, doc)


if __name__ == "__main__":
    unittest.main()
