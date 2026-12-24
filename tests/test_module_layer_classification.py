"""Recovery evidence privacy contracts for the singleton-scoped authority type."""
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from ci.rust_test_sources import rust_tokens


class RecoveryEvidencePrivacyTest(unittest.TestCase):
    def setUp(self):
        self.temporary = TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.scratch = Path(self.temporary.name)
        self.paths = {
            "module": ROOT / "src/domain/replay_evidence.rs",
            "recovery": ROOT / "src/domain/replay_evidence/recovery.rs",
            "root": ROOT / "src/domain/replay_evidence/recovery/root.rs",
            "root_issuer": ROOT / "src/services/replay_evidence/root_issuer.rs",
            "root_key": ROOT / "src/services/dcserver_singleton/issuer_key.rs",
        }
        for path in self.paths.values():
            self.assertTrue(path.is_file(), f"missing recovery authority source: {path}")

    def compile(self, body="", *, test=False):
        paths = {name: json.dumps(str(path)) for name, path in self.paths.items()}
        source = f"""
mod domain {{ #[path = {paths['module']}] pub(crate) mod replay_evidence; }}
mod services {{ pub(crate) mod dcserver_singleton {{
    #[path = {paths['root_key']}] pub(crate) mod issuer_key;
    #[cfg(unix)]
    pub(crate) fn owned(path: std::path::PathBuf, lock: std::sync::Arc<std::fs::File>) ->
        crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot {{
        crate::domain::replay_evidence::recovery::root::issuer::owned(
            issuer_key::SingletonRootKey(()), path, lock)
    }}
}}
}}
use domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use services::dcserver_singleton::issuer_key::SingletonRootKey;
fn positive_control(root: OwnedRuntimeRoot) {{
    let _ = root.covers(std::path::Path::new("/"));
}}
#[cfg(unix)]
fn singleton_positive_control(path: std::path::PathBuf, lock: std::sync::Arc<std::fs::File>) {{
    positive_control(services::dcserver_singleton::owned(path, lock));
}}
{body}
"""
        path = self.scratch / "recovery_privacy.rs"
        path.write_text(source)
        command = ["rustc", "--edition=2024", "--crate-type=lib", "--emit=metadata",
                   "--error-format=json", str(path), "--out-dir", str(self.scratch)]
        if test:
            command += ["--cfg", "test"]
        return subprocess.run(command, text=True, capture_output=True, timeout=30)

    def assert_compiles(self, **kwargs):
        result = self.compile(**kwargs)
        self.assertEqual(result.returncode, 0, result.stderr)

    def assert_refused(self, body, codes, **kwargs):
        result = self.compile(body, **kwargs)
        diagnostics = [json.loads(line) for line in result.stderr.splitlines() if line.startswith("{")]
        errors = [d for d in diagnostics if d.get("level") == "error" and d.get("code")]
        self.assertNotEqual(result.returncode, 0, "sibling unexpectedly acquired replay authority")
        self.assertTrue(errors, result.stderr)
        self.assertTrue(all(d["code"]["code"] in codes for d in errors), result.stderr)

    def assert_sealed_layout(self, values, *, fields=False, key=None, modules=()):
        self.assertEqual([values[i + 1] for i, value in enumerate(values) if value == "mod"], list(modules))
        if key:
            self.assertEqual(values, ["pub", "(", "crate", ")", "struct", key, "(",
                                      "pub", "(", "super", ")", "(", ")", ")", ";"])
        if fields:
            for i, value in enumerate(values):
                if value != "struct":
                    continue
                start = values.index("{", i)
                end, depth = start + 1, 1
                while depth:
                    depth += (values[end] == "{") - (values[end] == "}")
                    end += 1
                self.assertNotIn("pub", values[start + 1:end - 1], "evidence fields stay private to their issuing subtree")

    def test_real_issuer_compiles_only_in_the_original_observer_scope(self):
        self.assert_compiles()
        self.assert_compiles(test=True)

    def test_sibling_cannot_construct_replay_proofs_or_the_observer_key(self):
        self.assert_compiles()
        cases = {
            "root": 'fn sibling(path: std::path::PathBuf, lock: std::sync::Arc<std::fs::File>) { let _ = OwnedRuntimeRoot { root: path, _lock: lock }; }',
            "root_path": 'fn sibling(mut root: OwnedRuntimeRoot) { root.root = "/other".into(); }',
            "root_lock": 'fn sibling(mut root: OwnedRuntimeRoot, lock: std::sync::Arc<std::fs::File>) { root._lock = lock; }',
            "root_key": 'fn sibling() { let _ = SingletonRootKey(()); }',
            "wrong_root_key": 'fn sibling(path: std::path::PathBuf, lock: std::sync::Arc<std::fs::File>) { let _ = domain::replay_evidence::recovery::root::issuer::owned((), path, lock); }',
        }
        for name, body in cases.items():
            with self.subTest(name=name):
                codes = {"E0308"} if name.startswith("wrong_") else {"E0451", "E0423", "E0616"}
                if name == "wrong_root_key" and sys.platform == "win32":
                    codes = {"E0433"}
                self.assert_refused(body, codes)

    def test_replay_authority_has_no_default_clone_or_copy_escape(self):
        self.assert_compiles()
        for ty in ("OwnedRuntimeRoot", "SingletonRootKey"):
            bodies = {
                "default": f"fn sibling() {{ let _: {ty} = Default::default(); }}",
                "copy": f"fn need_copy<T: Copy>() {{}} fn sibling() {{ need_copy::<{ty}>(); }}",
            }
            if ty != "OwnedRuntimeRoot":
                bodies["clone"] = f"fn sibling(value: &{ty}) -> {ty} {{ Clone::clone(value) }}"
            for trait, body in bodies.items():
                with self.subTest(type=ty, trait=trait):
                    self.assert_refused(body, {"E0277"})
                    self.assert_refused(body, {"E0277"}, test=True)

    def test_authority_api_has_no_extra_factory_or_test_constructor(self):
        expected = {"module": Counter(), "recovery": Counter(),
                    "root": Counter(covers=1),
                    "root_issuer": Counter(owned=1), "root_key": Counter()}
        keys = {"root_issuer": "SingletonRootKey"}
        for name, path in self.paths.items():
            tokens = rust_tokens(path.read_text(), extended=True)
            values = [token.value for token in tokens if token.kind != "string"]
            self.assert_sealed_layout(values, fields=name == "root",
                                      key={"root_key": "SingletonRootKey"}.get(name),
                                      modules={"module": ("recovery",), "recovery": ("root",), "root": ("issuer",)}.get(name, ()))
            public = Counter()
            for i, value in enumerate(values):
                if value == "fn":
                    if name in keys:
                        self.assertEqual(values[i + 2], "(", "issuer requires its concrete private key")
                        first_end = values.index(",", i + 3)
                        self.assertEqual(values[i + 4:first_end], [":", keys[name]])
                    start = i - 1
                    while start >= 0 and values[start] not in {"{", "}", ";"}:
                        start -= 1
                    if "pub" in values[start + 1:i]:
                        public[values[i + 1]] += 1
                if value == "impl":
                    end = values.index("{", i)
                    self.assertNotIn("for", values[i:end], f"trait factory/replication impl in {path}")
            self.assertEqual(public, expected[name], f"unreviewed recovery authority factory in {path}")
            if name not in {"module", "recovery"}:
                for i, value in enumerate(values):
                    if value == "derive":
                        end = values.index(")", i)
                        allowed = {"Debug", "Clone"} if name == "root" else {"Debug"}
                        derives = {v for v in values[i + 2:end] if v != ","}
                        self.assertLessEqual(derives, allowed, f"authority derive in {path}")
            self.assertNotIn("macro_rules", values, f"generated authority API in {path}")
            self.assertNotIn("const", values, f"constant authority factory in {path}")
            self.assertNotIn("static", values, f"static authority factory in {path}")
            for i, value in enumerate(values[:-1]):
                if value == "!" and values[i + 1] in {"(", "{", "["} and i > 0:
                    self.assertFalse(values[i - 1].isidentifier(), f"macro-generated authority API in {path}")


if __name__ == "__main__":
    unittest.main()
