from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from scripts import check_crate_cfg_test as gate


SCRIPT = Path(gate.__file__).resolve()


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
                 "commit", "-qm", "fixture base", "--allow-empty")

    def snapshot(self):
        rows = sorted(gate.scan(self.root))
        self.write(gate.BASELINE, "".join(f"{key}\n" for key in rows))

    def run_gate(self, base="HEAD", root=None):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *(["--base-ref", base] if base else [])],
            cwd=root or self.root, text=True, capture_output=True, check=False,
        )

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

    def test_removed_probe_requires_cleanup_and_cannot_reuse_its_row(self):
        self.write("src/dep.rs", "fn old() {\n    #[cfg(test)] probe();\n}\n")
        self.snapshot()
        self.commit_base()

        self.write("src/dep.rs", "fn old() {\n\n    #[cfg( test )]\n    probe ( );\n}\n")
        moved = self.run_gate()
        self.assertEqual(moved.returncode, 0, moved.stdout + moved.stderr)

        self.write("src/dep.rs", "fn old() {}\n")
        stale = self.run_gate()
        self.assertEqual(stale.returncode, 1, stale.stdout + stale.stderr)
        self.assertIn("CFG_TEST_BASELINE_FAIL stale row", stale.stdout)
        self.assertIn("baseline=1 sites=0 new=0 baseline_growth=0 baseline_stale=1", stale.stdout)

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
        findings = gate.file_findings("src/dep.rs", source)
        self.assertEqual([site.line for site in findings if site.allowed], [11])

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

    def cut(self, head, base=None, *, owned=False, ref="HEAD", dep="mod moved;", base_dep=""):
        """Commit moved.rs in the root crate, then let the dependency crate own it with every site in the baseline."""
        self.write("src/lib.rs", "mod moved;")
        self.write("src/moved.rs", head if base is None else base)
        self.write("src/dep.rs", dep if owned else base_dep)
        self.snapshot()
        self.commit_base()
        self.write("src/dep.rs", dep)
        self.write("src/moved.rs", head)
        self.snapshot()
        return self.run_gate(ref)

    def assert_rejected(self, reason, lines, head, base=None, **options):
        result = self.cut(head, base, **options)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual({row for row in result.stdout.splitlines() if row.startswith("attach_rejected=")},
                         {f"attach_rejected={reason} src/moved.rs:{line}" for line in lines})
        for line in lines:
            self.assertIn(f"CFG_TEST_IN_CRATE src/moved.rs:{line} ", result.stdout)
        self.assertEqual(result.stdout.count("CFG_TEST_BASELINE_FAIL added row"), len(lines))

    def assert_each_rejected(self, reason, sources):
        self.assert_rejected(reason, range(1, len(sources) + 1), "\n".join(sources))

    def test_named_definitions_of_a_newly_owned_file_attach_once(self):
        source = """#[cfg(test)] pub(crate) async fn probe() {}
#[cfg(test)] #[derive(Debug)] struct Seen;
#[cfg(test)] enum Mode { On }
#[cfg(test)] type Alias = u8;
#[cfg(test)] const LIMIT: &str = "}";
#[cfg(test)] static mut COUNT: u8 = 0;
#[cfg(test)] use crate::a::{self, b::C, D as E};
#[cfg(not(unix))] fn probe_elsewhere() { let brace = '{'; }
#[cfg(any(test, feature = "test-support"))] mod inner { #[cfg(test)] fn nested() {} }
"""
        result = self.cut("\n" + source.replace("probe() {}", "probe( ) { moved(); }"), source)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("sites=8 new=0 baseline_growth=0 baseline_stale=0\n", result.stdout)
        self.commit_base()
        self.write("src/moved.rs", source + "#[cfg(test)] fn later() {}\n")
        self.snapshot()
        later = self.run_gate()
        self.assertEqual(later.returncode, 1, later.stdout + later.stderr)
        self.assertIn("attach_rejected=a src/moved.rs:10\n", later.stdout)

    def test_attach_needs_an_explicit_base_ref(self):
        self.cut("#[cfg(test)] fn probe() {}")
        self.commit_base()
        self.assertEqual(self.run_gate("HEAD^1").returncode, 0)
        result = self.run_gate(None)
        row = next(iter(gate.scan(self.root)))
        self.assertEqual((result.returncode, result.stderr), (1, ""))
        self.assertEqual(result.stdout, f"CFG_TEST_BASELINE_FAIL added row {row}\n"
                         "CFG_TEST_IN_CRATE src/moved.rs:1 cfg-test-item\n"
                         "CFG_TEST_IN_CRATE_SUMMARY baseline=1 sites=1 new=1 baseline_growth=1 baseline_stale=0\n")

    def test_attach_rejects_a_file_the_base_crate_owned(self):
        self.assert_rejected("a", [1], "#[cfg(test)] fn probe() {}", "fn probe() {}", owned=True)

    def test_attach_rejects_a_row_outside_dependency_crates(self):
        self.write(gate.BASELINE, "")
        self.commit_base()
        self.write(gate.BASELINE, '["src/root_only.rs", "cfg-test-item", "# [ cfg ( test ) ] pub fn root_probe ( )", "site", 1]\n')
        result = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("attach_rejected=a src/root_only.rs:0\n", result.stdout)
        self.assertIn("CFG_TEST_BASELINE_FAIL stale row", result.stdout)

    def test_attach_rejects_a_site_missing_from_the_base_file(self):
        probe = "#[cfg(test)] fn probe() {}\n"
        for base in ("fn probe() {}", probe.replace("probe", "other"), probe.replace("#[cfg(test)]", "#[cfg(all(test))]")):
            with self.subTest(base=base):
                self.assert_rejected("b", [1], probe, base)
        self.assert_rejected("b", [2], probe * 2, probe)

    def test_attach_rejects_a_renamed_file(self):
        old, moved = self.root / "src/old.rs", self.root / "src/moved.rs"
        for linked in (False, True):
            with self.subTest(linked=linked):
                self.write("src/old.rs", "#[cfg(test)] fn probe() {}\n")
                if linked:
                    moved.symlink_to("old.rs")
                self.write("src/lib.rs", "mod old;")
                self.write("src/dep.rs", "")
                self.write(gate.BASELINE, "")
                self.commit_base()
                old.replace(moved)
                self.write("src/dep.rs", "mod moved;")
                self.snapshot()
                result = self.run_gate()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("attach_rejected=b src/moved.rs:1\n", result.stdout)
                moved.unlink()

    def test_attach_rejects_allowance_rows(self):
        self.assert_rejected("b", [1], "#[cfg(test)] // cfg-test-in-crate: allow unit only\nfn probe() {}\n")

    def test_attach_rejects_items_without_a_listed_kind_or_a_name(self):
        self.assert_each_rejected("c", [f"#[cfg(test)] {item}" for item in (
            "use crate::a::*;", "use crate::{a::b, c::*};", "use crate::Hook as _;", "const _: () = ();",
            "trait Hook {}", "union Bits { a: u8 }", "macro_rules! probe { () => {} }", 'extern "C" fn probe() {}',
        )])
        self.assert_rejected("c", [1], "#![cfg(test)]\nfn probe() {}\n")

    def test_attach_rejects_a_production_definition_of_the_same_name(self):
        pairs = (
            ("fn probe() {}", "#[cfg(not(test))] fn probe() {}"),
            ("use fake::{Clock, Other};", "#[cfg(not(test))] use a::{self, Clock};"),
            ("use fake::real;", "#[cfg(not(test))] use a::real::{self};"),
            ("static SLOT: u8 = 0;", "#[cfg(not(test))] thread_local! { static SLOT: u8 = 0; }"),
            ("fn probe() {}", '#[cfg(not(test))] extern "C" { fn probe(); }'),
            ("fn probe() {}", "cfg_if! { if #[cfg(not(test))] { fn probe() {} } }"),
            ("use fake::Clock;", "#[cfg(not(test))] use real::*;"),
            ("fn r#probe() {}", "#[inline] #[cfg(all(not(test), unix))] pub(crate) const fn probe() {}"),
            ("fn probe() {}", "#[cfg_attr(unix, cfg(not(test)))] fn probe() {}"),
            ("fn probe() {}", '#[cfg(feature = "test-support")] fn probe() {}'),
            ("use fake::Clock;", '} #[cfg(all(not(test), feature = "mock"))] mod m10 { pub use real::*;'),
            ("fn probe() {}", "#[cfg(not(test))] unsafe extern { safe fn other(a: u8); pub static mut probe: u8; }"),
        )
        twin = '#[cfg(any(test, not(feature = "mock")))] '
        result = self.cut("\n".join(f"{twin}mod m{n} {{ #[cfg(test)] {site} {pair} }}" for n, (site, pair) in enumerate(pairs)))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for line, (_, pair) in enumerate(pairs, 1):
            self.assertIn(f"attach_rejected=d src/moved.rs:{line}\n", result.stdout, pair)
        apart = "#[cfg(test)] fn probe() {}\n#[cfg_attr(test, allow(dead_code))] mod a {\n#[cfg(not(test))] fn probe() {} }\n"
        result = self.cut(apart)
        self.assertEqual((result.returncode, result.stdout.count("attach_rejected=")), (1, 1), result.stderr)
        self.assertIn("CFG_TEST_BASELINE_ATTACHED rows=1\n", result.stdout)
        self.assertIn("attach_rejected=e src/moved.rs:3\n", result.stdout)

    def test_attach_rejects_impls_statements_and_switches(self):
        self.assert_each_rejected("e", (
            "#[cfg(test)] impl Drop for Seen {}", "#[cfg(test)] impl Seen {}",
            "impl Seen { #[cfg(test)] fn probe(&self) {} }", "impl Hook for Seen { #[cfg(test)] fn probe() {} }",
            "trait Hook { #[cfg(test)] fn probe() {} }", "fn f() { #[cfg(test)] probe(); }",
            "fn f() { #[cfg(test)] use fake::Clock; }", "fn f() { mod m { #[cfg(test)] fn probe() {} } }",
            "fn f() { let a = (#[cfg(test)] 1, 2); }", "struct Data { #[cfg(test)] field: u8 }",
            "enum Mode { #[cfg(test)] On, Off }", "fn f() { match a { #[cfg(test)] 1 => {}, _ => {} } }",
            "fn f() { if cfg!(test) {} }", "#[cfg(not(test))] fn probe() {}", "#[cfg(not(test))] mod a {}",
            "#[cfg(test)] thread_local! { static SLOT: u8 = 0; }", "wrap! { mod m { #[cfg(test)] fn probe() {} } }",
        ))

    def test_silent_probe_shapes_still_fail_in_an_owned_file(self):
        shapes = ("fn read() { #[cfg(all(test, unix))] io_trace::record_source(file); }\n"
                  "fn judge() { #[cfg(test)] probe(channel); }\n"
                  "#[cfg(test)] fn probe(channel: u64) {}\n"
                  "#[cfg(test)] pub(crate) fn forced_probes(name: &str) -> usize { 0 }\n")
        result = self.cut(shapes, "", owned=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for line in range(1, 5):
            self.assertIn(f"CFG_TEST_IN_CRATE src/moved.rs:{line} ", result.stdout)
            self.assertIn(f"attach_rejected=a src/moved.rs:{line}\n", result.stdout)
        self.assert_rejected("e", [1, 2], shapes)

    def test_attach_needs_a_full_clone_and_a_base_parent(self):
        self.cut("#[cfg(test)] fn probe() {}")
        orphan = self.run_gate("HEAD^1")
        self.assertEqual((orphan.returncode, orphan.stdout), (2, ""), orphan.stderr)
        self.commit_base()
        self.assertEqual(self.run_gate("HEAD^1").returncode, 0)
        for depth, code in ((1, 2), (2, 1)):
            clone = self.root / f"depth{depth}"
            gate.git(self.root, "clone", "-q", f"--depth={depth}", self.root.as_uri(), str(clone))
            result = self.run_gate("HEAD^1", clone)
            self.assertEqual(result.returncode, code, result.stdout + result.stderr)
            self.assertEqual("attach_rejected=base src/moved.rs:1\n" in result.stdout, depth == 2)

    def test_attach_rejects_a_use_beside_a_glob_of_the_same_module(self):
        clock = "#[cfg(test)] use fake::Clock;"
        self.assert_each_rejected("glob", (
            f"mod a {{ use real::*; {clock} }}", f"mod b {{ pub(crate) use real::{{self, inner::*}}; {clock} }}",
            f"mod c {{ #[cfg(unix)] use real::*; {clock} }}"))
        for apart in ("mod inner { use real::*; }", "fn f() { use real::*; }", "#[cfg(test)] mod tests { use real::*; }",
                      "fn f() -> impl Copy + use<> { let a = 2 * 2; }"):
            with self.subTest(apart=apart):
                self.assertEqual(self.cut(f"{clock}\n{apart}\n").returncode, 0)

    def test_attach_rejects_definitions_with_process_wide_attributes(self):
        self.assert_each_rejected("effect", [f"mod m{n} {{ {item} }}" for n, item in enumerate((
            "#[cfg(test)] #[ctor] fn probe() {}", "#[ctor::ctor] #[cfg(test)] fn probe() {}",
            "#[cfg(test)] #[global_allocator] static A: u8 = 0;", "#[unsafe(no_mangle)] #[cfg(test)] fn probe() {}",
            '#[cfg(test)] #[cfg_attr(unix, unsafe(link_section = ".init_array"))] static A: u8 = 0;',
            "#[used] #[cfg(test)] static A: u8 = 0;"))])
        self.assertEqual(self.cut("#[cfg(test)] #[allow(dead_code)] fn ctor() {}\n#[used] static B: u8 = 0;").returncode, 0)

    def test_attach_rejects_a_use_that_can_import_a_trait(self):
        self.write("src/hooks.rs", "pub(crate) unsafe trait r#Hook<T> {}\n")
        self.assert_each_rejected("trait", [f"mod m{n} {{ #[cfg(test)] use {tree}; }}" for n, tree in enumerate((
            "crate::hooks::Hook", "super::{a, hooks::{Hook as H}}", "crate::hooks::Other as Hook"))])
        self.assertEqual(self.cut("#[cfg(test)] use crate::hooks::Hooked;").returncode, 0)

    def test_attach_rejects_a_use_from_another_crate(self):
        self.write("crates/local/Cargo.toml", '[package]\nname = "local"\n[dependencies]\nasync-hook = "1"\n'
                   '[target."cfg(unix)".dev-dependencies]\nplain = "1"\n')
        self.write("src/hooks.rs", "extern crate plain as renamed;\n")
        self.assert_each_rejected("extern", [f"mod m{n} {{ #[cfg(test)] use {tree}; }}" for n, tree in enumerate((
            "async_hook::A", "plain::A", "renamed::A", "std::fmt::Write", "::unlisted::A", "r#plain::{A, B}"))])
        self.assertEqual(self.cut("#[cfg(test)] use crate::plain::{std, Seen};").returncode, 0)

    def test_attach_rejects_while_the_base_crates_are_not_fully_read(self):
        probe = "#[cfg(test)] fn probe() {}"
        self.write("src/other.rs", "")
        for base_dep in ('include!(concat!("moved", ".rs"));', 'include! { "moved.rs" }',
                         'use std::include as inc; inc!("moved.rs");', '#[cfg_attr(unix, path = "moved.rs")] mod other;'):
            with self.subTest(base_dep=base_dep):
                self.assert_rejected("a", [1], probe, base_dep=base_dep)
        self.assertEqual(self.cut(probe, dep='// include\ninclude!("moved.rs");').returncode, 0)

    def test_attach_rejects_any_name_a_production_build_can_define(self):
        probe = "#[cfg(test)] fn probe() {}"
        pair = '#[cfg(all(test, feature = "mock"))] fn probe() {} #[cfg(not(feature = "mock"))] fn NAME() {}'
        branch = ('cfg_if::cfg_if! { if #[cfg(any(test, feature = "test-support"))] {} else { fn NAME() {} } } ' + probe)
        macro = 'extern "C" fn f() { log!(probe); } trait T { fn probe(); } #[cfg(unix)] mod g { use real::*; } thread_local! { static NAME: u8 = 0; } tokio::task_local!(static B: u8;); ' + probe
        sources = [f"mod m{n} {{ {text} }}" for n, text in enumerate((pair, branch, macro))]
        sources.append(f"mod m3 {{ pub use {{self::a::NAME, b::{{C, D as E}}}}; {probe} }}")
        self.assert_each_rejected("d", [text.replace("NAME", "probe") for text in sources])
        self.assertEqual(self.cut("\n".join(sources).replace("NAME", "other")).returncode, 0)

    def test_attach_rejects_a_module_whose_macro_names_are_unknown(self):
        probe, rules = "#[cfg(test)] fn probe() {}", "macro_rules! make { () => { fn probe() {} }; }"
        self.assert_each_rejected("macro", [f"mod m{n} {{ {text} {probe} }}" for n, text in enumerate((
            "#[cfg_attr(test, cfg(any()))] make!();", "crate::make! { p }", "cfg_if! { if #[cfg(unix)] {} else { make!(); } }",
            "extern { make!(); }", "fn f() -> A<{ 1 }> {}"))])
        self.assert_rejected("macro", [1], f"{probe}\nuse fake::thread_local; thread_local! {{ static A: u8 = 0; }}")
        self.assert_rejected("macro", [1], f"{probe}\nmod tokio {{}}")
        self.write("src/rules.rs", "use fake::make as cfg_if;\n")
        self.assert_rejected("macro", [1], probe)
        self.write("src/rules.rs", "fn f() { a as std::B }\n")
        apart = f"{rules} #[cfg(test)] make!(); mod a {{ make!(); }} fn f() {{ make!(); }} const A: u8 = make!();\n{probe}"
        self.assert_rejected("e", [1], apart)

    def test_attach_compares_every_file_of_the_effective_module(self):
        probe, real = "#[cfg(test)] fn probe() {}", "#[cfg(not(test))] fn probe() {}\n"
        moved = 'include!("moved.rs");'
        self.write("src/real.rs", real)
        for base_dep in (real, 'include!("real.rs");\n'):
            with self.subTest(base_dep=base_dep):
                self.assert_rejected("d", [1], probe, dep=base_dep + moved, base_dep=base_dep)
        self.assert_rejected("d", [1], probe, dep="mod moved;\n#[cfg(unix)] mod moved { pub use real::*; }")
        base_dep = "mod real {\n" + real + "}\n"
        self.assertEqual(self.cut(probe, dep=base_dep + moved, base_dep=base_dep).returncode, 0)
        self.write("src/real.rs", "")
        for dep in ("fn f() { " + moved + " }", "const A: u8 = " + moved,
                    'mod moved;\ninclude!(concat!("re", "al.rs"));', 'include! { "real.rs" } mod moved;',
                    '#[cfg_attr(unix, path = "real.rs")] mod moved;'):
            with self.subTest(dep=dep):
                self.assertIn("\nattach_rejected=include src/moved.rs:1\n", self.cut(probe, dep=dep).stdout)

    def test_foreign_parameters_are_not_definitions(self):
        foreign = '#[cfg_attr(test, cfg(any()))] unsafe extern "C" { fn other(probe: u8); }\n#[cfg(test)] fn probe() {}'
        self.assertEqual(self.cut(foreign).returncode, 0)
        self.assert_rejected("d", [2], foreign.replace("other(probe", "probe(other"))
