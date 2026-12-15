from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from audit_maintainability.checks.module_layers import _code, analyze
from audit_maintainability.checks.structure_public import collect, surface
from audit_maintainability.checks.structure_ratchet import compare
from ci.rust_test_sources import rust_tokens


class PublicSurface(unittest.TestCase):
    def graph(self, code):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            lib = root / "src/lib.rs"
            lib.parent.mkdir()
            (root / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
            lib.write_text(code)
            return analyze(root, measure_structure=True)

    def measure(self, code):
        return self.graph(code)["structure"]

    def test_boundary_counts_direct_public_child_without_double_counting_a_boundary(self):
        code = "pub mod services { pub mod provider { pub mod child { CONTENT } } }"
        base = self.measure(code.replace("CONTENT", "fn internal() {}"))
        head = self.measure(code.replace("CONTENT", "fn internal() {} pub fn new_api() {}"))
        boundary = "src/lib.rs::crate::services::provider"
        self.assertEqual(base["public"][boundary]["count"], 1)
        self.assertEqual(head["public"][boundary]["count"], 2)
        findings = compare(base, head)
        self.assertEqual([finding["code"] for finding in findings], ["public-surface-growth"])
        self.assertIn(boundary + " public symbols grew from 1 to 2", findings[0]["message"])

    def test_inherent_impl_from_private_modules_belongs_to_the_declared_type(self):
        for code in (
            "pub struct Api; mod private { pub struct Api; impl super::Api { MEMBER } }",
            "pub use details::Api; mod details { pub struct Api; } "
            "mod hidden { use super::details::Api as Target; impl Target { MEMBER } }",
            "pub use facade::*; mod facade { pub struct Api; "
            "mod hidden { use super::*; impl Api { MEMBER } } }",
            "pub use facade::*; mod facade { mod child { pub struct Api; } pub use child::*; "
            "mod hidden { use super::*; impl Api { MEMBER } } }",
            "pub use facade::Api; mod facade { mod child { pub struct Api; } pub use child::*; } "
            "mod hidden { use super::facade::Api as Target; impl Target { MEMBER } }",
        ):
            with self.subTest(code=code):
                base = self.measure(code.replace("MEMBER", "fn internal(&self) {}"))
                head = self.measure(code.replace("MEMBER", "pub fn leaked(&self) {}"))
                self.assertEqual(base["public"]["src/lib.rs::crate"]["count"], 1)
                self.assertEqual(head["public"]["src/lib.rs::crate"]["count"], 2)
                self.assertEqual([row["code"] for row in compare(base, head)], ["public-surface-growth"])

    def test_globs_require_one_canonical_type_and_respect_shadowing(self):
        code = """
            pub mod left { pub struct Api; }
            pub mod right { pub struct Api; }
            mod link { pub use super::left::*; pub use super::cycle::*; }
            mod cycle { pub use super::link::*; }
            mod hidden { use super::left::*; OTHER impl Api { pub fn leaked(&self) {} } }
        """
        for other, expected in (
            ("use super::link::*;", (2, 1)),
            ("use super::right::*;", (1, 1)),
            ("use super::right::Api;", (1, 2)),
            ("struct Api;", (1, 1)),
        ):
            with self.subTest(other=other):
                public = self.measure(code.replace("OTHER", other))["public"]
                counts = tuple(public[f"src/lib.rs::crate::{side}"]["count"] for side in ("left", "right"))
                self.assertEqual(counts, expected)

    def test_globs_do_not_resolve_ordinary_dependency_paths(self):
        graph = self.graph("""
            pub mod facade {
                pub struct Api;
                mod hidden {
                    use super::*;
                    impl Api { pub fn leaked() {} }
                    fn call() { Api::leaked(); }
                }
            }
        """)
        self.assertEqual(graph["structure"]["public"]["src/lib.rs::crate::facade"]["count"], 2)
        self.assertEqual(graph["edges"], [])
        self.assertIn(("Api::leaked", "unknown path root"), {
            (row["path"], row["reason"]) for row in graph["coverage"]["unresolved_references"]
        })

    def test_tuple_struct_counts_fields_after_function_arrow(self):
        for output, final_field in (("IdleFuture", "pub extra: u32"),
                                    ("(IdleFuture, Arc<IdleFuture>)", "pub u32")):
            with self.subTest(output=output, final_field=final_field):
                text = f"pub struct Idle(pub Arc<dyn Fn() -> {output}>, {final_field});"
                head = self.measure(text)
                self.assertEqual(head["public"]["src/lib.rs::crate"]["count"], 3)

    def test_inherent_impl_scans_where_parens_and_arrows_in_generic_bounds(self):
        for header in ("impl<F> Api<F> where F: Fn()", "impl<F: Fn() -> i32> Api<F>"):
            with self.subTest(header=header):
                base = self.measure(f"pub struct Api<F>(F); {header} {{ fn internal(&self) {{}} }}")
                head = self.measure(f"pub struct Api<F>(F); {header} {{ pub fn leaked(&self) {{}} }}")
                self.assertEqual(base["public"]["src/lib.rs::crate"]["count"], 1)
                self.assertEqual(head["public"]["src/lib.rs::crate"]["count"], 2)
                self.assertEqual([row["code"] for row in compare(base, head)], ["public-surface-growth"])

    def test_grouped_reexports_aliases_and_restricted_visibility(self):
        code = '''
pub async fn run() {}
pub(crate) fn internal() {}
const DATA: &str = "pub fn imaginary() {}";
pub use details::{Item as Renamed, group::{self, Other}, Ignored as _};
pub(super) use details::Hidden;
'''
        tokens = rust_tokens(code, extended=True)
        public = {}
        collect(tokens, [((), ("lib.rs",))] * len(tokens),
                lambda owner: "src/lib.rs::crate", public, code, _code(tokens), lambda *args: None)
        self.assertEqual(
            public["src/lib.rs::crate"]["names"], {"Renamed", "group", "Other"}
        )

        self.assertEqual(surface(public)["src/lib.rs::crate"]["count"], 4)

    def test_actual_declared_members_and_separate_type_and_value_namespaces(self):
        code = """
            pub struct Api { pub field: i32, pub(crate) hidden: i32 }
            pub fn Api() {}
            impl Api { pub fn first() { pub fn local() {} } pub const VALUE: i32 = 1; }
            struct Private { pub field: i32 }
            impl Private { pub fn not_exposed() {} }
            macro_rules! unused { () => { pub fn ignored() {} } }
        """
        tokens, metadata, braces = rust_tokens(code, extended=True), [], []
        for token in tokens:
            metadata.append(((), ("lib.rs", *braces)))
            if token.kind == "punct" and token.value == "{":
                braces.append(token.start)
            elif token.kind == "punct" and token.value == "}":
                braces.pop()
        root = "src/lib.rs::crate"
        public = {}
        collect(tokens, metadata, lambda owner: root, public, code, _code(tokens),
                lambda path, *args: path)
        self.assertEqual(self.measure(code)["public"][root]["count"], 5)
        self.assertEqual(public[root]["members"], {("Api", "field", "field")})
        self.assertEqual(public[root]["impl_members"], {
            (("Api",), "fn", "first"), (("Api",), "const", "VALUE"), (("Private",), "fn", "not_exposed")})

    def test_transitive_globs_count_names_and_keep_opaque_identity(self):
        root = "src/lib.rs::crate"
        child = root + "::details::nested"
        remote = "src/adk_runtime_lib.rs::crate::services::tui_o::child"
        public = {
            root: {"names": {"Root"}, "globs": {(child, "details::nested::*"), (None, "kit::*")}},
            child: {"names": {"Child"}, "globs": {(remote, "foreign::*")}},
            remote: {"names": {"Child", "Remote"}, "globs": {(root, "root::*")}},
        }
        self.assertEqual(surface(public), {root: {"count": 3, "opaque": [root + " -> kit::*"]}})
        public[remote]["names"].add("Growth")
        self.assertEqual(surface(public)[root]["count"], 4)
        public[remote]["names"].remove("Growth")
        self.assertEqual(surface(public)[root]["count"], 3)
        public[remote]["names"].remove("Remote")
        self.assertEqual(surface(public)[root]["count"], 2)

    def test_named_reexports_preserve_module_and_type_members(self):
        root = "src/lib.rs::crate"
        private = root + "::hidden"
        module = private + "::exports"
        public = {
            root: {"names": {"api", "Api"}, "globs": set(),
                   "links": {("api", module), ("Api", private + "::Ty")}},
            module: {"names": set(), "globs": set(), "declarations": {("value", "a")}},
            private: {"names": set(), "globs": set(), "declarations": {("type", "Ty")},
                      "members": {("Ty", "fn", "a")}},
        }
        self.assertEqual(surface(public)[root]["count"], 4)
        public[module]["declarations"].add(("value", "b"))
        self.assertEqual(surface(public)[root]["count"], 5)
        public[private]["members"].add(("Ty", "fn", "b"))
        self.assertEqual(surface(public)[root]["count"], 6)
