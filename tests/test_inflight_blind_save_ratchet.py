"""Self-tests for scripts/check_inflight_blind_save_ratchet.py (#4259 PR-1).

Covers the counting contract: (a) production call count, (b) test-file
exclusion, (c) `#[cfg(test)]` module exclusion (incl. a test block sitting
BEFORE a later production call, mirroring turn_bridge/mod.rs), (d) guarded /
suffixed variants not counted, (e) comment/string exclusion — incl. the
codex r1 cross-line cases: an unbalanced `{` in a multi-line raw string inside
a cfg(test) module must not hide later production calls, and fake calls inside
multi-line raw strings / block comments must not count — plus the FAIL/NOTE/OK
exit branches and the live-repo baseline agreement.
"""

from __future__ import annotations

import importlib.util
import io
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "check_inflight_blind_save_ratchet.py"

_spec = importlib.util.spec_from_file_location("check_inflight_blind_save_ratchet", SCRIPT)
ratchet = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ratchet)


def _write(root: Path, rel: str, body: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")


# A single production file exercising every counting rule. Expected production
# hits are the four lines tagged `// COUNT`.
SAMPLE_RS = """\
// line comment mentioning save_inflight_state(&ignored) must NOT count
/// doc comment mentioning save_inflight_state(&ignored) must NOT count

// the definition itself is not a blind call site
fn save_inflight_state(state: &S) -> Result<(), String> {
    save_inflight_state_in_root(&root, state)
}

fn production() {
    let _ = save_inflight_state(&a);                      // COUNT
    save_inflight_state(&b).expect("save inflight");      // COUNT
    let s = "save_inflight_state(&in_a_string)";          // string, NOT counted
    save_inflight_state_if_identity_unchanged(&g, "who"); // guard variant, NOT counted
    save_inflight_state_if_matches_identity(&g);          // suffix variant, NOT counted
    save_inflight_state(&c); // trailing save_inflight_state(&x) comment  COUNT (once)
}

#[cfg(test)]
mod early_tests {
    fn t() {
        save_inflight_state(&t1).unwrap();  // cfg(test), NOT counted
        save_inflight_state(&t2).unwrap();  // cfg(test), NOT counted
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    fn u() {
        save_inflight_state(&u1).unwrap();  // cfg(all(test, ...)), NOT counted
    }
}

fn after_tests() {
    // a production call AFTER earlier cfg(test) blocks must still count
    let _ = save_inflight_state(&z);                      // COUNT
}
"""


class CountingTests(unittest.TestCase):
    def _count(self, builder) -> tuple[int, list[str]]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            builder(root)
            return ratchet.count_blind_saves(root)

    def test_production_calls_counted_and_variants_comments_strings_defn_excluded(self):
        # (a) production count, (d) variants, (e) comments/strings, definition.
        total, locs = self._count(
            lambda r: _write(r, "src/services/discord/sample.rs", SAMPLE_RS)
        )
        self.assertEqual(total, 4, locs)
        self.assertEqual(len(locs), 4)
        self.assertTrue(all("sample.rs" in loc for loc in locs))

    def test_cfg_test_block_before_production_call_is_excluded_but_call_survives(self):
        # (c) balanced-brace tracking: the early cfg(test) blocks are skipped,
        # yet `after_tests` (past them) is still counted.
        _total, locs = self._count(
            lambda r: _write(r, "src/services/discord/sample.rs", SAMPLE_RS)
        )
        lines = sorted(int(loc.rsplit(":", 1)[1]) for loc in locs)
        # last COUNT (after_tests) is the highest line and must be present.
        self.assertIn(max(lines), lines)
        self.assertEqual(len(lines), 4)

    def test_test_files_excluded_by_name(self):
        # (b) tests.rs / *_tests.rs are never production.
        call = "fn t() { let _ = save_inflight_state(&x); }\n"

        def build(r: Path) -> None:
            _write(r, "src/services/discord/tests.rs", call)
            _write(r, "src/services/discord/widget_tests.rs", call)

        total, locs = self._count(build)
        self.assertEqual(total, 0, locs)

    def test_cfg_gated_test_support_files_excluded(self):
        # (b2) a `*_test_support.rs` mounted under a test or test-support cfg is a test surface.
        call = "fn t() { let _ = save_inflight_state(&x); }\n"

        def build(r: Path) -> None:
            _write(
                r,
                "src/services/discord/engine.rs",
                '#[cfg(any(test, feature = "test-support"))]\n'
                '#[path = "engine/fixture_test_support.rs"]\n'
                "pub(crate) mod fixture;\n"
                "#[cfg(test)]\n"
                "mod plain_test_support;\n",
            )
            _write(r, "src/services/discord/engine/fixture_test_support.rs", call)
            _write(r, "src/services/discord/engine/plain_test_support.rs", call)

        total, locs = self._count(build)
        self.assertEqual(total, 0, locs)

    def test_discord_source_read_once_with_external_cfg_mount(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            production = "src/services/discord/engine.rs"
            unrelated = "src/services/discord/unrelated.rs"
            _write(root, unrelated, "fn unrelated_marker() {}\n")
            _write(root, production, "fn run() {\n    save_inflight_state(&state);\n}\n")
            _write(
                root,
                "src/services/discord/fixture_test_support.rs",
                "fn setup() { save_inflight_state(&fixture); }\n",
            )
            _write(
                root,
                "src/test_helpers.rs",
                '#[cfg(test)]\n#[path = "services/discord/fixture_test_support.rs"]\n'
                "mod fixture;\n",
            )

            with mock.patch.object(
                Path, "read_text", autospec=True, side_effect=Path.read_text
            ) as read, mock.patch.object(
                ratchet, "strip_line", wraps=ratchet.strip_line
            ) as strip:
                result = ratchet.count_blind_saves(root)

            self.assertEqual(result, (1, [f"{production}:2"]))
            paths = [call.args[0] for call in read.call_args_list]
            self.assertEqual(paths.count(root / production), 1)
            self.assertEqual(paths.count(root / unrelated), 1)
            lexed = "\n".join(call.args[0] for call in strip.call_args_list)
            self.assertIn("save_inflight_state(&state)", lexed)
            self.assertNotIn("unrelated_marker", lexed)

    def test_only_files_with_save_literal_are_lexed_from_first_line(self):
        candidate = "src/services/discord/save.rs"
        body = (
            "/*\n"
            "save_inflight_state(&comment);\n"
            "*/\n"
            "fn run() {\n"
            '    let text = r#"\n'
            "save_inflight_state(&string);\n"
            '    "#;\n'
            "    save_inflight_state /* gap */ (&state);\n"
            "}\n"
        )

        def build(root: Path) -> None:
            _write(root, "src/services/discord/other.rs", "fn unrelated() {}\n")
            _write(root, candidate, body)

        with mock.patch.object(ratchet, "strip_line", wraps=ratchet.strip_line) as strip:
            result = self._count(build)

        self.assertEqual([call.args[0] for call in strip.call_args_list], body.splitlines())
        self.assertEqual(result, (1, [f"{candidate}:8"]))

    def test_ungated_test_support_file_still_counted(self):
        # (b3) the support name alone is not enough: an ungated mount stays production.
        call = "fn t() { let _ = save_inflight_state(&x); }\n"

        def build(r: Path) -> None:
            _write(
                r,
                "src/services/discord/engine.rs",
                '#[path = "engine/fixture_test_support.rs"]\n'
                "mod fixture;\n"
                '#[cfg(not(feature = "test-support"))]\n'
                "mod negated_test_support;\n",
            )
            _write(r, "src/services/discord/engine/fixture_test_support.rs", call)
            _write(r, "src/services/discord/engine/negated_test_support.rs", call)

        total, locs = self._count(build)
        self.assertEqual(total, 2, locs)
        self.assertTrue(any("fixture_test_support.rs" in loc for loc in locs))
        self.assertTrue(any("negated_test_support.rs" in loc for loc in locs))

    def test_files_outside_scan_root_are_ignored(self):
        # Scoped to src/services/discord only.
        def build(r: Path) -> None:
            _write(r, "src/other_area/outside.rs", "fn f() { save_inflight_state(&x); }\n")
            _write(r, "src/services/discord/inside.rs", "fn f() { save_inflight_state(&x); }\n")

        total, locs = self._count(build)
        self.assertEqual(total, 1, locs)
        self.assertIn("inside.rs", locs[0])

    def test_unbalanced_brace_in_cfg_test_raw_string_does_not_hide_later_calls(self):
        # codex r1 repro: an unbalanced `{` inside a MULTI-LINE raw string in a
        # cfg(test) module must not poison the brace depth — with a single-line
        # stripper, skip mode outlived the module and hid the production call.
        body = (
            "#[cfg(test)]\n"
            "mod tests {\n"
            '    const TEMPLATE: &str = r#"\n'
            '        { "channel_id": 1,\n'
            '    "#;\n'
            "    fn t() { save_inflight_state(&x).unwrap(); }\n"
            "}\n"
            "\n"
            "fn production() {\n"
            "    let _ = save_inflight_state(&y);\n"
            "}\n"
        )
        total, locs = self._count(
            lambda r: _write(r, "src/services/discord/repro.rs", body)
        )
        self.assertEqual(total, 1, locs)
        self.assertTrue(locs[0].endswith(":10"), locs)

    def test_fake_call_inside_multiline_raw_string_not_counted(self):
        # A `save_inflight_state(` spelled inside a production-side multi-line
        # raw string is prose, not a call site.
        body = (
            "fn production() {\n"
            '    let doc: &str = r#"\n'
            "        example: save_inflight_state(&x) must NOT count\n"
            '    "#;\n'
            "    let _ = save_inflight_state(&y);\n"
            "}\n"
        )
        total, locs = self._count(
            lambda r: _write(r, "src/services/discord/raw.rs", body)
        )
        self.assertEqual(total, 1, locs)
        self.assertTrue(locs[0].endswith(":5"), locs)

    def test_fake_call_inside_block_comment_not_counted(self):
        # Multi-line /* … */ comments are stripped cross-line too.
        body = (
            "/*\n"
            " * save_inflight_state(&x) in a block comment must NOT count\n"
            " */\n"
            "fn production() {\n"
            "    let _ = save_inflight_state(&y);\n"
            "}\n"
        )
        total, locs = self._count(
            lambda r: _write(r, "src/services/discord/blockc.rs", body)
        )
        self.assertEqual(total, 1, locs)
        self.assertTrue(locs[0].endswith(":5"), locs)

    def test_interleaved_comment_before_paren_still_counted(self):
        # codex r2: `save_inflight_state /* blind */ (&s)` — the stripper blanks
        # the comment to spaces, so the call regex must tolerate whitespace
        # before `(`. Suffixed variants must still be rejected.
        body = (
            "fn production() {\n"
            "    let _ = save_inflight_state /* blind */ (&state);\n"
            "    save_inflight_state_if_identity_unchanged /* g */ (&s, \"c\");\n"
            "}\n"
        )
        total, locs = self._count(
            lambda r: _write(r, "src/services/discord/interleaved.rs", body)
        )
        self.assertEqual(total, 1, locs)
        self.assertTrue(locs[0].endswith(":2"), locs)

    def test_guard_variant_only_file_counts_zero(self):
        # (d) a file with only the guarded/suffixed variants -> 0.
        body = (
            "fn f() {\n"
            "    save_inflight_state_if_identity_unchanged(&s, \"c\");\n"
            "    save_inflight_state_in_root(&root, &s);\n"
            "    save_inflight_state_if_matches_identity(&s);\n"
            "}\n"
        )
        total, _ = self._count(
            lambda r: _write(r, "src/services/discord/guarded.rs", body)
        )
        self.assertEqual(total, 0)


class ExitBranchTests(unittest.TestCase):
    """FAIL/NOTE/OK branches, isolated from the real tree via mocking."""

    def _run_main(self, current: int, baseline: int) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(ratchet, "BASELINE", baseline), mock.patch.object(
            ratchet, "count_blind_saves", return_value=(current, ["a.rs:1"] * current)
        ), redirect_stdout(out), redirect_stderr(err):
            code = ratchet.main()
        return code, out.getvalue(), err.getvalue()

    def test_over_baseline_fails(self):
        code, _out, err = self._run_main(current=30, baseline=29)
        self.assertEqual(code, 1)
        self.assertIn("FAIL", err)

    def test_below_baseline_notes_and_passes(self):
        code, out, _err = self._run_main(current=28, baseline=29)
        self.assertEqual(code, 0)
        self.assertIn("NOTE", out)
        self.assertIn("Lower BASELINE to 28", out)

    def test_at_baseline_ok(self):
        code, out, _err = self._run_main(current=29, baseline=29)
        self.assertEqual(code, 0)
        self.assertIn("OK", out)


class LiveRepoBaselineTests(unittest.TestCase):
    def test_live_repo_matches_baseline(self):
        # (a) The real src/services/discord tree matches the frozen BASELINE.
        result = subprocess.run(
            [sys.executable, str(SCRIPT)],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"OK: {ratchet.BASELINE}", result.stdout)


if __name__ == "__main__":
    unittest.main()
