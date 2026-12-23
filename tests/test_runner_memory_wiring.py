"""Independent checks that memory samples bracket the real build steps."""

import copy
import json
import os
import subprocess
import sys
import tempfile
import unittest
from functools import cache
from pathlib import Path

import yaml

from scripts.ci.check_action_pins import pinned_action

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts/ci"))
import nextest_archives  # noqa: E402
BUILD = "Archive, list, compare and plan"
PHASES = {
    "rust_build": [BUILD],
    "base_compare": ["Compare tests with the comparison base"],
    "test_non_lib": ["Non-lib tests and doctests"],
    "pg15_owner_proof": ["PostgreSQL 15 exact owner proof"],
    "lint": ["just lint"],
    "scripts": ["Run script checks"],
    "relay_authority_mutations": ["Require relay-authority mutations to be killed"],
}
NIGHTLY_RELAY = "relay_authority_mutations_full"
TARGETS = {"ci-pr.yml": set(PHASES), "ci-main.yml": {"rust_build", "lint", "scripts", "test_non_lib"}, "ci-nightly.yml": {"rust_build", NIGHTLY_RELAY}}
PHASES[NIGHTLY_RELAY] = PHASES["relay_authority_mutations"]
NAMES = ["Start runner memory sampler", "Begin runner memory step", "End runner memory step", "Summarize runner memory", "Upload runner memory"]
COMMANDS = dict(zip(NAMES[:4], ["start", 'begin "$MEMORY_STEP"', "end", "finish"]))
CHECKPOINT = ["Save runner memory checkpoint", "Upload runner memory checkpoint"]
COMMANDS[CHECKPOINT[0]] = "checkpoint"
ARTIFACT = {
    "name": "runner-memory-${{ github.job }}-${{ strategy.job-index || 0 }}-attempt-${{ github.run_attempt }}",
    "path": "${{ runner.temp }}/runner-memory", "if-no-files-found": "warn", "retention-days": 7,
}


@cache
def workflow_seed(name):
    return yaml.safe_load((ROOT / ".github/workflows" / name).read_text())


def pr_build_job():
    return copy.deepcopy(workflow_seed("ci-pr.yml")["jobs"]["rust_build"])


