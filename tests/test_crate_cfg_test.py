from argparse import Namespace
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import call, patch

from scripts import check_crate_cfg_test as gate
from scripts.rust_lex import COMMENT, blank_segments


SCRIPT = Path(gate.__file__).resolve()
ATTACH_LIST = "scripts/crate_split/cfg_test_attach.tsv"
ATTACH_PATH = "crates/local/src/lib.rs"
ATTACH_ITEM = "#[cfg(test)]\nfn probe() -> u8 { 1 }"
ATTACH_ROW = f"{ATTACH_PATH}\tfn\tprobe\t{sha256(ATTACH_ITEM.encode()).hexdigest()}\n"


class CrateCfgTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.write("Cargo.toml", '[workspace]\nmembers = ["crates/runtime", "crates/local"]\n'
                   '[package]\nname = "agentdesk"\n')
        self.write("crates/runtime/Cargo.toml", '[package]\nname = "runtime"\n'
                   '[lib]\npath = "../../src/dep.rs"\n')
        self.write("crates/local/Cargo.toml", '[package]\nname = "local"\n')
        self.write("crates/local/src/lib.rs", "")
        self.write("src/lib.rs", "mod root_only;")
        self.write("src/root_only.rs", "#[cfg(test)] pub fn root_probe() {}")
        self.write("src/dep.rs", "")

    def write(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def commit_base(self):
        gate.git(self.root, "init", "-q")
        gate.git(self.root, "add", ".")
        gate.git(self.root, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com",
                 "-c", "commit.gpgSign=false", "-c", "core.hooksPath=/dev/null",
                 "commit", "-qm", "fixture base")

    def snapshot(self):
        rows = sorted(gate.scan(self.root))
        self.write(gate.BASELINE, "".join(f"{key}\n" for key in rows))

    def run_gate(self, base="HEAD", *options):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--base-ref", base, *options],
            cwd=self.root, text=True, capture_output=True, check=False,
        )

    def test_production_cfg_ratchet_tracks_behavior_not_locations(self):
        path = "src/root_only.rs"
        old = """fn store() {
    #[cfg(not(any(test, feature = "test-support")))]
    return Err("missing");
    #[cfg(any(test, feature = "test-support"))] memory();
}
"""
        change = old.replace('"missing"', '"unavailable"')
        paired = """#[cfg(test)] pub fn get() -> u8 { 1 }
#[cfg(not(test))] pub(crate) fn get() -> u8 { 1 }
"""
        self.write(path, old)
        self.snapshot()
        args = ("HEAD", "--production")
        snapshot = self.run_gate(*args, "--snapshot")
        self.assertEqual(snapshot.returncode, 0, snapshot.stderr)
        baseline = "scripts/production_cfg_baseline.json"
        self.assertEqual(json.loads(snapshot.stdout)[path][0]["kind"], "behavior")
        self.write(baseline, snapshot.stdout)
        self.commit_base()
        self.write(path, old + change.replace("fn store", "fn claim"))
        self.assertEqual(self.run_gate().returncode, 0)
        result = self.run_gate(*args)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"PRODUCTION_CFG_NEW {path}:7 claim", result.stdout)
        variants = (
            ("\n// heading\n" + old.replace("return Err", "return /* note */ Err"), 0),
            (old.replace('test, feature = "test-support"', 'feature = "test-support",\n test,')
                .replace(")))]", "),),)]"), 0),
            (old + paired, 0),
            (old + paired.replace("u8 { 1 }", "u8 { 2 }", 1), 1),
            (old + '// #[cfg(not(test))]\nconst X: &str = r#"#[cfg(not(test))]"#;', 0),
            (old + "const X: &str = stringify!(#[cfg(not(test))] fn fake() {});", 0),
            (old + "#[cfg(test)] mod tests { #[cfg(not(test))] fn inert() {} }", 0),
            (old + "#[cfg(all(test, unix))] fn unused() { #[cfg(not(test))] return; }", 0),
            ("mod tests { #![cfg(test)] } " + old + change.replace("store", "claim"), 1),
            (old + '#[path="a.rs"] #[cfg(test)] mod api; #[path="b.rs"] #[cfg(not(test))] pub mod api;', 1),
            (old + "fn f() { #[cfg(not(test))] { invoke(); } }", 1),
            (old + "fn f() { let v = (#[cfg(not(test))] 1, 2); }", 1),
            (old + "fn f() { match pool { #[cfg(not(test))] None => error(), _ => {} } }", 1),
            (old + "fn f() { if cfg!(not(test)) { invoke(); } }", 1),
            (old + "#[cfg(not(test))] fn f() { 1 }", 1),
            (change, 1),
            (old.replace("return Err", 'return Err("missing");\n    #[cfg(not(any(test, feature="test-support")))] return Err'), 1),
        )
        for source, expected in variants:
            with self.subTest(source=source):
                self.write(path, source)
                result = self.run_gate(*args)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                self.assertIn("behavior=" + str(1 if not expected or source == change else 2), result.stdout)
                if source == old + paired:
                    self.assertIn("visibility=1", result.stdout)
        self.write(path, change)
        self.write(baseline, self.run_gate(*args, "--snapshot").stdout)
        result = self.run_gate(*args)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("PRODUCTION_CFG_BASELINE_FAIL", result.stdout)
        self.assertIn(f"{path}:2", result.stdout)
        self.write(baseline, snapshot.stdout)
        self.write(path, "")
        self.assertEqual(self.run_gate(*args, "--prune").returncode, 0)
        self.assertEqual(json.loads((self.root / baseline).read_text()), {})
        self.write(ATTACH_PATH, "#[cfg(not(test))] fn new_branch() {}")
        result = self.run_gate(*args)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"{ATTACH_PATH}:1", result.stdout)

    def test_production_cfg_accepts_only_the_pinned_initial_coverage_update(self):
        path = "src/root_only.rs"
        old_source = "#[cfg(not(test))] fn existing() {}"
        new_source = old_source + "\nfn switch() { if cfg!(test) { probe(); } }"
        args = Namespace(snapshot=False, list=False, base_ref="HEAD", prune=False)
        self.write(path, old_source)
        old = self.run_gate("HEAD", "--production", "--snapshot").stdout
        self.write(gate.PRODUCTION_BASELINE, old)
        self.commit_base()
        self.write(path, new_source)
        new = self.run_gate("HEAD", "--production", "--snapshot").stdout
        self.write(gate.PRODUCTION_BASELINE, new)
        self.assertNotEqual(old, new)

        def result(expected_previous, expected_current):
            with patch.object(gate, "PREVIOUS_PRODUCTION_SHA256", sha256(expected_previous.encode()).hexdigest()):
                with patch.object(gate, "INITIAL_PRODUCTION_SHA256", sha256(expected_current.encode()).hexdigest()):
                    output = StringIO()
                    with redirect_stdout(output):
                        status = gate.production_gate(self.root, args)
                    return status, output.getvalue()

        status, output = result(old, new)
        self.assertEqual(status, 0, output)
        self.assertIn("new=0 growth=0 stale=0", output)
        status, output = result("{}\n", new)
        self.assertEqual(status, 1, output)
        self.assertIn("PRODUCTION_CFG_BASELINE_FAIL", output)

        self.write(path, new_source + "\n#[cfg(not(test))] fn unrelated() {}")
        self.write(gate.PRODUCTION_BASELINE, self.run_gate("HEAD", "--production", "--snapshot").stdout)
        status, output = result(old, new)
        self.assertEqual(status, 1, output)
        self.assertIn("PRODUCTION_CFG_NEW", output)

    def test_both_checks_share_one_walk_and_either_violation_fails(self):
        self.write(gate.BASELINE, "")
        self.write(gate.PRODUCTION_BASELINE, "{\n\n}\n")
        self.commit_base()
        for path, source, expected in (
            (ATTACH_PATH, "", None),
            (ATTACH_PATH, "#[cfg(test)] fn probe() {}", f"CFG_TEST_IN_CRATE {ATTACH_PATH}:1"),
            ("src/root_only.rs", "#[cfg(not(test))] fn live() {}", "PRODUCTION_CFG_NEW src/root_only.rs:1"),
        ):
            with self.subTest(path=path, source=source):
                self.write(path, source)
                argv = ["gate", "--root", str(self.root), "--base-ref", "HEAD", "--both"]
                with patch.object(sys, "argv", argv), redirect_stdout(StringIO()) as output, patch.object(
                    gate, "crate_sources", wraps=gate.crate_sources
                ) as walks:
                    self.assertEqual(gate.main(), int(expected is not None), output.getvalue())
                walks.assert_called_once()
                self.assertIn(expected or "PRODUCTION_CFG_SUMMARY", output.getvalue())
            self.write(path, "")

    def test_production_cfg_requires_the_same_platform_assignment(self):
        for predicate, expected in (
            ('all(not(test), not(feature = "test-support"))', 1),
            ('all(unix, not(any(test, feature = "test-support")))', 1),
            ('not(feature = "test-support")', 1),
            ('all(unix, not(unix), not(test))', 0),
            ('any(unix, all(unix, not(test)))', 0),
            ('any(all(test, not(feature = "test-support")), not(all(test, feature = "test-support")))', 1),
        ):
            with self.subTest(predicate=predicate):
                source = f"#[cfg({predicate})] fn production() {{ invoke(); }}"
                findings = list(gate.production_sites(source))
                self.assertEqual(len(findings), expected, findings)
                if expected:
                    self.assertEqual(findings[0][0][0], "production")
                    self.assertEqual(findings[0][0][2], "behavior")

    def test_production_cfg_macro_finds_both_directions_of_the_switch(self):
        for predicate in (
            "cfg!(test)",
            'cfg!(any(test, feature = "test-support"))',
            '!cfg!(any(test, feature = "test-support"))',
            "cfg!(not(all(unix, test)))",
            "cfg! { test, }",
        ):
            with self.subTest(predicate=predicate):
                source = f"fn f() {{ if {predicate} {{ first(); }} else {{ second(); }} }}"
                findings = list(gate.production_sites(source))
                self.assertEqual(len(findings), 1, findings)
                self.assertEqual(findings[0][0][2], "behavior")
                self.assertIn("second", findings[0][0][1])
        for source in (
            "fn f() { if cfg!(unix) { first(); } }",
            "fn f() { if cfg!(all(test, not(test))) { first(); } }",
            "fn f() { stringify!(if cfg!(test) { first(); }); }",
            '#[cfg(feature = "test-support")] fn f() { if cfg!(test) { first(); } }',
        ):
            with self.subTest(source=source):
                self.assertEqual(list(gate.production_sites(source)), [])

    def test_switches_statements_fields_and_items_in_dependency_owned_files(self):
        self.write("src/dep.rs", """
mod a {
    #[path = "routed.rs"]
    pub(in crate) mod selected;
}
""")
        self.write("src/a/routed.rs", """#[cfg(not(test))]
fn production() { if cfg! { test, } {} }
#[cfg(test)]
#[inline]
pub(crate) fn probe() {}
#[cfg(test)] pub use crate::Thing;
fn f() {
    #[cfg ( /* cfg note */ test )] probe();
    let value = (#[cfg(test)] 1, 2);
}
struct Data {
    #[cfg(test)] field: usize,
}
""")
        self.write("crates/local/src/lib.rs", "#[cfg(all(test, unix))] fn test_hook() {}")
        found = {(site.path, site.line, site.kind) for site in gate.scan(self.root).values()}
        self.assertEqual(found, {
            ("crates/local/src/lib.rs", 1, "cfg-test-item"),
            ("src/a/routed.rs", 1, "cfg-not-test"),
            ("src/a/routed.rs", 2, "cfg-bang-test"),
            ("src/a/routed.rs", 3, "cfg-test-item"),
            ("src/a/routed.rs", 6, "cfg-test-item"),
            ("src/a/routed.rs", 8, "cfg-test-statement"),
            ("src/a/routed.rs", 9, "cfg-test-statement"),
            ("src/a/routed.rs", 12, "cfg-test-statement"),
        })

    def test_excluded_test_modules_feature_gates_comments_and_literals_pass(self):
        self.write("src/dep.rs", '''mod local_tests;
#[cfg(test)]
#[path = "private_suite.rs"]
mod external;
#[cfg(any(test, feature = "test-support"))] fn feature_hook() {}
#[cfg(all(unix, any(feature = "test-support", test)))] fn unix_hook() {}
#[cfg(test)]
mod inline {
    mod helper;
    #[cfg(not(test))] mod no_runtime {}
    const BODY: &str = r#" { } "#;
}
const TEXT: &str = r#" # [cfg(test)] fn raw() {} cfg!(test) "#;
// #[cfg(test)] fn comment() {}
/* outer /* cfg!(test) */ #[cfg(test)] fn comment() {} */
const TOKENS: &str = stringify! { #[cfg(test)] fn inert() {} };
''')
        for path in ("src/local_tests.rs", "src/private_suite.rs", "src/inline/helper.rs"):
            self.write(path, "#[cfg(test)] fn ignore() { let _ = cfg!(test); }")
        self.write(gate.BASELINE, "")
        self.commit_base()
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("sites=0 new=0 baseline_growth=0", result.stdout)

    def test_dependency_test_fixes_features_and_reuses_predicate_values(self):
        self.write("src/dep.rs", '''#[cfg(any(test, not(feature = "test-support")))] fn missing() {}
#[cfg(all(any(test, feature = "test-support"), not(feature = "test-support")))] fn missing_again() {}
#[cfg(all(any(test, unix), not(unix)))] fn same_target_atom() {}
#[cfg(any(test, feature = "test-support"))] fn linked() {}
#[cfg(all(unix, any(test, feature = "test-support")))] fn linked_on_unix() {}
#[cfg(any(test, all(feature = "foo", not(feature = "bar"))))] fn distinct_features() {}
#[cfg(not(any(test, feature = "test-support")))] fn production_alternative() {}
#[cfg(all(test, feature = "test-support"))] fn opted_in_unit_tests() {}
''')
        found = [(site.line, site.kind) for site in gate.scan(self.root).values()]
        self.assertEqual(found, [(line, "cfg-test-item") for line in (1, 2, 3, 8)])

    def test_dependency_test_does_not_hide_production_modules(self):
        self.write("src/dep.rs", '''#[cfg(any(test, not(feature = "test-support")))]
mod inline {
    #[cfg(test)] fn inline_probe() {}
}
#[cfg(any(test, not(feature = "test-support")))]
mod external;
''')
        self.write("src/external.rs", "#[cfg(test)] fn external_probe() {}\n")
        found = [(site.path, site.line) for site in gate.scan(self.root).values()]
        self.assertEqual(found, [("src/dep.rs", 3), ("src/external.rs", 1)])

    def test_existing_keys_survive_line_drift_and_new_occurrence_fails(self):
        old = "#[cfg(test)]\nfn old() {}\n#[cfg(not(test))] fn regular() {}\n"
        self.write("src/dep.rs", old)
        self.snapshot()
        self.commit_base()
        self.write("src/dep.rs", "\n// moved down\n#[cfg( test )] fn old( ) { useful(); }\n"
                   "#[cfg(not(test))] fn regular() {}\n")
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("baseline=2 sites=2 new=0 baseline_growth=0", result.stdout)
        self.write("src/dep.rs", old + "#[cfg(test)] fn new() {}\n")
        result = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("CFG_TEST_IN_CRATE src/dep.rs:4 cfg-test-item\n", result.stdout)
        self.assertIn("baseline=2 sites=3 new=1 baseline_growth=0", result.stdout)

    def test_repeated_signature_counts_each_occurrence(self):
        call = "fn f() { #[cfg(test)] probe(); }\n"
        self.write("src/dep.rs", call)
        self.snapshot()
        self.commit_base()
        self.write("src/dep.rs", call + call.replace("fn f", "fn g"))
        result = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("CFG_TEST_IN_CRATE src/dep.rs:2 cfg-test-statement\n", result.stdout)

    def test_repeated_sites_after_test_module_count_newlines_once(self):
        class MeasuredSource(str):
            scanned = 0

            def count(self, sub, start=0, end=None):
                if sub == "\n":
                    self.scanned += len(range(*slice(start, end).indices(len(self))))
                return super().count(sub, start, end)

        source = MeasuredSource("""#[cfg(test)]
mod tests {
    #[cfg(test)] fn ignored() {}
}
fn run() {
    #[cfg(
        test
    )
    ]
    probe();
    #[cfg(test)] probe();
}
""")
        self.write("src/dep.rs", source)
        result = self.run_gate("HEAD", "--snapshot")
        self.assertEqual(result.returncode, 0, result.stderr)
        signature = "# [ cfg ( test ) ] probe ( ) ;"
        self.assertEqual([json.loads(row) for row in result.stdout.splitlines()], [
            ["src/dep.rs", "cfg-test-statement", signature, "site", n] for n in (1, 2)
        ])
        sites = gate.file_findings("src/dep.rs", source)
        self.assertEqual([(site.line, site.signature) for site in sites], [(6, signature), (11, signature)])
        self.assertLessEqual(source.scanned, len(source))

    def test_stale_baseline_warns_without_failing(self):
        self.write("src/dep.rs", "#[cfg(test)] fn gone() {}\n")
        self.snapshot()
        self.commit_base()
        baseline = self.root / gate.BASELINE
        original = baseline.read_bytes()
        self.write("src/dep.rs", "")

        result = self.run_gate()

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"CFG_TEST_BASELINE_STALE {original.decode().strip()}\n", result.stdout)
        self.assertEqual(baseline.read_bytes(), original)

    def test_prune_removes_only_stale_rows(self):
        first = "#[cfg(test)] fn alpha() {}\n"
        last = "#[cfg(test)] fn zeta() {}\n"
        self.write("src/dep.rs", first + "#[cfg(test)] fn gone() {}\n" + last)
        self.snapshot()
        baseline = self.root / gate.BASELINE
        first_row, stale_row, last_row = baseline.read_bytes().splitlines(keepends=True)
        first_row = first_row.replace(b"\n", b"\r\n")
        baseline.write_bytes(first_row + stale_row + last_row)
        self.commit_base()
        self.write("src/dep.rs", first + last)

        result = self.run_gate("HEAD", "--prune")

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(baseline.read_bytes(), first_row + last_row)

    def test_removed_probe_requires_cleanup_and_cannot_reuse_its_row(self):
        self.write("src/dep.rs", "fn old() {\n    #[cfg(test)] probe();\n}\n")
        self.snapshot()
        self.commit_base()

        self.write("src/dep.rs", "fn old() {\n\n    #[cfg( test )]\n    probe ( );\n}\n")
        moved = self.run_gate()
        self.assertEqual(moved.returncode, 0, moved.stdout + moved.stderr)

        self.write("src/dep.rs", "fn old() {}\n")
        self.snapshot()
        cleaned = self.run_gate()
        self.assertEqual(cleaned.returncode, 0, cleaned.stdout + cleaned.stderr)
        self.commit_base()

        self.write("src/dep.rs", "fn old() {}\nfn new() { #[cfg(test)] probe(); }\n")
        restored = self.run_gate()
        self.assertEqual(restored.returncode, 1, restored.stdout + restored.stderr)
        self.assertIn("CFG_TEST_IN_CRATE src/dep.rs:2 cfg-test-statement\n", restored.stdout)

        self.snapshot()
        growth = self.run_gate()
        self.assertEqual(growth.returncode, 1, growth.stdout + growth.stderr)
        self.assertIn("CFG_TEST_BASELINE_FAIL added row", growth.stdout)

    def test_retired_claude_screen_unread_veto_stays_removed(self):
        root = SCRIPT.parent.parent
        retired = re.compile(r"\b(?:ScreenUnread|screen_unread)\b")
        for path in (
            "src/services/claude_tui/busy_inject.rs",
            "src/services/claude_tui/host_input/busy.rs",
        ):
            with self.subTest(path=path):
                source = (root / path).read_text(encoding="utf-8")
                (code,) = blank_segments(source, {COMMENT})
                self.assertIsNone(retired.search(code), f"Retired Claude veto in {path}")

    def test_allow_comment_must_be_in_base_as_an_allowance(self):
        ordinary = "#[cfg(test)]\nfn ordinary() {}\n"
        allowed = "#[cfg(test)] // cfg-test-in-crate: allow used by this crate's unit tests\nfn allowed() {}\n"
        self.write("src/dep.rs", ordinary + allowed)
        self.snapshot()
        self.commit_base()
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("baseline=2 sites=2 new=0 baseline_growth=0", result.stdout)
        promoted = ordinary.replace("#[cfg(test)]", "#[cfg(test)] // cfg-test-in-crate: allow unit only")
        self.write("src/dep.rs", promoted + allowed)
        result = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("CFG_TEST_IN_CRATE src/dep.rs:1 cfg-test-item\n", result.stdout)
        self.snapshot()
        result = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("CFG_TEST_BASELINE_FAIL added row", result.stdout)
        self.assertIn("baseline=2 sites=2 new=1 baseline_growth=1", result.stdout)

    def test_allow_marker_only_matches_real_same_line_comment_with_reason(self):
        source = """#[cfg(test)]
// cfg-test-in-crate: allow wrong line
fn next_line() {}
#[cfg(test)] /* cfg-test-in-crate: allow block comment */
fn not_comment() {}
#[cfg(test)] const FAKE: &str = "// cfg-test-in-crate: allow in string";
#[cfg(test)] // cfg-test-in-crate: allow
fn no_reason() {}
/*
// cfg-test-in-crate: allow inside block */ #[cfg(test)] fn after_block() {}
#[cfg(test)] // cfg-test-in-crate: allow private unit helper
fn helper() {}
"""
        gate._requires_test.cache_clear()
        self.addCleanup(gate._requires_test.cache_clear)
        predicate = 'any(test, not(feature = "test-support"))'
        with patch.object(gate, "cfg_requires_test", wraps=gate.cfg_requires_test) as evaluate:
            findings = list(gate.file_findings("src/dep.rs", source))
            for expression in (predicate, f" {predicate}, "):
                self.assertTrue(gate.requires_test(expression))
                self.assertFalse(gate.requires_test(expression, dependency_test=False))
        self.assertEqual(len(findings), 6)
        self.assertEqual([site.line for site in findings if site.allowed], [11])
        self.assertEqual(evaluate.call_args_list, [
            call("test", strict=False, dependency_test=True),
            call(predicate, strict=False, dependency_test=True),
            call(predicate, strict=True, dependency_test=False),
        ])

    def test_initial_baseline_is_pinned_and_duplicate_rows_fail(self):
        self.write("src/dep.rs", "#[cfg(test)] fn existing() {}\n")
        self.commit_base()
        self.snapshot()
        baseline = (self.root / gate.BASELINE).read_text(encoding="utf-8")
        digest = sha256(baseline.encode()).hexdigest()
        with patch.object(gate, "INITIAL_BASELINE_SHA256", digest), redirect_stdout(StringIO()) as output:
            self.assertEqual(gate.check(self.root, gate.scan(self.root), "HEAD"), 0)
            self.write("src/dep.rs", "#[cfg(test)] fn changed() {}\n")
            self.snapshot()
            self.assertEqual(gate.check(self.root, gate.scan(self.root), "HEAD"), 1)
            self.assertIn("CFG_TEST_BASELINE_FAIL initial baseline differs", output.getvalue())
        self.write(gate.BASELINE, baseline * 2)
        result = self.run_gate()
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("baseline rows must be sorted, nonempty, and unique", result.stderr)

    def test_bad_base_or_no_crate_fails_instead_of_reporting_zero(self):
        self.write(gate.BASELINE, "")
        self.commit_base()
        result = self.run_gate("not-a-base")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("CFG_TEST_SCAN_FAIL", result.stderr)
        self.write("Cargo.toml", '[workspace]\nmembers = []\n')
        result = self.run_gate()
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("no library crates found", result.stderr)

    def test_attach_accepts_a_listed_item_with_matching_sha256(self):
        self.snapshot()
        self.write(ATTACH_LIST, ATTACH_ROW)
        self.commit_base()
        self.write(ATTACH_PATH, ATTACH_ITEM + "\n")
        self.commit_base()

        result = self.run_gate("HEAD^1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_baseline_and_attach_share_one_tree_lookup(self):
        self.snapshot()
        self.write(ATTACH_LIST, ATTACH_ROW)
        self.commit_base()
        self.write(ATTACH_PATH, ATTACH_ITEM + "\n")
        found = gate.scan(self.root)

        with patch.object(gate, "git", wraps=gate.git) as git, redirect_stdout(StringIO()):
            self.assertEqual(gate.check(self.root, found, "HEAD"), 0)
        lookups = [entry.args for entry in git.call_args_list if entry.args[1] == "ls-tree"]
        self.assertEqual(len(lookups), 1)
        self.assertEqual(lookups[0][-3:], ("--", gate.BASELINE, ATTACH_LIST))

        added = ATTACH_ROW.replace("\tprobe\t", "\tsecond\t")
        self.write(ATTACH_LIST, ATTACH_ROW + added)
        with redirect_stdout(StringIO()) as output:
            self.assertEqual(gate.check(self.root, found, "HEAD"), 1)
        self.assertIn(f"CFG_TEST_ATTACH_FAIL added row {added}", output.getvalue())

    def test_attach_rejects_a_one_character_change(self):
        self.snapshot()
        self.write(ATTACH_LIST, ATTACH_ROW)
        self.commit_base()

        for item, expected in ((ATTACH_ITEM, 0), (ATTACH_ITEM.replace("1", "2"), 1)):
            with self.subTest(item=item):
                self.write(ATTACH_PATH, item + "\n")
                result = self.run_gate()
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn(f"CFG_TEST_IN_CRATE {ATTACH_PATH}:1 cfg-test-item\n", result.stdout)

    def test_attach_rejects_an_unlisted_item_beside_a_listed_item(self):
        self.snapshot()
        self.write(ATTACH_LIST, ATTACH_ROW)
        self.commit_base()
        self.write(ATTACH_PATH, ATTACH_ITEM + "\n#[cfg(test)] fn other() {}\n")

        result = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"CFG_TEST_IN_CRATE {ATTACH_PATH}:3 cfg-test-item\n", result.stdout)
        self.assertNotIn(f"CFG_TEST_IN_CRATE {ATTACH_PATH}:1 cfg-test-item\n", result.stdout)

    def test_attach_list_can_shrink_but_cannot_gain_rows(self):
        self.snapshot()
        self.write(ATTACH_LIST, ATTACH_ROW)
        self.commit_base()
        other = ATTACH_ROW.replace("\tprobe\t", "\tsecond\t")

        for rows, expected in (("", 0), (ATTACH_ROW + other, 1), (other, 1)):
            with self.subTest(rows=rows):
                self.write(ATTACH_LIST, rows)
                result = self.run_gate()
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)

    def test_attach_rejects_the_same_item_at_an_unlisted_path(self):
        self.snapshot()
        self.write(ATTACH_LIST, ATTACH_ROW)
        self.commit_base()

        with self.subTest(path=ATTACH_PATH):
            self.write(ATTACH_PATH, ATTACH_ITEM + "\n")
            result = self.run_gate()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        moved = "crates/local/src/moved.rs"
        with self.subTest(path=moved):
            self.write(ATTACH_PATH, "mod moved;\n")
            self.write(moved, ATTACH_ITEM + "\n")
            result = self.run_gate()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn(f"CFG_TEST_IN_CRATE {moved}:1 cfg-test-item\n", result.stdout)
