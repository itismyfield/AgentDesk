from __future__ import annotations

import contextlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "audit_state_lint_hardening.py"

_SPEC = importlib.util.spec_from_file_location("audit_state_lint_hardening", SCRIPT_PATH)
AUDIT = importlib.util.module_from_spec(_SPEC)
assert _SPEC.loader is not None
sys.modules[_SPEC.name] = AUDIT
_SPEC.loader.exec_module(AUDIT)


class TestRegionTests(unittest.TestCase):
    def classified_lines(self, source: str) -> set[int]:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.rs"
            path.write_text(source, encoding="utf-8")
            return AUDIT.test_region_lines(str(path))

    def test_cfg_test_attribute_marks_non_tests_module_as_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(test)]\nmod postgres_tests {\n    probe().unwrap();\n}\n"
        )

        self.assertIn(3, lines)

    def test_cfg_all_test_attribute_marks_module_as_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(all(test, unix))]\nmod platform_probes {\n    probe().unwrap();\n}\n"
        )

        self.assertIn(3, lines)

    def test_test_support_gate_marks_module_as_test_region_and_its_negation_does_not(self) -> None:
        gate = 'any(test, feature = "test-support")'
        for cfg, expected in ((gate, True), (f"not({gate})", False)):
            lines = self.classified_lines(f"#[cfg({cfg})]\nmod probes {{\n    probe().unwrap();\n}}\n")
            self.assertEqual(3 in lines, expected, cfg)

    def test_cfg_any_test_only_attribute_marks_module_as_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(any(test))]\nmod alternate_probes {\n    probe().unwrap();\n}\n"
        )

        self.assertIn(3, lines)

    def test_nested_all_any_test_attribute_marks_module_as_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(all(unix, any(test)))]\n"
            "mod nested_probes {\n    probe().unwrap();\n}\n"
        )

        self.assertIn(3, lines)

    def test_cfg_attr_with_effective_test_gate_marks_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg_attr(not(test), cfg(test))]\n"
            "mod conditional_probes {\n    probe().unwrap();\n}\n"
        )

        self.assertIn(3, lines)

    def test_cfg_attr_test_non_gate_remains_production_visible(self) -> None:
        lines = self.classified_lines(
            "#[cfg_attr(test, allow(dead_code))]\n"
            "mod conditional_lints {\n    production_probe().unwrap();\n}\n"
        )

        self.assertNotIn(3, lines)

    def test_not_test_predicates_remain_production_visible(self) -> None:
        for predicate in ("not(test)", "all(not(test), unix)"):
            with self.subTest(predicate=predicate):
                lines = self.classified_lines(
                    f"#[cfg({predicate})]\n"
                    "mod production_probes {\n    production_probe().unwrap();\n}\n"
                )

                self.assertNotIn(3, lines)

    def test_test_like_feature_string_remains_production_visible(self) -> None:
        lines = self.classified_lines(
            '#[cfg(feature = "test-tools")]\n'
            "mod feature_probes {\n    production_probe().unwrap();\n}\n"
        )

        self.assertNotIn(3, lines)

    def test_tests_module_name_remains_a_test_region(self) -> None:
        lines = self.classified_lines("mod tests {\n    probe().unwrap();\n}\n")

        self.assertIn(2, lines)

    def test_production_module_without_cfg_test_is_not_a_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(test)] fn inline_test_helper() {}\n"
            "mod production {\n    production_probe().unwrap();\n}\n"
        )

        self.assertNotIn(3, lines)

    def test_non_code_braces_do_not_extend_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(test)]\n"
            "mod postgres_tests {\n"
            "    let normal = \"{\";\n"
            "    let raw = r#\"}\"#;\n"
            "    let byte_raw = br#\"{\"#;\n"
            "    let character = '{';\n"
            "    // }\n"
            "    /* { */\n"
            "}\n"
            "fn production() {\n    production_probe().unwrap();\n}\n"
        )

        self.assertNotIn(11, lines)

    def test_single_line_test_module_does_not_extend_test_region(self) -> None:
        lines = self.classified_lines(
            "#[cfg(test)] mod inline_tests { fn probe() {} }\n"
            "fn production() {\n    production_probe().unwrap();\n}\n"
        )

        self.assertNotIn(3, lines)


class MigrationIntegerAuditTests(unittest.TestCase):
    def test_add_column_if_not_exists_integer_is_flagged(self) -> None:
        fixture = AUDIT.AddedLine(
            "migrations/postgres/0099_fixture.sql",
            7,
            "ALTER TABLE pr_tracking ADD COLUMN IF NOT EXISTS retry_count INTEGER NOT NULL DEFAULT 0;",
        )

        findings = AUDIT.audit_migration_integers([fixture])

        self.assertEqual(len(findings), 1)
        self.assertIn("retry_count INTEGER", findings[0])
        self.assertIn("use BIGINT", findings[0])


