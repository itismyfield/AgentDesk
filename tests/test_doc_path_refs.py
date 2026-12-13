"""Unit tests for scripts/check_doc_path_refs.py."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "check_doc_path_refs.py"

_SPEC = importlib.util.spec_from_file_location("check_doc_path_refs", SCRIPT_PATH)
CHECKER = importlib.util.module_from_spec(_SPEC)
assert _SPEC.loader is not None
sys.modules[_SPEC.name] = CHECKER
_SPEC.loader.exec_module(CHECKER)

TREE = {
    "src/services/turn_host.rs": "fn configured_turn() {}\n" * 10,
    "src/services/discord/turn_bridge/mod.rs": "fn a() {}\n" * 5,
    "docs/guide.md": "# Guide\n",
    "docs/generated/route-inventory.md": "`src/gone.rs`\n",
    "policies/lib/helpers.js": "module.exports = {};\n",
}


class RepoCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self._initialized = False
        for rel, body in TREE.items():
            self.write(rel, body)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, rel: str, body: str) -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(body).lstrip("\n"), encoding="utf-8")

    def findings(self, doc_body: str, doc: str = "docs/page.md") -> list[str]:
        self.write(doc, doc_body)
        if not self._initialized:
            subprocess.run(["git", "init", "-q", str(self.root)], check=True)
            self._initialized = True
        subprocess.run(["git", "-C", str(self.root), "add", "-A"], check=True)
        return [f.render() for f in CHECKER.scan_repo(self.root)]


class PathExistenceTest(RepoCase):
    def test_missing_anchored_path_is_reported(self) -> None:
        found = self.findings("See `src/services/kanban.rs` and `src/services/turn_host.rs`.\n")
        self.assertEqual(len(found), 1)
        self.assertIn("src/services/kanban.rs -> path missing", found[0])

    def test_extensionless_token_outside_code_is_prose(self) -> None:
        with mock.patch.object(subprocess, "run", wraps=subprocess.run) as run:
            self.assertEqual(self.findings("Route via the dashboard/API layer.\n"), [])
            found = self.findings("Lives under `src/nowhere/`.\n")
        commands = [call.args[0] for call in run.call_args_list
                    if call.args[0][0] == "git" and str(self.root) in call.args[0]]
        self.assertEqual(sum("init" in command for command in commands), 1)
        self.assertEqual(sum("add" in command for command in commands), 2)
        self.assertIn("src/nowhere -> path missing", found[0])

    def test_glob_needs_its_literal_directory(self) -> None:
        self.assertEqual(self.findings("All of `policies/lib/*.js`.\n"), [])
        found = self.findings("All of `src/integration_tests/postgres_only/*`.\n")
        self.assertIn("directory missing", found[0])

    def test_partial_rust_path_matches_by_suffix(self) -> None:
        files = [
            "src/services/discord/turn_bridge/mod.rs",
            "src/other_turn_bridge/mod.rs",
            "crates/turn_bridge/mod.rs",
        ]
        index = CHECKER.RepoIndex(files, self.root)
        self.assertEqual(sum(map(len, index.by_basename.values())), len(files))
        self.assertEqual(index.resolve("docs/page.md", "turn_bridge/mod.rs"), [files[0], files[2]])
        body = "<!-- doc-path-refs: removed `turn_bridge/mod.rs/` ./turn_bridge/mod.rs bridge/mod.rs -->"
        self.assertEqual(
            CHECKER.scan_doc("docs/page.md", body, index),
            [CHECKER.Finding("docs/page.md", 1, "turn_bridge/mod.rs", "declared removed/proposed but exists")],
        )
        self.assertEqual(self.findings("Edit `turn_bridge/mod.rs` only.\n"), [])
        found = self.findings("Edit `dod.rs` only.\n")
        self.assertIn("dod.rs -> no tracked .rs file ends with this", found[0])

    def test_generated_docs_are_out_of_scope(self) -> None:
        self.assertEqual(self.findings("Nothing here.\n"), [])

    def test_checkout_local_output_may_be_named_but_not_linked(self) -> None:
        self.assertEqual(self.findings("Build `docs/generated/module-inventory.md` first.\n"), [])
        found = self.findings("[inventory](generated/module-inventory.md)\n")
        self.assertIn("link target missing", found[0])


    def test_checkout_local_statechart_index_may_be_named_but_not_linked(self) -> None:
        self.assertEqual(self.findings("Build `docs/statecharts/index.generated.md` first."), [])
        found = self.findings("[index](statecharts/index.generated.md)")
        self.assertIn("link target missing", found[0])


class LineRefTest(RepoCase):
    def test_line_past_eof_is_reported(self) -> None:
        found = self.findings("`src/services/turn_host.rs:10` and `src/services/turn_host.rs:11`.\n")
        self.assertEqual(len(found), 1)
        self.assertIn("turn_host.rs:11 -> line past EOF (10 lines)", found[0])

    def test_range_end_and_continuation_refs_are_checked(self) -> None:
        found = self.findings("`src/services/turn_host.rs:9-12`; `turn_host.rs:2`, `:40`.\n")
        self.assertEqual(len(found), 2)
        self.assertIn(":9-12 -> line past EOF", found[0])
        self.assertIn("`:40` -> line past EOF", found[1])

    def test_missing_file_line_ref_is_reported(self) -> None:
        found = self.findings("`dispatches/outbox.rs:334`\n")
        self.assertIn("dispatches/outbox.rs:334 -> file missing", found[0])

    def test_plain_prose_lines_skip_path_regex_search(self) -> None:
        calls: dict[str, int] = {}

        class Counted:
            def __init__(self, name: str, pattern: re.Pattern) -> None:
                self.name, self.pattern = name, pattern

            def finditer(self, line: str):
                calls[self.name] = calls.get(self.name, 0) + 1
                return self.pattern.finditer(line)

        names = ("LINE_REF_RE", "ANCHORED_RE", "RUST_PARTIAL_RE")
        with contextlib.ExitStack() as stack:
            for name in names:
                stack.enter_context(mock.patch.object(CHECKER, name, Counted(name, getattr(CHECKER, name))))
            found = self.findings(
                "Plain prose with no references at all.\n"
                "Another plain prose line.\n"
                "See src/services/turn_host.rs#L3 for the hook.\n"
                "Range `src/services/turn_host.rs:2` and `:30` continue.\n"
                "Directory `src/services/discord/` holds the bridge.\n"
                "Partial `turn_host.rs` and `missing_mod.rs`.\n"
            )
        self.assertEqual(calls, {"LINE_REF_RE": 2, "ANCHORED_RE": 3, "RUST_PARTIAL_RE": 3})
        self.assertEqual(
            found,
            [
                "docs/page.md:4: src/services/turn_host.rs:2 … `:30` -> line past EOF (10 lines)",
                "docs/page.md:6: missing_mod.rs -> no tracked .rs file ends with this",
            ],
        )


class LinkTest(RepoCase):
    def test_relative_link_resolves_from_the_doc(self) -> None:
        self.assertEqual(self.findings("[guide](guide.md) [top](../docs/guide.md#x)\n"), [])
        found = self.findings("[gone](../docs/docs/guide.md)\n")
        self.assertIn("link target missing", found[0])

    def test_statechart_fragment_links_resolve_from_rendered_readme(self) -> None:
        self.write("docs/statecharts/area/report.md", "# Report\n")
        body = "key: entry\n| Area | sha | rules | [report](area/report.md) |\n"
        self.assertEqual(self.findings(body, "docs/statecharts/index.d/entry.md"), [])

    def test_fragment_directory_shadow_does_not_hide_missing_readme_link(self) -> None:
        self.write("docs/statecharts/index.d/area/report.md", "# Wrong base\n")
        body = "key: entry\n| Area | sha | rules | [report](area/report.md) |\n"
        found = self.findings(body, "docs/statecharts/index.d/entry.md")
        self.assertEqual(len(found), 1)
        self.assertIn("index.d/entry.md:2: area/report.md -> link target missing", found[0])


class MarkerTest(RepoCase):
    def test_inline_markers_accept_absent_paths(self) -> None:
        body = (
            "`src/kanban.rs` (removed) was split; `src/x.rs`(삭제됨);\n"
            "`src/new.rs` (proposed, not created) and `src/y.rs` (missing).\n"
        )
        self.assertEqual(self.findings(body), [])

    def test_doc_level_declaration_covers_partial_mentions(self) -> None:
        body = """
        <!-- doc-path-refs: removed src/services/relay/cohort.rs scripts/old.py -->
        `cohort.rs`, `relay/cohort.rs:105`, and `scripts/old.py:9` are history.
        """
        self.assertEqual(self.findings(body), [])

    def test_declaring_an_existing_path_is_an_error(self) -> None:
        found = self.findings("<!-- doc-path-refs: proposed src/services/turn_host.rs -->\n")
        self.assertIn("declared removed/proposed but exists", found[0])

    def test_external_prefix_is_skipped(self) -> None:
        body = """
        <!-- doc-path-refs: external packages/opencode/ -->
        See `packages/opencode/src/session/prompt.ts:1677-1704`.
        """
        self.assertEqual(self.findings(body), [])

    def test_deprecated_doc_checks_links_only(self) -> None:
        body = """
        ---
        deprecated: true
        ---
        Planned `src/db/schema.rs` and [missing](nope.md).
        """
        found = self.findings(body)
        self.assertEqual(len(found), 1)
        self.assertIn("nope.md -> link target missing", found[0])


class ZeroTestCommandTest(RepoCase):
    def test_bin_agentdesk_test_command_is_reported(self) -> None:
        body = """
        Run `cargo test --bin agentdesk high_risk_recovery::` first.
        ```bash
        cargo test --bin=agentdesk multinode_regression:: -- --test-threads=1
        cargo nextest run --bin agentdesk foo
        ```
        """
        found = self.findings(body)
        self.assertEqual(len(found), 3)
        self.assertTrue(all("runs 0 tests" in f for f in found))

    def test_lib_and_other_commands_pass(self) -> None:
        body = """
        `cargo test --lib high_risk_recovery::` and `cargo build --bin agentdesk`.
        `cargo test --lib x` builds the agentdesk binary with `--bin agentdesk` elsewhere.
        """
        self.assertEqual(self.findings(body), [])


class BaselineTest(RepoCase):
    def run_main(self, *args: str) -> tuple[int, str]:
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            code = CHECKER.main(["--root", str(self.root), *args])
        return code, err.getvalue()

    @mock.patch.object(CHECKER, "BASELINE_MAX_ENTRIES", 10)
    def test_baseline_tolerates_listed_pairs_only(self) -> None:
        self.findings("`src/a.rs`\n`src/b.rs`\n")
        code, err = self.run_main()
        self.assertEqual(code, 1)
        self.assertIn("2 broken doc path reference(s)", err)
        self.write("scripts/doc_path_refs_baseline.txt", "# c\ndocs/page.md\tsrc/a.rs\n")
        code, err = self.run_main()
        self.assertEqual(code, 1)
        self.assertIn("src/b.rs", err)
        self.assertNotIn("src/a.rs", err)

    @mock.patch.object(CHECKER, "BASELINE_MAX_ENTRIES", 10)
    def test_zero_test_command_cannot_be_baselined(self) -> None:
        self.findings("`cargo test --bin agentdesk foo::`\n")
        self.assertEqual(self.run_main("--write-baseline")[0], 0)
        self.assertEqual(self.run_main()[0], 1)
        self.write("scripts/doc_path_refs_baseline.txt", "docs/page.md\tcargo test --bin agentdesk\n")
        code, err = self.run_main()
        self.assertEqual(code, 1)
        self.assertIn("runs 0 tests", err)

    @mock.patch.object(CHECKER, "BASELINE_MAX_ENTRIES", 10)
    def test_write_baseline_then_pass(self) -> None:
        self.findings("`src/a.rs`\n")
        self.assertEqual(self.run_main("--write-baseline")[0], 0)
        self.assertEqual(self.run_main()[0], 0)

    def test_baseline_cannot_grow_past_ceiling(self) -> None:
        self.findings("`src/a.rs`\n")
        self.write("scripts/doc_path_refs_baseline.txt", "docs/page.md\tsrc/a.rs\n")
        code, err = self.run_main()
        self.assertEqual(code, 1)
        self.assertIn("only shrinks", err)

    def test_write_baseline_refuses_entries_past_ceiling(self) -> None:
        self.findings("`src/a.rs`\n")
        code, err = self.run_main("--write-baseline")
        self.assertEqual(code, 1)
        self.assertIn("only shrinks", err)
        self.assertFalse((self.root / "scripts/doc_path_refs_baseline.txt").exists())

    def test_repo_baseline_is_within_ceiling(self) -> None:
        entries = CHECKER.load_baseline(REPO_ROOT / CHECKER.BASELINE_REL)
        self.assertLessEqual(len(entries), CHECKER.BASELINE_MAX_ENTRIES)


class LaunchLogExampleTest(unittest.TestCase):
    def test_s2_launch_log_uses_a_thread_id_placeholder(self) -> None:
        text = (REPO_ROOT / "docs/design/i8118/s2-prep.md").read_text(encoding="utf-8")
        launch = next(line for line in text.splitlines() if "launch provider=claude tmux=" in line)

        self.assertIn("resumed=false", launch)
        self.assertTrue("-t<thread-id>" in launch, "expected a thread ID placeholder")


if __name__ == "__main__":
    unittest.main()
