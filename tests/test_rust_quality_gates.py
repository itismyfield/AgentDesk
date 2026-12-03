import copy
from pathlib import Path
import unittest
import json
import subprocess
import os
import tempfile
import shutil
import re

ROOT = Path(__file__).resolve().parents[1]
RUN = """set -o pipefail
mkdir -p target/clippy-observation
cargo clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all | tee target/clippy-observation/diagnostics.jsonl
${{ runner.environment == 'self-hosted' && 'ADK_CARGO_SLOT_HELD=1 ' || '' }}python3 scripts/check_clippy_warning_count.py --input target/clippy-observation/diagnostics.jsonl --output target/clippy-observation/report.json --baseline scripts/clippy_warning_baseline.json --base-ref HEAD^1
"""
PR_RUN = RUN.replace("--base-ref HEAD^1", '--base-ref "$CLIPPY_BASE_REF"')
LIB_BIN_KINDS = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro", "bin"}


def workspace_packages():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1"], cwd=ROOT,
    ))
    members = set(metadata["workspace_members"])
    return [package for package in metadata["packages"] if package["id"] in members]


def valid(document):
    job = document["jobs"]["lint"]
    steps = job["steps"]
    lint = [s for s in steps if s.get("name") == "just lint"]
    upload = [s for s in steps if s.get("name") == "Upload Clippy observation"]
    return lint == [{"name": "just lint", "shell": "bash", "run": RUN}] and upload == [{"name": "Upload Clippy observation", "uses": "actions/upload-artifact@v4", "with": {"name": "clippy-observation-${{ github.sha }}", "path": "target/clippy-observation/", "if-no-files-found": "error"}}] and not any(k in job for k in ("if", "continue-on-error"))


