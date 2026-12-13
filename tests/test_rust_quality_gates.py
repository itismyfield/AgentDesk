import copy
from pathlib import Path
import unittest
from unittest import mock
import json
import subprocess
import os
import tempfile
import shutil
import sys
import re
from scripts.ci.script_check_registry import check_files, registry_text

ROOT = Path(__file__).resolve().parents[1]
RUN = "./scripts/ci-script-checks.sh"
LINT_CHECKS = (
    ("1000-lint-rust-format.sh", "Rust format"),
    ("1010-lint-policy-js.sh", "Policy JS unit tests"),
    ("1020-lint-clippy-changed-lines.sh", "Clippy changed-line diagnostics"),
    ("1030-lint-windows-gnu.sh", "Windows GNU workspace check"),
)
LINT_TOOLS = (
    ["fmt", "--all", "--check"], ["run", "test:policies"],
    ["clippy", "--workspace", "--all-targets", "--features", "adk-base/test-support",
     "--message-format=json", "--", "-W", "clippy::all"],
    ["check", "--workspace", "--all-targets", "--target", "x86_64-pc-windows-gnu",
     "--features", "adk-base/test-support"],
)


def lint_step(document):
    return next(step for step in document["jobs"]["lint"]["steps"] if step.get("name") == "just lint")


def valid(document, base):
    job = document["jobs"]["lint"]
    aggregate = [s for s in job["steps"] if s.get("name") == "just lint" or RUN in s.get("run", "")]
    expected = {"name": "just lint", "shell": "bash", "run": RUN, "env": {
        "BASH_ENV": "/dev/null", "PYTHON": "python3", "GFP_EVENT_NAME": "${{ github.event_name }}",
        "SCRIPT_CHECK_SHARD": "lint", "CLIPPY_BASE_REF": base}}
    return aggregate == [expected] and "continue-on-error" not in job


class QualityWiringTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.document = cls.read_workflow("ci-main.yml")

    @staticmethod
    def read_workflow(name):
        return json.loads(subprocess.check_output([
            "ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))",
            str(ROOT / ".github/workflows" / name),
        ]))

    def test_clean(self):
        self.assertTrue(valid(self.document, "HEAD^1"))
        self.assertEqual(self.document["jobs"]["lint"]["if"],
                         "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}")
        aggregate = registry_text(ROOT)
        self.assertIn('"$PYTHON" scripts/check_dead_code_allow_ratchet.py', aggregate)

    def test_weakening_observation_fails(self):
        for replacement in ("true", RUN + " --check \"Rust format\"", RUN + " || true"):
            document = copy.deepcopy(self.document)
            lint_step(document)["run"] = replacement
            self.assertFalse(valid(document, "HEAD^1"))
        document = copy.deepcopy(self.document)
        lint_step(document)["env"]["CLIPPY_BASE_REF"] = "HEAD"
        self.assertFalse(valid(document, "HEAD^1"))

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

    def test_pr_runs_same_lint_shard_without_the_native_windows_deferral(self):
        document = self.read_workflow("ci-pr.yml")
        self.assertTrue(valid(document, "${{ github.event.pull_request.base.sha }}"))
        job = document["jobs"]["lint"]
        self.assertEqual(job["steps"][0], {"uses": "actions/checkout@v4", "with": {"fetch-depth": 0}})
        self.assertNotIn("cross_os_rust", job["if"])
        self.assertNotIn("landing_platform", job["if"])
        self.assertIn("lint", document["jobs"]["required_contexts"]["needs"])

    def lint_fixture(self, root):
        from tests.test_clippy_warning_count import CLIPPY, RUSTC
        from tests.test_ci_script_checks_registry import clean_env, runner_root

        root.mkdir()
        checks = runner_root(root)
        for file, _ in LINT_CHECKS:
            shutil.copy2(ROOT / "scripts/ci/checks.d" / file, checks / file)
        for file in ("scripts/check_clippy_warning_count.py", "scripts/ci/script_check_gate.py",
                     ".github/workflows/ci-pr.yml"):
            destination = root / file
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / file, destination)
        fake = root.parent / "bin"
        fake.mkdir()
        probe = fake / "probe"
        probe.write_text(f"#!{sys.executable}\n" + """
import json, os, sys
from pathlib import Path
name = Path(sys.argv[0]).name
args = sys.argv[1:]
if name == "rustc":
    print(os.environ["RUSTC_VERSION"], end="")
elif name == "cargo" and args == ["clippy", "-V"]:
    print(os.environ["CLIPPY_VERSION"], end="")
elif name == "x86_64-w64-mingw32-gcc":
    assert args == ["-print-file-name=libkernel32.a"]
    print(os.environ["IMPORT_LIB"])
else:
    with open(os.environ["LINT_LOG"], "a") as out:
        print(json.dumps([args, os.environ.get("CARGO_BUILD_JOBS"),
                          os.environ.get("CARGO_TARGET_DIR"),
                          os.environ.get("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"),
                          os.environ.get("BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu")]), file=out)
    if args[0] == "clippy":
        print(os.environ["PAYLOAD"])
        sys.exit(int(os.environ["CLIPPY_RC"]))
    if args[0] == "check":
        sys.exit(int(os.environ["CROSS_RC"]))
""")
        probe.chmod(0o755)
        for name in ("cargo", "rustc", "node", "npm", "x86_64-w64-mingw32-gcc"):
            (fake / name).symlink_to(probe)
        include = root.parent / "cross toolchain/include"
        include.mkdir(parents=True)
        (include / "windows.h").touch()
        link = include.parent / "lib/libkernel32.a"
        link.parent.mkdir()
        link.touch()
        def git(*args):
            return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()

        git("init", "-q", "-b", "main")
        git("config", "user.name", "Lint fixture")
        git("config", "user.email", "fixture@example.invalid")
        git("config", "commit.gpgsign", "false")
        (root / "fixture.rs").write_text("old\nkept\n")
        git("add", ".")
        git("commit", "-qm", "base")
        (root / "fixture.rs").write_text("changed\nkept\n")
        git("commit", "-qam", "head")
        env = {**clean_env(), "PATH": f"{fake}{os.pathsep}{Path(sys.executable).parent}{os.pathsep}{os.environ['PATH']}",
               "RUSTC_VERSION": RUSTC, "CLIPPY_VERSION": CLIPPY, "IMPORT_LIB": str(link),
               "LINT_LOG": str(root.parent / "lint-log"), "CLIPPY_RC": "0", "CROSS_RC": "0",
               "BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu": ""}
        return git, env

    def test_pr_and_main_use_the_same_fail_closed_lint_argv(self):
        from tests.test_clippy_warning_count import FINISHED, stream, warning

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            git, env = self.lint_fixture(root)
            log = Path(env["LINT_LOG"])
            pr = self.read_workflow("ci-pr.yml")
            for doc in (pr, self.document):
                job = doc["jobs"]["lint"]
                step = lint_step(doc)
                caller_env = {**env, **job["env"], **step["env"], "GFP_EVENT_NAME": "pull_request",
                              "CLIPPY_BASE_REF": git("rev-parse", "HEAD^1")}
                cases = [
                    (stream(warning("fixture.rs", 2), FINISHED), "0", "0", 0, 4),
                    (stream(warning("fixture.rs", 1), FINISHED), "0", "0", 1, 3),
                    ("garbage", "0", "0", 1, 3),
                    ("garbage", "17", "0", 17, 3),
                    (stream(FINISHED), "0", "23", 23, 4),
                ]
                for payload, clippy_rc, cross_rc, expected, count in cases:
                    with self.subTest(payload=payload, clippy_rc=clippy_rc, cross_rc=cross_rc):
                        log.write_text("")
                        report = root / "target/clippy-observation/report.json"
                        report.unlink(missing_ok=True)
                        result = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=root, text=True,
                                                env=dict(caller_env, PAYLOAD=payload, CLIPPY_RC=clippy_rc,
                                                         CROSS_RC=cross_rc), capture_output=True)
                        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                        calls = [json.loads(line) for line in log.read_text().splitlines()]
                        self.assertEqual([call[0] for call in calls], list(LINT_TOOLS[:count]))
                        self.assertEqual({(call[1], call[2]) for call in calls}, {("2", "target")})
                        if count == 4:
                            self.assertEqual(calls[-1][3], "x86_64-w64-mingw32-gcc")
                            self.assertIn('cross toolchain/include"', calls[-1][4])
                        self.assertEqual(report.is_file(), clippy_rc == "0")
                        if report.is_file():
                            self.assertEqual(json.loads(report.read_text())["valid"], payload != "garbage")

    def test_gate_runs_same_lint_checks_with_candidate_base_and_isolated_target(self):
        from tests.test_clippy_warning_count import FINISHED, stream, warning

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            git, env = self.lint_fixture(root)
            base = git("rev-parse", "HEAD^1")
            target = (root.parent / "stable-target").resolve()
            env.update(GFP_EVENT_NAME="pull_request", TEST_LANE_BASELINE_REF=base,
                       CLIPPY_BASE_REF="wrong-caller-base", CARGO_TARGET_DIR=str(target),
                       SCRIPT_CHECK_CHANGES_RESULT="success", SCRIPT_CHECK_CHANGED_FILES='["fixture.rs"]',
                       PAYLOAD=stream(warning("fixture.rs", 2), FINISHED), PYTHON=sys.executable)
            result = subprocess.run(["bash", RUN, "--gate"], cwd=root, env=env,
                                    capture_output=True, text=True, timeout=90)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("GATE_OK", result.stdout)
            self.assertEqual([row.rsplit("\t", 1)[1] for row in result.stdout.splitlines() if row.startswith("PASS\tlint\t")],
                             [title for _, title in LINT_CHECKS])
            calls = [json.loads(line) for line in Path(env["LINT_LOG"]).read_text().splitlines()]
            self.assertEqual([call[0] for call in calls], list(LINT_TOOLS))
            self.assertEqual({(call[1], call[2]) for call in calls}, {("2", str(target / "lint"))})
            report = json.loads((target / "lint/clippy-observation/report.json").read_text())
            self.assertEqual(report["comparison_base"], base)

    def test_policy_lint_resolves_the_pinned_node_on_a_non_login_path(self):
        registration = ROOT / "scripts/ci/checks.d" / LINT_CHECKS[1][0]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copy2(ROOT / ".nvmrc", root / ".nvmrc")
            version = (root / ".nvmrc").read_text().strip()
            nvm = root / "nvm toolchain"
            bin_dir = nvm / "versions/node" / f"v{version}" / "bin"
            bin_dir.mkdir(parents=True)
            tools = {
                "node": "#!/bin/bash\nexit 0\n",
                "npm": '#!/bin/bash\n[[ $(command -v node) == "${0%/*}/node" ]] || exit 99\n'
                       'printf "%s\\n" "$@"\nexit "$NPM_RESULT"\n',
            }
            for name, body in tools.items():
                executable = bin_dir / name
                executable.write_text(body)
                executable.chmod(0o755)
            bare_path = str(root / "non-login-bin")
            for expected in (0, 23):
                result = subprocess.run(
                    [shutil.which("bash"), "-e", "-c", 'run_check() { :; }; source "$1"; [[ $PATH == "$2" ]]',
                     "policy-lint", str(registration), bare_path], cwd=root,
                    env={"PATH": bare_path, "NVM_DIR": str(nvm), "NPM_RESULT": str(expected)},
                    capture_output=True, text=True, timeout=20,
                )
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                self.assertEqual(result.stdout.splitlines(), LINT_TOOLS[1])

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
