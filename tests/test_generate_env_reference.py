import contextlib
import io
from collections.abc import Iterator
from pathlib import Path
import re
import sys
import tempfile
import textwrap
import unittest
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts"))

import generate_env_reference as gen  # noqa: E402


class BlankTestModulesTests(unittest.TestCase):
    def test_cfg_test_module_is_blanked_but_line_numbers_survive(self) -> None:
        source = textwrap.dedent(
            """\
            const KEEP_ENV: &str = "AGENTDESK_KEEP";

            #[cfg(test)]
            mod tests {
                const DROP_ENV: &str = "AGENTDESK_DROP";
                fn f() { let _ = std::env::var("AGENTDESK_DROP_READ"); }
            }
            fn after() { let _ = std::env::var("AGENTDESK_AFTER"); }
            """
        )
        blanked = gen.blank_test_modules(source)
        self.assertEqual(blanked.count("\n"), source.count("\n"))
        self.assertIn("AGENTDESK_KEEP", blanked)
        self.assertNotIn("AGENTDESK_DROP", blanked)
        self.assertIn("AGENTDESK_AFTER", blanked)
        after_line = blanked.splitlines().index('fn after() { let _ = std::env::var("AGENTDESK_AFTER"); }') + 1
        self.assertEqual(after_line, 8)

    def test_non_candidates_skip_line_scanning_and_preserve_offsets(self) -> None:
        fake = '// env::var("ADK_FAKE")'
        live = 'fn live() { std::env::var("ADK_LIVE"); }'
        with mock.patch.object(gen, "strip_line", wraps=gen.strip_line) as strip:
            for prefix in ("", "#[inline]\n", "fn cfg() {}\n"):
                source = f"{prefix}{fake}\n{live}\n"
                self.assertEqual(gen.blank_test_modules(source), source)
                self.assertEqual(
                    gen.blank_test_modules(source, keep_comments=False),
                    f"{prefix}{' ' * len(fake)}\n{live}\n",
                )
            self.assertEqual(strip.call_count, 0)
        gated = '#[cfg(test)]\nfn hidden() { env::var("ADK_HIDDEN"); }\n'
        blanked = gen.blank_test_modules(gated + live, keep_comments=False)
        self.assertNotIn("ADK_HIDDEN", blanked)
        self.assertEqual(blanked.index(live), len(gated))

    def test_not_test_cfg_module_is_kept(self) -> None:
        source = '#[cfg(not(test))]\nmod prod {\n    const X: &str = "AGENTDESK_PROD";\n}\n'
        self.assertIn("AGENTDESK_PROD", gen.blank_test_modules(source))

    def test_test_support_gated_module_is_blanked_and_its_negation_is_kept(self) -> None:
        for cfg, kept in (('any(test, feature = "test-support")', False), ('not(any(test, feature = "test-support"))', True)):
            source = f'#[cfg({cfg})]\nmod m {{\n    const X: &str = "AGENTDESK_GATED";\n}}\n'
            self.assertEqual("AGENTDESK_GATED" in gen.blank_test_modules(source), kept, cfg)


class PatternTests(unittest.TestCase):
    def test_read_const_and_helper_patterns(self) -> None:
        source = textwrap.dedent(
            """\
            const STAMP_ENV: &str = "AGENTDESK_STAMP";
            pub(crate) static OTHER: &'static str = "ADK_OTHER";
            fn f() {
                let _ = std::env::var("HOME");
                let _ = env::var_os(STAMP_ENV);
                let _ = explicit_env_path("AGENTDESK_PATHY");
                let _ = resolve_with_env_pg(pool, "ADK_CHANNEL");
                std::env::set_var("AGENTDESK_NOT_A_READ", "1");
            }
            """
        )
        literal = {m.group("name") for m in gen._LITERAL_READ_RE.finditer(source)}
        consts = {m.group("ident"): m.group("name") for m in gen._CONST_DEF_RE.finditer(source)}
        helpers = {m.group("name") for m in gen._HELPER_READ_RE.finditer(source)}
        self.assertEqual(literal, {"HOME"})
        self.assertEqual(consts, {"STAMP_ENV": "AGENTDESK_STAMP", "OTHER": "ADK_OTHER"})
        self.assertEqual(helpers, {"AGENTDESK_PATHY", "ADK_CHANNEL"})
        self.assertNotIn("AGENTDESK_NOT_A_READ", helpers)