class RunnerMemoryWiring(unittest.TestCase):
    def assert_job(self, workflow, job_id, job):
        steps = job["steps"]
        names = [s.get("name") for s in steps]
        self.assertTrue(steps[0]["uses"].startswith("actions/checkout@"))
        if workflow == "ci-main.yml" or (workflow == "ci-pr.yml" and job_id == "test_non_lib"):
            self.assertEqual(names[1:3], ["Retry checkout", NAMES[0]])
        else:
            self.assertEqual(names[1], NAMES[0])
        self.assertEqual(names[-2:], NAMES[-2:])
        if job_id in ("lint", "pg15_owner_proof"):
            saved, uploaded = [names.index(name) for name in CHECKPOINT]
            self.assertEqual(saved + 1, uploaded)
            first = "just lint" if job_id == "lint" else "Reuse archived lib test binary"
            self.assertLess(uploaded, names.index(first))
            self.assertEqual(names.count(CHECKPOINT[0]), 1)
            self.assertEqual(names.count(CHECKPOINT[1]), 1)
        else:
            self.assertFalse(set(CHECKPOINT) & set(names))
        phases = ["Archive, list and plan"] if workflow == "ci-main.yml" and job_id == "rust_build" else PHASES[job_id]
        begins = [i for i, s in enumerate(steps) if s.get("name") == NAMES[1]]
        ends = [i for i, s in enumerate(steps) if s.get("name") == NAMES[2]]
        self.assertEqual([steps[i]["env"]["MEMORY_STEP"] for i in begins], phases)
        self.assertEqual(len(ends), len(phases))
        for name in (NAMES[0], *NAMES[-2:]):
            self.assertEqual(names.count(name), 1)
        for label, begin, end in zip(phases, begins, ends):
            self.assertEqual(begin + 1, names.index(label))
            self.assertEqual(end - 1, names.index(label))
            build = steps[names.index(label)]
            self.assertNotIn("continue-on-error", build)
            self.assertEqual(steps[begin].get("if"), build.get("if"))
        for step in steps:
            name = step.get("name")
            if "runner-memory.sh" in step.get("run", ""):
                self.assertIn(name, COMMANDS)
            if name not in NAMES + CHECKPOINT:
                continue
            self.assertIs(step.get("continue-on-error"), True)
            if name in NAMES[2:]:
                self.assertEqual(step.get("if"), "always()")
            if name in COMMANDS:
                self.assertEqual(step["run"], "bash scripts/ci/runner-memory.sh " + COMMANDS[name])
                self.assertEqual(step.get("shell"), "bash")
                self.assertEqual(step["env"].get("BASH_ENV"), "/dev/null")
            else:
                self.assertTrue(pinned_action(step.get("uses"), "actions/upload-artifact"))
                expected_artifact = ARTIFACT
                if name == CHECKPOINT[1]:
                    expected_artifact = {**ARTIFACT, "name": ARTIFACT["name"] + "-before-build",
                                         "path": "${{ runner.temp }}/runner-memory-checkpoint"}
                self.assertEqual(step["with"], expected_artifact)
                self.assertEqual(step.get("timeout-minutes"), 2)
        self.assertEqual(steps[-2].get("timeout-minutes"), 1)


    @unittest.skipUnless(sys.platform == "linux", "requires the Linux CI utilities")
    def test_fake_e2e_parallel_builds_isolate_targets_and_wait_for_both_results(self):
        script = ROOT / "scripts/ci/prepare-fake-e2e.sh"
        for warm, fail in ((True, ""), (False, "build"), (True, "test")):
            with self.subTest(warm=warm, fail=fail), tempfile.TemporaryDirectory() as temp:
                work = Path(temp)
                target = work / "shared target"
                if warm:
                    target.mkdir()
                    (target / "seed").write_text("cached")
                (work / "self").mkdir()
                (work / "self/cgroup").write_text("0::/")
                (work / "memory.current").write_text(str(14_000_000_000 + bool(fail)))
                os.mkfifo(work / "joined")
                cargo = work / "cargo"
                cargo.write_text("""#!/bin/bash
set -eu
kind=$1
shift
target=$CARGO_TARGET_DIR
case "$kind $*" in
    "test -p agentdesk --test e2e --no-run"|"build -p agentdesk --bin agentdesk") ;;
    *) exit 62 ;;
esac
if [[ $WARM == 1 ]]; then
    [[ $(cat "$target/seed") == cached ]]
    stat -c '%d:%i' "$target/seed" > "$kind.inode"
fi
mkdir -p "$target/debug/deps"
if [[ $kind == test ]]; then
    timeout 3 cat joined > joined-token
    [[ $(cat joined-token) == ready ]]
    install -m700 /dev/null "$target/debug/deps/e2e-test"
    printf 'test' > "$target/debug/deps/e2e-test"
    printf 'not product' > "$target/debug/agentdesk"
else
    timeout 3 bash -c 'printf ready > joined'
    printf 'product' > "$target/debug/agentdesk"
fi
printf '%s' "$target" > "$kind.done"
[[ $kind != "$FAIL" ]] || exit 23
""")
                cargo.chmod(0o700)
                env = {**os.environ, "PATH": f"{work}:{os.environ['PATH']}", "RUNNER_TEMP": temp,
                       "CARGO_TARGET_DIR": str(target), "WARM": str(int(warm)), "FAIL": fail,
                       "GITHUB_STEP_SUMMARY": "", "RUNNER_MEMORY_EXPORT_MINUTES": "",
                       "RUNNER_MEMORY_CGROUP_ROOT": temp, "RUNNER_MEMORY_PROC_ROOT": temp}
                result = subprocess.run(["bash", str(script)], cwd=work, env=env, timeout=15,
                                        text=True, capture_output=True)
                self.assertEqual(result.returncode, 23 if fail else 0, result.stderr + result.stdout)
                self.assertEqual((work / "test.done").read_text(), str(target))
                second = Path((work / "build.done").read_text())
                self.assertNotEqual(second, target)
                self.assertFalse(second.exists())
                if warm:
                    self.assertNotEqual((work / "test.inode").read_text(), (work / "build.inode").read_text())
                self.assertIn(f"limit_bytes=14000000000 over_limit={str(bool(fail)).lower()}", result.stdout)
                outputs = work / "fake-e2e-bin"
                if fail:
                    self.assertFalse(outputs.exists())
                else:
                    self.assertEqual([(outputs / name).read_text() for name in ("e2e", "agentdesk")],
                                     ["test", "product"])

    def test_every_heavy_build_has_bounded_step_measurements(self):
        for workflow, targets in TARGETS.items():
            jobs = workflow_seed(workflow)["jobs"]
            self.assertEqual({j for j, job in jobs.items() if any(s.get("name") in NAMES for s in job.get("steps", []))}, targets)
            for job_id in targets:
                with self.subTest(workflow=workflow, job=job_id):
                    self.assert_job(workflow, job_id, jobs[job_id])

    def test_relay_mutation_jobs_name_mid_build_copies_after_their_final_artifact(self):
        for workflow, job_id in (("ci-pr.yml", "relay_authority_mutations"), ("ci-nightly.yml", NIGHTLY_RELAY)):
            job = workflow_seed(workflow)["jobs"][job_id]
            with self.subTest(workflow=workflow):
                self.assertEqual(job["env"]["RUNNER_MEMORY_EXPORT_NAME"], ARTIFACT["name"])
                # Dense copies near the 61-63 minute loss bound how long the runner stayed alive.
                self.assertEqual(job["env"]["RUNNER_MEMORY_EXPORT_MINUTES"], "15 30 45 50 55 58 60")
                gate = next(step for step in job["steps"] if step.get("name") == PHASES[job_id][0])
                self.assertLess(60, gate["timeout-minutes"])
                # The exporter reads the artifact token that Setup sccache leaves in the environment.
                names = [step.get("name") for step in job["steps"]]
                self.assertLess(names.index("Setup sccache"), names.index(NAMES[1]))

    def test_cleanup_condition_and_phase_label_are_required(self):
        for name, field, replacement in [(NAMES[2], "if", "success()"), (NAMES[1], "env", {"BASH_ENV": "/dev/null", "MEMORY_STEP": "setup"})]:
            job = pr_build_job()
            next(s for s in job["steps"] if s.get("name") == name)[field] = replacement
            with self.subTest(mutation=name), self.assertRaises(AssertionError):
                self.assert_job("ci-pr.yml", "rust_build", job)

    def test_manual_cold_build_hands_archives_an_empty_target_and_no_wrappers(self):
        # #8588: the lib-test peak counts only from a run that cannot reuse earlier compilation.
        workflow = workflow_seed("ci-main.yml")
        self.assertEqual(workflow[True]["workflow_dispatch"]["inputs"]["cold_build"]["default"], False)
        job = workflow["jobs"]["rust_build"]
        self.assertEqual(job["env"]["ADK_CI_COLD_BUILD"],
                         "${{ github.event_name == 'workflow_dispatch' && inputs.cold_build && '1' || '' }}")
        names = [step.get("name") for step in job["steps"]]
        cold = job["steps"][names.index("Bypass compiler caches for the cold build")]
        self.assertEqual(cold["if"], "env.ADK_CI_COLD_BUILD == '1'")
        self.assertLess(max(names.index("Setup sccache"), names.index("Disable remote compiler cache")),
                        names.index(cold["name"]))
        self.assertLess(names.index(cold["name"]), names.index("Archive, list and plan"))
        # Pushes keep today's cache settings.
        self.assertEqual(workflow["env"]["RUSTC_WRAPPER"], "sccache")
        for name in ("Setup sccache", "Cache Cargo dependencies"):
            self.assertEqual(job["steps"][names.index(name)]["if"], "runner.environment == 'github-hosted'")
        evidence = job["steps"][names.index("Record cold build evidence")]
        self.assertEqual(evidence["if"], "always() && env.ADK_CI_COLD_BUILD == '1'")
        self.assertLess(names.index("Archive, list and plan"), names.index(evidence["name"]))

        with tempfile.TemporaryDirectory() as temp:
            temp = Path(temp)
            stale = temp / "cold-target-7-1/debug"
            stale.mkdir(parents=True)  # a rerun on a persistent runner must not inherit it
            # The caller's shell must not decide what the archive Cargo call sees.
            caller = {k: v for k, v in os.environ.items() if k not in ("CARGO_TARGET_DIR", "RUSTC_WORKSPACE_WRAPPER")}
            base = {**caller, **workflow["env"], **{k: str(v) for k, v in job["env"].items()}, "ADK_CI_COLD_BUILD": "1"}
            step_env = {**base, "RUNNER_TEMP": str(temp), "GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "1",
                        "GITHUB_ENV": str(temp / "env"), **cold["env"]}
            subprocess.run(["bash", "-c", cold["run"]], env=step_env, check=True)
            exported = dict(line.split("=", 1) for line in (temp / "env").read_text().splitlines())
            self.assertEqual(exported["CARGO_TARGET_DIR"], str(temp / "cold-target-7-1"))
            self.assertFalse(stale.exists())

            # A stand-in cargo records the environment the real archive call hands its child.
            (temp / "bin").mkdir()
            (temp / "bin/cargo").write_text('#!/bin/sh\nprintf "%s %s|%s|%s|%s\\n" "$1" "$2" "${CARGO_TARGET_DIR-unset}" '
                                            '"${RUSTC_WRAPPER-unset}" "${RUSTC_WORKSPACE_WRAPPER-unset}" >> "$FAKE_CARGO_LOG"\nexit 3\n')
            (temp / "bin/cargo").chmod(0o755)
            for label, env, seen in (("cold", {**base, **exported}, f"{temp / 'cold-target-7-1'}||"),
                                     ("push", {**base, "ADK_CI_COLD_BUILD": ""}, "unset|sccache|unset")):
                with self.subTest(path=label):
                    log = temp / f"{label}.log"
                    rc = subprocess.run([sys.executable, "scripts/ci/nextest_ci.py", "archive", "--output", str(temp / label),
                                         "--workspace-remap", str(ROOT)], cwd=ROOT, capture_output=True,
                                        env={**env, "PATH": f"{temp / 'bin'}:{env['PATH']}", "FAKE_CARGO_LOG": str(log)}).returncode
                    self.assertEqual(rc, 3)
                    self.assertEqual(log.read_text().splitlines(), [f"nextest archive|{seen}"])
                    row, = json.loads((temp / label / "archives.json").read_text())
                    self.assertEqual(row["build"]["cold"], label == "cold")

            stems = [stem for stem, _ in nextest_archives.archive_groups(ROOT)]
            rows = [{"sha": "abc", "archive": f"{stem}.tar.zst", "exit_code": 0, "build": {"cold": True},
                     "compiled_crates": 1, "hwm_bytes": 2 ** 30 * (i + 1)} for i, stem in enumerate(stems)]

            def verdict(rows):
                (temp / "archives.json").write_text(json.dumps(rows))
                rc = subprocess.run([sys.executable, "scripts/ci/nextest_ci.py", "cold-evidence",
                                     "--archives", str(temp / "archives.json"), "--output", str(temp / "out.json")],
                                    cwd=ROOT, env={**os.environ, "GITHUB_STEP_SUMMARY": ""}, capture_output=True).returncode
                return rc, json.loads((temp / "out.json").read_text())

            rc, measured = verdict(rows)
            self.assertEqual((rc, measured["status"], measured["sha"]), (0, "measured", "abc"))
            self.assertEqual([a["hwm_bytes"] for a in measured["archives"]], [row["hwm_bytes"] for row in rows])
            rc, missing = verdict(rows[:-1] + [{k: v for k, v in rows[-1].items() if k != "hwm_bytes"}])
            self.assertEqual((rc, missing["failures"]), (1, [f"hwm_evidence_missing:{stems[-1]}"]))
            self.assertEqual((missing["archives"][-1]["hwm_bytes"], missing["archives"][-1]["under_limit"]), (None, None))

    @unittest.skipUnless(sys.platform == "linux", "requires Linux wait4 rusage")
    def test_cold_evidence_takes_each_archive_peak_from_its_cargo_process_tree(self):
        mib = 2 ** 20
        cases = {"reused": ([], False), "short": ([96], False), "long": ([48, 160], True)}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "scripts").symlink_to(ROOT / "scripts", target_is_directory=True)
            compiler = root / "rustc"
            compiler.write_text(f"#!{sys.executable}\nimport sys, time\n"
                                "block = b'x' * (int(sys.argv[1]) << 20)\ntime.sleep(float(sys.argv[2]))\n")
            compiler.chmod(0o755)
            cargo = root / "cargo"
            cargo.write_text(f"#!{sys.executable}\n" + """\
import os
from pathlib import Path
import subprocess
import sys

if sys.argv[2] == "archive":
    sizes, pause = os.environ["COMPILE_MIB"].split(), os.environ["COMPILE_SECONDS"]
    for index, size in enumerate(sizes):
        print(f"\\x1b[1m\\x1b[92m   Compiling\\x1b[0m crate{index} v0.1.0", file=sys.stderr, flush=True)
        subprocess.run(["rustc", size, pause], check=True)
    print("    Finished `test` profile [unoptimized] target(s)", file=sys.stderr, flush=True)
    Path(sys.argv[sys.argv.index("--archive-file") + 1]).write_text("archive")
else:
    print('{"rust-suites": {}}')
""")
            cargo.chmod(0o755)
            for name, (sizes, long_compile) in cases.items():
                with self.subTest(case=name):
                    run = root / name
                    run.mkdir()
                    env = {**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "RUNNER_TEMP": str(run),
                           "ADK_CI_COLD_BUILD": "1", "CARGO_TARGET_DIR": str(run / "target"),
                           "RUSTC_WRAPPER": "", "RUSTC_WORKSPACE_WRAPPER": "", "GITHUB_STEP_SUMMARY": "",
                           "COMPILE_MIB": " ".join(map(str, sizes)), "COMPILE_SECONDS": "2" if long_compile else "0"}
                    cli = (sys.executable, "scripts/ci/nextest_ci.py")
                    subprocess.run([*cli, "archive", "--output", str(run), "--workspace-remap", str(root)],
                                   cwd=root, env=env, timeout=60, check=True, capture_output=True)
                    result = subprocess.run([*cli, "cold-evidence", "--archives", str(run / "archives.json"),
                                             "--output", str(run / "verdict.json")],
                                            cwd=root, env=env, timeout=20, capture_output=True, text=True)
                    verdict = json.loads((run / "verdict.json").read_text())
                    self.assertEqual((result.returncode, verdict["status"], verdict["failures"]), (0, "measured", []))
                    archive, = verdict["archives"]
                    self.assertEqual(archive["reused"], not sizes)
                    if sizes:
                        self.assertGreaterEqual(archive["hwm_bytes"], max(sizes) * mib)
                        self.assertLess(archive["hwm_bytes"], (max(sizes) + 64) * mib)
                        self.assertIn(f"- lib-tests: largest process HWM {archive['hwm_bytes'] / 2 ** 30:.2f} GiB",
                                      result.stdout)
                    else:
                        self.assertLess(archive["hwm_bytes"], 64 * mib)
                        self.assertIn("- lib-tests: reused (no compile)", result.stdout)

    def test_archive_universe_streams_the_merged_listing_bytes(self):
        # #8895: the merged inventory is written in pieces, byte for byte what the whole-string write produced.
        import nextest_ci
        from unittest import mock
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            upper = root / "crates/adk-upper-extra"
            upper.mkdir(parents=True)
            (upper / "Cargo.toml").write_text('[package]\nname = "adk-upper-extra"\n')
            cargo = root / "bin/cargo"
            cargo.parent.mkdir()
            stems = ("lib-tests", "lib-tests-adk-upper-extra")
            listings = [{"rust-build-meta": {"stem": stem}, "test-count": 1000,
                         "rust-suites": {f"{stem}::{i}": {"binary-id": f"{stem}::{i}", "kind": "lib",
                                                          "testcases": {f"t{n}": {"ignored": False} for n in range(50)}}
                                         for i in range(20)}} for stem in stems]
            for stem, listing in zip(stems, listings):
                (cargo.parent / f"{stem}.json").write_text(json.dumps(listing))
            cargo.write_text(f"#!{sys.executable}\n" + """\
from pathlib import Path
import sys

archive = Path(sys.argv[sys.argv.index("--archive-file") + 1])
if sys.argv[2] == "archive":
    archive.write_text("archive")
else:
    print((Path(sys.argv[0]).parent / archive.name.replace(".tar.zst", ".json")).read_text())
""")
            cargo.chmod(0o755)
            merged = copy.deepcopy(listings[0])
            merged["rust-suites"].update(listings[1]["rust-suites"])
            merged["test-count"] += listings[1]["test-count"]
            expected = json.dumps(merged) + "\n"
            out = root / "out"
            writes, real_open = [], Path.open

            def recording_open(path, *args, **kwargs):
                handle = real_open(path, *args, **kwargs)
                if path.name == "universe.json":
                    write = handle.write
                    handle.write = lambda data: writes.append(data) or write(data)
                return handle

            args = mock.Mock(output=str(out), workspace_remap=str(root), extract_to=None, memory_phase=None)
            env = {"PATH": f"{cargo.parent}:{os.environ['PATH']}", "RUSTC_WRAPPER": "", "RUSTC_WORKSPACE_WRAPPER": "",
                   "ADK_CI_COLD_BUILD": "", "RUNNER_ENVIRONMENT": ""}
            cwd = os.getcwd()
            os.chdir(root)
            try:
                with mock.patch.dict(os.environ, env), mock.patch.object(Path, "open", recording_open):
                    self.assertEqual(nextest_archives.cmd_archive(nextest_ci._SELF, args), 0)
            finally:
                os.chdir(cwd)
            self.assertEqual((out / "universe.json").read_bytes(), expected.encode())
            self.assertEqual("".join(writes), expected)
            self.assertGreater(len(writes), 1)


