from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from audit_maintainability.checks.module_layers import analyze
from audit_maintainability.checks.structure_ratchet import compare, renamed_modules


class ModuleRenameTests(unittest.TestCase):
    def revisions(self, *, extra_edge=False, split=False, reverse=False, rename=True, move_child=False):
        with TemporaryDirectory() as directory:
            repo = Path(directory).resolve()

            def git(*args):
                return subprocess.check_output(
                    ["git", "-C", str(repo), "-c", "user.name=fixture", "-c", "user.email=fixture@example.test", *args],
                    text=True,
                ).strip()

            git("init", "-q")
            shared = repo / "src/services/adapter"
            shared.mkdir(parents=True)
            (shared / "right.rs").write_text("pub fn run() { super::third::run(); }\n")
            (shared / "third.rs").write_text("pub fn run() { super::left::run(); }\n")
            graphs = []
            for index, name in enumerate(("discord", "chat")):
                root = "src/adk_chat_lib.rs" if index and rename else "src/adk_discord_lib.rs"
                if index and rename:
                    git("mv", "src/adk_discord_lib.rs", root)
                (repo / "Cargo.toml").write_text(f'[package]\nname="example"\nversion="0.1.0"\n[lib]\npath="{root}"\n')
                separate = split and index
                if move_child:
                    detail = repo / "src/services" / ("detail.rs" if index else "adapter/detail.rs")
                    if index:
                        git("mv", "src/services/adapter/detail.rs", "src/services/detail.rs")
                    else:
                        detail.write_text("pub fn detail() {}\n")
                (repo / root).write_text(
                    'pub mod services {\n    #[path = "adapter"]\n'
                    f'    pub mod {name} {{\n'
                    '        pub mod left;\n        pub mod right;\n        pub mod third;\n'
                    + ('        pub mod detail;\n' if move_child and not index else '')
                    + ('' if separate else '        pub mod context {}\n')
                    + '    }\n' + ('    pub mod context {}\n' if separate else '')
                    + ('    pub mod detail;\n' if move_child and index else '') + '}\n'
                )
                more = " super::third::run();" if extra_edge and index else ""
                (shared / "left.rs").write_text(f"pub fn run() {{ super::right::run();{more} }}\n")
                git("add", "-A")
                git("commit", "-qm", name)
                graphs.append(analyze(repo, measure_structure=True)["structure"])
            self.assertEqual([len(g["cyclic_edges"]) for g in graphs], [3, 3 + extra_edge])
            refs = ["HEAD~1", "HEAD"]
            if reverse:
                refs.reverse()
                graphs.reverse()
            moves = renamed_modules(repo, *refs, *graphs)
            return compare(*graphs, moves)["errors"]

    def test_crate_and_inline_module_rename_keeps_existing_cycle(self):
        self.assertEqual(self.revisions(), [])

    def test_extra_cyclic_edge_is_still_reported(self):
        errors = self.revisions(extra_edge=True)
        self.assertEqual([e["code"] for e in errors], ["new-cyclic-dependency"])
        self.assertIn("1 directed dependencies", errors[0]["message"])
        self.assertIn("chat::left -> src/adk_chat_lib.rs::crate::services::chat::third", errors[0]["message"])

    def test_split_or_merge_cannot_supply_a_prefix(self):
        for reverse in (False, True):
            with self.subTest(reverse=reverse):
                self.assertEqual([e["code"] for e in self.revisions(split=True, reverse=reverse)],
                                 ["new-cyclic-dependency"])

    def test_renamed_child_crossing_the_boundary_prevents_a_prefix_match(self):
        for reverse in (False, True):
            with self.subTest(reverse=reverse):
                errors = self.revisions(move_child=True, reverse=reverse)
                self.assertEqual([e["code"] for e in errors], ["new-cyclic-dependency"])

    def test_same_files_without_a_git_rename_are_not_evidence(self):
        self.assertEqual([e["code"] for e in self.revisions(rename=False)], ["new-cyclic-dependency"])