class SqlVersionDependentEscapeAuditTests(unittest.TestCase):
    CLEAN_RUST = 'fn noop() {}\n'
    CLEAN_SQL = "SELECT 1;\n"

    def audit(self, rust: str, sql: str, sql_name: str = "0999_fixture.sql") -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "src").mkdir()
            (root / "src" / "fixture.rs").write_text(rust, encoding="utf-8")
            (root / "migrations" / "postgres").mkdir(parents=True)
            (root / "migrations" / "postgres" / sql_name).write_text(sql, encoding="utf-8")
            findings, scanned = AUDIT.audit_sql_version_dependent_escapes(root)
        self.assertEqual(scanned, 2)
        return findings

    def test_vertical_tab_escape_in_e_string_fails_until_written_as_hex(self) -> None:
        cases = [
            ("rust string", 'fn q() {\n    query("SELECT BTRIM(k, E\' \\t\\\\f\\\\v\')");\n}\n', None, "src/fixture.rs:2"),
            ("rust raw string", 'const Q: &str = r#"\nWHERE k = E\'\\v\'"#;\n', None, "src/fixture.rs:2"),
            ("rust hex backslash", 'const Q: &str = "e\'\\x5cv\'";\n', None, "src/fixture.rs:1"),
            ("migration", None, "-- trims\nSELECT btrim(k, E' \\t\\v');\n", "0999_fixture.sql:2"),
            ("dollar-quoted body", None, "DO $$ BEGIN PERFORM E'\\v'; END $$;\n", "0999_fixture.sql:1"),
        ]
        for name, rust, sql, location in cases:
            with self.subTest(name):
                findings = self.audit(rust or self.CLEAN_RUST, sql or self.CLEAN_SQL)
                self.assertEqual(len(findings), 1, findings)
                self.assertIn(location, findings[0])
                fixed_rust = (rust or self.CLEAN_RUST).replace("\\v", "\\x0b").replace("\\x5cv", "\\x0b")
                fixed_sql = (sql or self.CLEAN_SQL).replace("\\v", "\\x0b")
                self.assertEqual(self.audit(fixed_rust, fixed_sql), [])

    def test_vertical_tab_outside_e_string_literals_is_not_flagged(self) -> None:
        cases = [
            ("rust comments", '// query("E\'\\\\v\'")\n/// "E\'\\\\v\'"\n/* "E\'\\\\v\'" */\nfn noop() {}\n', self.CLEAN_SQL),
            ("sql comment in rust string", 'const Q: &str = "-- E\'\\\\v\'\\nSELECT 1";\n', self.CLEAN_SQL),
            ("non-sql rust string", 'const P: &str = "C:\\\\vendor";\nconst T: &str = "ONE\'\\\\v\'";\n', self.CLEAN_SQL),
            ("escaped backslash", 'const Q: &str = "E\'\\\\\\\\v\'";\n', self.CLEAN_SQL),
            ("sql comments", self.CLEAN_RUST, "-- E'\\v'\n/* E'\\v' /* nested */ */\nSELECT 1;\n"),
            ("standard string", self.CLEAN_RUST, "SELECT '\\v', \"E'\\v\";\n"),
        ]
        for name, rust, sql in cases:
            with self.subTest(name):
                self.assertEqual(self.audit(rust, sql), [])

    def test_only_the_immutable_deploy_gate_migration_is_exempt(self) -> None:
        sql = "SELECT btrim(k, E'\\v');\n"
        self.assertEqual(self.audit(self.CLEAN_RUST, sql, "0100_block_untrusted_deploy_gate.sql"), [])
        self.assertEqual(len(self.audit(self.CLEAN_RUST, sql, "0186_fixture.sql")), 1)

    def test_current_tree_scans_runtime_sql_and_migrations_without_findings(self) -> None:
        findings, scanned = AUDIT.audit_sql_version_dependent_escapes(REPO_ROOT)
        rust, migrations = AUDIT.sql_escape_targets(REPO_ROOT)

        self.assertEqual(findings, [])
        self.assertIn(
            REPO_ROOT / "src/services/chat/watch/activity/unbound/live_publication.rs",
            rust,
        )
        self.assertIn(
            REPO_ROOT / "migrations" / "postgres" / "0100_block_untrusted_deploy_gate.sql",
            migrations,
        )
        self.assertEqual(scanned, len(rust) + len(migrations))

    def test_empty_root_fails_instead_of_passing(self) -> None:
        for target, rust, migrations in (
            (None, 0, 0),
            ("migrations/postgres/fixture.sql", 0, 1),
            ("src/fixture.rs", 1, 0),
        ):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                if target:
                    (root / target).mkdir(parents=True)
                findings, scanned = AUDIT.audit_sql_version_dependent_escapes(root)
                self.assertEqual(scanned, 0)
                self.assertEqual(findings, [
                    f"SQL escape audit found {rust} Rust and {migrations} migration files under {root}; "
                    "run it from the repository root"
                ])


KEPT_GUARD_ROW = "agentdesk kept::tests::kept_source_guard | include_str | fixture reason\n"
ALLOWLIST_HEADER = "# kept guards\n# <crate> <module path>::<test> | <tool> | <reason>\n"


