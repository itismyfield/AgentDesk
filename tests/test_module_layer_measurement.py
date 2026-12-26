"""Conservative production coverage for ambiguous cfg ranges and missing module paths."""
from collections import Counter, defaultdict
from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from audit_maintainability.checks.module_layers import analyze
from audit_maintainability.checks.structure_ratchet import compare
from ci.rust_test_sources import Inventory, production_tokens, walk


class ModuleLayerMeasurementTests(unittest.TestCase):
    def test_doctor_api_exposure_does_not_depend_on_server(self):
        from audit_maintainability.checks.module_layers import EXTERNAL_ROOTS, _crate

        source = "src/cli/doctor/orchestrator/api_exposure.rs"
        coverage = defaultdict(list, reached_files=set())
        # The census records written boundary paths without resolving other modules.
        _, _, census, *_ = _crate(ROOT / source, ROOT, coverage, EXTERNAL_ROOTS, {})
        self.assertEqual(coverage["read_failures"], [])
        self.assertEqual(
            [ref for ref in census if ref["target"] == f"{source}::crate::server"],
            [],
        )

    def test_workspace_dependency_paths_reach_the_member_that_owns_the_source(self):
        from audit_maintainability.checks.module_layers import analyze

        files = {
            "Cargo.toml": '''
[package]
name = "agentdesk"
version = "0.1.0"
[workspace]
members = ["crates/adk-store"]
[workspace.dependencies]
store-seed = { path = "crates/adk-store", package = "adk-store" }
[dependencies]
store-seed = { workspace = true }
''',
            "crates/adk-store/Cargo.toml": '''
[package]
name = "adk-store"
version = "0.1.0"
[lib]
path = "../../src/db/adk_store_lib.rs"
[dependencies]
url = "2"
''',
            "src/lib.rs": '''
mod db {
    pub use store_seed::queries as store;
}
mod caller {
    use crate::db::store::write;
    use store_seed as direct;
    fn run() {
        crate::db::store::write();
        direct::queries::write();
        direct::queries::missing();
    }
}
''',
            "src/db/adk_store_lib.rs": "pub mod queries;",
            "src/db/queries.rs": '''
pub fn write() { url::Url::parse("https://example.test/").unwrap(); }
''',
            "src/main.rs": "fn main() {}",
            "src/bin/tool.rs": "fn main() { store_seed::queries::write(); }",
        }
        read_text = Path.read_text
        manifest_reads = defaultdict(int)

        def counted_read(path, *args, **kwargs):
            if path.name == "Cargo.toml":
                manifest_reads[path.resolve()] += 1
            return read_text(path, *args, **kwargs)

        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            for path, content in files.items():
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")
            occurrences = []
            with mock.patch.object(Path, "read_text", autospec=True, side_effect=counted_read):
                graph = analyze(root, occurrence_projection=occurrences)
            manifests = {root.resolve() / path: 1 for path in files if path.endswith("Cargo.toml")}

        self.assertEqual(dict(manifest_reads), manifests)
        self.assertIn("src/bin/tool.rs", graph["coverage"]["reached_files"])
        self.assertIn("src/main.rs", graph["coverage"]["reached_files"])

        store = "src/db/adk_store_lib.rs::crate"
        caller = "src/lib.rs::crate::caller"
        self.assertEqual(graph["coverage"]["library_files"], {
            "src/db/adk_store_lib.rs": ["src/db/adk_store_lib.rs", "src/db/queries.rs"],
            "src/lib.rs": ["src/lib.rs"],
        })
        self.assertEqual(
            {(edge["source"], edge["target"], edge["kind"]): edge["count"] for edge in occurrences},
            {
                ("src/lib.rs::crate::db", store + "::queries", "reexport"): 1,
                (caller, store, "import"): 1,
                (caller, store + "::queries", "import"): 1,
                (caller, store + "::queries", "path"): 2,
                ("src/bin/tool.rs::crate", store + "::queries", "path"): 1,
            },
        )
        self.assertEqual(graph["coverage"]["module_errors"], [])
        self.assertEqual(graph["coverage"]["read_failures"], [])
        self.assertEqual(
            [(row["source"], row["path"]) for row in graph["coverage"]["unresolved_references"]],
            [(caller, "direct::queries::missing")],
        )

    def test_service_server_backflow_reads_workspace_crate_roots(self):
        from audit_maintainability.checks.service_server_backflow import CHECK
        from tests.test_audit_maintainability import _FakeSrcTree

        shared_root = "src/db/adk_store_lib.rs"
        member_root = "crates/extra/library.rs"
        local_alias = "mod server {}\nuse server as srv;\n"
        files = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/adk-store", "crates/extra"]\n',
            "crates/adk-store/Cargo.toml": f'''
[package]
name = "adk-store"
version = "0.1.0"
edition = "2024"
[lib]
path = "../../{shared_root}"
''',
            "crates/extra/Cargo.toml": '''
[package]
name = "extra"
version = "0.1.0"
edition = "2024"
[lib]
path = "library.rs"
''',
            shared_root: local_alias + "mod child {\n" + local_alias + "}\nmod sibling;\n",
            member_root: local_alias,
            "src/db/sibling.rs": local_alias,
            "src/plain.rs": "pub fn plain() {}\n",
        }
        read_text = Path.read_text
        reads = Counter()

        def counting_read_text(path, *args, **kwargs):
            reads[path.as_posix()] += 1
            return read_text(path, *args, **kwargs)

        with _FakeSrcTree(files), mock.patch.object(Path, "read_text", counting_read_text):
            findings = list(CHECK.runner(set()))

        self.assertEqual(
            [(finding.rule, finding.file, finding.line) for finding in findings],
            [("service_server_backflow", root, 2) for root in (member_root, shared_root)],
        )
        self.assertEqual(
            [count for path, count in reads.items() if path.endswith("/src/plain.rs")], [1]
        )

    def test_macro_expression_evidence_keeps_literals_operators_and_balanced_groups(self):
        from audit_maintainability.checks.module_layers import _call_expressions
        with TemporaryDirectory() as temporary:
            source = Path(temporary) / "caller.rs"
            original = 'fn run() { external::call!(r#"text // }"#, b\'x\', [1 + 2], {"a b"}); }'
            source.write_text(original)
            expected = list(_call_expressions(source).values())
            self.assertEqual(len(expected), 1)
            for before, after in (("1 + 2", "1 + 3"), ("+", "-"), ("b'x'", "b'y'"),
                                  ("text // }", "different // }"), ("a b", "ab")):
                with self.subTest(before=before):
                    source.write_text(original.replace(before, after))
                    self.assertNotEqual(list(_call_expressions(source).values()), expected)
            source.write_text(original.replace("external::call!(", "external /* note */ :: call ! (\n"))
            self.assertEqual(list(_call_expressions(source).values()), expected)
            source.write_text(original.replace("});", "};"))
            self.assertEqual(_call_expressions(source), {})
            for before, after in (("external::call!(r#value)", "external::call!(value)"),
                                  ("$callee!(value)", "callee!(value)")):
                source.write_text(before)
                expected = list(_call_expressions(source).values())
                self.assertEqual(len(expected), 1)
                source.write_text(after)
                self.assertNotEqual(list(_call_expressions(source).values()), expected)

    def test_shared_macro_source_is_read_and_analyzed_once_for_both_modules(self):
        from audit_maintainability import rust_accessor_scan
        from audit_maintainability.checks import module_layers

        with TemporaryDirectory() as temporary:
            repo = Path(temporary).resolve()
            (repo / "src").mkdir()
            (repo / "src/lib.rs").write_text(
                '#[path="shared.rs"] mod a;\n#[path="shared.rs"] mod b;\n', encoding="utf-8")
            shared = repo / "src/shared.rs"
            raw = 'fn run() { external::call!(r#value, "text"); }\n'
            shared.write_text(raw, encoding="utf-8")
            reads = Counter()
            original = Path.read_text

            def counted(path, *args, **kwargs):
                reads[path.resolve()] += 1
                return original(path, *args, **kwargs)

            with mock.patch.object(Path, "read_text", counted), mock.patch.object(
                    rust_accessor_scan, "tokens", wraps=rust_accessor_scan.tokens) as tokenize:
                graph = module_layers.analyze(repo, reference_expressions=True)

            evidence = graph["coverage"]["unresolved_references"]
            self.assertCountEqual([row["source"] for row in evidence],
                                  ["src/lib.rs::crate::a", "src/lib.rs::crate::b"])
            self.assertTrue(evidence[0]["expression"])
            self.assertEqual(evidence[0]["expression"], evidence[1]["expression"])
            self.assertEqual((reads[shared], tokenize.call_args_list.count(mock.call(raw))), (1, 1))

    def test_cfg_struct_field_comparison_preserves_production_field(self):
        text = """fn load(row: Row) {
    let before = row.try_get::<i32,_>("before").unwrap_or(0);
    let values = Values {
        #[cfg(test)] test_only: 0 < 1,
        production: row.try_get::<i32,_>("count").unwrap_or(0) > 0,
    };
}"""
        with TemporaryDirectory() as directory:
            path = Path(directory) / "consumer.rs"
            path.write_text(text)
            diagnostic = []
            ts = production_tokens(path, unreadable=diagnostic)
        self.assertEqual(diagnostic, [])
        self.assertNotIn("test_only", {t.value for t in ts})
        self.assertEqual([t.start for t in ts if t.value == "try_get"],
                         [text.index("try_get"), text.rindex("try_get")])

    def test_closure_test_parameter_keeps_production_body_and_reports_uncertainty(self):
        bodies = (
            "let closure = |#[cfg(test)] arg: crate::hidden::Hide| {\ncrate::prod::keep();\n};",
            "let closure = |\n#[cfg(test)] arg: crate::hidden::Hide\n| {\ncrate::prod::keep();\n};",
            "let closure = |keep: usize, #[cfg(test)] arg: crate::hidden::Hide| {\ncrate::prod::keep();\n};",
            "let closure = |#[cfg(test)] arg| {\ncrate::prod::keep();\n};",
            "let closure = |#[cfg(test)] arg: [u8; {1}]| {\ncrate::prod::keep();\n};",
            "let closure = |#[cfg(test)] arg: crate::hidden::Wrapper<{1}>| {\ncrate::prod::keep();\n};",
            "let closure = |#[cfg(test)] arg: usize| { #[cfg(test)] let only_test = 0;\ncrate::prod::keep();\n};",
            *(f"let closure = |#[cfg(test)] r#{name}: crate::hidden::Hide| {{\ncrate::prod::keep();\n}};"
              for name in ("type", "async", "let")),
        )
        for body in bodies:
            with self.subTest(body=body), TemporaryDirectory() as temporary:
                source = Path(temporary) / "consumer.rs"
                source.write_text("fn run() {\n" + body + "\n}", encoding="utf-8")
                uncertainty = []
                tokens = production_tokens(source, unreadable=uncertainty, diagnostic_path="src/consumer.rs")
                values = [token.value for token in tokens]
                self.assertIn("prod", values)
                self.assertNotIn("hidden", values)
                self.assertTrue(uncertainty)
                self.assertTrue(all(row.startswith("src/consumer.rs:") for row in uncertainty))

    def test_closure_parameter_offsets_survive_preceding_line_comments(self):
        contexts = (
            ("// harmless standalone comment\n", "", "#[cfg(test)]"),
            ("const BEFORE: () = (); // harmless trailing comment\n", "", "#[cfg(test)]"),
            ("", "let _before = (); // harmless local trailing comment\n", "#[cfg(test)]"),
            ("", "", "#[cfg(test)] // harmless attribute trailing comment\n"),
        )
        for prefix, local, gate in contexts:
            with self.subTest(context=(prefix, local, gate)), TemporaryDirectory() as temporary:
                source = Path(temporary) / "consumer.rs"
                source.write_text(prefix + "fn run() {\n" + local
                                  + "let closure = |" + gate + " arg: crate::hidden::Hide| {\n"
                                  + "crate::prod::keep();\n};\n}", encoding="utf-8")
                uncertainty = []
                values = [token.value for token in production_tokens(
                    source, unreadable=uncertainty, diagnostic_path="src/consumer.rs")]
                self.assertIn("prod", values)
                self.assertNotIn("hidden", values)
                self.assertTrue(uncertainty)

    def test_test_only_parameter_types_do_not_become_production_references(self):
        types = ("[u8; {crate::param_only::N}]", "Pair<{1}, crate::param_only::Marker>",
                 "TypeMacro!({crate::param_only::N})", "TypeMacro!{crate::param_only::N}",
                 "TypeMacro![crate::param_only::N]", "Outer<Pair<{1}, crate::param_only::Marker>>",
                 "[u8; {match 1 { 1 | 2 => crate::param_only::N, _ => 1 }}]",
                 "TypeMacro!{1 | 2 => crate::param_only::N}",
                 "Outer<fn() -> crate::param_only::Marker>")
        for parameter in types:
            with self.subTest(parameter=parameter), TemporaryDirectory() as temporary:
                source = Path(temporary) / "consumer.rs"
                source.write_text("fn run() {\nlet _f = |#[cfg(test)] _x: " + parameter
                                  + "| {\ncrate::prod::keep();\n};\n}", encoding="utf-8")
                uncertainty = []
                values = [token.value for token in production_tokens(source, unreadable=uncertainty)]
                self.assertIn("prod", values)
                self.assertNotIn("param_only", values)
                self.assertTrue(uncertainty)

    def test_following_production_parameter_survives_uncertain_header_masking(self):
        types = ("crate::param_only::Marker", "Pair<{1}, crate::param_only::Marker>", "\nfn()",
                 "Outer<fn()->crate::param_only::Marker>",
                 "\nPair<{1}, crate::param_only::Marker>", "\nTypeMacro!{crate::param_only::N}")
        for parameter in types:
            with self.subTest(parameter=parameter), TemporaryDirectory() as temporary:
                source = Path(temporary) / "consumer.rs"
                source.write_text("fn run() {\nlet _first = |#[cfg(test)] hidden: " + parameter
                                  + ", visible: crate::visible_only::Marker| {\ncrate::prod::keep();\n};\n"
                                  + "let _second = |#[cfg(test)] other: ()| {\ncrate::prod::keep();\n};\n}",
                                  encoding="utf-8")
                uncertainty = []
                values = [token.value for token in production_tokens(source, unreadable=uncertainty)]
                self.assertIn("prod", values)
                self.assertIn("visible_only", values)
                self.assertNotIn("param_only", values)
                self.assertTrue(uncertainty)

    def test_production_const_type_does_not_hide_a_later_test_parameter_boundary(self):
        for visible in ("[u8; {crate::visible_only::N}]", "Wrapper<{crate::visible_only::N}>"):
            for unknown in (False, True):
                with self.subTest(visible=visible, other_uncertainty=unknown), TemporaryDirectory() as temporary:
                    source = Path(temporary) / "consumer.rs"
                    prefix = "struct Record {\n#[cfg(test)] hidden: Pair<u8, u16>,\n}\n" if unknown else ""
                    source.write_text(prefix + "fn run() {\nlet _f = |#[cfg(test)] first: (), visible: " + visible
                                      + ", #[cfg(test)] last: ()| {\ncrate::prod::keep();\n};\n}", encoding="utf-8")
                    uncertainty = []
                    values = [token.value for token in production_tokens(source, unreadable=uncertainty)]
                    self.assertIn("visible_only", values)
                    self.assertIn("prod", values)
                    self.assertTrue(uncertainty)
                    if unknown:
                        self.assertTrue(all("closure parameter" in row for row in uncertainty))

    def test_test_only_match_arms_following_or_patterns_are_not_parameters(self):
        cases = (
            ("enum V { A, B, T, U }", "V::A | V::B if true", "V::T"),
            ("enum V { A(u8), B(u8), T(u8), U(u8) }", "V::A(_) | V::B(_)", "V::T(_)"),
            ("enum V { A, B, T, U }", "| V::A", "| V::T | V::U"),
        )
        for declaration, normal, test_only in cases:
            with self.subTest(pattern=(normal, test_only)), TemporaryDirectory() as temporary:
                source = Path(temporary) / "consumer.rs"
                source.write_text(declaration + "\nfn run(value: V) {\nmatch value {\n" + normal
                                  + " => (),\n#[cfg(test)]\n" + test_only + " => crate::param_only::keep(),\n"
                                  + "_ => crate::prod::keep(),\n}\n}", encoding="utf-8")
                uncertainty = []
                values = [token.value for token in production_tokens(source, unreadable=uncertainty)]
                self.assertIn("prod", values)
                self.assertNotIn("param_only", values)
                self.assertEqual(uncertainty, [])

    def test_test_only_closure_statement_stays_excluded_without_uncertainty(self):
        with TemporaryDirectory() as temporary:
            source = Path(temporary) / "consumer.rs"
            source.write_text("""fn run() {
                #[cfg(test)] let hidden = |arg: crate::hidden::Hide| {
                    crate::hidden::keep();
                };
                crate::prod::keep();
            }""", encoding="utf-8")
            uncertainty = []
            tokens = production_tokens(source, unreadable=uncertainty)
            values = [token.value for token in tokens]
            self.assertIn("prod", values)
            self.assertNotIn("hidden", values)
            self.assertEqual(uncertainty, [])

    def test_test_only_statement_closures_are_not_parameter_uncertainties(self):
        bodies = (
            "if let Some(value) = maybe.with(|cell| cell.get()) {\ncrate::hidden::keep();\n}",
            "invoke(|value| {\ncrate::hidden::keep();\n});",
            "hidden_macro!(|value| {\ncrate::hidden::keep();\n});",
        )
        for body in bodies:
            with self.subTest(body=body), TemporaryDirectory() as temporary:
                source = Path(temporary) / "consumer.rs"
                source.write_text("fn run() {\n#[cfg(test)] " + body + "\ncrate::prod::keep();\n}", encoding="utf-8")
                uncertainty = []
                tokens = production_tokens(source, unreadable=uncertainty)
                values = [token.value for token in tokens]
                self.assertIn("prod", values)
                self.assertNotIn("hidden", values)
                self.assertEqual(uncertainty, [])

    @staticmethod
    def _source(body="crate::upper::call();", *, prefix="", local="", gate="#[cfg(test)]", parameter="()"):
        return (prefix + "mod lower {\nstruct Wrapper<const N: usize>;\npub fn run() {\n" + local
                + "let _f = |" + gate + " _x: " + parameter + "| {\n" + body
                + "\n};\n}\n}\nmod upper { pub const N: usize = 1; pub struct Marker; pub fn call() {} }\n")

    @staticmethod
    def _tree(source):
        from tests.test_audit_maintainability import _FakeSrcTree
        return _FakeSrcTree({
            "src/lib.rs": source,
            "scripts/audit_maintainability/layers.toml": """
                schema_version=1
                [layers]
                foundation=1
                assembly=5
                [[rules]]
                prefix=""
                layer="assembly"
                reason="fixture assembly"
                [[rules]]
                prefix="lower"
                layer="foundation"
                reason="fixture lower layer"
                [[rules]]
                prefix="upper"
                layer="assembly"
                reason="fixture upper layer"
            """,
            "scripts/audit_allowlist.toml": "",
        })

    @staticmethod
    def _snapshot(root):
        from audit_maintainability.checks import module_layer_baseline as provider, module_layers
        occurrences = []
        graph = module_layers.analyze(root, occurrence_projection=occurrences)
        return provider.baseline(graph, provider.load_mapping(root), "fixture", occurrences)

    @staticmethod
    def _counts(snapshot):
        return {section: {row["id"]: row["count"] for row in snapshot[section]}
                for section in ("reverse_dependencies", "indeterminate_dependencies", "uncertainties")}

    @staticmethod
    def _git(root, *args):
        return subprocess.run(
            ["git", "-C", str(root), "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
             "-c", "commit.gpgsign=false", *args], capture_output=True, text=True, check=True).stdout.strip()

    def _commit_main(self, root):
        """Commit the fixture as main; the gate measures this commit as the base."""
        self._git(root, "init", "-q")
        self._git(root, "add", "src", "scripts")
        self._git(root, "commit", "-qm", "fixture main")
        self._git(root, "update-ref", "refs/remotes/origin/main", "HEAD")

    @staticmethod
    def _runner():
        from tests.test_audit_maintainability import HARNESS
        import audit_maintainability.common as common
        import os
        from unittest import mock
        stdout, stderr = io.StringIO(), io.StringIO()
        scrubbed = {k: v for k, v in os.environ.items() if not k.startswith(("GITHUB_", "GIT_")) and k != "MODULE_LAYER_BASE_REF"}
        with redirect_stdout(stdout), redirect_stderr(stderr), mock.patch.dict(os.environ, scrubbed, clear=True):
            result = HARNESS.main(["--check", "--format", "json", "--allowlist",
                                   str(common.REPO_ROOT / "scripts/audit_allowlist.toml")])
        return result, json.loads(stdout.getvalue()), stderr.getvalue()

    def test_comment_forms_preserve_reverse_and_uncertainty_identifier_counts(self):
        contexts = ({}, {"prefix": "// standalone comment\n"},
                    {"prefix": "const BEFORE: () = (); // trailing comment\n"},
                    {"local": "let _before = (); // local trailing comment\n"},
                    {"gate": "#[cfg(test)] // attribute trailing comment\n"})
        snapshots = []
        for context in contexts:
            with self.subTest(context=context), self._tree(self._source(**context)) as root:
                snapshot = self._snapshot(root)
                self.assertEqual(len(snapshot["reverse_dependencies"]), 1)
                self.assertTrue(snapshot["uncertainties"])
                snapshots.append(self._counts(snapshot))
        self.assertTrue(all(snapshot == snapshots[0] for snapshot in snapshots))

    def test_startup_orchestration_calls_storage_without_a_storage_forwarder(self):
        source = """
            mod db { pub fn put() {} }
            mod settings { pub fn reseed() { crate::db::put(); } }
        """
        with self._tree(source) as root:
            (root / "scripts/audit_maintainability/layers.toml").write_text("""
                schema_version=1
                [layers]
                adapter=2
                application=3
                assembly=5
                [[rules]]
                prefix=""
                layer="assembly"
                reason="fixture composition"
                [[rules]]
                prefix="db"
                layer="adapter"
                reason="fixture storage"
                [[rules]]
                prefix="settings"
                layer="application"
                reason="fixture startup orchestration"
            """, encoding="utf-8")
            self._commit_main(root)
            self.assertEqual(self._runner()[0], 0)
            self.assertFalse(self._snapshot(root)["reverse_dependencies"])

            (root / "src/lib.rs").write_text(source.replace(
                "pub fn put() {}", "pub fn put() { crate::settings::reseed(); }"),
                encoding="utf-8")
            self._git(root, "commit", "-qam", "add storage forwarding dependency")
            result, report, stderr = self._runner()
            self.assertEqual(result, 1, stderr)
            self.assertTrue(any(row["severity"] == "error"
                                for row in report["checks"]["module_layers"]["findings"]))
            self.assertTrue(any(row["source"].endswith("::db")
                                and row["target"].endswith("::settings")
                                for row in self._snapshot(root)["reverse_dependencies"]))

    def test_runner_blocks_new_body_dependency_with_comments_or_const_parameter_types(self):
        from tests.test_audit_maintainability import HARNESS

        contexts = ({}, {"prefix": "// standalone comment\n"},
                    {"prefix": "const BEFORE: () = (); // trailing comment\n"},
                    {"local": "let _before = (); // local trailing comment\n"},
                    {"parameter": "[u8; {1}]"}, {"parameter": "Wrapper<{1}>"})
        for context in contexts:
            with self.subTest(context=context), self._tree(self._source("", **context)) as root:
                with mock.patch.object(subprocess, "run", wraps=subprocess.run) as run:
                    self._commit_main(root)
                commands = [call.args[0] for call in run.call_args_list if call.args[0][0] == "git"]
                self.assertLessEqual(len(commands), 4)
                self.assertFalse(any("config" in command for command in commands))
                self.assertEqual(self._runner()[0], 0)
                (root / "src/lib.rs").write_text(self._source(**context), encoding="utf-8")
                self._git(root, "commit", "-qam", "add production dependency")
                result, report, stderr = self._runner()
                self.assertEqual(result, 1, stderr)
                self.assertTrue(any(row["severity"] == "error"
                                    for row in report["checks"]["module_layers"]["findings"]))
                self.assertEqual(set(report["checks"]),
                                 {spec.key for spec in HARNESS.load_check_specs()})
                self.assertFalse(any(row["severity"] == "error" for key, check in report["checks"].items()
                                     if key != "module_layers" for row in check["findings"]))

    def test_runner_allows_reference_changes_inside_test_only_const_parameter_types(self):
        types = (("[u8; {1}]", "[u8; {crate::upper::N}]"),
                 ("Pair<{1}, ()>", "Pair<{1}, crate::upper::Marker>"),
                 ("TypeMacro!({1})", "TypeMacro!({crate::upper::N})"),
                 ("TypeMacro!{1}", "TypeMacro!{crate::upper::N}"),
                 ("TypeMacro![1]", "TypeMacro![crate::upper::N]"))
        for before, after in types:
            with self.subTest(parameter=after), self._tree(self._source("", parameter=before)) as root:
                self._commit_main(root)
                original = self._counts(self._snapshot(root))
                self.assertEqual(self._runner()[0], 0)
                (root / "src/lib.rs").write_text(self._source("", parameter=after), encoding="utf-8")
                self._git(root, "commit", "-qam", "change test-only type reference")
                self.assertEqual(self._counts(self._snapshot(root)), original)
                self.assertEqual(self._runner()[0], 0)

    def test_runner_allows_comment_only_removal_from_existing_body_dependency(self):
        contexts = (
            ({"prefix": "// standalone comment\n"}, {}),
            ({"prefix": "const BEFORE: () = (); // trailing comment\n"},
             {"prefix": "const BEFORE: () = ();\n"}),
            ({"local": "let _before = (); // local trailing comment\n"},
             {"local": "let _before = ();\n"}),
            ({"gate": "#[cfg(test)] // attribute trailing comment\n"},
             {"gate": "#[cfg(test)]\n"}),
        )
        for before, after in contexts:
            with self.subTest(context=before), self._tree(self._source(**before)) as root:
                self._commit_main(root)
                original = self._counts(self._snapshot(root))
                self.assertEqual(self._runner()[0], 0)
                (root / "src/lib.rs").write_text(self._source(**after), encoding="utf-8")
                self._git(root, "commit", "-qam", "remove comment only")
                self.assertEqual(self._counts(self._snapshot(root)), original)
                self.assertEqual(self._runner()[0], 0)

    def test_missing_outside_module_is_a_coverage_error_for_both_walks(self):
        with TemporaryDirectory() as temporary:
            repo = Path(temporary) / "repo"
            source = repo / "src/lib.rs"
            source.parent.mkdir(parents=True)
            outside = Path(temporary) / "absent/external.rs"
            source.write_text(f'#[path="{outside.as_posix()}"] mod external;\n', encoding="utf-8")
            for production in (False, True):
                with self.subTest(production=production):
                    inventory = walk(source, repo, production=production)
                    self.assertEqual(len(inventory.errors), 1)
                    self.assertIn("src/lib.rs:1 mod external: no file at", inventory.errors[0])
                    self.assertIn("external.rs", inventory.errors[0])
                    self.assertNotIn(("external",), inventory.logical_modules)


    def test_production_walk_reads_each_source_once_across_shared_inventory_walks(self):
        with TemporaryDirectory() as temporary:
            repo = Path(temporary).resolve()
            sources = {
                "src/lib.rs": "mod a;\n#[cfg(test)]\nmod t;\n#[cfg(unix)]\nmod u;\n",
                "src/a.rs": "pub fn a() {}\n",
                "src/t.rs": "pub fn t() {}\n",
                "src/u.rs": "pub fn u() {}\n",
            }
            for name, text in sources.items():
                (repo / name).parent.mkdir(parents=True, exist_ok=True)
                (repo / name).write_text(text, encoding="utf-8")
            reads = defaultdict(int)
            original = Path.read_text

            def counted(path, *args, **kwargs):
                reads[path.resolve().relative_to(repo).as_posix()] += 1
                return original(path, *args, **kwargs)

            inventory = Inventory()
            with mock.patch.object(Path, "read_text", counted):
                walk(repo / "src/lib.rs", repo, inventory, production=True)
                first = dict(reads)
                walk(repo / "src/lib.rs", repo, inventory, production=True)
            self.assertEqual(first, {"src/lib.rs": 1, "src/a.rs": 1, "src/u.rs": 1})
            self.assertEqual(dict(reads), first)
            self.assertEqual(inventory.logical_modules, {(), ("a",), ("u",)})
            self.assertEqual(inventory.file_cfg_texts[repo / "src/u.rs"], {("unix",)})
            self.assertNotIn(repo / "src/t.rs", inventory.reached)

    def test_structure_totals_block_each_growth_and_accept_equal_or_lower(self):
        base = {
            "lib.rs": "mod db;\nmod services { pub mod discord; pub mod other; }\n",
            "db.rs": 'fn write() { sqlx::query("UPDATE turns SET a = 1"); sqlx::query("SELECT 1 FROM sessions FOR UPDATE"); }\n',
            "services/discord.rs": "use crate::db;\nstruct SharedData;\nfn one(shared: &SharedData) {}\n"
                                   "static A: Mutex<()> = Mutex::new(());\nfn call() { db::write(); }\n",
            "services/other.rs": "use crate::services::discord;\npub mod inner { pub fn x() {} }\nfn y() { discord::call(); }\n",
        }
        growth = [
            ("multi-area-tables", "services/other.rs", 'fn w() { sqlx::query("INSERT INTO turns (a) VALUES (1)"); }\n'),
            ("multi-area-tables", "services/other.rs",
             'fn purge(table: &str) { sqlx::query(&format!("DELETE FROM {table} WHERE a = 1")); }\nfn w() { purge("turns"); }\n'),
            ("multi-area-tables", "services/other.rs", 'fn w() { sqlx::query(r#"DELETE FROM "turns" WHERE a = 1"#); }\n'),
            ("multi-area-tables", "services/other.rs",
             'fn w(f: bool) { sqlx::query(if f { "SET LOCAL a = 1" } else { "DELETE FROM turns" }); }\n'),
            ("shared-data-functions", "services/other.rs", "fn two<F: Fn() -> u8>(f: F, s: &Arc<SharedData>) {}\n"),
            ("locked-statics", "services/other.rs", "static B: LazyLock<DashMap<u8, u8>> = LazyLock::new(d);\n"),
            ("largest-cycle-files", "db.rs", "fn back() { crate::services::discord::call(); }\n"),
        ]

        def measured(change=None):
            with TemporaryDirectory() as temporary:
                repo = Path(temporary)
                (repo / "src/services").mkdir(parents=True)
                (repo / "Cargo.toml").write_text('[package]\nname="fixture"\nversion="0.0.0"\n')
                for name, text in base.items():
                    extra = change[1] if change and change[0] == name else ""
                    (repo / "src" / name).write_text(text + extra)
                return analyze(repo, measure_structure=True)["structure"]

        old = measured()
        self.assertEqual(old["totals"], {"multi-area-tables": 0, "shared-data-functions": 1, "locked-statics": 1,
                                         "largest-cycle-files": 0})
        self.assertEqual(old["discord_two_hop"], {"modules": 2, "lines": 9})
        self.assertEqual(compare(old, old)["errors"], [])
        for metric, *change in growth:
            with self.subTest(metric, code=change[1]):
                grown = measured(change)
                self.assertIn(f"{metric}-growth", [row["code"] for row in compare(old, grown)["errors"]])
                self.assertEqual({name for name in old["totals"] if grown["totals"][name] != old["totals"][name]}, {metric})
                self.assertNotIn(f"{metric}-growth", [row["code"] for row in compare(grown, old)["errors"]])
        self.assertEqual((grown["largest_cycle_modules"], grown["totals"]["largest-cycle-files"]), (2, 2))

if __name__ == "__main__":
    unittest.main()
