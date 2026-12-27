from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from audit_maintainability.checks.module_layers import _sccs, analyze
from audit_maintainability.checks.structure_ratchet import compare, measure, renamed_modules


PADDING = "".join(f"fn padding_{i:03d}() {{ let value_{i:03d} = {i}; }}\n" for i in range(100))
CYCLE = {"lib.rs": "mod left; mod right; mod third;", "left.rs": "pub fn left() { crate::right::right(); }\n" + PADDING,
         "right.rs": "pub fn right() { crate::third::third(); }", "third.rs": "pub fn third() { crate::left::left(); }"}
RENAMED = {"lib.rs": "mod renamed; mod right; mod third;", "renamed.rs": CYCLE["left.rs"],
           "right.rs": CYCLE["right.rs"], "third.rs": "pub fn third() { crate::renamed::left(); }"}
EXTRA_EDGE = CYCLE["left.rs"].replace("crate::right::right();", "crate::right::right(); crate::third::third();")


def node(name):
    return f"src/lib.rs::crate::{name}"


def structure(edges, *, routes=()):
    edges = [(node(source), node(target), "path") for source, target in edges]
    nodes = {end for source, target, kind in edges for end in (source, target)}
    graph = {"nodes": nodes, "sccs": _sccs(nodes, edges),
             "edges": [{"source": source, "target": target} for source, target, kind in edges]}
    return measure(graph, {(node(source), node(target)) for source, target in routes}) | {"public": {}, "giants": {}}