# #8464: a hung evidence upload (PR #8842, >2h) must not hold the landing gate.
PR_EVIDENCE = ("Upload landing regeneration diff", "Upload giant-file progress evidence", "Upload maintainability audit artifact")
MAIN_EVIDENCE = ("Upload giant-file progress evidence", "Upload maintainability audit artifact")


class EvidenceUploadsAreBounded(unittest.TestCase):
    def test_build_and_upload_checks_share_one_parse_and_isolate_cleanup_edits(self):
        from unittest import mock

        workflow_seed.cache_clear()
        wiring = RunnerMemoryWiring()
        with mock.patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse:
            job = pr_build_job()
            next(step for step in job["steps"] if step.get("name") == NAMES[2])["if"] = "success()"
            with self.assertRaises(AssertionError):
                wiring.assert_job("ci-pr.yml", "rust_build", job)
            self.assertIn(PR_EVIDENCE[0], self.steps("ci-pr.yml"))
            wiring.assert_job("ci-pr.yml", "rust_build", pr_build_job())
        self.assertEqual(parse.call_count, 1)

    def steps(self, workflow):
        jobs = workflow_seed(workflow)["jobs"]
        return {step.get("name"): step for job in ("scripts", "scripts_census", "scripts_e2e", "scripts_contracts2")
                for step in jobs[job]["steps"]}

    def test_required_needs_evidence_uploads_are_bounded_and_non_failing(self):
        for workflow, names, non_failing in (("ci-pr.yml", PR_EVIDENCE, True), ("ci-main.yml", MAIN_EVIDENCE, False)):
            steps = self.steps(workflow)
            for name in names:
                with self.subTest(workflow=workflow, step=name):
                    step = steps[name]
                    self.assertTrue(step["uses"].startswith("actions/upload-artifact"))
                    self.assertEqual(step.get("timeout-minutes"), 10)
                    if non_failing:
                        self.assertIs(step.get("continue-on-error"), True)