class SourceTreeFixture(unittest.TestCase):
    """Render a scratch ``src/`` tree through the real file walk and renderer."""

    DEFINING = textwrap.dedent(
        """\
        /// `AGENTDESK_ALPHA` picks the alpha mode.
        pub const ALPHA_ENV: &str = "AGENTDESK_ALPHA";
        fn alpha() { let _ = std::env::var(ALPHA_ENV); }
        fn alpha_again() { let _ = std::env::var(ALPHA_ENV); }
        """
    )
    READER = 'fn beta() { let _ = std::env::var("AGENTDESK_BETA"); let _ = std::env::var("AGENTDESK_ALPHA"); }\n'

    @contextlib.contextmanager
    def source_tree(self, sources: list[tuple[str, str]]) -> Iterator[None]:
        with tempfile.TemporaryDirectory() as directory:
            self.root = Path(directory)
            for path, source in sources:
                self.write(path, source)
            with (
                mock.patch.object(gen, "REPO_ROOT", self.root),
                mock.patch.object(gen, "SRC_ROOT", self.root / "src"),
                mock.patch.dict(gen.DESCRIPTIONS, {"AGENTDESK_ALPHA": "`AGENTDESK_ALPHA` picks the alpha mode."}),
            ):
                yield

    def write(self, rel: str, text: str) -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    @contextlib.contextmanager
    def track_reads(self) -> Iterator[list[Path]]:
        reads: list[Path] = []
        real_read_text = Path.read_text

        def counting_read_text(path: Path, *args, **kwargs) -> str:
            reads.append(path.resolve())
            return real_read_text(path, *args, **kwargs)

        with mock.patch.object(Path, "read_text", counting_read_text):
            yield reads

    def collect_variables(self) -> dict[str, gen.Variable]:
        sources: dict[Path, str] = {}
        return gen.collect_variables(gen.production_rust_files(sources), sources)

    def render(self) -> str:
        return gen.render(self.collect_variables())

    def row(self, rendered: str, name: str) -> str:
        return next(line for line in rendered.splitlines() if line.startswith(f"| `{name}` |"))


