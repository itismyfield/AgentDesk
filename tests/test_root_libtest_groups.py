"""Exercise root lib-test group selection without building the workspace."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
GROUPS = Path("scripts/ci/root_libtest_groups.txt")
EXPECTATIONS = Path("scripts/ci/root_libtest_group_expectations.tsv")
GROUP_ENV = "ADK_ROOT_LIBTEST_GROUP"

SOURCE = """\
#[cfg(test)]
mod tests {
    #[test]
    fn common() {}

    #[cfg(not(adk_omit_root_libtest_g1))]
    mod legacy {
        #[test]
        fn send() {}
    }

    #[cfg(unix)]
    #[cfg(not(adk_omit_root_libtest_g2))]
    mod handoff;

    #[cfg(not(adk_omit_root_libtest_g3))]
    mod fixture {
        #[test]
        fn invariant() {}
    }
}
"""
HANDOFF = """\
#[test]
fn first() {}

#[test]
fn second() {}
"""
EXPECTED_ROWS = (
    "agentdesk\ttests::fixture::invariant\tg3\tlinux,macos,windows\tfalse\n"
    "agentdesk\ttests::handoff::first\tg2\tlinux,macos\tfalse\n"
    "agentdesk\ttests::handoff::second\tg2\tlinux,macos\tfalse\n"
    "agentdesk\ttests::legacy::send\tg1\tlinux,macos,windows\tfalse\n"
)


class SourceGroupsTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.write("Cargo.toml", '[package]\nname = "agentdesk"\n')
        self.write("src/lib.rs", SOURCE)
        self.write("src/tests/handoff.rs", HANDOFF)
        self.write(GROUPS, "g1\ng2\ng3\n")
        self.write(EXPECTATIONS, EXPECTED_ROWS)

    def write(self, name, contents):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8", newline="\n")

    def groups(self, mode="partial"):
        result = subprocess.run(
            [sys.executable, str(ROOT / "scripts/ci/rust_test_sources.py"),
             "--repo-root", str(self.root), "groups", "--mode", mode],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual((self.root / EXPECTATIONS).read_bytes(), EXPECTED_ROWS.encode())
        return result

    def test_partial_projects_independent_rows_and_leaves_common_tests_active(self):
        result = self.groups()
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["expected_rows"], 4)
        unix = {"default": 5, "groups": {"g1": 2, "g2": 3, "g3": 2},
                "expected_projection": {"g1": 1, "g2": 2, "g3": 1}}
        windows = {"default": 3, "groups": {"g1": 2, "g2": 1, "g3": 2},
                   "expected_projection": {"g1": 1, "g2": 0, "g3": 1}}
        self.assertEqual(report["platforms"], {"linux": unix, "macos": unix, "windows": windows})

    def test_complete_rejects_common_tests_until_they_have_one_group(self):
        result = self.groups("complete")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertRegex(result.stderr, r"linux .*tests::common.*expected exactly one owner, found g1,g2,g3")
        self.write("src/lib.rs", SOURCE.replace("    fn common() {}",
                   "    #[cfg(not(adk_omit_root_libtest_g1))]\n    fn common() {}"))
        result = self.groups("complete")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_deleted_group_attribute_exposes_both_handoff_ids_in_other_groups(self):
        self.write("src/lib.rs", SOURCE.replace("    #[cfg(not(adk_omit_root_libtest_g2))]\n", ""))
        result = self.groups()
        self.assertEqual(result.returncode, 1, result.stderr)
        for name in ("first", "second"):
            self.assertRegex(result.stderr, rf"linux .*tests::handoff::{name}.*found g1,g2,g3")
            self.assertRegex(result.stderr, rf"macos .*tests::handoff::{name}.*found g1,g2,g3")
        self.assertNotRegex(result.stderr, r"windows .*tests::handoff")

    def test_valid_but_wrong_owner_fails(self):
        self.write("src/lib.rs", SOURCE.replace("adk_omit_root_libtest_g2", "adk_omit_root_libtest_g3"))
        result = self.groups()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertRegex(result.stderr, r"linux .*tests::handoff::first.*expected owner g2, found g3")

    def test_deleted_test_fails_against_independent_rows(self):
        self.write("src/tests/handoff.rs", "#[test]\nfn second() {}\n")
        result = self.groups()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertRegex(result.stderr, r"linux .*tests::handoff::first")
        self.assertNotIn("tests::handoff::second", result.stderr)

    def test_ignore_changes_fail_for_affected_platforms(self):
        for attr, linux_affected in (("#[ignore]", True), ('#[cfg_attr(target_os = "macos", ignore)]', False)):
            with self.subTest(attr=attr):
                self.write("src/tests/handoff.rs", HANDOFF.replace("fn first", f"{attr}\nfn first"))
                result = self.groups()
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertRegex(result.stderr, r"macos .*tests::handoff::first.*expected ignored=false")
                if linux_affected:
                    self.assertRegex(result.stderr, r"linux .*tests::handoff::first.*expected ignored=false")
                else:
                    self.assertNotRegex(result.stderr, r"linux .*tests::handoff::first")
                self.assertNotRegex(result.stderr, r"windows .*tests::handoff")

    def test_two_owners_include_the_ignored_occurrence(self):
        second_site = """\
    #[cfg(unix)]
    #[cfg(all(adk_omit_root_libtest_g2, not(adk_omit_root_libtest_g3)))]
    mod handoff {
        #[test]
        #[ignore]
        fn first() {}
    }