class StructureRatchet(unittest.TestCase):
    def assertWarnings(self, base, head, *codes):
        result = compare(base, head)
        self.assertEqual(result["errors"], [])
        self.assertEqual([row["code"] for row in result["warnings"]], list(codes))
        return result["warnings"]

    def test_acyclic_growth_is_not_a_cycle_but_substitution_is(self):
        existing = [("a", "b"), ("b", "a")]
        before = structure(existing)
        self.assertWarnings(before, structure(existing + [("b", "out")]))
        self.assertWarnings(before, structure([("a", "b")]))
        after = structure([("a", "out"), ("out", "a")])
        result = compare(before, after)
        self.assertEqual(result["warnings"], [])
        self.assertEqual([row["code"] for row in result["errors"]], ["new-cyclic-dependency"])
        self.assertIn("a -> src/lib.rs::crate::out", result["errors"][0]["message"])

    def test_an_extra_cyclic_edge_fails_even_when_scc_size_stays_fixed(self):
        edges = [("a", "b"), ("b", "c"), ("c", "a")]
        before = structure(edges)
        result = compare(before, structure(edges + [("a", "c")]))
        self.assertEqual(result["warnings"], [])
        self.assertEqual([row["code"] for row in result["errors"]], ["new-cyclic-dependency"])

    def test_hub_measures_unique_disjoint_directions_and_only_two_hops(self):
        hub = "services::provider"
        pairs = [(hub, "first"), ("first", "second"), ("second", "far"),
                 ("other", "caller")]
        routes = [("caller", hub)]
        old = structure(pairs, routes=routes)
        self.assertEqual(old["hubs"][node(hub)], {"fan-in": 1, "two-hop-in": 2,
                                                "fan-out": 1, "two-hop-out": 2})
        self.assertWarnings(old, structure(pairs + [("far", "further")], routes=routes))
        self.assertWarnings(old, structure(pairs[:-1], routes=routes))
        more = structure(pairs + [("first", "new"), ("extra", "caller")], routes=routes)
        self.assertWarnings(old, more, "hub-neighborhood-growth", "hub-neighborhood-growth")
        shortcut = structure([(hub, "second"), *pairs], routes=routes)
        findings = self.assertWarnings(old, shortcut, "hub-neighborhood-growth")
        self.assertIn("fan-out grew from 1 to 2", findings[0]["message"])
        self.assertIn("two-hop-out grew from 2 to 3", findings[0]["message"])

    def test_facade_and_transitive_pub_glob_use_real_production_source(self):
        base = '''
pub use private::leaf::*;
mod private { pub mod leaf { pub struct Item; } }
pub mod services { pub mod provider { pub use crate::private::leaf::Item; } }
mod caller { fn call() { let value = crate::services::provider::Item; } }
#[cfg(test)] mod tests { pub struct Ignored; }
'''
        with TemporaryDirectory() as directory:
            root = Path(directory)
            src = root / "src/lib.rs"
            src.parent.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            src.write_text(base)
            old = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(old["hubs"][node("services::provider")]["fan-in"], 1)
            self.assertNotIn(node("tests"), old["public"])
            self.assertWarnings(old, old)
            src.write_text(base.replace("pub struct Item;", "pub struct Item; pub struct Extra;"))
            grown = analyze(root, measure_structure=True)["structure"]
            self.assertWarnings(old, grown, "public-surface-growth")
            self.assertWarnings(grown, old)

    def test_real_named_module_and_type_aliases_cannot_hide_growth(self):
        base = '''
pub use hidden::{exports as api, Ty as Api};
mod hidden {
    pub mod exports { pub fn a() {} }
    pub struct Ty;
    impl Ty { pub fn a() {} }
}
'''
        with TemporaryDirectory() as directory:
            root = Path(directory)
            lib = root / "src/lib.rs"
            lib.parent.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            lib.write_text(base)
            old = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(old["public"]["src/lib.rs::crate"]["count"], 4)
            lib.write_text(base.replace("pub fn a() {}", "pub fn a() {} pub fn b() {}"))
            grown = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(grown["public"]["src/lib.rs::crate"]["count"], 6)
            self.assertWarnings(old, grown, "public-surface-growth")

    def test_opaque_external_glob_cannot_switch_origin_under_same_alias(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            lib = root / "src/lib.rs"
            lib.parent.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n'
                                             '[dependencies]\nexternal-one="1"\nexternal-two="1"\n')
            lib.write_text("use external_one as kit; pub use kit::*;")
            old = analyze(root, measure_structure=True)["structure"]
            lib.write_text("use external_two as kit; pub use kit::*;")
            switched = analyze(root, measure_structure=True)["structure"]
            result = compare(old, switched)
            self.assertEqual(result["warnings"], [])
            self.assertEqual([row["code"] for row in result["errors"]], ["unknown-public-glob"])
            self.assertIn("external_two", result["errors"][0]["message"])

    def test_relative_config_import_does_not_grow_the_root_config_hub(self):
        text = """
pub mod config { pub mod effort { pub fn check() {} } }
mod outer {
    pub mod config { pub mod effort { pub fn check() {} } }
    mod caller { use super::config; fn run() { CALL } }
}
"""
        with TemporaryDirectory() as directory:
            root = Path(directory)
            lib = root / "src/lib.rs"
            lib.parent.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            lib.write_text(text.replace("CALL", ""))
            base = analyze(root, measure_structure=True)["structure"]
            lib.write_text(text.replace("CALL", "config::effort::check();"))
            relative = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(relative["hubs"][node("config")]["fan-in"], 0)
            self.assertWarnings(base, relative)
            lib.write_text(text.replace("CALL", "crate::config::effort::check();"))
            anchored = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(anchored["hubs"][node("config")]["fan-in"], 1)
            self.assertWarnings(base, anchored, "hub-neighborhood-growth")

    def test_new_giant_is_measured_by_production_reach_not_filename(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            lib = root / "src/lib.rs"
            lib.parent.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            lib.write_text("mod production_tests;\n#[cfg(test)]\nmod ordinary;\n")
            code = lambda count: "".join(f"fn item{index}() {{}}\n" for index in range(count))
            ordinary = lib.with_name("ordinary.rs")
            ordinary.write_text(code(1100))
            production = lib.with_name("production_tests.rs")
            production.write_text(code(999))
            small = analyze(root, measure_structure=True)["structure"]
            production.write_text(code(1000))
            boundary = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(boundary["giants"], {"src/production_tests.rs": 1000})
            self.assertWarnings(small, boundary, "new-giant-file")
            production.write_text(code(1001))
            over = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(over["giants"], {"src/production_tests.rs": 1001})
            self.assertWarnings(small, over, "new-giant-file")
            self.assertWarnings(boundary, over)
            self.assertWarnings(over, small)

    def test_public_reduction_cannot_pay_for_another_boundary_or_opaque_escape(self):
        old = structure([])
        old["public"] = {node("a"): {"count": 2, "opaque": ["already::*"]},
                         node("b"): {"count": 1, "opaque": []}}
        head = structure([])
        head["public"] = {node("a"): {"count": 0, "opaque": ["replacement::*"]},
                          node("b"): {"count": 2, "opaque": []}}
        result = compare(old, head)
        self.assertEqual([row["code"] for row in result["warnings"]], ["public-surface-growth"])
        self.assertEqual([row["code"] for row in result["errors"]], ["unknown-public-glob"])


    def revisions(self, before, after):
        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), "-c", "user.name=fixture",
                                                "-c", "user.email=fixture@example.test", *args], text=True).strip()
            git("init", "-q")
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            measured = []
            for files in (before, after):
                shutil.rmtree(root / "src", ignore_errors=True)
                for name, text in files.items():
                    path = root / "src" / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(text)
                git("add", "-A")
                git("commit", "-qm", "fixture")
                measured.append(analyze(root, measure_structure=True)["structure"])
            evidence = git("diff", "-M", "--name-status", "HEAD~1", "HEAD", "--", "*.rs")
            moves = renamed_modules(root, git("rev-parse", "HEAD~1"), "HEAD", *measured)
            return evidence, moves, compare(*measured, moves)["errors"]

    def assertCycles(self, errors, count, *samples):
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn(f"{count} directed dependencies", errors[0]["message"])
        for sample in samples:
            self.assertIn(sample, errors[0]["message"])

    def test_git_rename_preserves_only_existing_cycle(self):
        self.assertEqual(self.revisions(CYCLE, RENAMED)[2], [])

    def test_git_rename_and_extra_edge_still_fails(self):
        evidence, _, errors = self.revisions(CYCLE, RENAMED | {"renamed.rs": EXTRA_EDGE})
        self.assertRegex(evidence, r"R0\d+\tsrc/left\.rs\tsrc/renamed\.rs")
        self.assertCycles(errors, 1, "renamed -> src/lib.rs::crate::third")

    def test_git_split_is_not_a_one_to_one_rename(self):
        lines = CYCLE["left.rs"].splitlines(keepends=True)
        evidence, moves, errors = self.revisions(CYCLE, RENAMED | {
            "lib.rs": RENAMED["lib.rs"] + " mod extra;",
            "renamed.rs": "".join(lines[:61]), "extra.rs": "".join(lines[61:])})
        self.assertIn("A\tsrc/extra.rs", evidence)
        self.assertEqual(moves, {})
        self.assertCycles(errors, 2)

    def test_git_unchanged_names_and_extra_edge_still_fails(self):
        self.assertCycles(self.revisions(CYCLE, CYCLE | {"left.rs": EXTRA_EDGE})[2], 1)

    def test_git_merge_is_not_a_one_to_one_rename(self):
        extra = PADDING.replace("padding", "other")
        evidence, moves, errors = self.revisions(
            CYCLE | {"lib.rs": CYCLE["lib.rs"] + " mod extra;", "extra.rs": extra},
            RENAMED | {"renamed.rs": RENAMED["renamed.rs"] + extra})
        self.assertIn("D\tsrc/extra.rs", evidence)
        self.assertEqual(moves, {})
        self.assertCycles(errors, 2)

    def test_git_rename_cannot_reuse_existing_logical_name(self):
        _, moves, errors = self.revisions(CYCLE, RENAMED | {
            "lib.rs": RENAMED["lib.rs"] + ' #[path="replacement.rs"] mod left;', "replacement.rs": "pub fn new() {}"})
        self.assertEqual(moves, {})
        self.assertCycles(errors, 2)

    def test_git_rename_cannot_take_over_existing_destination(self):
        _, moves, errors = self.revisions(CYCLE | {
            "lib.rs": CYCLE["lib.rs"] + ' #[path="collision.rs"] mod renamed;', "collision.rs": "pub fn new() {}"}, RENAMED)
        self.assertEqual(moves, {})
        self.assertCycles(errors, 2)

    def test_git_rename_does_not_guess_among_shared_file_owners(self):
        _, moves, errors = self.revisions(
            CYCLE | {"lib.rs": CYCLE["lib.rs"] + ' #[path="left.rs"] mod alias;'},
            RENAMED | {"lib.rs": RENAMED["lib.rs"] + ' #[path="renamed.rs"] mod alias;'})
        self.assertEqual(moves, {})
        self.assertCycles(errors, 2)

    def test_edited_git_rename_survives_an_unrelated_sibling_removal_and_addition(self):
        evidence, moves, errors = self.revisions(
            CYCLE | {"lib.rs": CYCLE["lib.rs"] + " mod retired;", "retired.rs": "pub fn retired() {}"},
            RENAMED | {"lib.rs": RENAMED["lib.rs"] + " mod added;", "added.rs": "pub struct Added { pub value: u64 }",
                       "renamed.rs": RENAMED["renamed.rs"].replace("fn left()", "fn moved()"),
                       "third.rs": "pub fn third() { crate::renamed::moved(); }"})
        self.assertRegex(evidence, r"R0\d+\tsrc/left\.rs\tsrc/renamed\.rs")
        self.assertIn("D\tsrc/retired.rs", evidence)
        self.assertEqual(moves, {node("left"): node("renamed")})
        self.assertEqual(errors, [])

    def directory_case(self, before_child, after_child, before_parent="pub mod child;", after_parent="pub mod child;"):
        before = {"lib.rs": "mod old; mod peer;", "old.rs": before_parent,
                  "peer.rs": "pub fn peer() { crate::old::child::child(); }"}
        after = {"lib.rs": "mod renamed; mod peer;", "renamed.rs": after_parent,
                 "peer.rs": "pub fn peer() { crate::renamed::child::child(); }"}
        evidence, moves, errors = self.revisions(before | before_child, after | after_child)
        self.assertIn("R100\tsrc/old.rs\tsrc/renamed.rs", evidence)
        self.assertEqual(moves, {node("old"): node("renamed"), node("old::child"): node("renamed::child")})
        self.assertEqual(errors, [])
        return evidence

    def test_directory_prefix_uses_a_physically_unchanged_child(self):
        parent, child = '#[path="shared.rs"] pub mod child;', {"shared.rs": "pub fn child() { crate::peer::peer(); }"}
        self.directory_case(child, child, parent, parent)

    def test_directory_prefix_maps_a_child_file_rewritten_past_git_similarity(self):
        child = "pub fn child() { crate::peer::peer(); }\n"
        evidence = self.directory_case({"old/child.rs": child + PADDING}, {"renamed/child.rs": child})
        self.assertIn("D\tsrc/old/child.rs", evidence)
        self.assertIn("A\tsrc/renamed/child.rs", evidence)
