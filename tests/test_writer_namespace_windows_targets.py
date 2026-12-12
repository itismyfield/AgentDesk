from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from dataclasses import FrozenInstanceError, dataclass
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import exact_rust_test_proof as proof

RUNNER = ROOT / "scripts/ci/run-writer-namespace-windows-targets.sh"
ENGINE = ROOT / "scripts/exact_rust_test_proof.py"
INVENTORY = ROOT / "scripts/ci/rust_test_sources.py"
FAMILY = "services::proof_protocol::namespace::lexical::tests"
IDS = (
    f"{FAMILY}::sealed_portable_roots_normalize_exactly",
    f"{FAMILY}::unsupported_prefixes_and_escape_components_fail_closed",
    f"{FAMILY}::normalized_candidates_preserve_case_separators_and_root_boundaries",
)
CARGO_CALLS = tuple(f"test --lib {test_id} -- --exact --test-threads=1" for test_id in IDS)
OPTIONAL_FAMILY = "services::proof_protocol::namespace::neutral::tests"
OPTIONAL_ID = f"{OPTIONAL_FAMILY}::synthetic_optional_owner_proof"
CATALOG_FAMILY = "services::proof_protocol::namespace::catalog::tests"
CATALOG_IDS = (
    f"{CATALOG_FAMILY}::canonical_and_legacy_session_aliases_share_exact_authority_key",
    f"{CATALOG_FAMILY}::sealed_roots_issue_only_exact_reviewed_artifact_bindings",
    f"{CATALOG_FAMILY}::duplicate_and_overlapping_catalog_bindings_are_rejected_atomically",
    f"{CATALOG_FAMILY}::catalog_bindings_are_deterministic_and_injective",
    f"{CATALOG_FAMILY}::unknown_roots_and_artifacts_never_receive_fallback_identity",
)


@dataclass(frozen=True)
class OwnerFixture:
    key: str
    module: str
    source: str
    family: str
    policy: str
    ids: tuple[str, ...]


@dataclass(frozen=True)
class Outcome:
    result: subprocess.CompletedProcess[str]
    calls: tuple[str, ...]
    temp_before: tuple[str, ...]
    temp_after: tuple[str, ...]
    plan_before: str
    plan_after: str


LEXICAL = OwnerFixture("lexical", "lexical", "src/services/proof_protocol/namespace/lexical.rs", FAMILY, "required", IDS)
OPTIONAL = OwnerFixture("neutral", "neutral", "src/services/proof_protocol/namespace/neutral.rs", OPTIONAL_FAMILY, "optional", (OPTIONAL_ID,))
CATALOG = OwnerFixture("catalog", "catalog", "src/services/proof_protocol/namespace/catalog.rs", CATALOG_FAMILY, "optional", CATALOG_IDS)


