"""Run the repository generator through CI's static check entry point."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from collections import Counter
from collections.abc import Mapping
from functools import cache
from pathlib import Path
from unittest.mock import patch

import yaml
from scripts.ci.script_check_registry import check_files, registry_text


ROOT = Path(__file__).resolve().parents[1]
RUNNER = ROOT / "scripts/ci-script-checks.sh"
GENERATOR = ROOT / "scripts/generate_user_feature_map.py"
GUARD_TITLE = "User feature map static check"
CONTRACT_TITLE = "User feature map generation contract"
SOURCE_TITLE = "User feature map source contract"


def feature_map_base(env: Mapping[str, str]) -> str:
    base = env.get("TEST_LANE_BASELINE_REF") or env.get("GFP_BASE_SHA")
    if not base:
        if any(env.get(key) for key in ("CI", "GITHUB_ACTIONS", "GFP_EVENT_NAME", "GITHUB_EVENT_NAME")):
            raise ValueError("CI feature map check requires TEST_LANE_BASELINE_REF or GFP_BASE_SHA")
        base = "origin/main"
    done = subprocess.run(
        ["git", "rev-parse", "--verify", f"{base}^{{commit}}"], cwd=ROOT,
        capture_output=True, text=True, timeout=30,
    )
    if done.returncode or not re.fullmatch(r"[0-9a-f]{40}\n?", done.stdout):
        raise ValueError(f"feature map base commit unavailable: {base}")
    return base


def block(title: str, shard: str) -> str:
    source = registry_text(ROOT)
    start = source.index(f'if run_check {shard} "{title}"; then\n')
    next_check = source.find('\nif run_check ', start + 1)
    return source[start:next_check if next_check >= 0 else len(source)]


@cache
def workflow_jobs(name: str) -> dict:
    return yaml.safe_load((ROOT / ".github/workflows" / name).read_text())["jobs"]


class UserFeatureMapStatic(unittest.TestCase):
    def test_repository_generator_check_runs_and_inventory_is_nonempty(self) -> None:
        base = feature_map_base(os.environ)
        with tempfile.TemporaryDirectory(prefix="feature-map-guards-") as directory:
            done = subprocess.run(
                [sys.executable, str(GENERATOR), "--output-dir", directory, "--base-ref", base], cwd=ROOT,
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            report = json.loads((Path(directory) / "user-feature-coverage.json").read_text())
        self.assertEqual(report["schema_version"], 1)
        self.assertGreater(report["applicable"], 0)
        self.assertEqual(report["covered"] + report["missing"], report["applicable"])
        self.assertTrue(report["by_feature"])
        rows = yaml.safe_load((ROOT / "docs/user-feature-map.rows.yaml").read_text())
        expected = {feature["feature_id"]: feature for feature in rows["features"]}
        self.assertEqual(set(report["by_feature"]), set(expected))
        for feature_id, summary in report["by_feature"].items():
            with self.subTest(feature=feature_id):
                self.assertIs(type(summary["needs_live"]), bool)
                self.assertEqual(summary["needs_live"], expected[feature_id].get("needs_live", True))
                names = summary["test_names"]
                self.assertIsInstance(names, list)
                self.assertTrue(all(isinstance(name, str) and name.strip() for name in names))
                self.assertEqual(len(names), len(set(names)))
                self.assertCountEqual(names, expected[feature_id].get("test_names", []))
                self.assertIsInstance(summary["scenario_references"], list)
                if all(entry["status"] == "unsupported" for entry in summary["tuples"]):
                    self.assertEqual(summary["covered"], 0)
        scenarios = ROOT / "tests/e2e/tui_relay/scenarios"
        active = [yaml.safe_load(path.read_text()) for path in sorted(scenarios.glob("*.yaml"))]
        counts = Counter(item["coverage_class"] for item in active)
        self.assertEqual(report["scenario_counts"], {
            "active": len(active), "live": counts["live"], "fixture": counts["fixture"],
            "unsupported-known-gap": counts["unsupported-known-gap"],
            "retired": len(list((scenarios / "retired").glob("*.yaml"))),
        })
        self.assertGreater(counts["live"], 0)
        print(f"feature-map static: applicable={report['applicable']} scenarios={dict(counts)}")

    def test_guards_single_line_is_extracted_by_native_static_precheck(self) -> None:
        extracted = subprocess.run([
            "awk", '/^if run_check /{g=($3=="guards")} g && /^"\\$PYTHON" -m unittest [A-Za-z_0-9.]+ *$/ {print $NF}',
            str(RUNNER), *map(str, check_files(ROOT)),
        ], cwd=ROOT, capture_output=True, text=True, timeout=30)
        self.assertEqual(extracted.returncode, 0, extracted.stderr)
        self.assertEqual(extracted.stdout.splitlines().count("tests.test_user_feature_map_static"), 1)
        self.assertIn('"$PYTHON" -m unittest tests.test_user_feature_map_static\n',
                      block(GUARD_TITLE, "guards"))

    def test_contracts_register_generator_and_complete_red_suite(self) -> None:
        source = block(SOURCE_TITLE, "contracts")
        self.assertIn('"$PYTHON" scripts/generate_user_feature_map.py --validate --base-ref "$feature_map_base"', source)
        self.assertIn('-m scripts.ci.user_feature_map_report --base-ref "$feature_map_base"', source)
        self.assertIn('"$PYTHON" -m unittest tests.test_generate_user_feature_map',
                      block(CONTRACT_TITLE, "contracts"))
        self.assertIn("TEST_LANE_BASELINE_REF", source)
        self.assertIn("GFP_BASE_SHA", source)
        self.assertIn("origin/main", source)
        self.assertIn("exit 1", source)

    def test_ci_consumers_read_and_parse_each_workflow_once(self) -> None:
        workflow_jobs.cache_clear()
        directory = ROOT / ".github/workflows"
        reads = []
        read_text = Path.read_text

        def record(path, *args, **kwargs):
            text = read_text(path, *args, **kwargs)
            if path.parent == directory:
                reads.append((path.name, text))
            return text

        with (
            patch.object(Path, "read_text", record),
            patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse,
        ):
            self.assert_registered_job("scripts_contracts", "contracts")
            self.test_pr_and_main_publish_full_coverage_and_main_validates_landed_inputs()
        self.assertCountEqual([name for name, _ in reads], ["ci-pr.yml", "ci-main.yml"])
        self.assertCountEqual([call.args[0] for call in parse.call_args_list], [text for _, text in reads])

    def assert_registered_job(self, job_id: str, shard: str) -> None:
        jobs = workflow_jobs("ci-pr.yml")
        job = jobs[job_id]
        run = next(step for step in job["steps"] if step.get("name") == "Run script checks")
        self.assertEqual(run["run"], "./scripts/ci-script-checks.sh")
        self.assertEqual(run["env"]["SCRIPT_CHECK_SHARD"], shard)
        self.assertTrue(run["env"].get("TEST_LANE_BASELINE_REF") or run["env"].get("GFP_BASE_SHA"))
        self.assertIn(job_id, jobs["required_contexts"]["needs"])
        has_inline_pyyaml = any("pyyaml" in str(step.get("run", "")) for step in job["steps"])
        has_setup_action = (
            any(step.get("uses") == "./.github/actions/script-checks-setup" for step in job["steps"])
            and "pyyaml" in (ROOT / ".github/actions/script-checks-setup/action.yml").read_text(encoding="utf-8")
        )
        self.assertTrue(has_inline_pyyaml or has_setup_action)

    def test_ci_jobs_select_registered_shards_and_supply_explicit_base(self) -> None:
        for job_id, shard, title in (("scripts_guards", "guards", GUARD_TITLE),
                                     ("scripts_contracts", "contracts", CONTRACT_TITLE)):
            with self.subTest(job=job_id):
                self.assert_registered_job(job_id, shard)
                done = subprocess.run(["bash", str(RUNNER), "--shard", shard], cwd=ROOT,
                                      env={**os.environ, "PYTHON": sys.executable, "SCRIPT_CHECK_LIST": "1"},
                                      capture_output=True, text=True, timeout=60)
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                self.assertEqual(done.stdout.splitlines().count(f"{shard}\t{title}"), 1)

    def test_pr_and_main_publish_full_coverage_and_main_validates_landed_inputs(self) -> None:
        reuse = {step.get("id"): step for step in workflow_jobs("ci-main.yml")["reuse_pr_sweep"]["steps"]}
        landed = reuse["landed_map"]["run"].splitlines()[-1]
        self.assertEqual(landed, "python3 scripts/generate_user_feature_map.py --validate --base-ref HEAD")
        self.assertEqual(reuse["publish"]["if"], "steps.landed_map.outcome == 'success'")
        for workflow in ("ci-pr.yml", "ci-main.yml"):
            steps = workflow_jobs(workflow)["scripts_contracts"]["steps"]
            upload = next(step for step in steps if step.get("name") == "Upload user feature map")
            self.assertEqual(upload["with"]["path"], "target/generated-contracts/user-feature-map/")
            self.assertEqual(upload["with"]["if-no-files-found"], "error")
            checks = [step["run"] for step in steps if step.get("name") == "Check landed user feature map"]
            self.assertEqual(checks, [landed] if workflow == "ci-main.yml" else [])

    def test_base_resolution_is_explicit_in_ci_and_checked_locally(self) -> None:
        self.assertEqual(feature_map_base({}), "origin/main")
        self.assertEqual(feature_map_base({"GFP_BASE_SHA": "origin/main", "CI": "true"}), "origin/main")
        self.assertEqual(feature_map_base({"TEST_LANE_BASELINE_REF": "HEAD", "GFP_BASE_SHA": "missing"}), "HEAD")
        for marker in ("CI", "GITHUB_ACTIONS", "GFP_EVENT_NAME", "GITHUB_EVENT_NAME"):
            with self.subTest(marker=marker), self.assertRaisesRegex(ValueError, "requires"):
                feature_map_base({marker: "true"})
        with self.assertRaisesRegex(ValueError, "unavailable"):
            feature_map_base({"TEST_LANE_BASELINE_REF": "refs/heads/feature-map-nonexistent-base"})

    def test_generator_rejects_unavailable_base_instead_of_skipping(self) -> None:
        done = subprocess.run(
            [sys.executable, str(GENERATOR), "--validate", "--base-ref", "refs/heads/feature-map-nonexistent-base"],
            cwd=ROOT, capture_output=True, text=True, timeout=60,
        )
        self.assertNotEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("base", (done.stdout + done.stderr).lower())


if __name__ == "__main__":
    unittest.main()