class ProviderNameTests(unittest.TestCase):
    def test_new_provider_name_outside_the_table_is_rejected(self):
        with TemporaryDirectory() as directory:
            repo = Path(directory).resolve()
            src = repo / "src"
            table = src / "domain/provider/mod.rs"
            dialect = src / "services/agy_acp/dialect.rs"
            for path in (table, dialect):
                path.parent.mkdir(parents=True)
                path.write_text("")
            (repo / "Cargo.toml").write_text('[package]\nname="sample"\nversion="0.1.0"\n')
            (src / "lib.rs").write_text("mod domain { mod provider; } mod services { mod agy_acp { mod dialect; } } mod probe;")
            (src / "main.rs").write_text("mod probe; fn main() {}")
            probe = src / "probe.rs"
            probe.write_text("")

            def snapshot():
                return analyze(repo, measure_structure=True)["structure"]

            base = snapshot()
            for path in (table, dialect):
                path.write_text('fn exempt(x: &str) -> bool { x == "claude" }')
            for expr, count in (
                ('id == ProviderKind::Codex', 1), ('x == "codex"', 1),
                ('match x { "claude" | "codex" => true, _ => false }', 2),
                ('x != "antigravity"', 1), ('ProviderKind::Claude == ProviderKind::Antigravity', 2),
                ('matches!(x, "claude")', 1), ('matches!(Some(x), None | Some("antigravity"))', 1),
                ('match Some(x) { Some("codex") => true, _ => false }', 1),
                ('match (x, 1) { ("codex", 1) => true, _ => false }', 1),
                ('match x { "codex" if x.len() > 1 => true, _ => false }', 1),
                ('{ if let Some("claude") = Some(x) { true } else { false } }', 1),
                ('x.eq("codex") || "claude".eq_ignore_ascii_case(x) || Some(x) == Some("antigravity")', 3),
                ('{ println!("codex"); let _ = json!({"provider": "codex"}); show(x, Some("claude")) }', 0),
                ('match x { "other" => Some("codex"), _ => Some(label("claude")) }.is_some()', 0),
                ('matches!(label("codex"), Some(_)) || x == label("claude") || x == "agy"', 0),
                ('{ use ProviderKind::{Claude, Codex}; id == Claude || id == Codex }', 2),
                ('{ use ProviderKind::*; matches!(id, Antigravity) }', 1),
                ('{ use ProviderKind::{Claude}; true }'
                 ' && { enum Other { Claude } use Other::*; matches!(Claude, Other::Claude) }', 0),
                ('x == r#"codex"# || x.as_bytes() == b"claude" || "codex".is_empty()', 0),
            ):
                with self.subTest(expr=expr):
                    probe.write_text('#[derive(PartialEq)] enum ProviderKind { Claude, Codex, Antigravity }\n'
                                     f'fn branch(x: &str, id: ProviderKind) -> bool {{ {expr} }}\n'
                                     '#[cfg(test)] fn only_test() { let _ = ProviderKind::Codex; }\n')
                    errors = compare(base, snapshot())["errors"]
                    self.assertEqual([e["code"] for e in errors], ["provider-names-growth"] if count else [])
                    if count:
                        self.assertIn(f"from 0 to {count}", errors[0]["message"])