"""
        self.write("src/lib.rs", SOURCE.replace("    mod handoff;\n", "    mod handoff;\n" + second_site))
        result = self.groups()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertRegex(result.stderr, r"linux .*tests::handoff::first.*found g2,g3")
        self.assertNotIn("tests::handoff::second", result.stderr)


class BuildScriptTests(unittest.TestCase):
    def test_group_input_matrix(self):
        groups = (ROOT / GROUPS).read_text(encoding="utf-8").splitlines()
        atoms = {group: f"adk_omit_root_libtest_{group}" for group in groups}
        with tempfile.TemporaryDirectory() as temp:
            binary = Path(temp) / ("build.exe" if os.name == "nt" else "build")
            compile_result = subprocess.run(
                ["rustc", "--edition=2024", "build.rs", "-o", str(binary)],
                cwd=ROOT, capture_output=True, text=True, check=False,
            )
            self.assertEqual(compile_result.returncode, 0, compile_result.stderr)
            env = os.environ.copy()
            env.pop(GROUP_ENV, None)
            cases = [(None, True), *((group, True) for group in groups),
                     ("", False), ("G1", False), ("g1 ", False), ("g1,g2", False), ("g1 g2", False)]
            for selected, valid in cases:
                with self.subTest(selected=selected):
                    run_env = env if selected is None else {**env, GROUP_ENV: selected}
                    result = subprocess.run([str(binary)], cwd=ROOT, env=run_env,
                                            capture_output=True, text=True, check=False)
                    if not valid:
                        self.assertNotEqual(result.returncode, 0, result.stdout)
                        self.assertIn(GROUP_ENV, result.stderr)
                        continue
                    self.assertEqual(result.returncode, 0, result.stderr)
                    lines = result.stdout.splitlines()
                    self.assertIn(f"cargo:rerun-if-changed={GROUPS.as_posix()}", lines)
                    self.assertIn(f"cargo:rerun-if-env-changed={GROUP_ENV}", lines)
                    self.assertIn("cargo:rerun-if-changed=migrations/postgres", lines)
                    self.assertCountEqual(
                        [line for line in lines if line.startswith("cargo:rustc-check-cfg=")],
                        [f"cargo:rustc-check-cfg=cfg({atom})" for atom in atoms.values()],
                    )
                    self.assertCountEqual(
                        [line for line in lines if line.startswith("cargo:rustc-cfg=")],
                        [f"cargo:rustc-cfg={atom}" for group, atom in atoms.items()
                         if selected is not None and group != selected],
                    )


if __name__ == "__main__":
    unittest.main()