class QualityWiringTest(unittest.TestCase):
    def setUp(self):
        self.document = json.loads(subprocess.check_output(["ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))", str(ROOT / ".github/workflows/ci-main.yml")]))

    def test_clean(self):
        self.assertTrue(valid(self.document))
        aggregate = (ROOT / "scripts/ci-script-checks.sh").read_text()
        self.assertIn('"$PYTHON" scripts/check_dead_code_allow_ratchet.py', aggregate)

    def test_weakening_observation_fails(self):
        for replacement in ("true", RUN.replace("set -o pipefail", "true"), RUN.replace("--all-targets", ""), RUN.replace("-- -W clippy::all", "-- -A warnings")):
            document = copy.deepcopy(self.document)
            next(s for s in document["jobs"]["lint"]["steps"] if s.get("name") == "just lint")["run"] = replacement
            self.assertFalse(valid(document))

    def test_strict_not_required(self):
        for filename in ("ci-pr.yml", "ci-main.yml"):
            self.assertNotIn("run: just lint-strict", (ROOT / ".github/workflows" / filename).read_text())

    def test_pr_existing_lint_enforces_same_ceiling(self):
        document = json.loads(subprocess.check_output(["ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))", str(ROOT / ".github/workflows/ci-pr.yml")]))
        job = document["jobs"]["lint"]
        lint = [s for s in job["steps"] if s.get("name") == "just lint"]
        self.assertEqual(lint, [{"name": "just lint", "shell": "bash", "run": PR_RUN, "env": {"CLIPPY_BASE_REF": "${{ github.event.pull_request.base.sha }}"}}])
        self.assertEqual(job["steps"][0], {"uses": "actions/checkout@v4", "with": {"fetch-depth": 0}})

    def test_main_step_executes_same_argv_and_preserves_failures(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts").mkdir()
            shutil.copyfile(ROOT / "scripts/check_clippy_warning_count.py", root / "scripts/check_clippy_warning_count.py")
            shutil.copyfile(ROOT / "scripts/clippy_warning_baseline.json", root / "scripts/clippy_warning_baseline.json")
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            for value in ("parent", "head"):
                subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", "commit", "--allow-empty", "-qm", value], cwd=root, check=True)
            (root / "bin").mkdir()
            cargo = root / "bin/cargo"
            cargo.write_text('#!/bin/bash\nif [[ "$*" == "clippy -V" ]]; then\n printf "%s" "$ADK_CARGO_SLOT_HELD" > version_held\n echo "clippy 0.1.94 (e408947bf 2026-03-25)"\n exit 0\nfi\nprintf "%s" "$ADK_CARGO_SLOT_HELD" > build_held\nprintf "%s\\n" "$*" > argv\nprintf "%s\\n" "$PAYLOAD"\nexit "$RC"\n')
            cargo.chmod(0o755)
            rustc = root / "bin/rustc"
            rustc.write_text('#!/bin/bash\nprintf "%s" "$RUSTC_VERSION"\n')
            rustc.chmod(0o755)
            from tests.test_clippy_warning_count import RUSTC
            env = dict(os.environ, PATH=str(root / "bin") + ":" + os.environ["PATH"], RUSTC_VERSION=RUSTC, RUNNER_OS="Linux")
            env.pop("ADK_CARGO_SLOT_HELD", None)
            from tests.test_clippy_warning_count import stream
            from tests.test_fast_check_ci_wiring import eval_expression
            warning = {"reason": "compiler-message", "message": {"level": "warning"}}
            finished = {"reason": "build-finished", "success": True}
            for run, runner in ((run, runner) for run in (RUN, PR_RUN) for runner in ("self-hosted", "github-hosted")):
                env["CLIPPY_BASE_REF"] = "HEAD^1"
                script = re.sub(r"\$\{\{ [^{}]+ \}\}", lambda m: eval_expression(m[0], {"runner.environment": runner}), run)
                limit = json.loads((ROOT / "scripts/clippy_warning_baseline.json").read_text())["warnings"]
                for payload, rc, expected in ((stream(*([warning] * limit), finished), 0, 0), (stream(*([warning] * (limit + 1)), finished), 0, 1), ("garbage", 0, 1), ("garbage", 17, 17)):
                    with self.subTest(run=run, runner=runner, cargo_rc=rc, gate_rc=expected):
                        env.update(PAYLOAD=payload, RC=str(rc))
                        report = root / "target/clippy-observation/report.json"
                        report.unlink(missing_ok=True)
                        (root / "version_held").unlink(missing_ok=True)
                        result = subprocess.run(["bash", "-e", "-c", script], cwd=root, env=env, capture_output=True, text=True)
                        self.assertEqual(result.returncode, expected, result.stderr)
                        self.assertEqual((root / "argv").read_text().strip(), "clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all")
                        if payload == "garbage" and rc == 0:
                            self.assertFalse(json.loads(report.read_text())["valid"])
                        # The Clippy build takes the WSL cargo slot; only the later version query skips it.
                        self.assertEqual((root / "build_held").read_text(), "")
                        if rc == 17:
                            self.assertFalse(report.exists())
                        else:
                            self.assertEqual((root / "version_held").read_text(), "1" if runner == "self-hosted" else "")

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
        aggregate = (ROOT / guards["run"]).read_text()
        sections = re.split(r"(?=^if run_check )", aggregate, flags=re.MULTILINE)
        advisory = [block for block in sections[1:] if entrypoint in block]
        self.assertEqual(len(advisory), 1, "PR guards must call the shared advisory check")

        weekly = yaml.safe_load((ROOT / ".github/workflows/rust-advisories.yml").read_text())
        weekly_run = next(step["run"] for step in weekly["jobs"]["advisories"]["steps"]
                          if "run" in step)
        self.assertEqual(weekly_run, f"bash {entrypoint}")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts/ci").mkdir(parents=True)
            for filename in (entrypoint, "scripts/ci/script_check_inputs.py"):
                shutil.copyfile(ROOT / filename, root / filename)
            (root / guards["run"]).write_text(sections[0] + advisory[0])
            (root / guards["run"]).chmod(0o755)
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
        for package in workspace_packages():
            manifest = Path(package["manifest_path"])
            with self.subTest(package=package["name"], manifest=manifest.relative_to(ROOT)):
                self.assertEqual(tomllib.loads(manifest.read_text()).get("lints"), {"workspace": True})

            for target in package["targets"]:
                if LIB_BIN_KINDS.isdisjoint(target["kind"]):
                    continue
                source = Path(target["src_path"]).resolve()
                with self.subTest(package=package["name"], crate=source.relative_to(ROOT)):
                    code, ambiguous = neutralize_source(source.read_text())
                    self.assertFalse(ambiguous, source)
                    attributes = re.match(r"\s*(?:#!\[[^\[\]]*\]\s*)*", code).group()
                    for lint in sorted(group_members):
                        self.assertRegex(attributes, r"#!\[\s*deny\s*\([^)]*\bclippy::"
                                         + re.escape(lint) + r"\b[^)]*\)\s*\]", lint)

    def test_crate_roots_do_not_suppress_b05_lints(self):
        from scripts.check_clippy_allow_ratchet import (
            LINT_RE, neutralize_source, rust_attributes, suppression_bodies,
        )

        b05_lints = {
            "absurd_extreme_comparisons", "let_underscore_future",
            "overly_complex_bool_expr", "suspicious_open_options",
        }
        suppressions = []
        for package in workspace_packages():
            for target in package["targets"]:
                if LIB_BIN_KINDS.isdisjoint(target["kind"]):
                    continue
                source = Path(target["src_path"]).resolve()
                relative = source.relative_to(ROOT)
                code, ambiguous = neutralize_source(source.read_text())
                self.assertFalse(ambiguous, relative)
                # Skip an optional Unix shebang before the crate attributes.
                remaining = re.sub(r"\A#![^\S\n]*(?![\s\[])[^\n]*\n", "", code).lstrip()
                attributes, ambiguous = rust_attributes(remaining)
                self.assertFalse(ambiguous, relative)
                for attribute in attributes:
                    if not attribute.startswith("#!") or not remaining.startswith(attribute):
                        break
                    remaining = remaining[len(attribute):].lstrip()
                    bodies, ambiguous = suppression_bodies(attribute)
                    self.assertFalse(ambiguous, relative)
                    for body in bodies:
                        body = re.sub(r"\s*::\s*", "::", body)
                        for lint in sorted(b05_lints.intersection(LINT_RE.findall(body))):
                            suppressions.append(f"{relative}: clippy::{lint}")

        self.assertEqual(suppressions, [], "crate-wide B05 suppressions:\n" + "\n".join(suppressions))
