"""Comment-only CI skip: scripts/ci/comment_only_gate.py and its ci-pr.yml wiring.

A false ``comment_only=true`` skips the Rust tests, Windows and lint lanes for
real code, so the gate cases below pin the refusals. A false
``rust_tests_skip=true`` skips the Rust tests that read a changed file through
``include_str!``, so the include cases pin what that scan resolves. The workflow
cases evaluate ci-pr.yml's own expressions, the judge job's own `if` and the real
`CI required` judge over its needs, so a judge gate that reads a different output
than the job it expects turns a skipped lane into a red sub-verdict here.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from fnmatch import fnmatchcase
from graphlib import TopologicalSorter
from pathlib import Path

import yaml

from scripts.check_relay_authority_contract import JUDGE_NAME
from scripts.ci.check_action_pins import pinned_action

REPO_ROOT = Path(__file__).resolve().parents[1]
PR_WORKFLOW = REPO_ROOT / ".github/workflows/ci-pr.yml"
sys.path.insert(0, str(REPO_ROOT / "scripts" / "ci"))
sys.path.insert(0, str(REPO_ROOT / "scripts"))

import comment_only_gate as gate  # noqa: E402
import nextest_required  # noqa: E402
import rust_include_reads as includes  # noqa: E402

SKIPPED_WHEN_COMMENT_ONLY = (
    "rust_build",
    "base_compare",
    "rust_tests",
    "lint",
    "relay_authority_mutations",
    "pg15_owner_proof",
    "check_fast_cross_os",
    "check_fast_cross_os_targets",
    "fake_e2e",
)
KEPT_WHEN_COMMENT_ONLY = (*nextest_required.SCRIPT_JOBS, "test_evidence")
KEPT_FOR_INCLUDED_RUST = {"rust_build", "base_compare", "rust_tests", "lint",
                          "relay_authority_mutations", "pg15_owner_proof", "fake_e2e"}
REQUIRED_CONTEXTS = (
    "Fake Discord E2E",
    "Lint",
    "Script checks",
    "Fast check (ubuntu-latest)",
    "High-risk recovery",
    "Dashboard (Node 22)",
    "Fast targeted tests (ubuntu-latest)",
    "relay-authority-contract",
    "Library test sweep (ubuntu-latest)",
    "Fast check cross OS required context (ubuntu-latest)",
)


def outputs(**lists: list[str]) -> dict[str, str]:
    """paths-filter outputs as toJSON renders them with ``list-files: json``."""
    lists = {**dict.fromkeys(("dashboard", "high_risk_recovery", "rust_or_policy",
                            "rust_compile", "relay_contract", "relay_authority_mutation_sources",
                            "cross_os_rust", "win32_build_token",
                            "script_check_files"), []), **lists}
    rendered: dict[str, str] = {"changes": json.dumps([n for n, f in lists.items() if f])}
    for name, files in lists.items():
        rendered[name] = "true" if files else "false"
        rendered[f"{name}_count"] = str(len(files))
        rendered[f"{name}_files"] = json.dumps(files)
    return rendered


RS = "src/server/mod.rs"
RS_FILTERS = dict(rust_or_policy=[RS], rust_compile=[RS], cross_os_rust=[RS], dashboard=[],
                  relay_contract=[], script_check_files=[RS])


class DecideTests(unittest.TestCase):
    def assertVerdict(self, expected: bool, rc: int, entries, filters, reason: str = "") -> None:
        verdict, reasons = gate.decide(rc, entries, filters)
        self.assertEqual(verdict, expected, reasons)
        if reason:
            self.assertTrue(any(reason in item for item in reasons), reasons)

    def test_comment_only_rust_edit_passes(self) -> None:
        self.assertVerdict(True, 0, [("M", RS, RS)], outputs(**RS_FILTERS))

    def test_rust_edit_with_an_unfiltered_markdown_passes(self) -> None:
        entries = [("M", RS, RS), ("M", "docs/guide.md", "docs/guide.md"), ("A", "notes.md", "notes.md")]
        self.assertVerdict(True, 0, entries, outputs(**RS_FILTERS))

    def test_all_file_filter_preserves_verified_rust_and_markdown_skip(self) -> None:
        doc = "docs/guide.md"
        for entries, lists in (
            ([("M", RS, RS), ("M", doc, doc)], {**RS_FILTERS, "script_check_files": [RS, doc]}),
            ([("M", doc, doc)], {"script_check_files": [doc]}),
        ):
            with self.subTest(entries=entries):
                self.assertVerdict(True, 0, entries, outputs(**lists))

    def test_all_file_filter_refuses_unverified_inputs(self) -> None:
        filters = outputs(**{**RS_FILTERS, "script_check_files": [RS, "docs/unverified.md"]})
        self.assertVerdict(False, 0, [("M", RS, RS)], filters,
                           "filter script_check_files: selected by unverified file docs/unverified.md")

    def test_all_file_filter_missing_or_malformed_refuses(self) -> None:
        complete = outputs(**RS_FILTERS)
        missing = {key: value for key, value in complete.items()
                   if key not in {"script_check_files", "script_check_files_files", "script_check_files_count"}}
        missing["changes"] = json.dumps([name for name in json.loads(complete["changes"])
                                         if name != "script_check_files"])
        malformed = {**complete, "script_check_files_files": "not JSON"}
        wrong_type = {**complete, "script_check_files_files": '[true]'}
        wrong_count = {**complete, "script_check_files_count": "0"}
        for filters in (missing, malformed, wrong_type, wrong_count):
            with self.subTest(filters=filters):
                self.assertVerdict(False, 0, [("M", RS, RS)], filters, "filter script_check_files:")

    def test_judge_failure_or_usage_error_refuses(self) -> None:
        for rc in (1, 2, -9):
            with self.subTest(rc=rc):
                self.assertVerdict(False, rc, [("M", RS, RS)], outputs(**RS_FILTERS), "exited")

    def test_docs_only_changes_pass_including_filtered_markdown(self) -> None:
        for status in ("A", "M", "D", "R", "C"):
            with self.subTest(status=status):
                self.assertVerdict(True, 0, [(status, "README.md", "README.md")], outputs(rust_compile=["README.md"]))

    def test_non_markdown_file_refuses_even_when_no_filter_selects_it(self) -> None:
        entries = [("M", RS, RS), ("A", "docs/diagram.svg", "docs/diagram.svg")]
        self.assertVerdict(False, 0, entries, outputs(**RS_FILTERS), "non-Rust, non-Markdown")

    def test_workflow_file_refuses(self) -> None:
        wf = ".github/workflows/ci-pr.yml"
        filters = {**RS_FILTERS, "high_risk_recovery": [wf], "rust_or_policy": [RS, wf]}
        self.assertVerdict(False, 0, [("M", RS, RS), ("M", wf, wf)], outputs(**filters), "protected")

    def test_markdown_that_selects_a_filter_refuses(self) -> None:
        doc = "docs/relay-state-contract.md"
        for name in ("relay_contract", "dashboard", "win32_build_token"):
            filters = {**RS_FILTERS, name: [doc]}
            self.assertVerdict(False, 0, [("M", RS, RS), ("M", doc, doc)], outputs(**filters), doc)

    def test_protected_paths_refuse_even_when_the_filter_misses_them(self) -> None:
        for path in (".github/README.md", "scripts/README.md", "policies/a.yaml", "migrations/notes.md", "Cargo.md", "tools/build.rs"):
            with self.subTest(path=path):
                self.assertVerdict(False, 0, [("M", path, path)], outputs(), "protected")

    def test_yaml_requires_an_in_place_modification(self) -> None:
        for status in ("A", "D", "R", "C", "T"):
            with self.subTest(status=status):
                self.assertVerdict(False, 0, [(status, "tests/a.yaml", "tests/a.yaml")], outputs(), "in-place")

    def test_empty_diff_and_missing_protected_filter_refuse(self) -> None:
        self.assertVerdict(False, 0, [], outputs())
        missing = outputs(**RS_FILTERS)
        del missing["relay_contract"]
        self.assertVerdict(False, 0, [("M", RS, RS)], missing)

    def test_added_deleted_renamed_or_retyped_rust_refuses(self) -> None:
        for entry in (
            ("A", "src/new.rs", "src/new.rs"),
            ("D", RS, RS),
            ("R", "src/a.rs", "src/b.rs"),
            ("R", "src/a.rs", "src/a.md"),
            ("R", "src/a.md", "src/a.rs"),
            ("T", RS, RS),
        ):
            with self.subTest(entry=entry):
                self.assertVerdict(False, 0, [("M", RS, RS), entry], outputs(**RS_FILTERS), "not an in-place edit")

    def test_filter_file_git_did_not_report_refuses(self) -> None:
        filters = {**RS_FILTERS, "rust_compile": [RS, "src/db/postgres.rs"]}
        self.assertVerdict(False, 0, [("M", RS, RS)], outputs(**filters), "src/db/postgres.rs")

    def test_missing_or_malformed_filter_outputs_refuse(self) -> None:
        broken = outputs(**RS_FILTERS)
        del broken["rust_compile_files"]
        true_but_empty = {**outputs(**RS_FILTERS), "dashboard": "true"}
        for filters in (None, "[]", {}, broken, {**broken, "rust_compile_files": "not json"}, true_but_empty):
            with self.subTest(filters=filters):
                self.assertVerdict(False, 0, [("M", RS, RS)], filters)


class IncludeScanTests(unittest.TestCase):
    """What rust_include_reads.scan says each include call reads."""

    def scan(self, body: str, path: str = "src/a/reader.rs", cargo=("",), symlinks=()) -> list:
        return includes.scan(path, textwrap.dedent(body), set(cargo), set(symlinks))

    def test_literal_and_manifest_paths_resolve_like_rustc(self) -> None:
        sites = self.scan('''
            // include_str!("comment.rs") and "include_str!(\\"string.rs\\")" are not calls.
            const A: &str = include_str!("same.rs");
            const B: &str = include_str!("../b/up.rs");
            const C: &[u8] = include_bytes!(r#"./raw.rs"#);
            const D: &str = std::include_str!(concat!("../", "joined.rs"));
            const E: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/rooted.rs"));
            const F: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/", file!()));
            include!(
                "multi\\
                 line.rs",
            );
            const G: &str = include_str!("../../../outside.rs");
        ''')
        self.assertEqual(
            [site.target for site in sites],
            ["src/a/same.rs", "src/b/up.rs", "src/a/raw.rs", "src/joined.rs",
             "src/rooted.rs", "src/a/reader.rs", "src/a/multiline.rs"],
        )
        self.assertEqual([site.line for site in sites][:2], [3, 4])
        nested = self.scan('include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/x.rs"));', "tools/t/src/lib.rs", ("", "tools/t"))
        self.assertEqual([site.target for site in nested], ["tools/t/x.rs"])

    def test_unresolvable_arguments_may_read_any_rust_file(self) -> None:
        for body in (
            'macro_rules! grab { ($p:expr) => { include_str!($p) }; }',
            'include_str!(concat!(env!("OUT_DIR"), "/gen.rs"));',
            'include_str!(PATH);',
            'include_str!("\\u{2e}\\u{2e}/x.rs");',
            'use std::include_str as grab;',
            'include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/", file!()));',  # file!() outside the root crate
            'include_str!("linked/data.json");',  # a symlinked directory may lead to any file
        ):
            with self.subTest(body=body):
                sites = self.scan(body, "tools/t/src/lib.rs", ("", "tools/t"), {"tools/t/src/linked"})
                self.assertEqual(len(sites), 1, sites)
                self.assertIsNone(sites[0].target)
                self.assertTrue(sites[0].reads("src/server/mod.rs"), sites[0])
        (json_site,) = self.scan('include_str!(concat!(env!("OUT_DIR"), "/data.json"));')
        self.assertFalse(json_site.reads("src/server/mod.rs"))
        self.assertFalse(json_site.reads("docs/guide.md"))


class YamlTokenTests(unittest.TestCase):
    def test_comments_and_spaces_preserve_all_token_attributes(self) -> None:
        for before, after in (
            ("id: E-1\n", "# note\nid: E-1  # more\n"),
            ("a: &name [1, 2]\nb: *name\n", "a: &name [1,  2] # note\nb: *name\n"),
            ("---\nx: 1\n---\nx: 2\n", "---\nx: 1 # note\n---\nx: 2\n"),
            ("x: 1\nx: 2\n", "x: 1\nx: 2 # duplicate unchanged\n"),
        ):
            with self.subTest(before=before):
                self.assertEqual(gate.yaml_tokens(before.encode()), gate.yaml_tokens(after.encode()))

    def test_values_scalar_styles_tags_anchors_and_all_documents_are_significant(self) -> None:
        for before, after in (
            ("x: true\n", "x: 1\n"),
            ("x: 1\n", "x: 1.0\n"),
            ("x: 1\n", 'x: "1"\n'),
            ('x: "value"\n', "x: 'value'\n"),
            ("x: |\n  # content\n", "x: |\n  # changed content\n"),
            ("x: |\n  words\n", "x: >\n  words\n"),
            ("x: !!str 1\n", "x: 1\n"),
            ("x: &one 1\ny: *one\n", "x: &two 1\ny: *two\n"),
            ("---\nx: 1\n---\nx: 2\n", "---\nx: 1\n---\nx: 3\n"),
            ("x: 1\nx: 2\n", "x: 2\nx: 1\n"),
        ):
            with self.subTest(before=before, after=after):
                self.assertNotEqual(gate.yaml_tokens(before.encode()), gate.yaml_tokens(after.encode()))

    def test_invalid_syntax_aliases_and_encoding_refuse(self) -> None:
        for raw in (b"x: [1\n", b"x: *undefined\n", b"x: \xff\n", b"x: [1}\n"):
            with self.subTest(raw=raw), self.assertRaises(Exception):
                gate.yaml_tokens(raw)


class GateProcessTests(unittest.TestCase):
    """Runs the gate the way the workflow step does, against a real git history."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        for rel in (
            "scripts/check_comment_only_change.py",
            "scripts/env_descriptions.py",
            "scripts/generate_cli_reference.py",
            "scripts/generate_env_reference.py",
            "scripts/generate_inventory_docs.py",
            "scripts/rust_cfg.py",
            "scripts/rust_lex.py",
            "scripts/strip_comments.py",
            "scripts/ci/comment_only_gate.py",
            "scripts/ci/rust_test_workflow_gate.py",
            "scripts/ci/rust_include_reads.py",
            "scripts/ci/rust_runtime_reads.py",
        ):
            (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO_ROOT / rel, self.root / rel)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "gate@example.invalid")
        self.git("config", "user.name", "gate")
        (self.root / ".git/info/exclude").write_text("gh-output\ngh-summary\n")
        self.write("src/lib.rs", "// chatty\npub fn one() -> u32 {\n    1\n}\n")
        self.write("src/body.rs", "// body\npub fn two() -> u32 {\n    2\n}\n")
        self.write("src/reader.rs", 'const BODY: &str = include_str!("body.rs");\n')
        self.base = self.commit("seed")

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def git(self, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(self.root), *args], check=True, capture_output=True, text=True
        ).stdout.strip()

    def write(self, rel: str, body: str) -> None:
        (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
        (self.root / rel).write_text(body, encoding="utf-8")

    def commit(self, message: str) -> str:
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def run_gate(self, head: str, base: str | None = None, filters: str | None = None,
                 extra_env: dict[str, str] | None = None) -> tuple[subprocess.CompletedProcess[str], str]:
        out = self.root / "gh-output"
        out.write_text("", encoding="utf-8")
        env = {
            **os.environ,
            "PYTHONDONTWRITEBYTECODE": "1",
            "BASE_SHA": base or self.base,
            "HEAD_SHA": head,
            "FILTER_OUTPUTS": filters if filters is not None else json.dumps(outputs(rust_or_policy=["src/lib.rs"])),
            "GITHUB_OUTPUT": str(out),
            "GITHUB_STEP_SUMMARY": str(self.root / "gh-summary"),
            **(extra_env or {}),
        }
        result = subprocess.run(
            [sys.executable, str(self.root / "scripts/ci/comment_only_gate.py")],
            env=env, capture_output=True, text=True, check=False,
        )
        return result, out.read_text(encoding="utf-8")

    def test_shallow_checkout_steps_compare_with_the_true_merge_base(self) -> None:
        def commit(tree: str, *parents: str, message: str = "step") -> str:
            return self.git("commit-tree", tree, *(arg for parent in parents for arg in ("-p", parent)), "-m", message)

        def chain(tree: str, parent: str) -> str:
            for _ in range(80):
                parent = commit(tree, parent)
            return parent

        old_tree = self.git("rev-parse", "HEAD^{tree}")
        self.write("src/lib.rs", "// chatty\npub fn one() -> u32 {\n    2\n}\n")
        code_tree = self.git("rev-parse", f"{self.commit('code')}^{{tree}}")
        self.write("src/lib.rs", "// reworded\npub fn one() -> u32 {\n    1\n}\n")
        reverted_tree = self.git("rev-parse", f"{self.commit('revert')}^{{tree}}")
        fork = chain(code_tree, self.base)
        base = commit(code_tree, chain(code_tree, fork), commit(old_tree, self.base, message="old branch on main"))
        head = commit(reverted_tree, fork, commit(old_tree, self.base, message="old branch on head"))
        self.git("update-ref", "refs/heads/main", commit(code_tree, base))
        self.git("update-ref", "refs/pull/1/merge", commit(reverted_tree, base, head))
        self.git("config", "uploadpack.allowFilter", "true")

        steps = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["changes"]["steps"]
        checkout = next(step for step in steps if pinned_action(step.get("uses"), "actions/checkout"))
        depth, objects = checkout["with"]["fetch-depth"], checkout["with"]["filter"]
        self.assertGreater(depth, 0)
        with tempfile.TemporaryDirectory() as directory:
            runner = Path(directory)

            def git(*args: str) -> str:
                return subprocess.run(["git", "-C", directory, *args], check=True, capture_output=True,
                                      text=True).stdout.strip()

            git("init", "-q")
            git("remote", "add", "origin", self.root.as_uri())
            git("fetch", "-q", f"--depth={depth}", f"--filter={objects}", "origin", "refs/pull/1/merge")
            git("checkout", "-q", "--detach", "FETCH_HEAD")
            shutil.copytree(REPO_ROOT / "scripts/ci", runner / "scripts/ci", dirs_exist_ok=True)
            env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1", "BASE_SHA": base, "HEAD_SHA": head,
                   "FILTER_OUTPUTS": json.dumps(outputs(rust_or_policy=["src/lib.rs"])),
                   "GITHUB_OUTPUT": str(runner / "gh-output"), "GITHUB_STEP_SUMMARY": str(runner / "gh-summary")}
            log = ""
            for step in steps[steps.index(checkout) + 1:]:
                if "run" in step:
                    result = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=runner, env=env,
                                            capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    log += result.stdout + result.stderr
                if step.get("id") == "comment_only":
                    break
            self.assertEqual((runner / "gh-output").read_text(encoding="utf-8"),
                             "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", log)
            self.assertEqual(git("merge-base", base, head), fork)
            self.assertEqual(git("diff", "--name-only", "origin/main", "HEAD"), "src/lib.rs")

    def test_comment_only_commit_writes_true_and_the_judge_verdict(self) -> None:
        self.write("src/lib.rs", "pub fn one() -> u32 {\n    1 // why\n}\n")
        self.write("docs/guide.md", "# guide\n")
        result, output = self.run_gate(self.commit("comment only"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=false\n")
        summary = (self.root / "gh-summary").read_text(encoding="utf-8")
        self.assertIn("comment_only=true", summary)
        self.assertIn("scanned 1 include calls", summary)
        self.assertIn("OK: every changed Rust file is byte-identical", summary)
        self.assertIn("yaml_available=true version=", summary)

    def test_rust_comments_keep_lint_and_compile_even_when_sweep_skips(self) -> None:
        self.write("src/lib.rs", "// reworded\npub fn one() -> u32 {\n    1\n}\n")
        result, output = self.run_gate(self.commit("Rust comment only"))
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=false\n", result.stdout)

    def test_runtime_guide_only_skips_rust_but_mixed_changes_keep_checks(self) -> None:
        guide = "prompts/agentdesk-runtime-guide.md"
        tool = "prompts/tool-output-efficiency.md"
        registered = [
            "prompts/proactive-memory-guidance.md",
            "prompts/peer-agent-directory.md",
            "prompts/base-discord.md",
            "prompts/context-compression.md",
            "prompts/shared-agent-rules-index.md",
            "prompts/adk-api-usage.md",
            "prompts/review-rules.md",
            "prompts/lite-channel-rules.md",
            "prompts/shared-agent-rules.md",
            "prompts/channel-role-binding.md",
            "prompts/longterm-memory.md",
            "prompts/secretary-delegation.md",
        ]
        self.write(tool, "Tool guidance\n")
        self.write(guide, "# Guide\n")
        reads = "".join(f'std::fs::read_to_string("{path}").unwrap();' for path in [guide, tool, *registered])
        self.write("src/runtime.rs", f"fn load() {{ {reads} }}\n")
        self.write("tests/fixtures/decision.json", "{}\n")
        self.write("src/decision.rs", "fn capture() -> impl Copy + use<> { 0 }\n"
                   'fn fixture() -> &\'static str { include_str!("../tests/fixtures/decision.json") }\n')
        base = self.commit("runtime guide reader")
        self.write(guide, "# Updated guide\n")
        guide_only = self.commit("update runtime guide")
        self.write(tool, "Updated tool guidance\n")
        both = self.commit("update tool guidance")
        for start, head, paths in [(base, guide_only, [guide]), (guide_only, both, [tool]), (base, both, [guide, tool])]:
            result, output = self.run_gate(head, start, json.dumps(outputs(script_check_files=paths)))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=true\n", result.stdout)

        for path in registered:
            self.write(path, f"Initial {path}\n")
        added = self.commit("add registered templates")
        for path in registered:
            self.write(path, f"Revised {path}\n")
        revised = self.commit("edit registered templates")
        for start, end, paths in [(both, added, registered), (added, revised, registered),
                                  (base, revised, [guide, tool, *registered])]:
            result, output = self.run_gate(end, start, json.dumps(outputs(script_check_files=paths)))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=true\n", result.stdout)
        self.assertEqual(gate.RUNTIME_GUIDES, {guide, tool, *registered})

        self.write("prompts/unregistered.md", "Unregistered template\n")
        unregistered = self.commit("add unregistered template")
        result, output = self.run_gate(
            unregistered, revised, json.dumps(outputs(script_check_files=["prompts/unregistered.md"]))
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("not a runtime template only update", result.stdout)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")
        result, output = self.run_gate(
            unregistered, added, json.dumps(outputs(script_check_files=[*registered, "prompts/unregistered.md"]))
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("not a runtime template only update", result.stdout)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")

        self.git("rm", "-q", "prompts/unregistered.md")
        self.write("src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n")
        comments = self.commit("edit Rust comments too")
        result, output = self.run_gate(
            comments, added, json.dumps(outputs(script_check_files=[*registered, "src/lib.rs"], rust_or_policy=["src/lib.rs"]))
        )
        self.assertIn("not a runtime template only update", result.stdout)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")

        self.write("src/lib.rs", "pub fn one() -> u32 { 2 }\n")
        mixed = self.commit("update Rust code too")
        filters = outputs(script_check_files=[guide, tool, *registered, "src/lib.rs"], rust_or_policy=["src/lib.rs"])
        result, output = self.run_gate(mixed, base, json.dumps(filters))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("comment_only=false", output)

        self.git("rm", "-q", guide)
        deleted = self.commit("delete runtime guide")
        result, output = self.run_gate(deleted, mixed, json.dumps(outputs(script_check_files=[guide])))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")

    def test_markdown_path_changes_reach_literal_only_rust_readers(self) -> None:
        self.write("docs/deleted.md", "# deleted\n")
        self.write("docs/renamed.md", "# renamed\n")
        self.write("src/mentions.rs", 'const A: &str = "docs/deleted.md";\nconst B: &str = "docs/moved.md";\n')
        self.base = self.commit("Markdown path literals without I/O calls")
        self.git("rm", "-q", "docs/deleted.md")
        self.git("mv", "docs/renamed.md", "docs/moved.md")
        result, output = self.run_gate(self.commit("delete and rename docs"), filters=json.dumps(outputs()))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("docs/deleted.md", result.stdout)
        self.assertIn("docs/moved.md", result.stdout)

    def test_runtime_scan_reuses_each_revision_include_discovery_once(self) -> None:
        self.write("docs/guide.md", "# guide\n")
        self.write("src/runtime.rs", 'fn load() { std::fs::read_to_string("docs/guide.md").unwrap(); }\n')
        fork = self.commit("runtime reader of a doc")
        self.write("docs/other.md", "# main moved on\n")
        base = self.commit("main changes another doc")
        self.git("checkout", "-q", "-b", "pr", fork)
        self.write("docs/guide.md", "# guide reworded\n")
        head = self.commit("doc edit")
        shim = self.root / "git-shim"
        shim.mkdir()
        log = self.root / "git-calls"
        (shim / "git").write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >> "{log}"\nexec "{shutil.which("git")}" "$@"\n')
        (shim / "git").chmod(0o755)
        result, output = self.run_gate(head, base, json.dumps(outputs()),
                                       {"PATH": f"{shim}{os.pathsep}{os.environ['PATH']}"})
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("src/runtime.rs:1 runtime reader may read docs/guide.md", result.stdout)
        discoveries = [line for line in log.read_text().splitlines() if "-F -e include" in line]
        self.assertEqual({rev: sum(rev in line for line in discoveries) for rev in (base, fork, head)},
                         {base: 1, fork: 1, head: 1}, discoveries)

    def test_docs_and_36_yaml_comments_without_rust_skip(self) -> None:
        paths = [f"tests/e2e/tui_relay/scenarios/E-{i}.yaml" for i in range(1, 37)]
        for path in paths:
            self.write(path, "coverage_class: live\n")
        from rust_runtime_reads import SCENARIO_READER

        self.write(SCENARIO_READER, (REPO_ROOT / SCENARIO_READER).read_text())
        self.base = self.commit("scenario seed")
        for path in paths:
            self.write(path, "# manual procedure\ncoverage_class: live\n")
        docs = ["docs/e2e/manual.md", "docs/runbook.md", "tests/e2e/tui_relay/scenarios/README.md"]
        for path in docs:
            self.write(path, "# Manual procedure\n")
        filters = json.dumps(outputs(rust_or_policy=paths + docs[-1:], rust_compile=paths + docs[-1:]))
        result, output = self.run_gate(self.commit("docs and YAML comments"), filters=filters)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=true\n", result.stdout + result.stderr)

    def test_yaml_value_block_scalar_and_invalid_parse_keep_full_run(self) -> None:
        path = "tests/scenario.yaml"
        for before, after in (("x: true\n", "x: 1\n"),
                              ("x: |\n  # text\n", "x: |\n  # other\n"),
                              ("x: [1\n", "# comment\nx: [1\n")):
            with self.subTest(before=before):
                self.write(path, before)
                base = self.commit("YAML seed")
                self.write(path, after)
                result, output = self.run_gate(self.commit("YAML edit"), base=base,
                                               filters=json.dumps(outputs(rust_compile=[path])))
                self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)

    def test_yaml_rename_and_delete_cannot_use_parse_only_exception(self) -> None:
        old, new = "tests/old.yaml", "tests/new.yaml"
        self.write(old, "id: unchanged\n")
        self.base = self.commit("YAML seed")
        self.git("mv", old, new)
        result, output = self.run_gate(self.commit("rename YAML"), filters=json.dumps(outputs(rust_compile=[old, new])))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        base = self.git("rev-parse", "HEAD")
        self.git("rm", new)
        result, output = self.run_gate(self.commit("delete YAML"), base=base, filters=json.dumps(outputs(rust_compile=[new])))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)

    def test_unlisted_runtime_yaml_reader_keeps_full_run(self) -> None:
        path = "tests/scenario.yaml"
        self.write(path, "id: unchanged\n")
        self.write("src/raw_reader.rs", f'fn reader() {{ std::fs::read_to_string("{path}"); }}\n')
        self.base = self.commit("raw YAML reader")
        self.write(path, "# comment\nid: unchanged\n")
        result, output = self.run_gate(self.commit("YAML comment"), filters=json.dumps(outputs(rust_compile=[path])))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("runtime reader", result.stdout)

    def test_parse_only_reader_allows_yaml_but_source_pin_change_refuses(self) -> None:
        import rust_runtime_reads as runtime

        path = "tests/e2e/tui_relay/scenarios/a.yaml"
        self.write(path, "id: unchanged\n")
        reader = runtime.SCENARIO_READER
        self.write(reader, (REPO_ROOT / reader).read_text())
        self.base = self.commit("parse-only YAML reader")
        self.write(path, "# comment\nid: unchanged\n")
        head = self.commit("YAML comment")
        filters = json.dumps(outputs(rust_compile=[path]))
        result, output = self.run_gate(head, filters=filters)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=true\n", result.stdout)
        self.write(reader, (REPO_ROOT / reader).read_text() + "\n// reader source changed\n")
        result, output = self.run_gate(self.commit("reader pin drift"), filters=filters)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("source pin mismatch", result.stdout)

    def test_included_markdown_keeps_full_run(self) -> None:
        path = "docs/data.md"
        self.write(path, "# Before\n")
        self.write("src/raw_reader.rs", f'const DOC: &str = include_str!("../{path}");\n')
        self.base = self.commit("included Markdown")
        self.write(path, "# After\n")
        result, output = self.run_gate(self.commit("Markdown edit"), filters=json.dumps(outputs()))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("include_str!", result.stdout)

    def test_missing_yaml_module_and_runtime_scan_failure_keep_full_run(self) -> None:
        self.write("docs/guide.md", "# guide\n")
        head = self.commit("documentation")
        # A module placed next to the gate simulates an interpreter without PyYAML.
        (self.root / "scripts/ci/yaml.py").write_text("raise ImportError('unavailable')\n")
        result, output = self.run_gate(head, filters=json.dumps(outputs()))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("yaml_available=false version=unavailable", result.stdout)
        (self.root / "scripts/ci/yaml.py").unlink()
        (self.root / "scripts/ci/rust_runtime_reads.py").write_text("raise RuntimeError('runtime scan exploded')\n")
        result, output = self.run_gate(head, filters=json.dumps(outputs()))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("runtime reader scan error", result.stdout)

    def test_comment_edit_a_test_may_read_keeps_the_library_sweep(self) -> None:
        filters = json.dumps(outputs(rust_or_policy=["src/body.rs"]))
        self.write("src/body.rs", "// reworded\npub fn two() -> u32 {\n    2\n}\n")
        result, output = self.run_gate(self.commit("comment on an included file"), filters=filters)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=false\nrust_lint_skip=false\n")
        self.assertIn("src/body.rs is read by src/reader.rs:1 include_str! -> src/body.rs", result.stdout)

        # The call may exist only on the base side, when main added it after the PR branched.
        self.git("rm", "-q", "src/reader.rs")
        fork = self.commit("drop the reader")
        self.write("src/reader.rs", 'const BODY: &str = include_str!("body.rs");\n')
        base = self.commit("main adds the reader again")
        self.git("checkout", "-q", "-b", "pr", fork)
        self.write("src/body.rs", "// reworded twice\npub fn two() -> u32 {\n    2\n}\n")
        result, output = self.run_gate(self.commit("comment on body"), base=base, filters=filters)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
        self.assertIn("src/body.rs is read by src/reader.rs:1", result.stdout)

    def test_call_inside_a_file_include_splices_is_seen(self) -> None:
        self.write("src/reader.rs", 'include!("calls.inc");\n')
        self.write("src/calls.inc", 'const BODY: &str = include_str!("body.rs");\n')
        self.base = self.commit("reader splices its calls")
        self.write("src/body.rs", "// reworded\npub fn two() -> u32 {\n    2\n}\n")
        result, output = self.run_gate(self.commit("comment on body"), filters=json.dumps(outputs(rust_or_policy=["src/body.rs"])))
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=false\nrust_lint_skip=false\n")
        self.assertIn("src/body.rs is read by src/calls.inc:1 include_str!", result.stdout)

    def test_unresolved_include_keeps_the_library_sweep_and_a_scan_failure_writes_false(self) -> None:
        self.write("src/reader.rs", 'const BODY: &str = include_str!(concat!(env!("OUT_DIR"), "/gen.rs"));\n')
        self.base = self.commit("unresolvable include")
        self.write("src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n")
        head = self.commit("comment only")
        result, output = self.run_gate(head)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=false\nrust_lint_skip=false\n")
        self.assertIn("unresolved, tail '/gen.rs'", result.stdout)

        (self.root / "scripts/ci/rust_include_reads.py").write_text("raise RuntimeError('scan exploded')\n", encoding="utf-8")
        result, output = self.run_gate(head)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")
        self.assertIn("include scan error: RuntimeError('scan exploded')", result.stdout)

    def test_line_break_the_judge_erases_inside_a_literal_writes_false(self) -> None:
        # The judge splits with str.splitlines() and rejoins with LF, so these edits compare equal.
        for old, new in (("\n", "\u2028"), ("\n", "\r"), ("\n", "\x85"), ("\u2028", "\n")):
            with self.subTest(old=old, new=new):
                self.write("src/lib.rs", f'const S: &str = "a{old}b";\n')
                base = self.commit(f"literal with {old!r}")
                self.write("src/lib.rs", f'const S: &str = "a{new}b";\n')
                result, output = self.run_gate(self.commit(f"literal with {new!r}"), base=base)
                self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n", result.stdout)
                self.assertIn("other than LF/CRLF", result.stdout)

    def test_crlf_comment_edit_still_writes_true(self) -> None:
        self.git("config", "core.autocrlf", "false")
        (self.root / "src/lib.rs").write_bytes(b'const S: &str = "a\r\nb";\r\npub fn one() -> u32 {\r\n    1\r\n}\r\n')
        base = self.commit("crlf source")
        (self.root / "src/lib.rs").write_bytes(b'const S: &str = "a\r\nb";\r\npub fn one() -> u32 {\r\n    1 // why\r\n}\r\n')
        result, output = self.run_gate(self.commit("crlf comment"), base=base)
        self.assertEqual(output, "comment_only=true\nrust_tests_skip=true\nrust_lint_skip=false\n", result.stdout)

    def test_code_change_writes_false_with_the_judge_finding(self) -> None:
        self.write("src/lib.rs", "// chatty\npub fn one() -> u32 {\n    2\n}\n")
        result, output = self.run_gate(self.commit("code"))
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")
        self.assertIn("code differs after comment removal", result.stdout)

    def test_unknown_base_writes_false(self) -> None:
        self.write("src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n")
        head = self.commit("comment only")
        for base in ("0" * 40, "not-a-sha"):
            with self.subTest(base=base):
                _result, output = self.run_gate(head, base=base)
                self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")

    def test_broken_judge_or_filter_input_writes_false(self) -> None:
        self.write("src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n")
        head = self.commit("comment only")
        _result, output = self.run_gate(head, filters="{not json")
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")
        (self.root / "scripts/check_comment_only_change.py").write_text(
            "raise RuntimeError('judge exploded')\n", encoding="utf-8"
        )
        result, output = self.run_gate(head)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "comment_only=false\nrust_tests_skip=false\nrust_lint_skip=false\n")
        self.assertIn("judge exploded", result.stdout)


TOKEN = re.compile(r"\s*(?:(\|\||&&|==|!=|>=|<=|>|<|!|\(|\))|'((?:[^']|'')*)'|([0-9]+)|([A-Za-z_][\w.-]*))")


def evaluate(expr: str, lookup) -> object:
    """The subset of GitHub expression syntax ci-pr.yml uses in if/outputs/env."""
    expr = expr.strip()
    whole = re.fullmatch(r"\$\{\{(.*)\}\}", expr, re.S)
    if whole:
        expr = whole.group(1).strip()
    tokens: list[tuple[str, str]] = []
    pos = 0
    while pos < len(expr):
        match = TOKEN.match(expr, pos)
        if not match:
            raise AssertionError(f"unsupported expression syntax at {expr[pos:]!r}")
        op, text, num, ident = match.groups()
        tokens.append(("op", op) if op else ("str", text.replace("''", "'")) if text is not None else ("num", int(num)) if num is not None else ("id", ident))
        pos = match.end()
    tokens.append(("end", ""))
    index = 0

    def take() -> tuple[str, str]:
        nonlocal index
        index += 1
        return tokens[index - 1]

    def primary() -> object:
        kind, value = take()
        if (kind, value) == ("op", "!"):
            return not truthy(primary())
        if (kind, value) == ("op", "("):
            inner = disjunction()
            assert take() == ("op", ")"), expr
            return inner
        if kind in ("str", "num"):
            return value
        if kind == "id" and value in ("true", "false"):
            return value == "true"
        if kind == "id" and tokens[index] == ("op", "("):
            if value == "fromJSON":
                assert take() == ("op", "("), expr
                inner = disjunction()
                assert take() == ("op", ")"), expr
                return json.loads(str(inner))
            assert value in ("always", "cancelled") and take() == ("op", "(") and take() == ("op", ")"), expr
            return value == "always" or truthy(lookup("cancelled()"))
        assert kind == "id", expr
        return lookup(value)

    def comparison() -> object:
        left = primary()
        while tokens[index] in (("op", "=="), ("op", "!="), ("op", ">"), ("op", "<"), ("op", ">="), ("op", "<=")):
            op = take()[1]
            right = primary()
            if op in ("==", "!="):
                same = str(left).lower() == str(right).lower()
                left = same if op == "==" else not same
            else:
                a, b = float(left), float(right)
                left = (a > b) if op == ">" else (a < b) if op == "<" else (a >= b) if op == ">=" else (a <= b)
        return left

    def conjunction() -> object:
        left = comparison()
        while tokens[index] == ("op", "&&"):
            take()
            right = comparison()
            left = right if truthy(left) else left
        return left

    def disjunction() -> object:
        left = conjunction()
        while tokens[index] == ("op", "||"):
            take()
            right = conjunction()
            left = left if truthy(left) else right
        return left

    result = disjunction()
    assert tokens[index][0] == "end", expr
    return result


def truthy(value: object) -> bool:
    return value not in (None, "", False, 0)


def render(value: object, lookup) -> str:
    """An env/output value after `${{ }}` substitution, as a string."""
    if isinstance(value, bool):
        return "true" if value else "false"
    text = str(value)
    whole = re.fullmatch(r"\$\{\{(.*)\}\}", text.strip(), re.S)
    if whole:
        result = evaluate(whole.group(1), lookup)
        return ("true" if result else "false") if isinstance(result, bool) else ("" if result is None else str(result))
    assert "${{" not in text, text
    return text


def mirror_steps(job: dict) -> list[dict]:
    return [s for s in job.get("steps", []) if s.get("run") == "./scripts/required-check-mirror.sh"]


JUDGE = "required_contexts"


class WorkflowSimulation:
    """Evaluates one ci-pr.yml run from the filter and gate step outputs."""

    def __init__(
        self,
        filters: dict[str, str],
        comment_only: str | None,
        forced: dict[str, str] | None = None,
        rust_tests_skip: str | None = None,
        rust_lint_skip: str | None = None,
        gate_outcome: str = "success",
        run_cancelled: bool = False,
        scope_workers: str = "[]",
        ci_metadata_only: str | None = None,
        landing_platform_deferred: str = "false",
        wiring_changed: str = "false",
    ):
        self.run_cancelled = run_cancelled
        self.scope_workers = scope_workers
        self.jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        gate_outputs = {"comment_only": comment_only, "rust_tests_skip": rust_tests_skip,
                        "rust_lint_skip": rust_lint_skip, "ci_metadata_only": ci_metadata_only}
        steps = {
            "filter": filters,
            "comment_only": {k: v for k, v in gate_outputs.items() if v is not None},
            "mutation_wiring": {"wiring_changed": wiring_changed},
            "landing_platform": {"deferred": landing_platform_deferred},
            "sweep_cache": {"mode": ""},
        }
        outcomes = {"filter": "success", "comment_only": gate_outcome, "sweep_cache": "skipped", "reused_cap": "skipped"}

        def step_lookup(name: str) -> object:
            parts = name.split(".")
            if parts[2:] == ["outcome"]:
                return outcomes[parts[1]]
            _steps, step, _outputs, key = parts
            return steps[step].get(key, "")

        policy = next(step for step in self.jobs["changes"]["steps"] if step.get("id") == "sweep_policy")
        steps["sweep_policy"] = {"rust_tests": render(policy["env"]["RUST_TESTS"], step_lookup)}
        self.changes = {key: render(value, step_lookup) for key, value in self.jobs["changes"]["outputs"].items()}
        self.results = {"changes": "success"}
        forced = forced or {}
        order = TopologicalSorter()
        for job_id, job in self.jobs.items():
            needs = job.get("needs", [])
            order.add(job_id, *([needs] if isinstance(needs, str) else needs))
        for job_id in order.static_order():
            job = self.jobs[job_id]
            if job_id not in ("changes", JUDGE) and not mirror_steps(job):
                runs = self.job_runs(job)
                self.results[job_id] = forced.get(job_id, "success" if runs else "skipped")
        self.results.update(forced)

    def lookup(self, name: str) -> object:
        if name == "github.event.pull_request.draft":
            return False
        if name in ("github.event.action", "github.event.label.name"):
            return {"github.event.action": "opened"}.get(name, "")
        if name == "cancelled()":
            return self.run_cancelled
        parts = name.split(".")
        assert parts[0] == "needs", name
        if name == "needs.rust_build.outputs.scope_workers":
            return self.scope_workers if self.results["rust_build"] == "success" else ""
        if parts[2] == "outputs":
            assert parts[1] == "changes", name
            return self.changes.get(parts[3], "")
        return self.results[parts[1]]

    def verdicts(self) -> dict[str, tuple[bool, list[str]]]:
        """The judge's sub-verdict per context over `toJSON(needs)`, or {} when the judge job is not run."""
        judge = self.jobs[JUDGE]
        if not self.job_runs(judge):
            return {}
        needs = {name: {"result": self.results[name], "outputs": self.changes if name == "changes" else {}}
                 for name in judge["needs"]}
        _ok, rows = nextest_required.gate_verdict(needs, "success")
        return {name: (ok, lines) for name, ok, lines in rows}

    def gate(self) -> str:
        """The `CI required` conclusion branch protection reads; a skipped required check passes."""
        if not self.job_runs(self.jobs[JUDGE]):
            return "skipped"
        return "success" if all(ok for ok, _ in self.verdicts().values()) else "failure"

    def job_runs(self, job: dict) -> bool:
        """A job-level `if:`; one without a status function implies success(), as in Actions."""
        condition = str(job.get("if", "")).strip()
        if re.search(r"\b(?:always|cancelled)\s*\(", condition):
            return truthy(evaluate(condition, self.lookup))
        needs = job.get("needs", [])
        needs = [needs] if isinstance(needs, str) else needs
        succeeded = not self.run_cancelled and all(self.results[name] == "success" for name in needs)
        return succeeded and (not condition or truthy(evaluate(condition, self.lookup)))


# Raw filters for a comment edit that selects every heavy lane.
HEAVY_RAW = outputs(
    dashboard=[], high_risk_recovery=[RS], rust_or_policy=[RS], rust_compile=[RS],
    relay_contract=[], relay_authority_mutation_sources=[RS], cross_os_rust=[RS],
    win32_build_token=[], script_check_files=[RS],
)
OVERRIDDEN = {"high_risk_recovery": "high_risk_recovery", "cross_os_rust": "cross_os_rust",
              "rust_build": "rust_or_policy", "rust_tests": "rust_or_policy"}
N_JOBS = ("rust_build", "base_compare", "rust_tests", "test_evidence")
# The contexts each upstream job decides, written here independently of the judge's table.
CONTEXTS_OF = {
    **{job: set(REQUIRED_CONTEXTS) - {"Fake Discord E2E"} for job in N_JOBS},
    "fake_e2e": {"Fake Discord E2E"},
    "lint": {"Lint", "Fast check (ubuntu-latest)"},
    **{job: {"Script checks"} for job in nextest_required.SCRIPT_JOBS},
    "dashboard": {"Dashboard (Node 22)"},
    "pg15_owner_proof": {"Fast targeted tests (ubuntu-latest)"},
    "relay_authority_mutations": {"relay-authority-contract"},
    "check_fast_cross_os": {"Fast check cross OS required context (ubuntu-latest)"},
    "check_fast_cross_os_targets": {"Fast check cross OS required context (ubuntu-latest)"},
}


class LandingPlatformDeferralTests(unittest.TestCase):
    def test_only_same_repository_landing_prs_defer_the_four_platform_jobs(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        selector, = [step for step in jobs["changes"]["steps"] if step.get("id") == "landing_platform"]
        self.assertEqual(selector["env"], {"PR_HEAD_REPOSITORY": "${{ github.event.pull_request.head.repo.full_name }}"})
        repo = "itismyfield/AgentDesk"
        platform_jobs = ("check_macos_tests", "check_fast_cross_os", "check_fast_cross_os_targets", "win32_build_token")
        filters = {**HEAVY_RAW, "win32_build_token": "true"}
        for head, head_repo, deferred in (
            ("land/batch-123", repo, True),
            ("land/batch-123", "contributor/AgentDesk", False),
            ("feature/platform", repo, False),
            ("land/BATCH-123", repo, False),
        ):
            with self.subTest(head=head, head_repo=head_repo), tempfile.TemporaryDirectory() as temp:
                output = Path(temp) / "output"
                subprocess.run(["bash", "-e", "-c", selector["run"]], check=True, env={
                    **os.environ, "GITHUB_OUTPUT": str(output), "GITHUB_HEAD_REF": head,
                    "GITHUB_REPOSITORY": repo, "PR_HEAD_REPOSITORY": head_repo,
                })
                _, actual = output.read_text(encoding="utf-8").strip().split("=")
                self.assertEqual(actual, str(deferred).lower())
                run = WorkflowSimulation(filters, "false", landing_platform_deferred=actual)
                for job in platform_jobs:
                    self.assertEqual(run.results[job], "skipped" if deferred else "success", job)
                self.assertEqual(run.results["rust_tests"], "success")
                self.assertEqual(run.gate(), "success")

                mirror, = mirror_steps(run.jobs["win32_build_token_required_context"])
                self.assertTrue(run.job_runs(run.jobs["win32_build_token_required_context"]))
                env = {**os.environ, **{key: render(value, run.lookup) for key, value in mirror["env"].items()}}
                result = subprocess.run(["bash", "-c", mirror["run"]], env=env, cwd=REPO_ROOT,
                                        text=True, capture_output=True, check=False)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                run.results["check_fast_cross_os_targets"] = "failure" if deferred else "skipped"
                self.assertEqual(run.gate(), "failure")
                env["UPSTREAM_RESULT"] = "failure" if deferred else "skipped"
                rejected = subprocess.run(["bash", "-c", mirror["run"]], env=env, cwd=REPO_ROOT,
                                          capture_output=True, check=False)
                self.assertNotEqual(rejected.returncode, 0)


class CancelledPathExpressionTests(unittest.TestCase):
    def test_cancelled_path_gate_tracks_only_run_cancellation_and_path_truth(self) -> None:
        output = "needs.changes.outputs.pg_db == 'true'"
        variants = (
            "${{ !cancelled() && " + output + " }}",
            "!cancelled() && " + output,
            "${{ ((!cancelled()) && (" + output + ")) }}",
            "${{ ( ! ( cancelled ( ) ) ) && ((" + output + ")) }}",
            "${{\n (! cancelled ( )) && (needs.changes.outputs.pg_db=='true')\n }}",
        )
        for cancelled in (False, True):
            for selected in ("true", "false", "", None):
                def lookup(name):
                    self.assertIn(name, ("cancelled()", "needs.changes.outputs.pg_db"))
                    return cancelled if name == "cancelled()" else selected
                for expr in variants:
                    with self.subTest(cancelled=cancelled, selected=selected, expression=expr):
                        self.assertEqual(evaluate(expr, lookup), not cancelled and selected == "true")

    def test_existing_output_boolean_parser_and_standalone_status_are_preserved(self) -> None:
        lookup = lambda name: False if name == "cancelled()" else "true"
        self.assertTrue(evaluate("needs.changes.outputs.rust_compile == 'true' && needs.changes.outputs.cross_os_rust == 'true'", lookup))
        self.assertEqual(evaluate("steps.comment_only.outcome == 'true' && 'false' || 'true'", lookup), "false")
        self.assertTrue(evaluate("${{ !cancelled() }}", lookup))
        self.assertTrue(evaluate("always()", lookup))
        self.assertTrue(evaluate("always() && runner.os != 'macOS'", lookup))

    def test_spaced_status_guard_bypasses_failed_build_but_respects_cancellation(self) -> None:
        run = WorkflowSimulation(HEAVY_RAW, "false", forced={"rust_build": "failure"})
        job = {"needs": ["changes", "rust_build"], "if": "${{ ! (cancelled ( )) && needs.changes.outputs.rust_tests == 'true' }}"}
        self.assertTrue(run.job_runs(job))
        run.run_cancelled = True
        self.assertFalse(run.job_runs(job))

    def test_removing_wrapper_recognition_makes_named_workflow_tests_red(self) -> None:
        source = Path(__file__).read_text(encoding="utf-8")
        old = '    if whole:\n        expr = whole.group(1).strip()'
        self.assertEqual(source.count(old), 1)
        namespace = {"__name__": "comment_only_evaluator_mutant", "__file__": __file__}
        exec(compile(source.replace(old, '    if False and whole:\n        expr = whole.group(1).strip()'), __file__, "exec"), namespace)
        names = (
            "test_comment_only_skips_heavy_lanes_and_every_required_context_is_green",
            "test_gate_false_unset_or_failed_keeps_the_raw_filters",
        )
        suite = unittest.TestSuite(namespace["WorkflowWiringTests"](name) for name in names)
        result = unittest.TestResult()
        suite.run(result)
        self.assertFalse(result.wasSuccessful())
        self.assertEqual(result.errors, [])
        for name in names:
            self.assertTrue(any(name in test.id() for test, _ in result.failures), name)


class WorkflowWiringTests(unittest.TestCase):
    def test_ci_main_build_ignores_runtime_guide_only_pushes(self) -> None:
        path = REPO_ROOT / ".github/workflows/ci-main-build.yml"
        workflow = yaml.load(path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
        ignored_paths = workflow["on"]["push"].get("paths-ignore", [])
        assets = (REPO_ROOT / "scripts/runtime-assets.txt").read_text(encoding="utf-8").splitlines()
        pure_docs = {
            "docs/generated/**", "docs/design/**", "docs/agent-maintenance/**",
            "ARCHITECTURE.md", "TEST_PLAN.md", "docs/config-domains.md",
        }
        self.assertCountEqual(gate.RUNTIME_GUIDES | pure_docs, ignored_paths)
        self.assertCountEqual(gate.RUNTIME_GUIDES, [asset for asset in assets if asset.startswith("prompts/")])
        contract_or_embedded_docs = (
            "docs/data/api-endpoints.json", "docs/discord-slash-autocomplete.md", "docs/relay-state-contract.md",
            "docs/statecharts/input-single-path/start-failure.classification.md",
            "docs/user-feature-map.md", "docs/user-feature-map.rows.yaml",
            "docs/source-of-truth.md", "docs/test-infra.design.md", "docs/e2e/multi-provider-e2e.md",
            "README.md", "skills/manifest.json", "skills/decision-forum/SKILL.md",
            "skills/decision-forum/scripts/decision_ask.py",
            "docs/adr-settings-precedence.md", "docs/config-reload-classes.md",
        )
        for doc_path in contract_or_embedded_docs:
            self.assertFalse(any(fnmatchcase(doc_path, pattern) for pattern in ignored_paths), doc_path)
        for asset in (entry.strip() for entry in assets if entry.strip() and not entry.startswith("prompts/")):
            candidates = (asset, f"{asset}/probe") if (REPO_ROOT / asset).is_dir() else (asset,)
            for candidate in candidates:
                self.assertFalse(any(fnmatchcase(candidate, pattern) for pattern in ignored_paths), candidate)

    def test_runtime_guide_review_question_in_pr_checklist(self) -> None:
        template = (REPO_ROOT / ".github/PULL_REQUEST_TEMPLATE.md").read_text(encoding="utf-8")
        visible, details = template.split("<details>")
        self.assertEqual([line for line in visible.splitlines() if line.startswith("## ")],
                         ["## 무엇이 바뀌나요", "## 어떻게 확인했나요"])
        self.assertNotRegex(visible, r"<!--|i\d+-|project/|[0-9a-f]{7,40}|`|Queue Hygiene")
        self.assertTrue(details.strip().startswith("<summary>자세한 내용</summary>"))
        self.assertTrue(details.strip().endswith("</details>"))
        self.assertRegex(details.partition("## Queue Hygiene")[2].partition("\n## ")[0],
                         r"(?m)^- \[ \] .*에이전트가 알아야 할 동작이 바뀌었으면 .*`prompts/agentdesk-runtime-guide\.md`.*같은 PR에서 갱신했는가")

    def assertPublishedGreen(self, run: WorkflowSimulation) -> None:
        verdicts = run.verdicts()
        for context in REQUIRED_CONTEXTS:
            with self.subTest(context=context):
                self.assertIn(context, verdicts, f"{context} has no judge verdict")
                self.assertTrue(verdicts[context][0], verdicts[context][1])

    def assertRed(self, run: WorkflowSimulation, context: str, message: str) -> None:
        self.assertFalse(run.verdicts()[context][0], message)

    def test_comment_only_skips_heavy_lanes_and_every_required_context_is_green(self) -> None:
        for raw in (HEAVY_RAW, outputs(rust_or_policy=["tests/scenario.yaml", "tests/README.md"],
                                      rust_compile=["tests/scenario.yaml", "tests/README.md"])):
            run = WorkflowSimulation(raw, "true", rust_tests_skip="true", rust_lint_skip="true")
            with self.subTest(filters=raw):
                for job_id in SKIPPED_WHEN_COMMENT_ONLY:
                    self.assertEqual(run.results[job_id], "skipped", job_id)
                self.assertEqual(run.results["rust_scope"], "skipped")
                for job_id in KEPT_WHEN_COMMENT_ONLY:
                    self.assertEqual(run.results[job_id], "success", job_id)
                self.assertEqual(run.changes["comment_only"], "true")
                self.assertEqual(run.changes["rust_compile"], "false")
                self.assertEqual(run.changes["rust_or_policy"], "false")
                self.assertPublishedGreen(run)

    def test_rust_comments_skip_rust_tests_but_keep_lint_and_compile(self) -> None:
        for lint_skip in ("false", None, ""):
            run = WorkflowSimulation(HEAVY_RAW, "true", rust_tests_skip="true", rust_lint_skip=lint_skip)
            with self.subTest(rust_lint_skip=lint_skip):
                self.assertEqual(run.changes["rust_or_policy"], "true")
                self.assertEqual(run.changes["rust_compile"], "true")
                self.assertEqual(run.results["lint"], "success")
                self.assertEqual((run.results["rust_build"], run.results["rust_tests"]), ("skipped", "skipped"))
                self.assertPublishedGreen(run)

    def test_script_check_raw_files_survive_comment_only_filter_overrides(self) -> None:
        for comment_only in ("true", "false"):
            with self.subTest(comment_only=comment_only):
                run = WorkflowSimulation(HEAVY_RAW, comment_only, rust_tests_skip="true", rust_lint_skip="true")
                self.assertEqual(run.changes["script_check_files"], HEAVY_RAW["script_check_files_files"])
        mega = {**HEAVY_RAW, "script_check_files_count": "2132"}
        self.assertEqual(WorkflowSimulation(mega, "false").changes["script_check_files"], "[]")

    def test_include_reader_runs_the_rust_tests(self) -> None:
        for skip in ("false", None, ""):
            run = WorkflowSimulation(HEAVY_RAW, "true", rust_tests_skip=skip)
            with self.subTest(rust_tests_skip=skip):
                self.assertEqual(run.changes["rust_tests"], HEAVY_RAW["rust_or_policy"])
                for job_id in SKIPPED_WHEN_COMMENT_ONLY:
                    self.assertEqual(run.results[job_id], "success" if job_id in KEPT_FOR_INCLUDED_RUST else "skipped", job_id)
                self.assertPublishedGreen(run)

    def test_gate_false_unset_or_failed_keeps_the_raw_filters(self) -> None:
        # A step that failed after writing skip outputs still reads as the full run.
        for outcome, gate_output in (("success", "false"), ("success", None), ("success", ""), ("failure", "true")):
            run = WorkflowSimulation(HEAVY_RAW, gate_output, rust_tests_skip="true", rust_lint_skip="true", gate_outcome=outcome)
            with self.subTest(outcome=outcome, gate_output=gate_output):
                self.assertEqual(run.changes["comment_only"], "false")
                for output, raw_filter in OVERRIDDEN.items():
                    self.assertEqual(run.changes[output], HEAVY_RAW[raw_filter], output)
                for job_id in SKIPPED_WHEN_COMMENT_ONLY:
                    self.assertEqual(run.results[job_id], "success", job_id)
                self.assertPublishedGreen(run)

    def test_scope_outcome_does_not_hold_full_workers(self) -> None:
        for outcome in ("success", "failure", "skipped"):
            with self.subTest(scope=outcome):
                run = WorkflowSimulation(HEAVY_RAW, "false", forced={"rust_scope": outcome}, scope_workers="[0]")
                self.assertEqual(run.results["rust_tests"], "success")

    def test_heavy_jobs_still_fail_closed_when_not_comment_only(self) -> None:
        for job_id, contexts in CONTEXTS_OF.items():
            if job_id == "dashboard":
                continue
            with self.subTest(job=job_id):
                run = WorkflowSimulation(HEAVY_RAW, "false", forced={job_id: "skipped"})
                for context in contexts:
                    self.assertRed(run, context, f"{context} passed with {job_id} skipped while its filter is true")
        kept = WorkflowSimulation(HEAVY_RAW, "true", forced={"rust_tests": "skipped"}, rust_tests_skip="false")
        self.assertRed(kept, "Library test sweep (ubuntu-latest)", "Rust tests kept for an include reader passed while skipped")

    def test_every_need_failure_cancel_or_unexpected_skip_fails_ci_required(self) -> None:
        # A job timeout reads as `cancelled`; only a skip its filter allows may pass.
        judge = WorkflowSimulation(HEAVY_RAW, "false").jobs[JUDGE]
        self.assertEqual(judge["name"], JUDGE_NAME)
        self.assertEqual(sorted(set(judge["needs"]) - {"changes"}), sorted(CONTEXTS_OF))
        self.assertEqual(WorkflowSimulation(HEAVY_RAW, "false").gate(), "success")
        for upstream in sorted(CONTEXTS_OF):
            for outcome in ("failure", "skipped", "cancelled"):
                with self.subTest(upstream=upstream, outcome=outcome):
                    run = WorkflowSimulation(HEAVY_RAW, "false", forced={upstream: outcome})
                    verdicts = run.verdicts()
                    self.assertEqual(set(verdicts), set(REQUIRED_CONTEXTS), "a live run skipped a sub-verdict")
                    # dashboard is not selected by HEAVY_RAW, so its skip is the allowed path-filter skip.
                    red = set() if (upstream, outcome) == ("dashboard", "skipped") else CONTEXTS_OF[upstream]
                    if outcome in ("failure", "cancelled") and upstream in run.jobs["rust_tests"]["needs"]:
                        red = red | CONTEXTS_OF["rust_tests"]
                    self.assertEqual({context for context, (ok, _) in verdicts.items() if not ok}, red)
                    self.assertEqual(run.gate(), "failure" if red else "success")

    def test_a_cancelled_run_still_runs_ci_required_and_fails_it(self) -> None:
        for upstream in sorted(CONTEXTS_OF):
            with self.subTest(upstream=upstream):
                run = WorkflowSimulation(HEAVY_RAW, "false", forced={upstream: "cancelled"}, run_cancelled=True)
                self.assertEqual(run.gate(), "failure")

    def test_comment_only_gate_requires_exactly_the_workflow_filters(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        step = next(s for s in jobs["changes"]["steps"] if pinned_action(s.get("uses"), "dorny/paths-filter"))
        self.assertEqual(gate.REQUIRED_FILTERS, set(yaml.safe_load(step["with"]["filters"])))

    def test_relay_authority_mutations_skips_unrelated_prs_and_fails_closed(self) -> None:
        unrelated = {**HEAVY_RAW, "relay_authority_mutation_sources": "false"}
        run = WorkflowSimulation(unrelated, "false", wiring_changed="false")
        self.assertEqual(run.changes["relay_authority_mutations"], "false")
        self.assertEqual(run.results["relay_authority_mutations"], "skipped")
        self.assertPublishedGreen(run)
        for filters, wiring in (
            (HEAVY_RAW, "false"),
            (unrelated, "true"),
            (unrelated, ""),
            ({**HEAVY_RAW, "relay_authority_mutation_sources": ""}, "false"),
        ):
            with self.subTest(sources=filters["relay_authority_mutation_sources"], wiring=wiring):
                active = WorkflowSimulation(filters, "false", wiring_changed=wiring)
                self.assertEqual(active.changes["relay_authority_mutations"], "true")
                self.assertEqual(active.results["relay_authority_mutations"], "success")
                self.assertPublishedGreen(active)


if __name__ == "__main__":
    unittest.main()
