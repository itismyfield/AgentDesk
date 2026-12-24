import copy
from pathlib import Path
import unittest
from unittest import mock
import json
import subprocess
import os
import tempfile
import shutil
import re
from scripts.ci.check_action_pins import action_pin, pinned_action
from scripts.ci.script_check_registry import check_files, registry_text

ROOT = Path(__file__).resolve().parents[1]
RUN = """set -o pipefail
mkdir -p target/clippy-observation
cargo clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all | tee target/clippy-observation/diagnostics.jsonl
python3 scripts/check_clippy_warning_count.py --input target/clippy-observation/diagnostics.jsonl --output target/clippy-observation/report.json --diff-base HEAD^1
"""


def valid(document):
    job = document["jobs"]["lint"]
    steps = job["steps"]
    lint = [s for s in steps if s.get("name") == "just lint"]
    upload = [s for s in steps if s.get("name") == "Upload Clippy observation"]
    if len(upload) != 1 or not pinned_action(upload[0].get("uses"), "actions/upload-artifact"):
        return False
    expected_upload = {
        "name": "Upload Clippy observation",
        "with": {"name": "clippy-observation-${{ github.sha }}", "path": "target/clippy-observation/", "if-no-files-found": "error"},
    }
    return (
        lint == [{"name": "just lint", "shell": "bash", "run": RUN}]
        and {key: value for key, value in upload[0].items() if key != "uses"} == expected_upload
        and "continue-on-error" not in job
        and job.get("if") == "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}"
    )


class QualityWiringTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.document = json.loads(subprocess.check_output([
            "ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))",
            str(ROOT / ".github/workflows/ci-main.yml"),
        ]))

    def test_clean(self):
        self.assertTrue(valid(self.document))
        registered = registry_text(ROOT).splitlines()
        for command in (
            "check_await_holding_lock_ratchet.py",
            "check_dead_code_allow_ratchet.py",
            "check_inflight_blind_save_ratchet.py",
        ):
            self.assertEqual(registered.count(f'"$PYTHON" scripts/{command}'), 1)

    def test_weakening_observation_fails(self):
        for replacement in ("true", RUN.replace("set -o pipefail", "true"), RUN.replace("--all-targets", ""), RUN.replace("-- -W clippy::all", "-- -A warnings")):
            document = copy.deepcopy(self.document)
            next(s for s in document["jobs"]["lint"]["steps"] if s.get("name") == "just lint")["run"] = replacement
            self.assertFalse(valid(document))

    def test_clean_and_weakened_checks_parse_main_once(self):
        class MainChecks(QualityWiringTest):
            pass

        suite = unittest.TestSuite([
            MainChecks("test_clean"),
            MainChecks("test_weakening_observation_fails"),
        ])
        with mock.patch.object(subprocess, "check_output",
                               return_value=json.dumps(self.document)) as parse:
            result = suite.run(unittest.TestResult())
        self.assertTrue(result.wasSuccessful(), result.errors + result.failures)
        self.assertEqual(parse.call_count, 1)

    def test_strict_not_required(self):
        for filename in ("ci-pr.yml", "ci-main.yml"):
            self.assertNotIn("run: just lint-strict", (ROOT / ".github/workflows" / filename).read_text())

    def test_pr_existing_lint_enforces_same_diff_gate(self):
        document = json.loads(subprocess.check_output(["ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))", str(ROOT / ".github/workflows/ci-pr.yml")]))
        job = document["jobs"]["lint"]
        lint = [s for s in job["steps"] if s.get("name") == "just lint"]
        self.assertEqual(lint, [{"name": "just lint", "shell": "bash", "run": RUN}])
        self.assertEqual(job["steps"][0], {"uses": action_pin(job["steps"], "actions/checkout"), "with": {"fetch-depth": 2, "persist-credentials": False}})

    def test_main_step_executes_same_argv_and_preserves_failures(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for helper in ("check_clippy_warning_count.py", "ci/clippy_diff.py", "ci/rust_test_sources.py",
                           "rust_cfg.py", "rust_lex.py", "rust_production.py", "generate_inventory_docs.py"):
                target = root / "scripts" / helper
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / "scripts" / helper, target)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "src").mkdir()
            for value in ("parent", "head"):
                with (root / "src/lib.rs").open("a") as source:
                    source.write(f"pub fn {value}() {{}}\n")
                subprocess.run(["git", "add", "src/lib.rs"], cwd=root, check=True)
                subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", "commit", "-qm", value], cwd=root, check=True)
            (root / "bin").mkdir()
            cargo = root / "bin/cargo"
            cargo.write_text('#!/bin/bash\nif [[ "$*" == "clippy -V" ]]; then\n printf "%s" "$ADK_CARGO_SLOT_HELD" > version_held\n echo "clippy 0.1.94 (e408947bf 2026-03-25)"\n exit 0\nfi\nprintf "%s" "$ADK_CARGO_SLOT_HELD" > build_held\nprintf "%s\\n" "$*" > argv\nprintf "%s\\n" "$PAYLOAD"\nexit "$RC"\n')
            cargo.chmod(0o755)
            rustc = root / "bin/rustc"
            rustc.write_text('#!/bin/bash\nprintf "%s" "$RUSTC_VERSION"\n')
            rustc.chmod(0o755)
            from tests.test_clippy_warning_count import RUSTC, stream, warning
            env = dict(os.environ, PATH=str(root / "bin") + ":" + os.environ["PATH"], RUSTC_VERSION=RUSTC, RUNNER_OS="Linux")
            env.pop("ADK_CARGO_SLOT_HELD", None)
            finished = {"reason": "build-finished", "success": True}
            for run in (RUN,):
                for payload, rc, expected in ((stream(warning(root, 1), finished), 0, 0), (stream(warning(root, 1), warning(root, 2), finished), 0, 1), ("garbage", 0, 1), ("garbage", 17, 17)):
                    with self.subTest(run=run, cargo_rc=rc, gate_rc=expected):
                        env.update(PAYLOAD=payload, RC=str(rc))
                        report = root / "target/clippy-observation/report.json"
                        report.unlink(missing_ok=True)
                        (root / "version_held").unlink(missing_ok=True)
                        result = subprocess.run(["bash", "-e", "-c", run], cwd=root, env=env, capture_output=True, text=True)
                        self.assertEqual(result.returncode, expected, result.stderr)
                        self.assertEqual((root / "argv").read_text().strip(), "clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all")
                        if payload == "garbage" and rc == 0:
                            self.assertFalse(json.loads(report.read_text())["valid"])
                        self.assertEqual((root / "build_held").read_text(), "")
                        if rc == 17:
                            self.assertFalse(report.exists())
                        else:
                            self.assertEqual((root / "version_held").read_text(), "")

    def test_configured_denies_are_documented(self):
        import tomllib
        lints = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["lints"]["clippy"]
        doc = (ROOT / "docs/ci/rust-quality-gates.md").read_text()
        self.assertEqual(sum((v.get("level") if isinstance(v, dict) else v) == "deny"
                             for v in lints.values()), 11)
        for lint, level in lints.items():
            if (level.get("level") if isinstance(level, dict) else level) == "deny":
                self.assertIn("`" + lint + "`", doc)

    def test_rust_advisory_gate_preserves_severity(self):
        import sys
        import yaml

        pr = yaml.safe_load((ROOT / ".github/workflows/ci-pr.yml").read_text())
        guards = next(step for step in pr["jobs"]["scripts_guards"]["steps"]
                      if step.get("name") == "Run script checks")
        entrypoint = "scripts/ci/check-rust-advisories.sh"
        advisory = [path for path in check_files(ROOT) if entrypoint in path.read_text()]
        self.assertEqual(len(advisory), 1, "PR guards must call the shared advisory check")

        weekly = yaml.safe_load((ROOT / ".github/workflows/rust-advisories.yml").read_text())
        weekly_run = next(step["run"] for step in weekly["jobs"]["advisories"]["steps"]
                          if "run" in step)
        self.assertEqual(weekly_run, f"bash {entrypoint}")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts/ci/checks.d").mkdir(parents=True)
            for filename in (entrypoint, "scripts/ci/script_check_inputs.py",
                             "scripts/ci/script_check_timing.sh", guards["run"],
                             advisory[0].relative_to(ROOT).as_posix()):
                shutil.copy2(ROOT / filename, root / filename)
            (root / "Cargo.lock").write_text(
                'version = 4\n[[package]]\nname = "serenity"\nversion = "0.12.5"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            )
            tool = root / "cargo-deny"
            tool.write_text(
                '#!/bin/bash\n'
                'if [[ "$1" == --version ]]; then echo "cargo-deny 0.22.2"; exit 0; fi\n'
                'if [[ -n "${RUSTC_WRAPPER:-}" ]]; then echo "missing wrapper: $RUSTC_WRAPPER" >&2; exit 99; fi\n'
                'printf "%s\\n" "$@" > deny-args\n'
                'printf "%s\\n" "$PAYLOAD" >&2\n'
                'exit "$RC"\n'
            )
            tool.chmod(0o755)
            subprocess.run(["git", "init", "-q", tmp], check=True)
            git_commit = ["git", "-c", "user.name=Fixture", "-c",
                          "user.email=fixture@example.com", "commit", "-qm", "fixture"]
            subprocess.run([*git_commit, "--allow-empty"], cwd=root, check=True)
            env = dict(PATH=f"{root}:{os.environ['PATH']}", PYTHON=sys.executable,
                       SCRIPT_CHECK_SHARD=guards["env"]["SCRIPT_CHECK_SHARD"])
            cases = (
                (None, "warning[unmaintained]", 0),
                ("Cargo.lock", "error[vulnerability]", 1),
                ("fuzz/Cargo.lock", "error[vulnerability]", 1),
                ("crates/member/Cargo.toml", "warning[unmaintained]", 0),
                (".config/rust-advisories.toml", "error: advisory DB update failed", 17),
                ("scripts/ci-script-checks.sh", "", 0),
                (".github/workflows/ci-pr.yml", "", 0),
                ("README.md", "", 0),
            )
            for path, diagnostic, status in cases:
                with self.subTest(path=path):
                    if path is not None:
                        changed = root / path
                        changed.parent.mkdir(parents=True, exist_ok=True)
                        with changed.open("a") as file:
                            file.write("# changed\n")
                        subprocess.run(["git", "add", path], cwd=root, check=True)
                        subprocess.run(git_commit, cwd=root, check=True)
                    argv = root / "deny-args"
                    argv.unlink(missing_ok=True)
                    command = weekly_run if path is None else guards["run"]
                    result = subprocess.run(
                        ["bash", "-e", "-c", command], cwd=root, capture_output=True, text=True,
                        env=dict(env, GITHUB_EVENT_NAME="schedule" if path is None else "pull_request",
                                 RUSTC_WRAPPER=pr["env"]["RUSTC_WRAPPER"] if path is not None else "",
                                 PAYLOAD=diagnostic or "unexpected scan", RC=str(status)),
                        timeout=30,
                    )
                    self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                    if diagnostic:
                        self.assertIn(diagnostic, result.stderr)
                        self.assertEqual(argv.read_text().splitlines(), [
                            "--config", ".config/rust-advisories.toml", "--workspace",
                            "--all-features", "--locked", "check", "--warn", "unmaintained", "advisories",
                        ])
                    else:
                        self.assertFalse(argv.exists())

    def test_forked_serenity_keeps_registry_advisories(self):
        import sys

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            entrypoint = "scripts/ci/check-rust-advisories.sh"
            (root / entrypoint).parent.mkdir(parents=True)
            shutil.copy2(ROOT / entrypoint, root / entrypoint)
            (root / "fuzz").mkdir()
            package = 'version = 4\n[[package]]\nname = "serenity"\nversion = "0.12.5"\n'
            main = package + 'source = "git+https://example.invalid/serenity#' + "a" * 40 + '"\n'
            registry = (package + 'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                        + 'checksum = "' + "b" * 64 + '"\n')
            (root / "Cargo.lock").write_text(main)
            (root / "fuzz/Cargo.lock").write_text(registry)
            tool = root / "cargo-deny"
            tool.write_text(
                '#!/bin/bash\n'
                'if [[ "$1" == --version ]]; then echo "cargo-deny 0.22.2"; exit 0; fi\n'
                'printf "%s\\n" "$*" >> deny-args\n'
                'if [[ "$*" == *fuzz/Cargo.toml* ]]; then exit "$REGISTRY_RC"; fi\n'
                'exit "$MAIN_RC"\n'
            )
            tool.chmod(0o755)
            command = ["bash", entrypoint]
            env = dict(os.environ, PYTHON=sys.executable, PATH=f"{root}:{os.environ['PATH']}")
            expected = "--config .config/rust-advisories.toml --workspace --all-features --locked check --warn unmaintained advisories"
            for main_rc, registry_rc, status, argv in (
                (0, 0, 0, [expected, f"--manifest-path fuzz/Cargo.toml {expected}"]),
                (1, 0, 1, [expected]),
                (0, 1, 1, [expected, f"--manifest-path fuzz/Cargo.toml {expected}"]),
            ):
                with self.subTest(main_rc=main_rc, registry_rc=registry_rc):
                    (root / "deny-args").unlink(missing_ok=True)
                    result = subprocess.run(command, cwd=root, capture_output=True, text=True,
                                            env=dict(env, MAIN_RC=str(main_rc), REGISTRY_RC=str(registry_rc)))
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertEqual((root / "deny-args").read_text().splitlines(), argv)
            wrong_registry = registry.replace('name = "serenity"\nversion = "0.12.5"',
                                              'name = "serenity"\nversion = "0.12.4"')
            self.assertNotEqual(wrong_registry, registry)
            (root / "fuzz/Cargo.lock").write_text(wrong_registry)
            result = subprocess.run(command, cwd=root, capture_output=True, text=True,
                                    env=dict(env, MAIN_RC="0", REGISTRY_RC="0"))
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Serenity", result.stderr)

    def test_effective_group_denies_have_crate_attributes(self):
        import tomllib
        from scripts.check_clippy_allow_ratchet import neutralize_source

        doc = (ROOT / "docs/ci/rust-quality-gates.md").read_text()
        paragraphs = [p for p in doc.split("\n\n") if p.startswith(
            "Effective denies for lib/bin under the staged command:")]
        self.assertEqual(len(paragraphs), 1)
        effective = set(re.findall(r"`([a-z_]+)`", paragraphs[0]))
        group_members = {
            "await_holding_lock", "correctness", "drop_non_drop", "mistyped_literal_suffixes",
        }
        self.assertEqual(effective, group_members | {"dbg_macro", "todo", "unimplemented"})
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1"], cwd=ROOT,
        ))
        lib_bin_kinds = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro", "bin"}
        for package in metadata["packages"]:
            manifest = Path(package["manifest_path"])
            with self.subTest(package=package["name"], manifest=manifest.relative_to(ROOT)):
                self.assertEqual(tomllib.loads(manifest.read_text()).get("lints"), {"workspace": True})

            for target in package["targets"]:
                if lib_bin_kinds.isdisjoint(target["kind"]):
                    continue
                source = Path(target["src_path"]).resolve()
                with self.subTest(package=package["name"], crate=source.relative_to(ROOT)):
                    code, ambiguous = neutralize_source(source.read_text())
                    self.assertFalse(ambiguous, source)
                    attributes = re.match(r"\s*(?:#!\[[^\[\]]*\]\s*)*", code).group()
                    for lint in sorted(group_members):
                        self.assertRegex(attributes, r"#!\[\s*deny\s*\([^)]*\bclippy::"
                                         + re.escape(lint) + r"\b[^)]*\)\s*\]", lint)