class AuditRepoCase(unittest.TestCase):
    """Run the real script on a throwaway repository whose HEAD adds the given files."""

    BASE_FILES = {
        "src/lib.rs": "pub fn production() {}\n",
        "src/kept_tests.rs": "#[test]\nfn kept_source_guard() {\n    let _ = 1;\n}\n",
        "scripts/ci/source_text_guard_allowlist.txt": ALLOWLIST_HEADER + KEPT_GUARD_ROW,
        "migrations/postgres/0001_fixture.sql": "SELECT 1;\n",
    }

    def git(self, root: Path, *args: str) -> str:
        return subprocess.run(
            ["git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid", *args],
            cwd=root,
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()

    def write(self, root: Path, files: dict[str, str]) -> None:
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def run_audit(
        self,
        added: dict[str, str],
        *,
        base: bool = True,
        base_files: dict[str, str] | None = None,
    ) -> tuple[int, str]:
        """``base=False`` is a one-commit clone: no main, no origin/main and no HEAD^."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.git(root, "init", "-q", "-b", "work")
            self.write(root, {**self.BASE_FILES, **(base_files or {})})
            if base:
                self.git(root, "add", "-A")
                self.git(root, "commit", "-q", "-m", "base")
                base_sha = self.git(root, "rev-parse", "HEAD")
            self.write(root, added)
            self.git(root, "add", "-A")
            self.git(root, "commit", "-q", "-m", "change")
            env = {key: value for key, value in os.environ.items() if key != "AGENTDESK_AUDIT_BASE"}
            if base:
                env["AGENTDESK_AUDIT_BASE"] = base_sha
            result = subprocess.run(
                [sys.executable, str(SCRIPT_PATH)], cwd=root, env=env, capture_output=True, text=True
            )
        return result.returncode, result.stdout + result.stderr

    def assert_flagged(self, added: dict[str, str], needle: str) -> None:
        rc, output = self.run_audit(added)
        self.assertEqual(rc, 1, output)
        self.assertIn(needle, output)

    def assert_passes(self, added: dict[str, str]) -> None:
        rc, output = self.run_audit(added)
        self.assertEqual(rc, 0, output)


class ModuleLayerBaseTests(AuditRepoCase):
    def test_main_dispatch_compares_first_parent(self) -> None:
        with patch.object(sys, "path", [str(REPO_ROOT / "scripts"), *sys.path]):
            from audit_maintainability.checks.module_layer_gate import GateError, resolve_base

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.git(root, "init", "-q", "-b", "main")
            self.git(root, "commit", "-q", "--allow-empty", "-m", "base")
            base = self.git(root, "rev-parse", "HEAD")
            self.git(root, "commit", "-q", "--allow-empty", "-m", "head")
            head = self.git(root, "rev-parse", "HEAD")
            payload = root / "event.json"
            env = {"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
                   "GITHUB_EVENT_PATH": str(payload)}
            payload.write_text(json.dumps({"ref": "refs/heads/main"}), encoding="utf-8")
            self.assertEqual(resolve_base(root, env), {"mode": "dispatch", "base": base, "head": head})
            with self.assertRaises(GateError):
                resolve_base(root, {**env, "MODULE_LAYER_BASE_REF": head})
            payload.write_text(json.dumps({"ref": "refs/heads/feature"}), encoding="utf-8")
            self.assertEqual(resolve_base(root, env), {"mode": "self", "base": head, "head": head})
            payload.write_text(json.dumps({"ref": "refs/heads/main"}), encoding="utf-8")
            self.git(root, "checkout", "-q", "--detach", base)
            with self.assertRaisesRegex(GateError, r"unresolvable commit: HEAD\^1"):
                resolve_base(root, env)


class DiscordBoundaryAuditTests(AuditRepoCase):
    def run_boundary(self, files: dict[str, str]) -> tuple[int, str]:
        base = {
            "Cargo.toml": '[package]\nname = "agentdesk"\nversion = "0.1.0"\n\n'
                          '[workspace]\nmembers = [".", "crates/*"]\n\n'
                          '[workspace.dependencies]\nchat_sdk = { package = "serenity", version = "0.12" }\n\n'
                          '[dependencies]\nserenity = "0.12"\n',
            "crates/adk-chat/Cargo.toml": '[package]\nname = "adk-chat"\nversion = "0.1.0"\n\n'
                                          '[dependencies]\npoise = "0.7"\n',
            "crates/adk-chat/src/lib.rs": "",
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copytree(REPO_ROOT / "scripts", root / "scripts", ignore=shutil.ignore_patterns("__pycache__", "rust_test_relocations"))
            self.git(root, "init", "-q", "-b", "main")
            self.write(root, {**self.BASE_FILES, **base})
            self.git(root, "add", "-A")
            self.git(root, "commit", "-q", "-m", "base")
            self.write(root, files)
            env = {name: value for name, value in os.environ.items() if not name.startswith("GITHUB_")}
            env["MODULE_LAYER_BASE_REF"] = self.git(root, "rev-parse", "HEAD")
            result = subprocess.run(
                [sys.executable, "scripts/audit_maintainability.py", "--check"],
                cwd=root, env=env, capture_output=True, text=True,
            )
        return result.returncode, result.stderr

    def test_sdk_dependency_outside_allowed_manifests_is_rejected(self) -> None:
        cases = {
            "normal": ('[dependencies]\nserenity = "0.12"\n', "`serenity` declared in dependencies as `serenity`"),
            "dev": ('[dev-dependencies]\npoise = "0.7"\n', "`poise` declared in dev-dependencies as `poise`"),
            "target": ('[target."cfg(unix)".dependencies]\nserenity = "0.12"\n',
                       "`serenity` declared in dependencies as `serenity`"),
            "renamed": ('[dependencies]\nsdk = { package = "serenity", version = "0.12" }\n',
                        "`serenity` declared in dependencies as `sdk`"),
            "shared": ("[dependencies]\nchat_sdk.workspace = true\n",
                       "`serenity` declared in dependencies as `chat_sdk`"),
        }
        files = {}
        allowed = {"adk-discord": ('[dependencies]\npoise = "0.7"\n', "")}
        for name, (declaration, _) in {**cases, **allowed, "clean": ('[dependencies]\nserde = "1"\n', "")}.items():
            files[f"crates/{name}/Cargo.toml"] = (
                f'[package]\nname = "{name}"\nversion = "0.1.0"\n\n{declaration}'
            )
            files[f"crates/{name}/src/lib.rs"] = ""
        rc, output = self.run_boundary(files)
        self.assertEqual(rc, 1, output)
        for name, (_, message) in cases.items():
            self.assertIn(f"crates/{name}/Cargo.toml: Discord SDK {message}", output)
        self.assertEqual(output.count("Discord SDK `"), len(cases), output)

    def test_phone_card_answer_reaching_discord_is_rejected(self) -> None:
        routes = "src/server/routes"
        rejected = {
            f"{routes}/mobile/direct.rs": ("use crate::services::chat::button_cards::app;\n", "chat::button_cards"),
            f"{routes}/mobile/grouped.rs": (
                "use crate::services::chat::{\n    questions::Press,\n    session_choice::click,\n};\n",
                "chat::session_choice",
            ),
            f"{routes}/agents_turn_deliver.rs": ("struct Body(adk_discord::connect::Input);\n", "adk_discord"),
            f"{routes}/agents_turn_deliver/card.rs": (
                "fn probe() { crate::services::discord::receive(); }\n",
                "services::discord",
            ),
        }
        reaching = "use crate::services::chat::button_cards::app;\n"
        clean = {
            f"{routes}/mobile/cards.rs": "use crate::services::chat::cards::receipt::app;\n",
            f"{routes}/agents_turn_deliver/pg_tests.rs": reaching,
            f"{routes}/health_api.rs": reaching,
            f"{routes}/mobile/wording.rs": (
                '// chat::button_cards\nconst NOTE: &str = "services::discord and chat::session_choice";\n'
            ),
            "crates/adk-mobile/Cargo.toml": (
                '[package]\nname = "adk-mobile"\nversion = "0.1.0"\n\n'
                '[dependencies]\nadk-discord = { path = "../adk-discord" }\n'
            ),
            "crates/adk-mobile/src/lib.rs": "",
        }
        rc, output = self.run_boundary({**{name: text for name, (text, _) in rejected.items()}, **clean})
        self.assertEqual(rc, 1, output)
        self.assertIn(
            "crates/adk-mobile/Cargo.toml: Discord SDK `adk-discord` declared in dependencies as `adk-discord`", output
        )
        for name, (_, path) in rejected.items():
            self.assertIn(f"{name}: card answer route reaches Discord code: `{path}`", output)
        self.assertEqual(output.count("card answer route reaches Discord code"), len(rejected), output)

    def test_common_input_policy_reaching_discord_is_rejected(self) -> None:
        with patch.object(sys, "path", [str(REPO_ROOT / "scripts"), *sys.path]):
            from audit_maintainability.checks.module_layers import sdk_declarations

        admission = "src/services/chat/input/admission.rs"
        command = "src/services/chat/actions/text_command_match.rs"
        clear = "src/services/chat/actions/control/clear_audit.rs"
        ingress = "src/services/chat/queue/input_owner/ingress.rs"
        messenger = "src/services/chat/state/parts.rs"
        input_mod = "src/services/chat/input/mod.rs"
        chat_root = "src/adk_chat_lib.rs"
        manifest = "crates/adk-chat/Cargo.toml"
        files = {
            admission: (
                "use crate::services::{chat::input::receive, discord::events};\n"
                "fn probe() { let _ = poise::serenity_prelude::Message::default(); }\n"
                'const NOTE: &str = "adk_discord";\n'
            ),
            command: (
                "use adk_discord::connect::Command;\n"
                "use serenity::{model::channel::Message};\n"
            ),
            clear: "use crate::services::discord::clear;\n",
            ingress: "use super::receive::Click;\n",
            messenger: (
                "use poise::serenity_prelude as serenity;\n"
                "pub struct Messenger { pub turn_message: fn(&serenity::Message) }\n"
            ),
            input_mod: '#[path = "../../discord/receive.rs"] mod adapter;\n',
            chat_root: '#[cfg_attr(unix, path = "services/discord/receive/gate.rs")] mod gate;\n',
            "src/services/chat/input/portable.rs": (
                'const NOTE: &str = "discord/receive.rs";\n'
                "use crate::services::discord::events;\n"
            ),
            "src/services/discord/receive/gate.rs": "use poise::serenity_prelude::Message;\n",
            "src/services/chat/input/admission_tests.rs": "use serenity::model::channel::Message;\n",
            "Cargo.toml": '[workspace]\nmembers = ["crates/adk-chat"]\n',
            manifest: (
                '[package]\nname = "adk-chat"\nversion = "0.1.0"\n'
                '[dependencies]\npoise = "0.7"\n'
                '[dev-dependencies]\nadapter = { package = "adk-discord", path = "../adk-discord" }\n'
            ),
        }
        expected = {
            (source, f"common input policy reaches Discord code: `{path}`")
            for source, paths in {
                admission: ("input::receive", "services::discord", "poise", "serenity_prelude"),
                command: ("adk_discord", "serenity"),
                clear: ("services::discord",),
                ingress: ("super::receive",),
                messenger: ("poise", "serenity_prelude", "serenity"),
            }.items()
            for path in paths
        }
        expected.update({
            (input_mod, "common chat remounts Discord receive adapter"),
            (chat_root, "common chat remounts Discord receive adapter"),
            (manifest, "Discord SDK `adk-discord` declared in dev-dependencies as `adapter`"),
        })
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write(root, files)
            self.assertEqual(set(sdk_declarations(root)), expected)

    def test_common_outbound_rejects_discord_payload_and_links(self) -> None:
        with patch.object(sys, "path", [str(REPO_ROOT / "scripts"), *sys.path]):
            from audit_maintainability.checks.module_layers import sdk_declarations

        intent = "src/domain/outbound/intent.rs"
        policy = "src/domain/outbound/policy.rs"
        port = "src/domain/outbound/port.rs"
        assembly = "src/domain/outbound.rs"
        queue = "src/services/chat/queue/retained.rs"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write(root, {
                intent: "pub struct Intent { pub embed: Option<serde_json::Value> }",
                policy: "pub struct DiscordOutboundPolicy;",
                port: "fn discord_error_code() {}",
                assembly: "pub use policy::DiscordOutboundPolicy;",
                queue: 'fn url() { format!("https://discord.com/channels/{guild}/{channel}"); }',
                "src/services/discord/http.rs": 'fn url() { format!("https://discord.com/channels/{guild}/{channel}"); }',
                "src/services/chat/queue/retained_tests.rs": 'const URL: &str = "https://discord.com/channels/1/2";',
                "src/services/chat/queue/neutral.rs": '#[cfg(test)] mod tests { const URL: &str = "https://discord.com/channels/1/2"; }',
            })
            self.assertEqual(set(sdk_declarations(root)), {
                *((file, "common outbound uses Discord payload or names")
                  for file in (intent, policy, port, assembly)),
                (queue, "common chat constructs Discord post URL"),
            })
            self.write(root, {
                intent: "pub struct Intent { pub notice: Option<NoticeCard>, pub policy: OutboundPolicy }",
                policy: "pub struct OutboundPolicy;",
                port: "fn platform_error_code() {}",
                assembly: "pub use policy::OutboundPolicy;",
                queue: "fn url() { post_url(guild, channel, None); }",
            })
            self.assertEqual(set(sdk_declarations(root)), set())

    def test_common_card_parser_reaching_discord_is_rejected(self) -> None:
        with patch.object(sys, "path", [str(REPO_ROOT / "scripts"), *sys.path]):
            from audit_maintainability.checks.module_layers import sdk_declarations

        parser = "src/services/chat/a2ui/mod.rs"
        receipt = "src/services/chat/cards/receipt/app.rs"
        chat_root = "src/adk_chat_lib.rs"
        files = {
            parser: (
                "use crate::services::{discord::events, chat::a2ui::Surface};\n"
                "use crate::discord_a2ui::DiscordMessage;\n"
                "fn probe() { let _ = poise::serenity_prelude::Message::default(); }\n"
            ),
            receipt: (
                "use adk_discord::connect::Command;\n"
                "use serenity::{model::channel::Message};\n"
                "use crate::services::chat::a2ui::Control;\n"
            ),
            chat_root: (
                'mod chat { #[path = "../discord/a2ui/mod.rs"] mod a2ui; }\n'
                '#[cfg_attr(unix, path = "services/discord/a2ui/command.rs")] mod command;\n'
                '#[path = "services/discord/a2ui/render.rs"] mod discord_a2ui;\n'
            ),
            "src/services/chat/a2ui/portable.rs": (
                'const NOTE: &str = "DiscordMessage discord_a2ui services::discord poise serenity";\n'
                "#[cfg(test)] mod tests { use adk_discord::test_support; }\n"
            ),
            "src/services/chat/cards/receipt_tests.rs": "use poise::serenity_prelude::Message;\n",
            "src/services/discord/a2ui/render.rs": "use crate::services::chat::a2ui::Surface;\n",
        }
        expected = {
            (source, f"common card parser reaches Discord code: `{path}`")
            for source, paths in {
                parser: ("services::discord", "discord_a2ui", "DiscordMessage", "poise", "serenity_prelude"),
                receipt: ("adk_discord", "serenity"),
            }.items()
            for path in paths
        }
        expected.add((chat_root, "common chat remounts Discord card interpreter or command"))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write(root, files)
            self.assertEqual(set(sdk_declarations(root)), expected)
            self.write(root, {
                parser: "pub struct Surface;\n",
                receipt: "use crate::services::chat::a2ui::Surface;\n",
            })
            for mounted in ("mod", "command"):
                self.write(root, {chat_root: f'#[path = "services/discord/a2ui/{mounted}.rs"] mod adapter;\n'})
                self.assertEqual(set(sdk_declarations(root)), {
                    (chat_root, "common chat remounts Discord card interpreter or command"),
                })
            self.write(root, {
                chat_root: '#[path = "services/discord/a2ui/render.rs"] mod discord_a2ui;\n',
            })
            self.assertEqual(set(sdk_declarations(root)), set())

    def test_chat_provider_names_guard_blocks_unlisted_and_cap_excess(self) -> None:
        with patch.object(sys, "path", [str(REPO_ROOT / "scripts"), *sys.path]):
            from audit_maintainability.checks import structure_ratchet
            from audit_maintainability.checks.module_layers import sdk_declarations

        unlisted_enum = "src/services/chat/models.rs"
        unlisted_literal = "src/services/chat/actions/probe.rs"
        unlisted_bare = "src/services/chat/settings/bare.rs"
        allowed_file = "src/services/chat/actions/control.rs"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write(root, {
                unlisted_enum: "fn f(p: ProviderKind) -> bool { matches!(p, ProviderKind::Codex) }\n",
                unlisted_literal: 'fn f(x: &str) -> bool { matches!(x, "claude") }\n',
                unlisted_bare: "use ProviderKind::Antigravity;\nfn f(p: ProviderKind) -> bool { p == Antigravity }\n",
                allowed_file: (
                    "fn f(p: ProviderKind) -> bool {\n"
                    "    p == ProviderKind::Claude || p == ProviderKind::Codex\n"
                    "}\n"
                ),
                "src/services/chat/models/inline_tests_only.rs": (
                    "#[cfg(test)]\nmod tests {\n    fn f(p: ProviderKind) -> bool { p == ProviderKind::Codex }\n}\n"
                ),
                "src/services/chat/models/unit_tests.rs": (
                    "fn f(p: ProviderKind) -> bool { p == ProviderKind::Antigravity }\n"
                ),
            })
            findings = dict(sdk_declarations(root))
            self.assertEqual(
                set(findings),
                {unlisted_enum, unlisted_literal, unlisted_bare, allowed_file},
            )
            self.assertIn("allowlist cap 0", findings[unlisted_enum])
            self.assertIn("allowlist cap 0", findings[unlisted_literal])
            self.assertIn("allowlist cap 0", findings[unlisted_bare])
            self.assertIn("allowlist cap 1", findings[allowed_file])

            self.write(root, {
                unlisted_enum: "fn f() {}\n",
                unlisted_literal: "fn f() {}\n",
                unlisted_bare: "fn f() {}\n",
                allowed_file: "fn f(p: ProviderKind) -> bool { p == ProviderKind::Claude }\n",
            })
            self.assertEqual(set(sdk_declarations(root)), set())

            with patch.dict(
                structure_ratchet.CHAT_PROVIDER_NAME_ALLOWLIST,
                {
                    "src/services/other.rs": (1, "outside chat"),
                    "src/services/chat/bad_cap.rs": (0, "nonpositive cap"),
                    "src/services/chat/todo_reason.rs": (1, "TODO: explain later"),
                },
                clear=True,
            ):
                bad = dict(sdk_declarations(root))
                self.assertIn("src/services/other.rs", bad)
                self.assertIn("src/services/chat/bad_cap.rs", bad)
                self.assertIn("src/services/chat/todo_reason.rs", bad)

    def test_raw_discord_http_outside_discord_crate_is_rejected(self) -> None:
        source = (
            "pub async fn probe() {\n"
            "    let client = build_discord_reqwest_client();\n"
            "    let base = discord_api_base_url();\n"
            '    let url = discord_api_url(&base, "/users/@me");\n'
            "    let port = HttpOutbound::new(client, url, base);\n"
            "    let literal = HttpOutbound { client, token, discord_api_base };\n"
            "}\n"
        )
        rejected = ("src/services/chat/probe.rs", "crates/adk-chat/src/probe.rs")
        allowed = (
            "src/services/discord/probe.rs",
            "src/services/discord_http.rs",
            "src/server/routes/discord.rs",
        )
        rc, output = self.run_boundary({name: source for name in (*rejected, *allowed)})
        self.assertEqual(rc, 1, output)
        for path in rejected:
            for line in (2, 3, 4, 5, 6):
                self.assertIn(f"{path}:{line}: raw Discord HTTP outside src/services/discord", output)
        self.assertEqual(output.count("raw Discord HTTP outside"), 10, output)


class UnwrapPanicAuditTests(AuditRepoCase):
    def test_relocated_outbound_files_still_reject_unwrap(self) -> None:
        paths = (
            "src/services/discord/answer_port.rs",
            "src/services/discord/answer_port/agy.rs",
            "src/services/discord/answer_port/agy/recovery.rs",
            "src/services/discord/answer_port/attachment.rs",
            "src/services/discord/answer_port/repost.rs",
            "src/services/chat/finish/done_ledger.rs",
            "src/services/chat/recovery/restart_report_types.rs",
        )
        rc, output = self.run_audit({path: "fn probe() { Some(()).unwrap(); }\n" for path in paths})
        self.assertEqual(rc, 1, output)
        for path in paths:
            self.assertIn(f"{path}:1: new production unwrap/expect", output)

    def test_unwrap_panic_respects_inherited_module_cfg(self) -> None:
        directory = "services/discord/outbound"
        parent = f'#[path = "{directory}/parent.rs"]\nmod parent;\n'
        child = f"src/{directory}/probes.rs"
        source = (
            "fn probe() {\n"
            "    Some(()).unwrap();\n"
            '    Some(()).expect("fixture");\n'
            '    panic!("fixture");\n'
            "}\n"
        )
        cases = (
            ("test ancestor", "#[cfg(test)]\n" + parent, "", 0),
            ("production ancestor", parent, "", 1),
            ("mixed ancestors", "#[cfg(test)]\n" + parent, parent, 1),
            ("unreached child", "", "", 1),
        )
        for name, lib_parent, main_parent, expected_rc in cases:
            with self.subTest(name=name):
                rc, output = self.run_audit(
                    {child: source},
                    base_files={
                        "src/lib.rs": lib_parent,
                        "src/main.rs": main_parent + "fn main() {}\n",
                        f"src/{directory}/parent.rs": "mod probes;\n",
                    },
                )
                self.assertEqual(rc, expected_rc, output)
                if expected_rc:
                    self.assertIn(f"{child}:2: new production unwrap/expect", output)
                    self.assertIn(f"{child}:3: new production unwrap/expect", output)
                    self.assertIn(f"{child}:4: new production panic!", output)


class MutantHookAuditTests(AuditRepoCase):
    def test_mutant_env_in_production_code_fails(self) -> None:
        self.assert_flagged(
            {"src/lib.rs": 'pub fn production() {\n    let _ = std::env::var("ADK_NEW_MUTANT");\n}\n'},
            "src/lib.rs:2: new mutant env `ADK_NEW_MUTANT`",
        )

    def test_mutant_hook_fn_in_a_test_module_file_fails(self) -> None:
        # The generic form has no `mutant(` call text, so only rule B can catch it.
        for signature in ("fn mutant(name: &str)", "fn mutant<T: AsRef<str>>(name: T)"):
            with self.subTest(signature):
                self.assert_flagged(
                    {"src/owner/tests/mod.rs": f"pub(crate) {signature} -> bool {{\n    false\n}}\n"},
                    "src/owner/tests/mod.rs:1: new mutant hook fn `mutant`",
                )

    def test_env_rule_compares_whole_literal_values(self) -> None:
        prose = 'pub const HELP: &str =\n    r#"The switch "ADK_NEW_MUTANT" is no longer used."#;\n'
        self.assert_passes({"src/help.rs": prose})
        for literal in ('r#"ADK_NEW_MUTANT"#', '"ADK_NEW_MUTANT"'):
            with self.subTest(literal):
                self.assert_flagged(
                    {"src/help.rs": f"pub const KEY: &str = {literal};\n"},
                    "src/help.rs:1: new mutant env `ADK_NEW_MUTANT`",
                )

    def test_comments_naming_a_mutant_pass(self) -> None:
        self.assert_passes(
            {
                "src/lib.rs": (
                    "// ADK_OLD_MUTANT was removed with its mutant(\"x\") calls\n"
                    "/* \"ADK_OLD_MUTANT\" */\n"
                    "/// fn mutant(name: &str) is gone\n"
                    "pub fn production() {}\n"
                )
            }
        )

    def test_production_fn_ending_in_mutation_passes(self) -> None:
        self.assert_passes(
            {"src/lib.rs": "pub fn production() {}\npub fn begin_sink_delivery_mutation(seq: u64) -> u64 {\n    seq\n}\n"}
        )

    def test_reformatting_an_existing_hook_passes_but_a_second_read_fails(self) -> None:
        existing = {"src/lib.rs": 'pub fn production() {\n    let _ = std::env::var("ADK_OLD_MUTANT");\n}\n'}
        reformatted = 'pub fn production() {\n    let _old = std::env::var("ADK_OLD_MUTANT");\n}\n'
        rc, output = self.run_audit({"src/lib.rs": reformatted}, base_files=existing)
        self.assertEqual(rc, 0, output)
        rc, output = self.run_audit(
            {"src/lib.rs": reformatted[: -len("}\n")] + '    let _ = std::env::var("ADK_OLD_MUTANT");\n}\n'},
            base_files=existing,
        )
        self.assertEqual(rc, 1, output)
        self.assertIn("new mutant env `ADK_OLD_MUTANT`", output)

    def test_deleted_comments_and_strings_do_not_offset_a_new_hook(self) -> None:
        cases = {
            "env in a block comment": (
                '/*\nUse "ADK_NEW_MUTANT" for the experiment.\n*/\npub fn production() {}\n',
                'pub fn production() {\n    let _ = std::env::var("ADK_NEW_MUTANT");\n}\n',
                "new mutant env `ADK_NEW_MUTANT`",
            ),
            "fn in a block comment": (
                "/*\nfn mutant(name: &str) -> bool {\n*/\npub fn production() {}\n",
                "pub fn production() {}\nfn mutant(name: &str) -> bool {\n    false\n}\n",
                "new mutant hook fn `mutant`",
            ),
        }
        for name, (before, after, needle) in cases.items():
            with self.subTest(name):
                rc, output = self.run_audit({"src/lib.rs": after}, base_files={"src/lib.rs": before})
                self.assertEqual(rc, 1, output)
                self.assertIn(needle, output)

    def test_missing_diff_base_fails_instead_of_passing(self) -> None:
        rc, output = self.run_audit({"src/next.rs": "pub fn next() {}\n"}, base=False)
        self.assertNotEqual(rc, 0, output)
        self.assertIn("no diff base", output)


class SourceTextGuardAuditTests(AuditRepoCase):
    def test_source_reads_are_attributed_to_the_test_or_file(self) -> None:
        path = "src/owner/reader_tests.rs"
        source = (
            "#[test]\nfn guard() {\n"
            '    // include_str!("decoy.rs");\n'
            '    let _ = include_str!(\n        "lib.rs"\n    );\n}\n'
        )
        inline = "src/owner/session.rs"
        helper = '#[cfg(test)]\nmod probes {\n    fn inspect() { read_dir(REPO_ROOT.join("src")); }\n}\n'
        stale = '    let _ = include_bytes!("other.rs");'
        added = [AUDIT.AddedLine(path, n, text) for n, text in enumerate(source.splitlines(), 1)]
        added.append(AUDIT.AddedLine(path, 2, stale))
        added.append(AUDIT.AddedLine(inline, 3, helper.splitlines()[2]))
        with tempfile.TemporaryDirectory() as directory, contextlib.chdir(directory):
            self.write(Path("."), {**self.BASE_FILES, path: source, inline: helper})
            findings = AUDIT.audit_source_text_guards(added)
        self.assertEqual([finding.split(";")[0] for finding in findings], [
            *(f"{path}:{n}: include of a .rs file in test `guard`" for n in (4, 5, 6)),
            f"{path}:2: include of a .rs file in code outside any allowlisted guard's file",
            f"{inline}:3: source tree read in code outside any allowlisted guard's file",
        ])

    def test_a_new_test_reading_rust_source_fails(self) -> None:
        reads = {
            "include_str": '    let text = include_str!("lib.rs");\n',
            "include_bytes": '    let text = include_bytes!("lib.rs");\n',
            "rooted join on its own line": (
                '    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));\n'
                '    let text = std::fs::read_dir(root.join("src/owner"));\n'
            ),
            "multi-line include_str": '    let text = include_str!(\n        "lib.rs"\n    );\n',
            "lexer": "    let text = crate::test_support::strip_rust_comments(TEXT);\n",
            "manifest-rooted tree walk": (
                '    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));\n'
                '    let text = std::fs::read_dir(root.join("src"));\n'
            ),
            "root-constant tree walk": (
                "    let root = std::path::Path::new(crate::runtime_layout::REPO_ROOT);\n"
                '    let text = std::fs::read_dir(root.join("src"));\n'
            ),
            "cwd-relative read": '    let text = std::fs::read_to_string("src/lib.rs");\n',
            "split concat source path": (
                '    let text = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/", "lib.rs"));\n'
            ),
        }
        for name, body in reads.items():
            with self.subTest(name):
                self.assert_flagged(
                    {"src/owner/reader_tests.rs": f"#[test]\nfn new_guard() {{\n{body}}}\n"},
                    "in test `new_guard`",
                )

    def test_retargeting_an_existing_include_to_a_rust_file_fails(self) -> None:
        before = '#[test]\nfn data() {\n    let text = include_str!(\n        "data.txt"\n    );\n}\n'
        rc, output = self.run_audit(
            {"src/owner/data_tests.rs": before.replace("data.txt", "../lib.rs")},
            base_files={"src/owner/data_tests.rs": before},
        )
        self.assertEqual(rc, 1, output)
        self.assertIn("src/owner/data_tests.rs:4: include of a .rs file in test `data`", output)

    def test_nested_and_unfinished_function_ranges(self) -> None:
        source = (
            "trait Api { fn required(); }\n"
            "#[tokio::test]\nasync fn outer() {\n"
            '    fn inner() {\n        let _ = "fn fake() {";\n    }\n'
            '    let _ = include_str!("lib.rs");\n}\n'
            '#[test]\nfn unfinished() {\n    let _ = include_str!("other.rs");\n'
        )
        self.assertEqual(AUDIT.rust_test_functions(source), [
            (3, 8, "outer", True),
            (4, 6, "inner", False),
            (10, 11, "unfinished", True),
        ])

    def test_a_helper_reading_source_outside_a_kept_guard_file_fails(self) -> None:
        self.assert_flagged(
            {"src/owner/reader_tests.rs": 'const TEXT: &str = include_str!("../lib.rs");\n'},
            "src/owner/reader_tests.rs:1: include of a .rs file in code outside",
        )

    def test_the_listed_guard_and_its_file_helpers_may_read_source(self) -> None:
        kept = self.BASE_FILES["src/kept_tests.rs"].replace(
            "    let _ = 1;\n", '    let _ = include_str!("lib.rs");\n'
        )
        self.assert_passes(
            {"src/kept_tests.rs": kept + 'fn helper() -> &\'static str {\n    include_str!("lib.rs")\n}\n'}
        )
        self.assert_flagged(
            {"src/kept_tests.rs": kept + '#[test]\nfn other_guard() {\n    let _ = include_str!("lib.rs");\n}\n'},
            "in test `other_guard`",
        )

    def test_ordinary_tests_and_fixtures_pass(self) -> None:
        self.assert_passes(
            {
                "src/owner/plain_tests.rs": (
                    "// include_str!(\"lib.rs\") is not used here\n"
                    "#[test]\nfn plain() {\n"
                    '    let fixture = include_str!("../../tests/fixtures/upstream.rs");\n'
                    "    let dir = tempfile::tempdir().unwrap();\n"
                    '    let _ = (fixture, dir.path().join("src"), dir.path().join("src/x.rs"));\n'
                    '    let paths = serde_json::json!({"allowed_write_paths": ["src"]});\n'
                    '    assert_eq!(paths.to_string(), "src/x.rs");\n'
                    "}\n"
                ),
                "src/owner/prod.rs": (
                    "pub fn root() -> std::path::PathBuf {\n"
                    '    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")\n}\n'
                ),
            }
        )

    def test_split_fixture_paths_and_comment_only_crate_roots_pass(self) -> None:
        self.assert_passes(
            {
                "src/owner/split_tests.rs": (
                    "#[test]\nfn split() {\n"
                    '    let _ = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/", "upstream.rs"));\n'
                    "}\n"
                ),
                "src/owner/temp_tests.rs": (
                    '// example: env!("CARGO_MANIFEST_DIR")\n'
                    'const NOTE: &str = r#"env!("CARGO_MANIFEST_DIR")"#;\n'
                    "#[test]\nfn temp() {\n"
                    "    let tmp = tempfile::tempdir().unwrap();\n"
                    '    let _ = (NOTE, tmp.path().join("src"));\n'
                    "}\n"
                ),
            }
        )

    def test_root_tests_dir_and_the_lexer_file_are_checked(self) -> None:
        lexer = "pub(crate) fn strip_rust_comments(text: &str) -> String {\n    text.to_string()\n}\n"
        self.assert_passes({"src/test_support.rs": lexer})
        cases = {
            "tests/source.rs": 'const SOURCE: &str = include_str!("../src/lib.rs");\n#[test]\nfn new_guard() {}\n',
            "src/test_support.rs": lexer + '#[test]\nfn new_guard() {\n    let _ = include_str!("lib.rs");\n}\n',
        }
        for path, text in cases.items():
            with self.subTest(path):
                self.assert_flagged({path: text}, f"{path}:")

    def test_cli_reports_both_stale_guard_and_sql_escape(self) -> None:
        stale = "agentdesk gone::tests::removed_guard | direct | fixture reason\n"
        rc, output = self.run_audit(
            {"scripts/ci/source_text_guard_allowlist.txt": ALLOWLIST_HEADER + KEPT_GUARD_ROW + stale},
            base_files={"src/escape.rs": "const Q: &str = \"SELECT E'\\\\v'\";\n"},
        )
        self.assertEqual(rc, 1, output)
        self.assertIn("`removed_guard` names no fn", output)
        self.assertIn("src/escape.rs:1: E'' literal uses \\v", output)


class TestInflowAuditTests(AuditRepoCase):
    SOURCE_READER = ('#[test]\nfn source_reader() {\n'
                     '    let _ = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"));\n}\n')

    def test_new_test_file_reading_rust_source_fails(self):
        self.assert_flagged({"crates/member/src/reader_tests.rs": self.SOURCE_READER},
                            "source tree read in test `source_reader`")

    def test_adding_cases_to_an_existing_file_leaves_old_source_reads_alone(self):
        path = "src/owner/first_tests.rs"
        rc, out = self.run_audit({path: self.SOURCE_READER + "#[test]\nfn added() {}\n"},
                                 base_files={path: self.SOURCE_READER})
        self.assertEqual(rc, 0, out)


class SourceTextGuardAllowListFormatTests(unittest.TestCase):
    def findings(self, text: str) -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "allowlist.txt"
            path.write_text(text, encoding="utf-8")
            return AUDIT.load_source_guard_allowlist(path)[1]

    def test_well_formed_rows_pass(self) -> None:
        self.assertEqual(self.findings(ALLOWLIST_HEADER + KEPT_GUARD_ROW), [])

    def test_malformed_files_fail(self) -> None:
        cases = {
            "missing header": (KEPT_GUARD_ROW, "header comment"),
            "duplicate row": (ALLOWLIST_HEADER + KEPT_GUARD_ROW * 2, "listed twice"),
            "empty reason": (ALLOWLIST_HEADER + "agentdesk a::b | lexer |  \n", "needs a reason"),
            "unknown tool": (ALLOWLIST_HEADER + "agentdesk a::b | grep | why\n", "tool `grep`"),
            "comment after header": (ALLOWLIST_HEADER + "# late\n" + KEPT_GUARD_ROW, "expected `<crate>"),
            "blank row": (ALLOWLIST_HEADER + "\n" + KEPT_GUARD_ROW, "expected `<crate>"),
        }
        for name, (text, needle) in cases.items():
            with self.subTest(name):
                findings = self.findings(text)
                self.assertTrue(any(needle in finding for finding in findings), findings)

    def test_missing_file_fails(self) -> None:
        names, findings = AUDIT.load_source_guard_allowlist(Path("/nonexistent/allowlist.txt"))
        self.assertEqual(names, set())
        self.assertIn("missing", findings[0])


class MutantHookOldSnapshotTests(unittest.TestCase):
    def test_removed_line_without_a_readable_old_file_offsets_nothing(self) -> None:
        line = '    let _ = std::env::var("ADK_OLD_MUTANT");'
        added = [AUDIT.AddedLine("src/missing_fixture.rs", 1, line)]
        for rev in (None, "0" * 40):
            with self.subTest(rev=rev):
                removed = [AUDIT.RemovedLine("src/missing_fixture.rs", 1, line, rev)]
                findings = AUDIT.audit_mutant_hooks(added, True, removed)
                self.assertEqual(len(findings), 1, findings)
                self.assertIn("ADK_OLD_MUTANT", findings[0])


if __name__ == "__main__":
    unittest.main()