class SourceTreeStabilityTests(SourceTreeFixture):
    def setUp(self) -> None:
        self.enterContext(self.source_tree([("src/config/alpha.rs", self.DEFINING), ("src/reader.rs", self.READER)]))

    def test_cfg_test_item_does_not_enter_production_reference(self) -> None:
        self.write("src/items.rs", '''
            #[cfg(test)]
            fn only_test() { let _ = std::env::var("ADK_TEST_ITEM"); }
            #[cfg(all(unix, test))]
            pub(crate) async fn helper() { env_flag("ADK_TEST_HELPER", false); }
            #[cfg(test)] const NAME: &str = "ADK_TEST_CONST";
            #[cfg(test)] static VALUE: &str = "ADK_TEST_STATIC";
            #[cfg(any(test, feature = "test-support"))]
            fn fixture() { env_flag("ADK_TEST_SUPPORT", false); }
            #[cfg(not(test))]
            fn prod() { env_flag("AGENTDESK_ITEM_PROD", false); }
            #[cfg(any(test, unix))]
            fn shared() { env_flag("AGENTDESK_ITEM_SHARED", false); }
            struct Fields { #[cfg(test)] probe: bool, live: bool }
            fn after_field() { env_flag("AGENTDESK_AFTER_FIELD", false); }
        ''')
        output = self.render()
        self.assertIn("AGENTDESK_ITEM_PROD", output)
        self.assertIn("AGENTDESK_ITEM_SHARED", output)
        self.assertIn("AGENTDESK_AFTER_FIELD", output)
        for name in ("ADK_TEST_ITEM", "ADK_TEST_HELPER", "ADK_TEST_CONST", "ADK_TEST_STATIC", "ADK_TEST_SUPPORT"):
            self.assertNotIn(name, output)

    def test_file_under_test_only_parent_mod_does_not_enter_production_reference(self) -> None:
        self.write("src/lib.rs", '#[cfg(any(test, feature = "test-support"))]\nmod fixture;\n')
        self.write("src/fixture.rs", 'fn f() { let _ = std::env::var("ADK_TEST_CHILD"); }\n')
        self.assertNotIn("ADK_TEST_CHILD", self.render())

    def test_stdout_reads_each_production_file_once(self) -> None:
        self.write("src/lib.rs", '#[cfg(test)]\nmod fixture;\nmod reader;\nfn f() { let _ = std::env::var("AGENTDESK_LIB"); }\n')
        self.write("src/fixture.rs", 'fn f() { let _ = std::env::var("ADK_TEST_CHILD"); }\n')
        stdout = io.StringIO()
        with self.track_reads() as reads, contextlib.redirect_stdout(stdout):
            self.assertEqual(gen.main(["--stdout"]), 0)
        output = stdout.getvalue()
        self.assertEqual(output, self.render())
        for name in ("AGENTDESK_LIB", "AGENTDESK_ALPHA", "AGENTDESK_BETA"):
            self.assertIn(name, output)
        self.assertNotIn("ADK_TEST_CHILD", output)
        for rel in ("src/lib.rs", "src/reader.rs", "src/config/alpha.rs"):
            self.assertEqual(reads.count((self.root / rel).resolve()), 1, rel)

    def test_read_patterns_only_scan_env_candidates(self) -> None:
        self.write("src/unrelated.rs", "const _: u8 = 0;\n" * 4096)
        self.write("src/gated.rs", '#[cfg(test)] fn hidden() { env::var("HIDDEN"); }\n')
        self.write("src/names.rs", 'pub const MODE_ENV: &str = "ADK_MODE";\n')
        self.write("src/consumer.rs", 'fn read() {\n    env::var(crate::names::MODE_ENV);\n    env::var("HOME");\n}\n')
        self.write("src/flags.rs", 'fn flags() {\n    env_flag(crate::names::MODE_ENV, false);\n    env_flag("ADK_FLAG", true);\n}\n')
        self.write("src/log.rs", 'fn log() {\n    EnvFilter::from_default_env();\n    EnvFilter::try_from_env("ADK_LOG");\n}\n')
        patterns = (
            "_LITERAL_READ_RE", "_CONST_READ_RE", "_HELPER_READ_RE",
            "_HELPER_CONST_READ_RE", "_ENV_FILTER_DEFAULT_RE", "_ENV_FILTER_NAMED_RE",
        )
        readers = {name: mock.Mock(wraps=getattr(gen, name)) for name in patterns}
        sources = {}
        files = gen.production_rust_files(sources)
        self.assertIn(self.root / "src/unrelated.rs", files)
        with mock.patch.multiple(gen, **readers):
            variables = gen.collect_variables(files, sources)
        for name, reader in readers.items():
            calls = reader.finditer.call_args_list
            self.assertTrue(calls, name)
            self.assertEqual(sum("env" not in call.args[0] for call in calls), 0, name)
        self.assertEqual(variables["ADK_MODE"].sites, [
            gen.Site("src/consumer.rs", 2, "read"),
            gen.Site("src/flags.rs", 2, "helper"),
            gen.Site("src/names.rs", 1, "const"),
        ])
        self.assertEqual(variables["HOME"].sites, [gen.Site("src/consumer.rs", 3, "read")])
        self.assertEqual(variables["ADK_FLAG"].sites, [gen.Site("src/flags.rs", 3, "helper")])
        self.assertEqual(variables["RUST_LOG"].sites, [gen.Site("src/log.rs", 2, "helper")])
        self.assertEqual(variables["ADK_LOG"].sites, [gen.Site("src/log.rs", 3, "helper")])

    def test_named_helper_argument_records_the_reader_file(self) -> None:
        self.write("src/names.rs", 'pub const FLAG_ENV: &str = "AGENTDESK_DYNAMIC";')
        self.write("src/consumer.rs", 'fn read() -> bool { crate::utils::env_flag(FLAG_ENV, false) }')
        for prefix in ("crate::names::", "super::", "self::"):
            suffix = prefix.split("::")[0]
            self.write(f"src/direct_{suffix}.rs", f'fn read() {{ std::env::var({prefix}FLAG_ENV); }}')
            self.write(f"src/helper_{suffix}.rs", f'fn read() {{ env_flag({prefix}FLAG_ENV, false); }}')
        row = self.row(self.render(), "AGENTDESK_DYNAMIC")
        self.assertIn("`src/names.rs`", row)
        self.assertIn("`src/consumer.rs`", row)
        for suffix in ("crate", "super", "self"):
            self.assertIn(f"`src/direct_{suffix}.rs`", row)
            self.assertIn(f"`src/helper_{suffix}.rs`", row)

    def test_cfg_test_list_elements_preserve_production_readers(self) -> None:
        for source in (
            'fn f(k: K) { match k { #[cfg(test)] K::T => true, _ => std::env::var("AGENTDESK_PROD_LIST").is_ok() } }',
            'fn f(#[cfg(test)] mut p: u8) { std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { K::Pair(#[cfg(test)] K::T, || std::env::var("AGENTDESK_PROD_LIST")); }',
            'fn f(k: K) { match k { #[cfg(test)] K::T => { env_flag("ADK_TEST_HIDDEN", false) }, _ => std::env::var("AGENTDESK_PROD_LIST").is_ok() } }',
            'fn f(k: K) { match k { #[cfg(test)] K::T => { env_flag("ADK_TEST_HIDDEN", false) } _ => std::env::var("AGENTDESK_PROD_LIST").is_ok() } }',
            '#[cfg(test)] #[inline] fn gone() { env_flag("ADK_TEST_HIDDEN", false); } fn kept() { std::env::var("AGENTDESK_PROD_LIST"); }',
            '#[cfg(test)] union Probe { byte: u8 } fn kept() { std::env::var("AGENTDESK_PROD_LIST"); }',
            '#[cfg(test)] gone! { env_flag("ADK_TEST_HIDDEN", false); } fn kept() { std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] if tests::bypass() { return; } std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] if let Some(p) = tests::probe() { return; } std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] { env_flag("ADK_TEST_HIDDEN", false); } #[cfg(not(test))] { std::env::var("AGENTDESK_PROD_LIST"); } }',
            'fn f() { #[cfg(test)] match tests::probe() { _ => {} } std::env::var("AGENTDESK_PROD_LIST"); }',
            'struct Fields { #[cfg(test)] pub probe: bool, live: field_type!(std::env::var("AGENTDESK_PROD_LIST")), }',
            'fn f() { #[cfg(test)] if tests::bypass() {} else if tests::probe() {} else { env_flag("ADK_TEST_HIDDEN", false); } std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] let probe = if tests::bypass() {} else { env_flag("ADK_TEST_HIDDEN", false); }; std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f(k: K) { match k { #[cfg(test)] K::T { field: _ } | K::U => env_flag("ADK_TEST_HIDDEN", false), _ => std::env::var("AGENTDESK_PROD_LIST").is_ok() } }',
            'fn f() { #[cfg(test)] for p in tests::probes() {} std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] while tests::bypass() {} std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] loop { break; } std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] K { field: 0 }.probe(env_flag("ADK_TEST_HIDDEN", false))?; std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] K { field: 0 } + env_flag("ADK_TEST_HIDDEN", false); std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f(k: i32) -> bool { match k { #[cfg(test)] 1 => { false } -1 => std::env::var("AGENTDESK_PROD_LIST").is_ok(), _ => false } }',
            'fn f(x: &mut bool) { #[cfg(test)] \'outer: loop { break; } *x = std::env::var("AGENTDESK_PROD_LIST").is_ok(); }',
            'fn f() { #[cfg(test)] \'b: {} &std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f(k: &K) -> bool { match k { #[cfg(test)] K::T => unsafe { false } &K::U => std::env::var("AGENTDESK_PROD_LIST").is_ok(), _ => false } }',
            'fn f(k: i32) -> bool { match k { #[cfg(test)] 1 => \'a: { false } -1 => std::env::var("AGENTDESK_PROD_LIST").is_ok(), _ => false } }',
            'fn f() { K { #[cfg(test)] probe: if tests::bypass() { false } else { env_flag("ADK_TEST_HIDDEN", false) }, live: std::env::var("AGENTDESK_PROD_LIST") }; }',
            'fn f() { #[cfg(test)] x = if tests::bypass() { false } else { env_flag("ADK_TEST_HIDDEN", false) }; std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f(k: K) -> bool { match k { #[cfg(test)] K::T => if tests::bypass() { false } else { env_flag("ADK_TEST_HIDDEN", false) }, _ => std::env::var("AGENTDESK_PROD_LIST").is_ok() } }',
            'fn f(k: K) -> bool { match k { #[cfg(test)] K::T { .. } if tests::bypass() => env_flag("ADK_TEST_HIDDEN", false), _ => std::env::var("AGENTDESK_PROD_LIST").is_ok() } }',
            'fn f() { #[cfg(test)] \'b: { false }.probe(env_flag("ADK_TEST_HIDDEN", false))?; std::env::var("AGENTDESK_PROD_LIST"); }',
            'fn f() { #[cfg(test)] hook(); if live { std::env::var("AGENTDESK_PROD_LIST"); } }',
            'fn f() { #[cfg(test)] if c { hook(); } if live { std::env::var("AGENTDESK_PROD_LIST"); } }',
            'fn f() { K { #[cfg(test)] probe: { false }, ..std::env::var("AGENTDESK_PROD_LIST") }; }',
            'fn f() { #[cfg(test)] \'b: { false }; std::env::var("AGENTDESK_PROD_LIST"); }',
        ):
            with self.subTest(source=source):
                self.write("src/list.rs", source)
                output = self.render()
                self.assertIn("AGENTDESK_PROD_LIST", output)
                self.assertNotIn("ADK_TEST_HIDDEN", output)

    def test_cfg_boundary_errors_abort_generation(self) -> None:
        for gated, message in (
            ('K::T => if c { a } else { TEST } &K::U => PROD, _ => 0', 'multiple match arms'),
            ("K::T => 'b: loop { break TEST; } &K::U => PROD, _ => 0", 'multiple match arms'),
            ('K::T => { TEST }.probe(PROD), _ => 0', 'before continuation'),
            ('K::T => { #[cfg(not(test))] PROD }, _ => 0', 'production cfg'),
        ):
            with self.subTest(gated=gated):
                self.write('src/boundary.rs', 'fn f() { match k { #[cfg(test)] ' + gated + ' } }')
                destination = self.root / 'env.md'
                destination.write_text('previous reference')
                with self.assertRaisesRegex(gen.ParseError, message):
                    gen.main(['--output', str(destination)])
                self.assertEqual(destination.read_text(), 'previous reference')

    def test_external_helper_names_survive_parser_migration(self) -> None:
        self.write("src/external.rs", '''
            fn read() { env_flag("COKACDIR_DEBUG", false); env_flag("REQUIRE_WAKE_WORD", true); }
        ''')
        output = self.render()
        for name in ("COKACDIR_DEBUG", "REQUIRE_WAKE_WORD"):
            self.assertIn(f"| `{name}` |", output)
            self.assertIn("`src/external.rs`", self.row(output, name))

    def test_removing_source_comments_leaves_output_unchanged(self) -> None:
        before = self.render()
        self.assertEqual(
            self.row(before, "AGENTDESK_ALPHA"),
            "| `AGENTDESK_ALPHA` | `src/config/alpha.rs`, `src/reader.rs` "
            "| `AGENTDESK_ALPHA` picks the alpha mode. |",
        )
        self.assertIsNone(re.search(r"\.rs:\d", before))
        self.write("src/config/alpha.rs", self.DEFINING.split("\n", 1)[1])
        self.write("src/reader.rs", "\n\n" + self.READER)
        self.assertEqual(self.render(), before)

    def test_variable_add_and_remove_change_output(self) -> None:
        before = self.render()
        self.write("src/reader.rs", self.READER + 'fn gamma() { let _ = std::env::var("AGENTDESK_GAMMA"); }\n')
        added = self.render()
        self.assertNotEqual(added, before)
        self.assertIn("| `AGENTDESK_GAMMA` | `src/reader.rs` |", added)
        self.write("src/reader.rs", 'fn beta() { let _ = std::env::var("AGENTDESK_ALPHA"); }\n')
        removed = self.render()
        self.assertNotEqual(removed, before)
        self.assertNotIn("AGENTDESK_BETA", removed)

    def test_defining_file_move_changes_output(self) -> None:
        before = self.render()
        (self.root / "src/config/alpha.rs").unlink()
        self.write("src/settings/alpha.rs", self.DEFINING)
        moved = self.render()
        self.assertNotEqual(moved, before)
        self.assertIn("`src/settings/alpha.rs`", self.row(moved, "AGENTDESK_ALPHA"))
        self.assertNotIn("src/config/alpha.rs", moved)


