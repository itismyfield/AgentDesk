"""Contract and mutation tests for the #5071 T2 intake-outbox done-writer gate."""

from __future__ import annotations

import importlib.util
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import check_durable_frontier_writer_call_sites as durable
from scripts import skip_pin_registry
from scripts.ci.script_check_registry import registry_text

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_intake_outbox_done_writer_call_sites.py"
PROOF_OWNER = "src/services/discord/runtime_bootstrap/intake_delivery_reconciler.rs"
SPEC = importlib.util.spec_from_file_location("intake_outbox_done_writer_guard", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)

CURRENT_EXPECTED_CALL_SITES = {
    "mark_done": {"src/services/cluster/intake_worker.rs": 1},
    "mark_done_from_delivery_proof": {PROOF_OWNER: 1},
}


def write(root: Path, rel: str, body: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")


class SourceContractTests(unittest.TestCase):
    def test_shared_skip_pin_is_the_only_path_and_count_source(self):
        self.assertIs(
            guard.PINNED_TEST_ONLY_MODULE_FILES,
            guard._SKIP_PIN.PINNED_TEST_ONLY_MODULE_FILES,
        )

    def test_scan_root_is_all_of_src(self):
        self.assertEqual(guard.SCAN_ROOT.as_posix(), "src")

    def test_ci_script_checks_runs_the_gate(self):
        """Check the gate command's wiring; this module's own invocation is not checkable here."""
        wiring = registry_text(ROOT)
        self.assertIn("scripts/check_intake_outbox_done_writer_call_sites.py", wiring)

    def test_allowlisted_symbol_is_imported_by_its_owner_function_file(self):
        worker = (ROOT / "src/services/cluster/intake_worker.rs").read_text(encoding="utf-8")
        self.assertIn("pub async fn run_intake_worker_tick<S: IntakeHost>(", worker)
        self.assertIn("mark_done(pool, row.id, claim_owner)", worker)


class DiscriminationTests(unittest.TestCase):
    def fixture(self, proof: bool = False) -> Path:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(
            root,
            "src/services/cluster/intake_worker.rs",
            "use crate::db::intake_outbox::{mark_done, mark_spawned};\n"
            "pub(crate) async fn run_intake_worker_tick(\n"
            "    pool: &PgPool,\n"
            "    http: &Arc<serenity::http::Http>,\n"
            "    shared: &Arc<SharedData>,\n"
            "    token: &str,\n"
            "    target_instance_id: &str,\n"
            "    provider: &str,\n"
            "    claim_owner: &str,\n"
            "    cancel: &AtomicBool,\n"
            ") -> Result<TickOutcome, sqlx::Error> {\n"
            "    let advanced = mark_done(pool, row.id, claim_owner).await?;\n"
            "    Ok(TickOutcome::Processed)\n"
            "}\n",
        )
        if proof:
            write(
                root,
                PROOF_OWNER,
                "use crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof;\n"
                "async fn reconcile_in_tx(\n"
                "    connection: &mut PgConnection,\n"
                "    outbox_id: i64,\n"
                "    cutoff: DateTime<Utc>,\n"
                ") -> Result<ReconcileOutcome, sqlx::Error> {\n"
                "    Ok(\n"
                "        if mark_done_from_delivery_proof(connection, outbox_id).await? {\n"
                "            ReconcileOutcome::Done\n"
                "        } else {\n"
                "            ReconcileOutcome::Unchanged\n"
                "        },\n"
                "    )\n"
                "}\n",
            )
        return root

    def run_guard(self, root: Path, expected=None) -> tuple[bool, str]:
        return guard.check(root, expected, pinned_test_only_files=frozenset())

    def test_baseline_fixture_is_green(self):
        ok, message = self.run_guard(self.fixture())
        self.assertTrue(ok, message)

    def test_only_writer_candidates_are_lexed_and_report_production_calls(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            write(root, "src/main.rs", "fn main() {}\n")
            write(root, "src/tests.rs", "fn probe() { intake_outbox::mark_done(); }\n")
            with patch.object(guard, "strip_source", wraps=guard.strip_source) as lex:
                ok, message = self.run_guard(root, {})
                self.assertTrue(ok, message)
                self.assertIn("scanned 1 Rust files under src/, skipped 1 test files", message)

            write(
                root,
                "src/receipt.rs",
                "// intake_outbox::mark_done();\n"
                'const EXAMPLE: &str = "intake_outbox::mark_done();";\n'
                "#[cfg(test)]\nfn probe() { intake_outbox::mark_done(); }\n"
                "fn receipt() { intake_outbox::mark_done(); }\n",
            )
            ok, message = self.run_guard(root, {})
            self.assertFalse(ok)
            self.assertEqual(
                message.splitlines()[:2],
                [
                    "FAIL: intake-outbox done writer call sites moved (expected 0, found 1).",
                    "  mark_done: UNLISTED call site in src/receipt.rs (1x)",
                ],
            )
            lex.assert_not_called()

    def test_script_process_exit_code_maps_failure(self):
        root = self.fixture()
        copied_script = root / "scripts/check_intake_outbox_done_writer_call_sites.py"
        copied_script.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(SCRIPT, copied_script)
        for name in ("test_only_module_skip_pin.py", "skip_pin_registry.py", "registration_fragments.py", "rust_cfg.py"):
            shutil.copy2(ROOT / "scripts" / name, root / "scripts" / name)
        shutil.copytree(ROOT / "scripts/test_only_module_skip_pin.d", root / "scripts/test_only_module_skip_pin.d")
        shutil.copy2(
            ROOT / "scripts/test_only_module_skip_pin_paths.py",
            root / "scripts/test_only_module_skip_pin_paths.py",
        )
        shutil.copy2(
            ROOT / "scripts/generate_inventory_docs.py",
            root / "scripts/generate_inventory_docs.py",
        )
        shutil.copy2(
            ROOT / "scripts/rust_lex.py",
            root / "scripts/rust_lex.py",
        )
        shutil.copy2(ROOT / "scripts/rust_cfg.py", root / "scripts/rust_cfg.py")
        declarations = []
        for index, rel in enumerate(sorted(guard.PINNED_TEST_ONLY_MODULE_FILES)):
            write(root, rel, "")
            declarations.append(
                f'#[cfg(test)]\n#[path = "{rel.removeprefix("src/")}"]\n'
                f"mod pinned_skip_{index};"
            )
        write(root, "src/pinned_skip_owner.rs", "\n".join(declarations))
        write(
            root,
            "src/services/cluster/receipt_sink.rs",
            "use crate::db::intake_outbox::mark_done;\n"
            "fn receipt() { mark_done(); }\n",
        )
        failing = subprocess.run(
            [sys.executable, str(copied_script)],
            cwd=root,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(failing.returncode, 0, failing.stdout + failing.stderr)
        self.assertIn("UNLISTED call site", failing.stderr)

    def test_allowlist_entry_deleted_is_fail_closed(self):
        expected = {**CURRENT_EXPECTED_CALL_SITES, "mark_done": {}}
        ok, message = self.run_guard(self.fixture(), expected)
        self.assertFalse(ok)
        self.assertIn("mark_done: UNLISTED call site", message)

        ok, message = self.run_guard(self.fixture(), {})
        self.assertFalse(ok)
        self.assertIn("mark_done: UNLISTED call site", message)

    def test_unlisted_writer_is_fail_closed(self):
        root = self.fixture()
        write(
            root,
            "src/services/cluster/receipt_sink.rs",
            "use crate::db::intake_outbox;\n"
            "fn receipt() { intake_outbox::mark_done(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "mark_done: UNLISTED call site in src/services/cluster/receipt_sink.rs (1x)",
            message,
        )

    def test_allowlist_path_typo_is_fail_closed(self):
        typo = {"mark_done": {"src/services/cluster/intake_wroker.rs": 1}}
        ok, message = self.run_guard(self.fixture(), typo)
        self.assertFalse(ok)
        self.assertIn("call site GONE from src/services/cluster/intake_wroker.rs", message)
        self.assertIn("UNLISTED call site in src/services/cluster/intake_worker.rs", message)

    def test_cfg_test_writer_call_is_not_a_production_site(self):
        root = self.fixture()
        write(
            root,
            "src/services/cluster/test_only.rs",
            "#[cfg(test)]\nmod tests { fn probe() { crate::db::intake_outbox::mark_done(); } }\n"
            "#[cfg(all(test, unix))]\nfn probe_all() { crate::db::intake_outbox::mark_done(); }\n",

        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)


    def test_production_possible_cfg_forms_are_scanned(self):
        for body in (
            "#[cfg(any(test, unix))] fn x(){crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof();}",
            "#[cfg_attr(test, allow(dead_code))] fn x(){crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof();}",
        ):
            root = self.fixture()
            write(root, "src/services/discord/cfg_writer.rs", body)
            ok, message = self.run_guard(root)
            self.assertFalse(ok)
            self.assertIn("mark_done_from_delivery_proof: UNLISTED call site", message)

    def test_test_support_gate_is_judged_on_the_composed_cfg(self):
        F = 'feature = "test-support"'
        call = "fn w() { crate::db::intake_outbox::mark_done(); }\n"
        comment_mounts = ("/* test-support helpers */ unix", 'any(test, feature = "production" /* "test-support" */)')
        feature_only = {
            "src/services/w.rs": [f"#[cfg(any(test, {F}))]\n#[cfg(not(test))]\n{call}",
                                  f"#[cfg(not(test))]\n#[cfg(any(test, {F}))]\n{call}",
                                  f"#[cfg_attr(test, cfg(any()))]\n#[cfg(any(test, {F}))]\n{call}",
                                  f"#[cfg(any(test, {F}))]\nmod m {{\n    #[cfg(not(test))]\n    {call}}}\n"],
            "src/services/seam.rs": [f"#[cfg(not(test))]\n{call}"],
            "src/services/plain.rs": [f"#[cfg(any(test, {F}))]\n{call}"],
            "src/services/attr.rs": [f"#[cfg(any(test, {F}))]\n{call}"],
            "src/services/both.rs": [call],
        }
        mounts = {"src/services/seam.rs": f"#[cfg(any(test, {F}))]\nmod seam;\n",
                  "src/services/plain.rs": "#[cfg(not(test))]\nmod plain;\n",
                  "src/services/attr.rs": "#[cfg_attr(test, cfg(any()))]\nmod attr;\n",
                  "src/services/both.rs": f"#[cfg(any(test, {F}))]\n#[cfg_attr(test, cfg(any()))]\nmod both;\n"}
        for predicate in comment_mounts:
            root = self.fixture()
            write(root, "src/lib.rs", f'#[cfg({predicate})]\n#[path = "helpers_tests.rs"]\npub mod helpers;\n')
            write(root, "src/helpers_tests.rs", call)
            with self.subTest(mount=predicate):
                self.assertIn("production module mounts basename test file", self.run_guard(root)[1])
        for rel, bodies in feature_only.items():
            for body in bodies:
                root = self.fixture()
                write(root, "src/services.rs", mounts.get(rel, "mod w;\n"))
                write(root, rel, body)
                negated = rel.endswith(("plain.rs", "attr.rs"))
                expected = "only in feature-linked builds" if negated else "mark_done: UNLISTED"
                with self.subTest(rel=rel, body=body):
                    self.assertIn(expected, self.run_guard(root)[1])
        for body in (f"#[cfg(any(test, {F}))]\n{call}", f"#[cfg(all(any(test, {F}), unix))]\n{call}"):
            root = self.fixture()
            write(root, "src/services/w.rs", body)
            with self.subTest(control=body):
                self.assertEqual(self.run_guard(root), (True, self.run_guard(root)[1]))
        root = self.fixture()
        write(root, "src/services.rs", f"#[cfg(any(test, {F}))]\n#[cfg_attr(test, allow(dead_code))]\nmod kept;\n")
        write(root, "src/services/kept.rs", call)
        ok, message = guard.check(root, None, pinned_test_only_files=frozenset({"src/services/kept.rs"}))
        self.assertTrue(ok, message)

    def test_lifetime_does_not_hide_later_fully_qualified_writer(self):
        root = self.fixture()
        write(
            root,
            "src/services/session_backend.rs",
            "fn receipt<'a>() { crate::db::intake_outbox::mark_done(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "mark_done: UNLISTED call site in src/services/session_backend.rs (1x)",
            message,
        )

    def test_future_proof_writer_activates_and_mutations_fail_closed(self):
        root = self.fixture(proof=True)
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)
        self.assertIn("2 production sites across 2 symbols", message)

        write(
            root,
            PROOF_OWNER,
            "use crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof;\n"
            "fn reconcile() {}\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("mark_done_from_delivery_proof: call site GONE", message)

        for body in (
            "use crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof; fn x(){mark_done_from_delivery_proof();}",
            "fn x(){crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof();}",
        ):
            root = self.fixture(proof=True)
            write(root, "src/services/discord/unlisted.rs", body)
            ok, message = self.run_guard(root)
            self.assertFalse(ok)
            self.assertIn("mark_done_from_delivery_proof: UNLISTED call site", message)

        root = self.fixture(proof=True)
        source = root / PROOF_OWNER
        moved = source.with_name("intake_delivery_reconciler_typo.rs")
        source.rename(moved)
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("mark_done_from_delivery_proof: UNLISTED call site", message)

    def test_proof_import_without_call_and_aliases_fail_closed(self):
        for body, problem in (
            (
                "use crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof; fn x(){}",
                "UNLISTED protected import",
            ),
            (
                "use crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof as finish; fn x(){finish();}",
                "ALIASED protected import",
            ),
        ):
            root = self.fixture()
            write(root, "src/services/discord/unlisted.rs", body)
            ok, message = self.run_guard(root)
            self.assertFalse(ok)
            self.assertIn(problem, message)

        root = self.fixture(proof=True)
        write(
            root,
            PROOF_OWNER,
            "use crate::db::intake_outbox_delivery_proof::mark_done_from_delivery_proof as finish; fn x(){finish();}",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("ALIASED protected import", message)

    def test_proof_owner_constant_mutation_is_not_followed_by_fixture(self):
        root = self.fixture(proof=True)
        original = guard.PROOF_OWNER
        guard.PROOF_OWNER = "src/services/discord/runtime_bootstrap/alternate_absent.rs"
        try:
            ok, message = self.run_guard(root)
        finally:
            guard.PROOF_OWNER = original
        self.assertFalse(ok)
        self.assertIn(
            f"mark_done_from_delivery_proof: UNLISTED protected import in {PROOF_OWNER}",
            message,
        )


class TransportLegacyInventoryTests(unittest.TestCase):
    """#5485 S2a: read-only shutdown transport + seven legacy writer adapters.

    The `legacy_*` spellings are a convention the compiler cannot enforce, so
    these enumerated assertions are the entire S2a enforcement surface (design
    `adapters.ownership_boundary`); field narrowing is S2b's job.
    """

    WORKER = ROOT / "src/services/cluster/intake_worker.rs"
    OWNER = ROOT / "src/services/discord/shared_state.rs"
    HOST = ROOT / "src/services/discord/shared_state/g7_host.rs"
    BOOTSTRAP = ROOT / "src/services/discord/runtime_bootstrap"
    RAW_STORE = re.compile(r"(shutting_down|restart_pending)\s*\.store\(")
    ADAPTER_STORE = re.compile(
        r"self\.(shutting_down|restart_pending)\.store\((\w+), Ordering::SeqCst\)"
    )
    RAW_WRITER_CLONE = re.compile(
        r"restart\.shutting_down\.clone\(\)|Arc::clone\(&[\w.]*restart\.shutting_down\)"
    )
    # Every `impl ShutdownReader`/`impl <Trait> for ShutdownReader` item head.
    READER_IMPL = re.compile(
        r"^impl(?:<[^>]*>)?\s+(?:(?P<trait>[^\s{]+)\s+for\s+)?ShutdownReader\b[^\n{]*\{", re.M
    )
    READER_DECL = re.compile(r"struct ShutdownReader\((?P<field>.*)\);")
    RAW_HANDLE = re.compile(r"self\.0(?!\.load\()")
    CHECKPOINT = re.compile(
        r"admission_action\(\s*(cancelled|&owner_cancelled),\s*"
        r"(shared|runtime\.shared)\.intake_lifecycle\(\),"
        r"\s*AdmissionCheckpoint::(\w+),"
    )
    # "<adapter> <caller basename> <field>=<value>..." in exact store order.
    ADAPTERS = """
        legacy_deferred_begin deferred_restart.rs shutting_down=true
        legacy_deferred_ack deferred_restart.rs restart_pending=true
        legacy_deferred_rollback deferred_restart.rs shutting_down=false restart_pending=false
        legacy_promotion_fence gateway_lease_recovery.rs restart_pending=true
        legacy_promotion_unfence gateway_lease_recovery.rs restart_pending=false
        legacy_lease_lost owner_execution.rs shutting_down=true restart_pending=true
        legacy_sigterm shutdown.rs shutting_down=true restart_pending=true
    """

    def item(self, text: str, signature: str) -> str:
        start = text.index(signature)
        return text[start : text.index("\n}\n", start)]

    def has_raw_writer_clone(self, path: Path) -> bool:
        text = path.read_text(encoding="utf-8")
        return "restart.shutting_down" in text and self.RAW_WRITER_CLONE.search(text) is not None

    def test_transport_legacy_lexical_inventory(self):
        worker = self.WORKER.read_text(encoding="utf-8")
        owner = self.OWNER.read_text(encoding="utf-8")

        entry = self.item(worker, "pub async fn run_intake_worker_tick<S: IntakeHost>(")
        self.assertIn("cancelled: &(dyn Fn() -> bool + Sync),", entry)
        self.assertRegex(
            entry,
            r"worker_tick\(\s*pool,\s*shared,\s*target_instance_id,"
            r"\s*provider,\s*claim_owner,\s*cancelled,\s*port,",
        )
        tick = self.item(worker, "async fn worker_tick<S: IntakeHost, T: From<WorkerTurn>>(")
        self.assertIn("cancelled: &(dyn Fn() -> bool + Sync),", tick)
        self.assertEqual(
            self.CHECKPOINT.findall(tick),
            [
                ("cancelled", "shared", "BeforeClaim"),
                ("cancelled", "shared", "AfterClaim"),
                ("&owner_cancelled", "runtime.shared", "AfterClaim"),
            ],
        )
        self.assertEqual(tick.count("admission_action("), 3)
        self.assertEqual(tick.count("release_cancelled_claim(pool, &row, claim_owner)"), 3)
        self.assertIn("let owner_shutdown = runtime.shared.shutdown_probe();", tick)
        self.assertIn("shared.intake_lifecycle().admission_is_fenced()", tick)
        self.assertIn("|| owner_shutdown();", tick)
        self.assertNotIn(".restart.", tick)

        loop_body = self.item(
            worker, "pub async fn run_intake_worker_loop<S: IntakeHost>("
        )
        self.assertNotIn("cancel: Arc<AtomicBool>", loop_body)
        self.assertIn("let cancelled = shared.shutdown_probe();", loop_body)
        self.assertNotIn(".restart.", loop_body)

        # The worker's host hands out the reader only as a closure that loads it.
        host = self.HOST.read_text(encoding="utf-8")
        probe = self.item(host, "fn shutdown_probe(&self) -> ShutdownProbe {")
        self.assertIn("let reader = self.restart.shutdown_reader();", probe)
        self.assertIn("Box::new(move || reader.load(Ordering::Acquire))", probe)
        self.assertNotIn("shutting_down", host)
        code = guard.strip_source(loop_body)
        self.assertRegex(
            code,
            r"\bloop\s*\{\s*if cancelled\(\)\s*\{[^{}]*\breturn;\s*\}\s*"
            r"let tick = worker_tick\(\s*&pool,\s*&shared,\s*&target_instance_id,"
            r"\s*&provider,\s*&claim_owner,\s*&cancelled,",
        )
        self.assertRegex(code, r"Ok\(TickOutcome::Cancelled\) => \{[^{}]*\breturn;\s*\}")
        self.assertRegex(
            code,
            r"if accept_wake\s*\{\s*wait_for_intake_work\(\s*wakeup\.changed\(\),\s*"
            r"&cancelled,\s*config\.busy_poll_interval,\s*sleep_for,\s*\)\s*\.await;\s*\}"
            r"\s*else\s*\{\s*wait_for_retry\(&cancelled, config\.busy_poll_interval, sleep_for\)"
            r"\.await;\s*\}\s*\}\s*$",
            "both waits must return to the loop's pre-tick cancellation check",
        )
        wake_wait = self.item(worker, "async fn wait_for_intake_work(")
        self.assertRegex(
            guard.strip_source(wake_wait),
            r"tokio::select!\s*\{\s*\(\) = wakeup => \{\},\s*"
            r"\(\) = wait_for_retry\(cancelled, cancel_interval, sleep_for\) => \{\},\s*\}\s*$",
        )
        retry_wait = self.item(worker, "async fn wait_for_retry(")
        self.assertIn("cancel_interval.max(MIN_SLICE).min(sleep_for)", retry_wait)
        self.assertRegex(
            guard.strip_source(retry_wait),
            r"while !cancelled\(\)\s*\{[\s\S]*?"
            r"tokio::time::sleep_until\(\(now \+ slice\)\.min\(deadline\)\)\.await;\s*\}\s*$",
        )

        with tempfile.TemporaryDirectory() as directory, patch.object(
            self, "RAW_WRITER_CLONE", wraps=self.RAW_WRITER_CLONE
        ) as pattern:
            path = Path(directory) / "writer.rs"
            path.write_text("restart.shutting_up.clone()", encoding="utf-8")
            self.assertFalse(self.has_raw_writer_clone(path))
            pattern.search.assert_not_called()
            path.write_text("restart.shutting_down_flag.clone()", encoding="utf-8")
            self.assertFalse(self.has_raw_writer_clone(path))
            for source in ("restart.shutting_down.clone()", "Arc::clone(&shared.restart.shutting_down)"):
                path.write_text(source, encoding="utf-8")
                self.assertTrue(self.has_raw_writer_clone(path), source)

        escapes = [
            str(path) for path in sorted((ROOT / "src").rglob("*.rs"))
            if self.has_raw_writer_clone(path)
        ]
        self.assertEqual(escapes, [], "four raw writer-capability escapes stay replaced")

        self.assert_reader_surface(owner)

        stores = 0
        rows = [line.split() for line in self.ADAPTERS.strip().splitlines()]
        for name, caller_file, *spec in rows:
            expected = [tuple(pair.split("=")) for pair in spec]
            body = self.item(owner, f"fn {name}(&self) {{").split("\n    }")[0]
            self.assertEqual(self.ADAPTER_STORE.findall(body), expected, name)
            self.assertEqual(owner.count(f"fn {name}(&self)"), 1, name)
            caller = (self.BOOTSTRAP / caller_file).read_text(encoding="utf-8")
            self.assertEqual(caller.count(f".{name}();"), 1, name)
            self.assertEqual(self.RAW_STORE.findall(caller), [], caller_file)
            stores += len(expected)
        self.assertEqual((len(rows), stores), (7, 10))
        # The lease-loss fence now lives behind the shared owner helper; the lease path must still reach it.
        lease = (self.BOOTSTRAP / "gateway_lease.rs").read_text(encoding="utf-8")
        self.assertEqual(lease.count("owner_execution::gateway_transport_lost(shared)"), 1)
        self.assertEqual(self.RAW_STORE.findall(lease), [], "gateway_lease.rs")

    def assert_reader_surface(self, owner: str) -> None:
        """Audit every `impl ... ShutdownReader`; first-block-only was #5831 P1-1."""
        code = "\n".join(l for l in owner.splitlines() if not l.lstrip().startswith("//"))
        decl = self.READER_DECL.search(code)
        self.assertIsNotNone(decl, "ShutdownReader tuple struct declaration")
        self.assertNotIn("pub", decl.group("field"), "wrapped handle stays a private field")
        inherent = []
        for header in self.READER_IMPL.finditer(code):
            head = header.group(0)
            body = code[header.end() : code.index("\n}\n", header.end())]
            self.assertEqual(self.RAW_HANDLE.findall(body), [], f"raw handle escapes {head}")
            self.assertNotIn("Arc<", body, f"writable handle re-exposed by {head}")
            if header.group("trait") is None:
                inherent.append(body)
        self.assertEqual(len(inherent), 1, "exactly one inherent impl ShutdownReader")
        self.assertEqual(inherent[0].count("fn "), 1)
        self.assertIn("fn load(&self, order: Ordering) -> bool {", inherent[0])
        for forbidden in ("fn store", "fn swap", "impl Deref", "impl AsRef", "impl From<"):
            self.assertNotIn(forbidden, code, f"ShutdownReader must not gain {forbidden}")
        self.assertEqual(code.count("ShutdownReader(self.shutting_down.clone())"), 1)

    def mutate(self, old: str, new: str) -> str:
        owner = self.OWNER.read_text(encoding="utf-8")
        self.assertIn(old, owner)
        return owner.replace(old, new, 1)

    def test_reader_surface_is_red_when_a_second_impl_adds_a_raw_accessor(self):
        with self.assertRaises(AssertionError):
            self.assert_reader_surface(
                self.mutate(
                    "impl RestartLifecycle {",
                    "impl ShutdownReader {\n"
                    "    pub(in crate::services) fn raw_handle(&self) -> Arc<AtomicBool> {\n"
                    "        self.0.clone()\n"
                    "    }\n"
                    "}\n\nimpl RestartLifecycle {",
                )
            )

    def test_reader_surface_is_red_when_the_wrapped_handle_field_goes_public(self):
        with self.assertRaises(AssertionError):
            self.assert_reader_surface(
                self.mutate(
                    "struct ShutdownReader(Arc<",
                    "struct ShutdownReader(pub(in crate::services) Arc<",
                )
            )


class SharedSkipRuleTests(unittest.TestCase):
    def test_repository_skips_match_data_resolver_pin_and_basename_rule(self):
        data = runpy.run_path(str(ROOT / "scripts/test_only_module_skip_pin_paths.py"))
        self.assertNotIn("PINNED_BASENAME_TEST_FILES", data)
        resolver = skip_pin_registry.load(ROOT).frozensets()[1]
        self.assertLessEqual(data["PINNED_RESOLVER_TEST_ONLY_FILES"], resolver)
        self.assertEqual(guard.PINNED_TEST_ONLY_MODULE_FILES, resolver)
        basename = {
            path.relative_to(ROOT).as_posix() for path in (ROOT / "src").rglob("*.rs")
            if path.name == "tests.rs" or path.name.endswith("_tests.rs")
        }
        files, skips = guard._SKIP_PIN.validated_scan_files(
            ROOT, guard.SCAN_ROOT, guard.is_test_file
        )
        self.assertEqual({path.relative_to(ROOT).as_posix() for path in skips}, basename | resolver)
        self.assertEqual(len(skips), len(basename) + len(resolver))
        self.assertTrue(set(files) - skips)

    def test_basename_rule_is_exact(self):
        for name in ("tests.rs", "a_tests.rs", "_tests.rs"):
            self.assertTrue(guard.is_test_file(name), name)
        for name in ("test.rs", "tests/mod.rs", "a_test.rs", "tests_pg.rs", "Tests.rs", "a_tests.RS"):
            self.assertFalse(guard.is_test_file(name), name)
        self.assertIs(guard.PINNED_TEST_ONLY_MODULE_FILES,
                      guard._SKIP_PIN.PINNED_RESOLVER_TEST_ONLY_FILES)
        self.assertFalse(hasattr(guard._SKIP_PIN, "PINNED_BASENAME_TEST_FILES"))

    def run_both_skip_gates(self, root, pinned):
        names = ("EXPECTED_CALL_SITES", "EXPECTED_RAW_ATOMIC_MUTATIONS",
                 "EXPECTED_BARE_REFERENCES", "EXPECTED_PINNED_USE_ALIASES",
                 "EXPECTED_DEFINITION_FILE_COUNTS")
        expected = {name: {} for name in names}
        expected["EXPECTED_CALL_SITES"] = {symbol: {} for symbol in durable.EXPECTED_CALL_SITES}
        with patch.multiple(durable, **expected):
            return (durable.check(root, pinned_test_only_files=pinned),
                    guard.check(root, {}, pinned_test_only_files=pinned))

    def test_new_basename_files_need_no_pin_change(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "#[cfg(test)] mod new_tests;\nfn main() {}\n")
        body = (
            "fn probe() { crate::write_delivered_frontier(); "
            "crate::db::intake_outbox::mark_done(); }\n"
        )
        for rel in ("src/new_tests.rs", "src/nested/tests.rs"):
            write(root, rel, body)
        before = (ROOT / "scripts/test_only_module_skip_pin.py").read_bytes()
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertTrue(ok, message)
        self.assertEqual(before, (ROOT / "scripts/test_only_module_skip_pin.py").read_bytes())

    def test_production_mod_mounts_of_basename_files_fail_without_pin(self):
        for declaration in (
            "mod hidden_tests;",
            '#[path="hidden_tests.rs"] mod helper;',
            '#[cfg(not(test))] mod hidden_tests;',
            '#[cfg(any(test, feature="x"))] mod hidden_tests;',
            '#[cfg(not(any(test, feature = "test-support")))] mod hidden_tests;',
            '// #[cfg(any(test, feature = "test-support"))]\n#[cfg(not(any(test, feature = "test-support")))] mod hidden_tests;',
            '#[cfg(all(unix /*, feature = "test-support", */))] mod hidden_tests;',
        ):
            with self.subTest(declaration=declaration):
                root = Path(tempfile.mkdtemp())
                self.addCleanup(shutil.rmtree, root)
                write(root, "src/main.rs", declaration + "\nfn main() {}\n")
                write(root, "src/hidden_tests.rs", "pub fn probe() {}\n")
                for ok, message in self.run_both_skip_gates(root, frozenset()):
                    self.assertFalse(ok, message)
                    self.assertIn("production module mounts basename test file", message)

    def test_test_support_gated_mounts_of_basename_files_pass(self):
        gate = 'any(test, feature = "test-support")'
        for cfg in (gate, f"all({gate}, unix)"):
            with self.subTest(cfg=cfg):
                root = Path(tempfile.mkdtemp())
                self.addCleanup(shutil.rmtree, root)
                write(root, "src/main.rs", f"#[cfg({cfg})] mod hidden_tests;\nfn main() {{}}\n")
                write(root, "src/hidden_tests.rs", "pub fn probe() {}\n")
                for ok, message in self.run_both_skip_gates(root, frozenset()):
                    self.assertTrue(ok, message)

    def test_scan_resolves_each_lexical_file_once(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "#[cfg(test)] mod hidden_tests;\nfn main() {}\n")
        write(root, "src/hidden_tests.rs", "pub fn probe() {}\n")
        pin = guard._SKIP_PIN
        with (
            patch.object(pin._INVENTORY, "test_only_module_files", return_value=set()),
            patch.object(pin._INVENTORY, "_module_file_declarations", return_value=[]),
            patch.object(Path, "resolve", autospec=True, side_effect=Path.resolve) as resolve,
        ):
            files, skips = pin.validated_scan_files(
                root, guard.SCAN_ROOT, guard.is_test_file, pinned_paths=()
            )
        hidden = root / "src/hidden_tests.rs"
        self.assertEqual(files, [hidden, root / "src/main.rs"])
        self.assertEqual(skips, frozenset({hidden}))
        self.assertCountEqual([call.args[0] for call in resolve.call_args_list], files)

    def test_basename_classifier_widening_is_rejected(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "fn main() {}\n")
        write(root, "src/helper_test.rs", "")
        with self.assertRaisesRegex(RuntimeError, "basename classifier differs"):
            guard._SKIP_PIN.validated_scan_files(
                root, guard.SCAN_ROOT, lambda name: name.endswith("_test.rs"), pinned_paths=()
            )

    def test_test_only_parents_and_nested_test_cfg_mounts_are_accepted(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", '#[cfg(test)] mod harness;\nfn main() {}\n'
              '#[cfg(all(test, unix))] mod nested { #[path="../hidden_tests.rs"] mod helper; }\n')
        write(root, "src/harness.rs", '#[path="hidden_tests.rs"] mod helper;\n')
        write(root, "src/hidden_tests.rs", "fn probe() {}\n")
        for ok, message in self.run_both_skip_gates(root, {"src/harness.rs"}):
            self.assertTrue(ok, message)

    def test_production_basename_mount_cannot_be_authorized_by_resolver_pin(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "mod hidden_tests;\nfn main() {}\n")
        write(root, "src/hidden_tests.rs", "pub fn probe() {}\n")
        for ok, message in self.run_both_skip_gates(root, {"src/hidden_tests.rs"}):
            self.assertFalse(ok, message)
            self.assertIn("production module mounts basename test file", message)

    def test_ungated_mount_of_imports_and_test_gated_modules_keeps_production_items_visible(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "mod hidden_tests;\nfn main() {}\n")
        gated = "use super::*;\n#[cfg(test)] mod tests { fn probe() {} }"
        write(root, "src/hidden_tests.rs", gated)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertTrue(ok, message)
        for tail in (" fn production() {}", "\nconst PRODUCTION: u8 = 1;"):
            with self.subTest(tail=tail):
                write(root, "src/hidden_tests.rs", gated + tail)
                for ok, message in self.run_both_skip_gates(root, frozenset()):
                    self.assertFalse(ok, message)
                    self.assertIn("production module mounts basename test file", message)


if __name__ == "__main__":
    unittest.main()