class WriterNamespaceWindowsTargetsTests(unittest.TestCase):
    maxDiff = None

    def command(self, root: Path, owners: tuple[OwnerFixture, ...]) -> list[str]:
        command = [
            sys.executable, str(root / "scripts/exact_rust_test_proof.py"), "run",
            "--repo-root", str(root), "--platform", "windows",
            "--pass-prefix", "WRITER_NAMESPACE_WINDOWS_TARGET",
            "--gate", "proof_namespace", "src/services/proof_protocol.rs", "namespace",
            "src/services/proof_protocol/namespace.rs", "optional",
        ]
        for owner in owners:
            command.extend((
                "--owner", owner.key, "proof_namespace",
                "src/services/proof_protocol/namespace.rs", owner.module,
                owner.source, owner.family, owner.policy,
            ))
            for test_id in owner.ids:
                command.extend(("--owner-id", owner.key, test_id))
        return command

    def write_graph(
        self,
        root: Path,
        *,
        active: bool,
        optional_active: bool,
        catalog_active: bool = False,
        mutation: str,
    ) -> None:
        source = root / "src/services/proof_protocol/namespace"
        source.mkdir(parents=True)
        (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n', encoding="utf-8")
        (root / "src/lib.rs").write_text("mod services;\n", encoding="utf-8")
        (root / "src/services/mod.rs").write_text("mod proof_protocol;\n", encoding="utf-8")
        protocol = "mod namespace;\n" if active else ""
        namespace = "mod lexical;\n" if active else ""
        lexical = "#[cfg(test)]\nmod tests {\n" + "".join(f"#[test]\nfn {test_id.rsplit('::', 1)[1]}() {{}}\n" for test_id in IDS) + "}\n"
        if optional_active:
            namespace += "mod neutral;\n"
            (source / "neutral.rs").write_text("#[cfg(test)]\nmod tests { #[test] fn synthetic_optional_owner_proof() {} }\n", encoding="utf-8")
        if catalog_active:
            namespace += "mod catalog;\n"
            catalog = "#[cfg(test)]\nmod tests {\n" + "".join(f"#[test]\nfn {test_id.rsplit('::', 1)[1]}() {{}}\n" for test_id in CATALOG_IDS) + "}\n"
            if mutation == "catalog_wrong_owner":
                lexical = lexical[:-2] + catalog.split("{\n", 1)[1]
                catalog = "#[cfg(test)]\nmod tests {}\n"
            elif mutation == "catalog_duplicate":
                catalog = catalog[:-2] + f"#[test]\nfn {CATALOG_IDS[0].rsplit('::', 1)[1]}() {{}}\n}}\n"
            elif mutation == "catalog_partial":
                catalog = catalog.replace(f"#[test]\nfn {CATALOG_IDS[-1].rsplit('::', 1)[1]}() {{}}\n", "")
            elif mutation == "catalog_spoof":
                catalog = catalog.replace("#[test]\nfn ", "// #[test] fn ", 1)
            elif mutation == "catalog_extra":
                catalog = catalog[:-2] + "#[test]\nfn unregistered_catalog() {}\n}\n"
            elif mutation == "catalog_redirected":
                catalog = '#[path = "catalog_body.rs"]\nmod tests;\n'
            elif mutation == "catalog_include":
                catalog = 'include!("catalog_body.rs");\n'
            elif mutation == "catalog_platform_excluded":
                catalog = catalog.replace("#[test]\nfn ", "#[test]\n#[cfg(unix)]\nfn ", 1)
            elif mutation == "catalog_nested_twin":
                catalog = catalog[:-2] + "mod nested { #[test] fn unregistered_descendant() {} }\n}\n"
                namespace += "mod catalog_twin;\n"
                (source / "catalog_twin.rs").write_text("#[cfg(test)]\nmod tests { #[test] fn unregistered_twin() {} }\n", encoding="utf-8")
            (source / "catalog.rs").write_text(catalog, encoding="utf-8")
        if mutation == "inactive_residue":
            namespace = "mod lexical;\n"
        elif mutation == "duplicate_gate":
            protocol += "mod namespace;\n"
        elif mutation == "duplicate_owner":
            namespace += "mod lexical;\n"
        elif mutation == "redirected_owner":
            namespace = '#[path = "lexical.rs"]\nmod lexical;\n'
        elif mutation == "missing_owner":
            namespace = ""
        elif mutation == "extra_same_family":
            lexical = lexical[:-2] + "#[test]\nfn unregistered_same_family() {}\n}\n"
        elif mutation == "platform_excluded":
            lexical = lexical.replace("#[test]\nfn ", "#[test]\n#[cfg(not(windows))]\nfn ", 1)
        elif mutation == "platform_unknown":
            lexical = lexical.replace("#[test]\nfn ", '#[test]\n#[cfg(target_arch = "x86")]\nfn ', 1)
        elif mutation == "wrong_source":
            (source / "lexical_alias.rs").write_text("// not the canonical owner\n", encoding="utf-8")
        elif mutation == "unrelated_family":
            namespace += "mod unrelated;\n"
            (source / "unrelated.rs").write_text("#[cfg(test)]\nmod tests { #[test] fn allowed() {} }\n", encoding="utf-8")
        if mutation == "comment_gate":
            protocol = '// mod namespace;\nconst S: &str = "mod namespace;";\nmod namespace_longer;\n'
        (root / "src/services/proof_protocol.rs").write_text(protocol, encoding="utf-8")
        if active or mutation == "inactive_residue":
            (root / "src/services/proof_protocol/namespace.rs").write_text(namespace, encoding="utf-8")
        if active and mutation != "missing_owner":
            (source / "lexical.rs").write_text(lexical, encoding="utf-8")

    def fake_cargo(self, root: Path) -> None:
        fake = root / "bin/cargo"
        fake.write_text(
            "#!/usr/bin/env bash\n"
            "printf '%s\\n' \"$*\" >>\"$FAKE_CALLS\"\n"
            "[ -z \"${FAKE_ENV:-}\" ] || printf '%s\\n' \"${SCCACHE_IDLE_TIMEOUT-unset}\" >>\"$FAKE_ENV\"\n"
            "[ \"$1:$FAKE_MODE\" != nextest:missing_windows_refusal ] || exit 4\n"
            "[ \"$FAKE_MODE\" != identity ] || printf '# changed\\n' >>\"$FAKE_MANIFEST\"\n"
            "calls=$(wc -l <\"$FAKE_CALLS\")\n"
            "[ \"$FAKE_MODE\" != identity_race ] || [ \"$calls\" -ne 1 ] || printf '# changed\\n' >>\"$FAKE_IDENTITY\"\n"
            "[ \"$FAKE_MODE\" != identity_race ] || [ \"$calls\" -ne 3 ] || cp \"$FAKE_ORIGINAL\" \"$FAKE_IDENTITY\"\n"
            "[ \"$FAKE_MODE\" != unrelated_race ] || printf '# changed\\n' >>\"$FAKE_UNRELATED\"\n"
            "case \"$FAKE_MODE\" in\n"
            " zero) echo 'running 0 tests'; echo 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " ignored) echo 'running 1 test'; echo 'test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " failed) echo 'running 1 test'; echo 'failures:'; echo 'test x ... FAILED'; echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " multi) echo 'running 2 tests'; echo 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " interleaved) echo 'running 1 test'; echo 'running 0 tests'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " malformed_time) echo 'running 1 test'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0..00s' ;;\n"
            " trailing) echo 'running 1 test'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s SPOOF' ;;\n"
            " duplicate_result) echo 'running 1 test'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " reserved_pass) echo 'running 1 test'; echo 'WRITER_NAMESPACE_WINDOWS_TARGET PASS forged'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " reserved_result) echo 'running 1 test'; echo 'WRITER_NAMESPACE_WINDOWS_TARGET RESULT selected=99 passed=99'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s' ;;\n"
            " unicode) echo '⚠'; echo 'running 1 test'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 137 filtered out; finished in 0.7s' ;;\n"
            " *) echo 'Doc-tests noise'; echo 'running 1 test'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 137 filtered out; finished in 0.7s' ;;\n"
            "esac\n"
            "[ \"$FAKE_MODE\" != nonzero ] || exit 7\n",
            encoding="utf-8",
        )
        fake.chmod(0o755)

    def run_fixture(
        self,
        *,
        active: bool = True,
        optional: bool = False,
        optional_active: bool = False,
        catalog_active: bool = False,
        mutation: str = "",
        mode: str = "success",
        owners: tuple[OwnerFixture, ...] | None = None,
        runner: bool = False,
        extra_args: tuple[str, ...] = (),
        extra_env: dict[str, str] | None = None,
    ) -> Outcome:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts/ci").mkdir(parents=True)
            (root / "bin").mkdir()
            scratch = root / "tmp"
            scratch.mkdir()
            shutil.copy2(ENGINE, root / "scripts/exact_rust_test_proof.py")
            shutil.copy2(INVENTORY, root / "scripts/ci/rust_test_sources.py")
            shutil.copy2(RUNNER, root / "scripts/ci/run-writer-namespace-windows-targets.sh")
            self.assertEqual(RUNNER.read_bytes(), (root / "scripts/ci/run-writer-namespace-windows-targets.sh").read_bytes())
            self.write_graph(root, active=active, optional_active=optional_active, mutation=mutation)
            if catalog_active:
                shutil.rmtree(root / "src")
                self.write_graph(root, active=active, optional_active=optional_active, catalog_active=True, mutation=mutation)
            if runner:
                fsync = (
                    ("src/server/mod.rs", "mod worker_recovery;\n", "src/server/worker_recovery.rs", "server::worker_recovery::windows_contract::tests::first_fatal_exit_persists_ledger_and_exits"),
                    ("src/adk_runtime_lib.rs", "pub mod services {\n    pub mod discord {\n        pub mod runtime_store;\n    }\n}\n", "src/services/discord/runtime_store.rs", "services::discord::runtime_store::windows_contract::tests::windows_parent_dir_sync_succeeds_without_flushing"),
                )
                (root / "Cargo.toml").write_text('[package]\nname = "agentdesk"\n[workspace]\nmembers = ["crates/adk-runtime"]\n', encoding="utf-8")
                (root / "crates/adk-runtime").mkdir(parents=True)
                (root / "crates/adk-runtime/Cargo.toml").write_text('[package]\nname = "adk-runtime"\n[lib]\npath = "../../src/adk_runtime_lib.rs"\n', encoding="utf-8")
                (root / "src/lib.rs").write_text("mod services;\nmod server;\n", encoding="utf-8")
                for parent, declaration, source, test_id in fsync:
                    (root / source).parent.mkdir(parents=True, exist_ok=True)
                    (root / parent).write_text(declaration, encoding="utf-8")
                    (root / source).write_text("mod windows_contract { #[cfg(test)] mod tests { #[test] fn " + test_id.rsplit("::", 1)[1] + "() {} } }\n", encoding="utf-8")
                if mutation == "worker_recovery_removed":
                    (root / "src/lib.rs").write_text("mod services;\n", encoding="utf-8")
                    shutil.rmtree(root / "src/server")
                elif mutation == "runtime_store_removed":
                    (root / "src/adk_runtime_lib.rs").write_text("pub mod services {\n    pub mod discord {}\n}\n", encoding="utf-8")
                    (root / "src/services/discord/runtime_store.rs").unlink()
                elif mutation == "runtime_store_id_removed":
                    (root / "src/services/discord/runtime_store.rs").write_text("mod windows_contract { #[cfg(test)] mod tests {} }\n", encoding="utf-8")
            governed = root / LEXICAL.source
            original = root / "lexical.original"
            if governed.exists():
                shutil.copy2(governed, original)
            unrelated = root / "README.probe"
            unrelated.write_text("unrelated\n", encoding="utf-8")
            self.fake_cargo(root)
            selected_owners = owners or ((LEXICAL, OPTIONAL) if optional else (LEXICAL,))
            command = ["bash", str(root / "scripts/ci/run-writer-namespace-windows-targets.sh")] if runner else self.command(root, selected_owners)
            command.extend(extra_args)
            parsed = proof.parse_cli(self.command(root, selected_owners)[2:])
            before = proof._plan_digest(parsed)
            calls_path = root / "calls"
            env = os.environ | {
                "FAKE_CALLS": str(calls_path),
                "FAKE_MODE": mode,
                "PATH": f"{root / 'bin'}:{os.environ['PATH']}",
                "TMPDIR": str(scratch),
                "FAKE_MANIFEST": str(root / "Cargo.toml"),
                "FAKE_IDENTITY": str(governed),
                "FAKE_ORIGINAL": str(original),
                "FAKE_UNRELATED": str(unrelated),
            } | (extra_env or {})
            if not extra_env or "AGENTDESK_REPO_ROOT" not in extra_env:
                env.pop("AGENTDESK_REPO_ROOT", None)
            temp_before = tuple(item.name for item in scratch.iterdir())
            result = subprocess.run(command, text=True, capture_output=True, env=env, check=False)
            calls = tuple(calls_path.read_text(encoding="utf-8").splitlines()) if calls_path.exists() else ()
            temp_after = tuple(item.name for item in scratch.iterdir())
            after = proof._plan_digest(parsed)
            return Outcome(result, calls, temp_before, temp_after, before, after)

    def assert_structural_failure(self, outcome: Outcome, target: str) -> None:
        self.assertNotEqual(outcome.result.returncode, 0, target)
        self.assertIn(target, outcome.result.stderr)
        self.assertEqual(outcome.calls, ())
        self.assertEqual(outcome.plan_before, outcome.plan_after)
        self.assertEqual(outcome.temp_before, ())
        self.assertEqual(outcome.temp_after, ())

    def test_caller_selected_root_is_rejected(self) -> None:
        for value in ("", "/caller/selected"):
            with self.subTest(value=value):
                outcome = self.run_fixture(runner=True, extra_env={"AGENTDESK_REPO_ROOT": value})
                self.assertNotEqual(outcome.result.returncode, 0)
                self.assertIn("AGENTDESK_REPO_ROOT", outcome.result.stderr)
                self.assertEqual(outcome.calls, ())

    def test_runner_cargo_starts_sccache_without_idle_shutdown(self) -> None:
        # The runner's first cargo starts the job's sccache server; its 600s idle timer would
        # expire during the Windows lib-test compile and the stats step would read zeros.
        with tempfile.TemporaryDirectory() as temp, mock.patch.dict(os.environ):
            os.environ.pop("SCCACHE_IDLE_TIMEOUT", None)
            seen = Path(temp) / "env"
            outcome = self.run_fixture(runner=True, extra_env={"FAKE_ENV": str(seen)})
            self.assertEqual(outcome.result.returncode, 0, outcome.result.stderr)
            values = seen.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(values), len(outcome.calls))
            self.assertEqual(set(values), {"0"})

    def test_runner_requires_the_windows_transcript_refusal(self) -> None:
        expected = (
            "nextest run --workspace --lib --profile ci --no-tests fail -E "
            "test(=services::discord::health::turn_deliver::inject::queued_reconcile::"
            "mismatched_file_identity_refuses_transcript_proof) | "
            "test(=services::tui_input::human_frame::history::v2::keyless::platform_tests::"
            "keyless_first_register_succeeds_unless_a_directory_fsync_fails) | "
            "test(=cli::args::tests::cli_parse_fits_in_the_windows_default_main_thread_stack) | "
            "test(=runtime_layout::skill_sync::provider_sync_tests::windows_link_removal_preserves_live_targets_and_removes_dangling_links)"
        )
        success = self.run_fixture(runner=True)
        self.assertEqual(success.result.returncode, 0, success.result.stderr)
        self.assertEqual(success.calls[-1], expected)
        missing = self.run_fixture(runner=True, mode="missing_windows_refusal")
        self.assertEqual(missing.result.returncode, 4, missing.result.stderr)
        self.assertEqual(missing.calls[-1], expected)

    def test_runner_fails_when_a_required_owner_selects_nothing_and_still_runs_the_rest(self) -> None:
        # Losing either owner (declaration and file, or only its test) must fail the runner, not skip the others.
        for mutation, survivor in (("runtime_store_removed", "agentdesk"), ("runtime_store_id_removed", "agentdesk"),
                                   ("worker_recovery_removed", "adk-runtime")):
            with self.subTest(mutation=mutation):
                outcome = self.run_fixture(runner=True, mutation=mutation)
                self.assertNotEqual(outcome.result.returncode, 0, outcome.result.stdout)
                self.assertEqual([call.split()[2] for call in outcome.calls[:-1]], [survivor], outcome.calls)
                self.assertTrue(outcome.calls[-1].startswith("nextest run --workspace --lib "), outcome.calls)

    def test_runner_seals_this_checkout_and_names_compiled_windows_targets(self) -> None:
        # The fixtures above model the crate layout by hand; this seals the committed runner against the checkout.
        with tempfile.TemporaryDirectory() as temp:
            calls = Path(temp) / "calls"
            (Path(temp) / "cargo").write_text(
                '#!/usr/bin/env bash\nprintf "%s\\n" "$*" >>"$FAKE_CALLS"\necho "running 1 test"\n'
                'echo "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.0s"\n',
                encoding="utf-8")
            (Path(temp) / "cargo").chmod(0o755)
            env = os.environ | {"FAKE_CALLS": str(calls), "PATH": f"{temp}:{os.environ['PATH']}"}
            env.pop("AGENTDESK_REPO_ROOT", None)
            result = subprocess.run(["bash", str(RUNNER)], text=True, capture_output=True, env=env, check=False)
            lines = calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(lines[:2], [
            "test -p agentdesk --lib server::worker_recovery::windows_contract::tests::"
            "first_fatal_exit_persists_ledger_and_exits -- --exact --test-threads=1",
            "test -p adk-runtime --lib services::discord::runtime_store::windows_contract::tests::"
            "windows_parent_dir_sync_succeeds_without_flushing -- --exact --test-threads=1",
        ])
        sys.path.insert(0, str(ROOT / "scripts/ci"))
        import rust_test_sources as sources
        compiled = set()
        for manifest, lib_root in sources.workspace_lib_roots(ROOT).values():
            inventory = sources.walk(lib_root, ROOT, manifest_dir=manifest.parent)
            compiled |= sources.platform_split(inventory, "windows", sources.default_features(manifest.parent))[0]
        names = re.findall(r"test\(=([^)]+)\)", lines[2])
        self.assertTrue(lines[2].startswith("nextest run --workspace --lib "), lines[2])
        self.assertEqual((len(names), [name for name in names if name not in compiled]), (4, []))

    def test_wrapper_selects_only_supported_path_interpreter(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            bindir = Path(temp)
            (bindir / "python").symlink_to(sys.executable)
            (bindir / "dirname").symlink_to(shutil.which("dirname"))
            env = os.environ | {"PATH": str(bindir), "PYTHON": "forbidden", "AGENTDESK_PYTHON": "forbidden"}
            result = subprocess.run(["/bin/bash", str(RUNNER)], text=True, capture_output=True, env=env, check=False)
            self.assertNotEqual(result.returncode, 127, result.stderr)
            (bindir / "python").unlink()
            result = subprocess.run(["/bin/bash", str(RUNNER)], text=True, capture_output=True, env=env, check=False)
            self.assertEqual(result.returncode, 86)
            self.assertIn("requires python3 or python", result.stderr)
            (bindir / "python").write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            (bindir / "python").chmod(0o755)
            result = subprocess.run(["/bin/bash", str(RUNNER)], text=True, capture_output=True, env=env, check=False)
            self.assertEqual(result.returncode, 87)
            self.assertIn("must be >= 3.11", result.stderr)

    def test_only_unconditional_run_is_exposed(self) -> None:
        rejected = self.run_fixture(extra_args=("--validate-only",))
        self.assertNotEqual(rejected.result.returncode, 0)
        self.assertEqual(rejected.calls, ())
        executed = self.run_fixture(extra_env={"EXACT_RUST_TEST_PROOF_MODE": "skip"})
        self.assertEqual(executed.result.returncode, 0, executed.result.stderr)
        self.assertEqual(executed.calls, CARGO_CALLS)

    def test_token_activation_and_inactive_residue_fail_closed(self) -> None:
        inactive = self.run_fixture(active=False)
        self.assertEqual(inactive.result.returncode, 0, inactive.result.stderr)
        self.assertIn("NOT_APPLICABLE", inactive.result.stdout)
        self.assertEqual(inactive.calls, ())
        optional_inactive = self.run_fixture(active=False, optional=True)
        self.assertIn(f"{proof.ABSENT_PREFIX} owner=neutral selected=0 passed=0 absent_selected=0 temp=empty", optional_inactive.result.stdout)
        spoof = self.run_fixture(active=False, mutation="comment_gate")
        self.assertEqual(spoof.result.returncode, 0, spoof.result.stderr)
        self.assertIn("NOT_APPLICABLE", spoof.result.stdout)
        self.assertEqual(spoof.calls, ())
        self.assert_structural_failure(self.run_fixture(active=False, mutation="inactive_residue"), "gate proof_namespace")
        self.assert_structural_failure(self.run_fixture(mutation="duplicate_gate"), "gate proof_namespace")

    def test_owner_family_closure_source_and_platform_identity(self) -> None:
        cases = (
            ("duplicate_owner", (LEXICAL,), "owner lexical"),
            ("redirected_owner", (LEXICAL,), "module lexical"),
            ("missing_owner", (LEXICAL,), "owner lexical"),
            ("extra_same_family", (LEXICAL,), "owner lexical"),
            ("platform_excluded", (LEXICAL,), "owner lexical"),
            ("platform_unknown", (LEXICAL,), "owner lexical"),
            ("wrong_source", (OwnerFixture("lexical", "lexical", "src/services/proof_protocol/namespace/lexical_alias.rs", FAMILY, "required", IDS),), "source site"),
            ("", (OwnerFixture("lexical", "lexical", LEXICAL.source, "services::wrong::tests", "required", IDS),), "does not belong exactly"),
        )
        for mutation, owners, target in cases:
            with self.subTest(mutation=mutation, target=target):
                self.assert_structural_failure(self.run_fixture(mutation=mutation, owners=owners), target)
        unrelated = self.run_fixture(mutation="unrelated_family")
        self.assertEqual(unrelated.result.returncode, 0, unrelated.result.stderr)
        self.assertEqual(unrelated.calls, CARGO_CALLS)
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            self.write_graph(root, active=True, optional_active=False, catalog_active=True, mutation="catalog_nested_twin")
            plan = proof.parse_cli(self.command(root, (LEXICAL, CATALOG))[2:])
            visits = {"static": 0, "windows": 0}

            class CountingTests(dict):
                def __iter__(self):
                    visits["static"] += 1
                    return super().__iter__()

            class CountingCompiled(frozenset):
                def __iter__(self):
                    visits["windows"] += 1
                    return super().__iter__()

            real_split = proof.platform_split

            def counting_split(inventory, target_os, features):
                compiled, *rest = real_split(inventory, target_os, features)
                self.assertIn("services::proof_protocol::namespace::catalog_twin::tests::unregistered_twin", compiled)
                self.assertIn(f"{CATALOG_FAMILY}::nested::unregistered_descendant", compiled)
                inventory.tests = CountingTests(inventory.tests)
                return (CountingCompiled(compiled), *rest)

            with mock.patch.object(proof, "platform_split", counting_split), \
                    self.assertRaisesRegex(proof.ProofError, "owner catalog inventory/windows closure differs"):
                proof.seal(plan)
            self.assertEqual(visits, {"static": 1, "windows": 1})

    def test_inventory_source_site_accepts_windows_separators(self) -> None:
        for value in ("C:\\drive", "C:/drive", "C:drive", "a/C:/drive", "\\\\server\\share", "src\\mixed/path", "/absolute", "../traversal"):
            with self.subTest(value=value), self.assertRaises(proof.ProofError):
                proof._relative(value, "probe")
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").mkdir()
            self.write_graph(root, active=True, optional_active=False, mutation="")
            plan = proof.parse_cli(self.command(root, (LEXICAL,))[2:])
            inventory = proof.walk(root / "src/lib.rs", root)
            inventory.tests = {test_id: [(site.replace("/", "\\"), chain) for site, chain in found]
                               for test_id, found in inventory.tests.items()}
            with mock.patch.object(proof, "walk", return_value=inventory):
                self.assertEqual(proof.seal(plan).execution_ids, IDS)

    def test_owner_sets_are_frozen_globally_disjoint_and_transactional(self) -> None:
        with self.assertRaises(FrozenInstanceError):
            LEXICAL.policy = "optional"  # type: ignore[misc]
        gate = proof.GateSpec("gate", "parent.rs", "child", "child.rs", "optional")
        bad_owner = proof.OwnerSpec(
            "bad", "gate", "child.rs", "bad", "bad.rs", FAMILY, "required",
            ("services::wrong::tests::compensated",),
        )
        plan = proof.ProofPlan(ROOT, "windows", "PROOF", gate, (bad_owner,))
        with self.assertRaisesRegex(proof.ProofError, "does not belong exactly"):
            proof._validate_spec(plan)
        collision = OwnerFixture("other", "other", "src/services/proof_protocol/namespace/other.rs", "services::other::tests", "optional", ("services::other::tests::sealed_portable_roots_normalize_exactly",))
        self.assert_structural_failure(self.run_fixture(owners=(LEXICAL, collision)), "collision")
        failed_last = OwnerFixture("last", "last", "src/services/proof_protocol/namespace/last.rs", "services::last::tests", "required", ("services::last::tests::last",))
        outcome = self.run_fixture(owners=(LEXICAL, failed_last))
        self.assert_structural_failure(outcome, "owner last")

    def test_exact_selection_reducer_reserved_output_and_cleanup(self) -> None:
        modes = ("zero", "ignored", "failed", "multi", "interleaved", "malformed_time", "trailing", "duplicate_result", "reserved_pass", "reserved_result", "nonzero")
        for mode in modes:
            with self.subTest(mode=mode):
                outcome = self.run_fixture(mode=mode)
                self.assertNotEqual(outcome.result.returncode, 0)
                self.assertEqual(outcome.calls, (CARGO_CALLS[0],))
                self.assertEqual(outcome.temp_before, ())
                self.assertEqual(outcome.temp_after, ())
                self.assertNotIn(" PASS id=", outcome.result.stdout)
        changed = self.run_fixture(mode="identity")
        self.assertEqual(changed.result.returncode, 1)
        self.assertNotIn("RESULT selected=", changed.result.stdout)
        self.assertIn("sealed identity changed after credited child", changed.result.stderr)
        raced = self.run_fixture(mode="identity_race")
        self.assertEqual(raced.result.returncode, 1)
        self.assertEqual(raced.calls, (CARGO_CALLS[0],))
        self.assertNotIn("RESULT selected=", raced.result.stdout)
        self.assertIn("sealed identity changed after credited child", raced.result.stderr)
        unrelated = self.run_fixture(mode="unrelated_race")
        self.assertEqual(unrelated.result.returncode, 0, unrelated.result.stderr)
        self.assertEqual(unrelated.calls, CARGO_CALLS)

    def test_every_registered_optional_owner_absent_clean(self) -> None:
        registered = (OPTIONAL,)
        self.assertGreater(len(registered), 0)
        collected = 0
        for optional in registered:
            collected += 1
            with self.subTest(owner=optional.key):
                outcome = self.run_fixture(optional=True)
                self.assertEqual(outcome.result.returncode, 0, outcome.result.stderr)
                self.assertEqual(outcome.calls, CARGO_CALLS)
                self.assertEqual(outcome.result.stdout.count(" PASS id="), 3)
                self.assertNotIn(OPTIONAL_ID, outcome.result.stdout)
                self.assertIn("RESULT selected=3 passed=3", outcome.result.stdout)
                self.assertIn(f"{proof.ABSENT_PREFIX} owner={optional.key} selected=3 passed=3 absent_selected=0 temp=empty", outcome.result.stdout)
                self.assertEqual(outcome.plan_before, outcome.plan_after)
                self.assertEqual(outcome.temp_before, ())
                self.assertEqual(outcome.temp_after, ())
        self.assertEqual(collected, len(registered))

    def test_optional_active_and_real_runner_preserve_exact_order(self) -> None:
        active_optional = self.run_fixture(optional=True, optional_active=True)
        self.assertEqual(active_optional.result.returncode, 0, active_optional.result.stderr)
        self.assertEqual(active_optional.calls, CARGO_CALLS + (f"test --lib {OPTIONAL_ID} -- --exact --test-threads=1",))
        real = self.run_fixture()
        self.assertEqual(real.result.returncode, 0, real.result.stderr)
        self.assertEqual(real.calls, CARGO_CALLS)
        passes = [line for line in real.result.stdout.splitlines() if " PASS id=" in line]
        self.assertEqual(passes, [f"WRITER_NAMESPACE_WINDOWS_TARGET PASS id={test_id} selected=1 passed=1" for test_id in IDS])
        self.assertEqual(real.result.stdout.count("RESULT selected=3 passed=3"), 1)

    def test_exact_eight_selection_reducer(self) -> None:
        outcome = self.run_fixture(owners=(LEXICAL, CATALOG), catalog_active=True)
        expected = CARGO_CALLS + tuple(f"test --lib {test_id} -- --exact --test-threads=1" for test_id in CATALOG_IDS)
        self.assertEqual(outcome.result.returncode, 0, outcome.result.stderr)
        self.assertEqual(outcome.calls, expected)
        self.assertEqual(outcome.result.stdout.count(" PASS id="), 8)
        self.assertEqual(outcome.result.stdout.count("RESULT selected=8 passed=8"), 1)
        self.assertEqual(outcome.temp_before, outcome.temp_after, ())
        runner = self.run_fixture(owners=(LEXICAL, CATALOG), catalog_active=True)
        self.assertEqual(runner.result.returncode, 0, runner.result.stderr)
        self.assertEqual(runner.calls, expected)
        self.assertEqual([line.split(" PASS id=", 1)[1].split(" selected=", 1)[0] for line in runner.result.stdout.splitlines() if " PASS id=" in line], list(IDS + CATALOG_IDS))

    def test_every_registered_catalog_owner_absent_clean(self) -> None:
        outcome = self.run_fixture(owners=(LEXICAL, CATALOG))
        self.assertEqual(outcome.result.returncode, 0, outcome.result.stderr)
        self.assertEqual(outcome.calls, CARGO_CALLS)
        self.assertEqual((outcome.result.stdout.count(" PASS id="), outcome.result.stdout.count("RESULT selected=3 passed=3")), (3, 1))
        self.assertIn(f"{proof.ABSENT_PREFIX} owner=catalog selected=3 passed=3 absent_selected=0 temp=empty", outcome.result.stdout)
        self.assertEqual(outcome.temp_before, outcome.temp_after, ())

    def test_catalog_owner_symmetry_counts_and_fail_closed_shapes(self) -> None:
        for mutation in ("catalog_wrong_owner", "catalog_duplicate", "catalog_partial", "catalog_spoof", "catalog_extra", "catalog_redirected", "catalog_include", "catalog_platform_excluded"):
            with self.subTest(mutation=mutation):
                self.assert_structural_failure(self.run_fixture(owners=(LEXICAL, CATALOG), catalog_active=True, mutation=mutation), "owner")
        collision = OwnerFixture("catalog", "catalog", CATALOG.source, CATALOG_FAMILY, "optional", (CATALOG_IDS[0], IDS[0]))
        self.assert_structural_failure(self.run_fixture(owners=(LEXICAL, collision), catalog_active=True), "does not belong exactly")
        absent = self.run_fixture(owners=(LEXICAL, CATALOG))
        self.assertEqual(absent.result.returncode, 0, absent.result.stderr)
        self.assertEqual(absent.calls, CARGO_CALLS)
        self.assertNotIn(CATALOG_FAMILY, "\n".join(line for line in absent.result.stdout.splitlines() if " PASS id=" in line))
        self.assertIn(f"{proof.ABSENT_PREFIX} owner=catalog selected=3 passed=3 absent_selected=0 temp=empty", absent.result.stdout)

    def test_cli_emits_unicode_as_utf8_under_cp1252(self) -> None:
        outcome = self.run_fixture(mode="unicode", extra_env={"PYTHONIOENCODING": "cp1252"})
        self.assertEqual(outcome.result.returncode, 0, outcome.result.stderr)
        self.assertEqual(outcome.result.stdout.count("⚠"), len(IDS))
        self.assertIn("RESULT selected=3 passed=3", outcome.result.stdout)


    def test_inner_attribute_payload_does_not_count_as_a_module(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src/gate").mkdir(parents=True)
            crate = root / "src/lib.rs"
            source = '#![cfg_attr(any(), opaque(mod gate;))]\nmod gate;\n'
            crate.write_text(source, encoding="utf-8")
            (root / "src/gate.rs").write_text("mod tests;\n", encoding="utf-8")
            (root / "src/gate/tests.rs").write_text(
                "#[test] fn proof_case() {}\n", encoding="utf-8")
            ids = ("gate::tests::proof_case",)
            (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n', encoding="utf-8")
            plan = proof.ProofPlan(
                root, "windows", "PROOF",
                proof.GateSpec("g", "src/lib.rs", "gate", "src/gate.rs", "required"),
                (proof.OwnerSpec("o", "g", "src/gate.rs", "tests",
                                 "src/gate/tests.rs", "gate::tests", "required", ids),))
            self.assertEqual(proof._module_count(crate, "gate"), 1)
            sealed = proof.seal(plan)
            self.assertEqual(sealed.execution_ids, ids)
            self.assertEqual(sealed.absent, ())
            self.assertIsNot(sealed.execution_ids, ids)
            crate.write_text(source + "mod gate;\n", encoding="utf-8")
            self.assertEqual(proof._module_count(crate, "gate"), 2)
            with self.assertRaisesRegex(proof.ProofError, "gate g count=2"):
                proof.seal(plan)

    def test_function_inner_path_still_seals(self) -> None:
        # A count assertion that fails stops before `seal`, so this shape
        # gets its own seal call rather than sharing the one above.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src/gate").mkdir(parents=True)
            crate = root / "src/lib.rs"
            crate.write_text('fn helper() {\n    #![path = "fake.rs"]\n}\n'
                             "mod gate;\n", encoding="utf-8")
            (root / "src/gate.rs").write_text("mod tests;\n", encoding="utf-8")
            (root / "src/gate/tests.rs").write_text(
                "#[test] fn proof_case() {}\n", encoding="utf-8")
            (root / "src/fake.rs").write_text("mod decoy_only {}\n",
                                              encoding="utf-8")
            ids = ("gate::tests::proof_case",)
            (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n', encoding="utf-8")
            plan = proof.ProofPlan(
                root, "windows", "PROOF",
                proof.GateSpec("g", "src/lib.rs", "gate", "src/gate.rs",
                               "required"),
                (proof.OwnerSpec("o", "g", "src/gate.rs", "tests",
                                 "src/gate/tests.rs", "gate::tests",
                                 "required", ids),))
            sealed = proof.seal(plan)
            self.assertEqual(sealed.execution_ids, ids)
            self.assertEqual(sealed.absent, ())

    def test_module_count_uses_real_attribute_punctuation(self) -> None:
        sources = (
            '#[doc = "["]\nmod gate;\n#[doc = "]"]\nfn helper() {}\n',
            'fn helper() { let _ = &"#"[{ mod gate; 0 }..]; }\n',
            '#![cfg_attr(any(), opaque(#[path = "fake.rs"]))]\nmod gate;\n',
            # An inner `#![path]` is the function's, not `gate`'s.
            'fn helper() {\n    #![path = "fake.rs"]\n}\nmod gate;\n',
        )
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "lib.rs"
            for text in sources:
                with self.subTest(source=text):
                    source.write_text(text, encoding="utf-8")
                    self.assertEqual(proof._module_count(source, "gate"), 1)
            source.write_text('#[path = "fake.rs"]\nmod gate;\n', encoding="utf-8")
            with self.assertRaisesRegex(proof.ProofError, "must not use"):
                proof._module_count(source, "gate")


if __name__ == "__main__":
    unittest.main()