class ChatProviderNameRatchetTests(unittest.TestCase):
    def _git(self, repo: Path, *args: str) -> str:
        return subprocess.check_output(
            ["git", "-C", str(repo), "-c", "user.name=fixture", "-c", "user.email=fixture@example.test", *args],
            text=True,
        ).strip()

    def _init_repo(self, repo: Path, files: dict[str, str]) -> dict:
        self._git(repo, "init", "-q")
        (repo / "Cargo.toml").write_text('[package]\nname="sample"\nversion="0.1.0"\n')
        for rel, content in files.items():
            path = repo / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        self._git(repo, "add", "-A")
        self._git(repo, "commit", "-qm", "base")
        return analyze(repo, measure_structure=True)["structure"]

    def test_cross_area_laundering_into_chat_is_rejected(self):
        with TemporaryDirectory() as directory:
            repo = Path(directory).resolve()
            base = self._init_repo(repo, {
                "src/lib.rs": "pub mod services { pub mod other; pub mod chat { pub mod alpha; } }\n",
                "src/services/other.rs": "pub fn branch(x: &str) -> bool { x == \"codex\" }\n",
                "src/services/chat/alpha.rs": "pub fn branch(_x: &str) -> bool { false }\n",
            })
            (repo / "src/services/other.rs").write_text("pub fn branch(_x: &str) -> bool { false }\n")
            (repo / "src/services/chat/alpha.rs").write_text("pub fn branch(x: &str) -> bool { x == \"codex\" }\n")
            head = analyze(repo, measure_structure=True)["structure"]
            errors = compare(base, head)["errors"]
            self.assertEqual([e["code"] for e in errors], ["chat-provider-names-growth", "chat-provider-name-added"])
            self.assertEqual(errors[1]["file"], "src/services/chat/alpha.rs")

    def test_intra_chat_file_laundering_is_rejected(self):
        with TemporaryDirectory() as directory:
            repo = Path(directory).resolve()
            base = self._init_repo(repo, {
                "src/lib.rs": "pub mod services { pub mod chat { pub mod alpha; pub mod beta; } }\n",
                "src/services/chat/alpha.rs": "pub fn branch(x: &str) -> bool { x == \"claude\" || x == \"codex\" }\n",
                "src/services/chat/beta.rs": "pub fn branch(x: &str) -> bool { x == \"claude\" }\n",
            })
            (repo / "src/services/chat/alpha.rs").write_text("pub fn branch(x: &str) -> bool { x == \"claude\" }\n")
            (repo / "src/services/chat/beta.rs").write_text("pub fn branch(x: &str) -> bool { x == \"claude\" || x == \"codex\" }\n")
            head = analyze(repo, measure_structure=True)["structure"]
            errors = compare(base, head)["errors"]
            self.assertEqual([e["code"] for e in errors], ["chat-provider-name-added"])
            self.assertEqual(errors[0]["file"], "src/services/chat/beta.rs")

    def test_renamed_chat_file_keeps_limit_and_blocks_equal_total_laundering(self):
        with TemporaryDirectory() as directory:
            repo = Path(directory).resolve()
            alpha_prefix = (
                "pub fn helper_a(v: usize) -> usize { v + 1 }\n"
                "pub fn helper_b(v: usize) -> usize { v + 2 }\n"
                "pub fn helper_c(v: usize) -> usize { v + 3 }\n"
                "pub fn helper_d(v: usize) -> usize { v + 4 }\n"
            )
            base = self._init_repo(repo, {
                "src/lib.rs": "pub mod services { pub mod chat { pub mod alpha; pub mod gamma; } }\n",
                "src/services/chat/alpha.rs": (
                    alpha_prefix + 'pub fn branch(x: &str) -> bool { x == "claude" }\n'
                ),
                "src/services/chat/gamma.rs": 'pub fn branch(x: &str) -> bool { x == "claude" || x == "codex" }\n',
            })
            self._git(repo, "mv", "src/services/chat/alpha.rs", "src/services/chat/beta.rs")
            (repo / "src/lib.rs").write_text(
                "pub mod services { pub mod chat { pub mod beta; pub mod gamma; } }\n"
            )
            self._git(repo, "add", "-A")
            self._git(repo, "commit", "-qm", "rename")
            head = analyze(repo, measure_structure=True)["structure"]
            moves = renamed_modules(repo, "HEAD~1", "HEAD", base, head)
            self.assertEqual(compare(base, head, moves)["errors"], [])

            (repo / "src/services/chat/gamma.rs").write_text('pub fn branch(x: &str) -> bool { x == "claude" }\n')
            (repo / "src/services/chat/beta.rs").write_text(
                alpha_prefix + 'pub fn branch(x: &str) -> bool { x == "claude" || x == "codex" }\n'
            )
            self._git(repo, "add", "-A")
            self._git(repo, "commit", "-qm", "launder-into-renamed-file")
            grown = analyze(repo, measure_structure=True)["structure"]
            grown_moves = renamed_modules(repo, "HEAD~2", "HEAD", base, grown)
            errors = compare(base, grown, grown_moves)["errors"]
            self.assertEqual([e["code"] for e in errors], ["chat-provider-name-added"])
            self.assertEqual(errors[0]["file"], "src/services/chat/beta.rs")
            self.assertIn("from 1 to 2", errors[0]["message"])