class RepositoryTests(SourceTreeFixture):
    def test_explicit_config_override_has_a_reference_description(self) -> None:
        variables = gen.collect_variables([REPO_ROOT / "src/config/config_path/selection.rs"])
        row = next(line for line in gen.render(variables).splitlines()
                   if line.startswith("| `AGENTDESK_CONFIG` |"))
        self.assertTrue(row.rsplit("|", 2)[1].strip(), row)

    def test_generated_doc_covers_known_variables(self) -> None:
        sources = [
            ("src/config/alpha.rs", self.DEFINING),
            ("src/reader.rs", 'fn read() { std::env::var(crate::config::alpha::ALPHA_ENV); }\n'),
            ("src/beta.rs", 'fn beta() { std::env::var("AGENTDESK_BETA"); }\n'),
        ]

        def render_tree(entries: list[tuple[str, str]]) -> str:
            with self.source_tree(entries), self.track_reads() as reads:
                output = self.render()
                self.assertEqual(reads.count((self.root / "src/reader.rs").resolve()), 1)
                return output

        first = render_tree(sources)
        self.assertIn("`src/reader.rs`", self.row(first, "AGENTDESK_ALPHA"))
        self.assertEqual(first, render_tree(sources[::-1]))

        variables = self.collect_variables()
        reference = gen.render(variables)
        project = {name for name in variables if name.startswith(gen.PROJECT_PREFIXES)}
        retired = {
            "AGENTDESK_RELAY_CIRCUIT_STAMP",
            "AGENTDESK_STALE_REPLAY_CHANNELS",
            "AGENTDESK_STALE_REPLAY_V1",
        }
        self.assertIsNone(re.search(r"\.rs:\d", reference))
        self.assertEqual(project & retired, set())
        required_project = set("""
            ADK_API_URL ADK_BUSY_INJECT ADK_BUSY_INJECT_DISCORD_CHANNELS
            ADK_BUSY_INJECT_STASH_CHANNELS ADK_CAMPAIGN_PHASE_NONCE ADK_CARGO_SLOT_HELD
            ADK_FORCE_LOCAL_MEMORY ADK_HERDR_ADMISSION ADK_IMSG_OBLIGATIONS ADK_INTAKE_ROUTING_MODE
            ADK_MACHINE_RESOURCE_RETENTION_DAYS ADK_OBSERVABILITY_COUNTER_SNAPSHOT_RETENTION_DAYS
            ADK_OBSERVABILITY_EVENTS_PATH ADK_OBSERVABILITY_EVENT_RETENTION_DAYS
            ADK_OBSERVABILITY_QUALITY_RETENTION_DAYS ADK_QUEUED_HEAD_INJECT ADK_SLO_ALERT_CHANNEL
            ADK_TURN_PRESENCE_TAIL AGENTDESK_AGY_ACP_RELAY_SPEC AGENTDESK_API_URL
            AGENTDESK_BINDING_CONTEXT AGENTDESK_CATCH_UP_POLL_SECS AGENTDESK_CATCH_UP_SCAN_PACE_MS
            AGENTDESK_CLAUDE_LIVE_BRIDGE_GUARD AGENTDESK_CLAUDE_SUBMIT_GUARD_CHANNEL_IDS
            AGENTDESK_CLAUDE_TUI_FOLLOWUP_REQUEUE AGENTDESK_CLUSTER_API_BASE_URL
            AGENTDESK_CODEX_DIRECT_TUI_HOOKS AGENTDESK_CODEX_DIRECT_TUI_SOURCE_MODE
            AGENTDESK_CODEX_FIRST_EVENT_TIMEOUT_SECS AGENTDESK_CODEX_LIVE_BRIDGE_GUARD
            AGENTDESK_CODEX_REASONING_EFFORT AGENTDESK_CODEX_TUI_WARM_FOLLOWUP AGENTDESK_CONFIG
            AGENTDESK_CSWAP_PATH AGENTDESK_DCSERVER_LABEL AGENTDESK_DCSERVER_LOG_MAX_BYTES
            AGENTDESK_DCSERVER_LOG_MAX_FILES AGENTDESK_DISCORD_API_BASE_URL
            AGENTDESK_DISCORD_HIGH_RISK_ENABLED AGENTDESK_E2E_CHANNEL_IDS AGENTDESK_E2E_CONTROL
            AGENTDESK_GH_PATH AGENTDESK_HEADLESS_DISCORD_NONCE AGENTDESK_HEADLESS_DURABLE_OUTBOX
            AGENTDESK_HOOK_RELAY_FAILURE_MARKER_WORKER AGENTDESK_HOOK_RELAY_NON_WAIT_WORKER
            AGENTDESK_IDENTITY AGENTDESK_INSTANCE_ID AGENTDESK_MALLOC_RELIEF
            AGENTDESK_MIGRATED_AGENTFACTORY_WORKDIR AGENTDESK_OBSIDIAN_AGENTS_SRC
            AGENTDESK_OBSIDIAN_SKILL_ROOT AGENTDESK_PRUNE_GLOBAL_SLASH_COMMANDS
            AGENTDESK_QUEUE_EXIT_CLEAR_RETRY_SECS AGENTDESK_REBIND_ORIGIN_DEADLINE_SECS
            AGENTDESK_RECOVERY_ANCHOR_REPOST AGENTDESK_RELEASE_TMUX_SESSION
            AGENTDESK_REPORT_CHANNEL_ID AGENTDESK_REPORT_PROVIDER AGENTDESK_REPO_DIR
            AGENTDESK_REVIEW_MCP_ALLOWLIST AGENTDESK_ROOT_DIR AGENTDESK_SCHEMA_AHEAD_HOLD
            AGENTDESK_SELF_WATCHDOG_MODE AGENTDESK_SINGLE_MESSAGE_PANEL AGENTDESK_SOURCE_ZPROFILE
            AGENTDESK_STATUS_INTERVAL_SECS AGENTDESK_TEST_AGY_LOGIN AGENTDESK_TEST_LEASE
            AGENTDESK_TEST_MANIFEST AGENTDESK_TEST_RUN AGENTDESK_TEST_RUNTIME AGENTDESK_TOKEN
            AGENTDESK_WORKSPACE_ROOT
        """.split())
        self.assertEqual(required_project - project, set())
        for removed in ("AGENTDESK_POLICY_HARDENING", "AGENTDESK_POLICY_TRUST_ENFORCE",
                        "AGENTDESK_POLICY_TRUST_OVERRIDE", "AGENTDESK_PYTHON3_PATH"):
            self.assertNotIn(removed, variables)
        self.assertIn("RUST_LOG", variables)
        # README used to document this one; nothing in src/ reads it.
        self.assertNotIn("AGENTDESK_SERVER_PORT", variables)
        for variable in variables.values():
            for site in variable.sites:
                self.assertFalse(site.path.startswith("target/"), site.path)
                self.assertNotIn("/tests/", site.path)


if __name__ == "__main__":
    unittest.main()
