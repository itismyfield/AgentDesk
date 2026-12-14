from pathlib import Path
import sys
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from audit_maintainability.checks.module_layers import _code
from audit_maintainability.checks.structure_public import collect, surface
from ci.rust_test_sources import rust_tokens


class PublicSurface(unittest.TestCase):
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
                lambda owner: "src/lib.rs::crate", public, _code(tokens), lambda *args: None)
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
        tokens, metadata, braces = rust_tokens(code), [], []
        for token in tokens:
            metadata.append(((), ("lib.rs", *braces)))
            if token.kind == "punct" and token.value == "{":
                braces.append(token.start)
            elif token.kind == "punct" and token.value == "}":
                braces.pop()
        root = "src/lib.rs::crate"
        public = {}
        collect(tokens, metadata, lambda owner: root, public, _code(tokens), lambda *args: None)
        self.assertEqual(surface(public)[root]["count"], 5)
        self.assertEqual(public[root]["members"], {("Api", "field", "field"),
            ("Api", "fn", "first"), ("Api", "const", "VALUE"), ("Private", "fn", "not_exposed")})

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
