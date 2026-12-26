from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from audit_maintainability.checks.module_layers import _sccs, analyze
from audit_maintainability.checks.structure_ratchet import compare, measure, renamed_modules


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


    def rename_case(self, *, rename=False, extra_edge=False, split=False, merge=False, collision=False,
                    destination_collision=False, alias=False):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            src = root / "src"
            src.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            (src / "lib.rs").write_text("mod left; mod right; mod third;")
            padding = "".join(f"fn padding_{i:03d}() {{ let value_{i:03d} = {i}; }}\n" for i in range(100))
            (src / "left.rs").write_text("pub fn left() { crate::right::right(); }\n" + padding)
            (src / "right.rs").write_text("pub fn right() { crate::third::third(); }")
            (src / "third.rs").write_text("pub fn third() { crate::left::left(); }")
            if merge:
                (src / "extra.rs").write_text(padding.replace("padding", "other"))
                (src / "lib.rs").write_text("mod left; mod right; mod third; mod extra;")
            if destination_collision:
                (src / "collision.rs").write_text("pub fn replacement() {}")
                (src / "lib.rs").write_text((src / "lib.rs").read_text() + ' #[path="collision.rs"] mod renamed;')
            if alias:
                (src / "lib.rs").write_text((src / "lib.rs").read_text() + ' #[path="left.rs"] mod alias;')
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()
            git("init", "-q")
            git("config", "user.name", "fixture")
            git("config", "user.email", "fixture@example.test")
            git("add", ".")
            git("commit", "-qm", "base")
            base = git("rev-parse", "HEAD")
            old = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(len(old["cyclic_edges"]), 3)
            left = src / "left.rs"
            if rename:
                moved = left.with_name("renamed.rs")
                left.rename(moved)
                left = moved
                (src / "lib.rs").write_text("mod renamed; mod right; mod third;")
                (src / "third.rs").write_text("pub fn third() { crate::renamed::left(); }")
                if alias:
                    (src / "lib.rs").write_text((src / "lib.rs").read_text() + ' #[path="renamed.rs"] mod alias;')
            if destination_collision:
                (src / "collision.rs").unlink()
            if split:
                lines = left.read_text().splitlines(keepends=True)
                left.write_text("".join(lines[:61]))
                (src / "extra.rs").write_text("".join(lines[61:]))
                (src / "lib.rs").write_text((src / "lib.rs").read_text() + " mod extra;")
            if merge:
                extra = src / "extra.rs"
                left.write_text(left.read_text() + extra.read_text())
                extra.unlink()
            if collision:
                (src / "replacement.rs").write_text("pub fn replacement() {}")
                (src / "lib.rs").write_text((src / "lib.rs").read_text() + ' #[path="replacement.rs"] mod left;')
            if extra_edge:
                left.write_text(left.read_text().replace("crate::right::right();", "crate::right::right(); crate::third::third();"))
            git("add", "-A")
            git("commit", "-qm", "candidate")
            evidence = git("diff", "-M", "--name-status", base, "HEAD", "--", "*.rs")
            if rename:
                self.assertRegex(evidence, r"R\d+\tsrc/left\.rs\tsrc/renamed\.rs")
            if split:
                self.assertIn("A\tsrc/extra.rs", evidence)
            if merge:
                self.assertIn("D\tsrc/extra.rs", evidence)
            new = analyze(root, measure_structure=True)["structure"]
            moves = renamed_modules(root, base, "HEAD", old, new)
            if split or merge or collision or destination_collision or alias:
                self.assertNotIn(node("left"), moves)
            return compare(old, new, moves)

    def test_git_rename_preserves_only_existing_cycle(self):
        self.assertEqual(self.rename_case(rename=True)["errors"], [])

    def test_git_rename_and_extra_edge_still_fails(self):
        errors = self.rename_case(rename=True, extra_edge=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("1 directed dependencies", errors[0]["message"])
        self.assertIn("renamed -> src/lib.rs::crate::third", errors[0]["message"])

    def test_git_split_is_not_a_one_to_one_rename(self):
        errors = self.rename_case(rename=True, split=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("2 directed dependencies", errors[0]["message"])

    def test_git_unchanged_names_and_extra_edge_still_fails(self):
        errors = self.rename_case(extra_edge=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("1 directed dependencies", errors[0]["message"])


    def test_git_merge_is_not_a_one_to_one_rename(self):
        errors = self.rename_case(rename=True, merge=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("2 directed dependencies", errors[0]["message"])

    def test_git_rename_cannot_reuse_existing_logical_name(self):
        errors = self.rename_case(rename=True, collision=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("2 directed dependencies", errors[0]["message"])

    def test_directory_prefix_uses_a_physically_unchanged_child(self):
        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            src = root / "src"
            src.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            (src / "lib.rs").write_text("mod old; mod peer;")
            (src / "old.rs").write_text('#[path="shared.rs"] pub mod child;')
            (src / "shared.rs").write_text("pub fn child() { crate::peer::peer(); }")
            (src / "peer.rs").write_text("pub fn peer() { crate::old::child::child(); }")
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()
            git("init", "-q")
            git("config", "user.name", "fixture")
            git("config", "user.email", "fixture@example.test")
            git("add", ".")
            git("commit", "-qm", "base")
            base = git("rev-parse", "HEAD")
            old = analyze(root, measure_structure=True)["structure"]
            self.assertEqual(len(old["cyclic_edges"]), 2)
            (src / "old.rs").rename(src / "renamed.rs")
            (src / "lib.rs").write_text("mod renamed; mod peer;")
            (src / "peer.rs").write_text("pub fn peer() { crate::renamed::child::child(); }")
            git("add", "-A")
            git("commit", "-qm", "candidate")
            new = analyze(root, measure_structure=True)["structure"]
            moves = renamed_modules(root, base, "HEAD", old, new)
            self.assertEqual(moves[node("old::child")], node("renamed::child"))
            self.assertEqual(compare(old, new, moves)["errors"], [])


    def test_git_rename_cannot_take_over_existing_destination(self):
        errors = self.rename_case(rename=True, destination_collision=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("2 directed dependencies", errors[0]["message"])

    def test_git_rename_does_not_guess_among_shared_file_owners(self):
        errors = self.rename_case(rename=True, alias=True)["errors"]
        self.assertEqual([row["code"] for row in errors], ["new-cyclic-dependency"])
        self.assertIn("2 directed dependencies", errors[0]["message"])
