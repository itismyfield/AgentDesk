"""Selection contract for the `high_risk_recovery` path filter (#5232).

`dorny/paths-filter@v3` compiles every pattern into its own
`picomatch(pattern, {dot: true})` matcher and ORs them (`matchers.some(...)`),
so a leading `!` is not a subtraction but one more POSITIVE matcher for
"anything that is not this" -- which is what made this lane always true.
`test_every_pattern_stays_inside_the_reimplemented_dialect` keeps the matcher
honest: it fails if a pattern uses a picomatch feature it cannot reproduce.
"""

from __future__ import annotations

import re
import tempfile
import unittest
from functools import cache, cached_property
from pathlib import Path
from unittest import mock

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = REPO_ROOT / ".github/workflows"
WORKFLOW_PATH = WORKFLOW_DIR / "ci-pr.yml"
LANE = "high_risk_recovery"
GATES_DOC = REPO_ROOT / "docs/ci/release-gates.md"
ALWAYS_ON = "### Always-on (필터 없음)"
# One file per module imported by the three SUTs this lane runs:
# `src/high_risk_recovery.rs`, `services::hang_forensics` and
# `services::health_diagnostics`.
ONE_HOP_IMPORTS = """defaults.json policies/default-pipeline.yaml src/config.rs
    src/pipeline.rs src/services/dispatches/discord_delivery/mod.rs
    src/services/dispatches/outbox_queue.rs src/services/observability/mod.rs
    src/services/git/commit_resolver.rs src/services/platform/mod.rs
    src/config_live_reload.rs src/services/dispatch_gate.rs
    src/services/session_activity.rs""".split()
SUPPORTED_SEGMENT = re.compile(r"^[A-Za-z0-9._-]*\*?[A-Za-z0-9._-]*$")


@cache
def workflow_files() -> list[Path]:
    """GitHub honours both extensions; walking one leaves a blind spot."""
    return sorted(q for ext in ("*.yml", "*.yaml") for q in WORKFLOW_DIR.glob(ext))


class Workflow:
    def __init__(self, path: Path):
        self.path = path
        self.text = path.read_text(encoding="utf-8")
        self.jobs = (yaml.safe_load(self.text) or {}).get("jobs") or {}

    @cached_property
    def filter_blocks(self) -> tuple[dict, ...]:
        blocks = []
        for job in self.jobs.values():
            for step in job.get("steps") or []:
                if str(step.get("uses", "")).partition("@")[0] == "dorny/paths-filter":
                    assert "predicate-quantifier" not in step["with"], "quantifier moved"
                    blocks.append(yaml.safe_load(step["with"]["filters"]))
        return tuple(blocks)

    def lane_filters(self) -> dict[str, tuple[str, ...]]:
        for block in self.filter_blocks:
            if LANE in block:
                return {n: tuple(p) for n, p in block.items()}
        raise AssertionError(f"{self.path.name}: no paths-filter block defines {LANE}")


def load_filters(workflow: Path = WORKFLOW_PATH) -> dict[str, tuple[str, ...]]:
    return Workflow(workflow).lane_filters()


def _atom(part: str) -> str:
    return "[^/]*" if part == "*" else re.escape(part)


def pattern_to_regex(pattern: str) -> re.Pattern[str]:
    """Trailing `/**` matches the prefix and all beneath it; `*` matches a run
    of non-`/` characters (possibly empty, dots not special); rest is literal."""
    body, suffix = pattern, ""
    if pattern.endswith("/**"):
        body, suffix = pattern[: -len("/**")], "(?:/.*)?"
    segments = [
        "".join(map(_atom, re.split(r"(\*)", seg))) for seg in body.split("/")
    ]
    return re.compile("^" + "/".join(segments) + suffix + "$")


def select(filters: dict[str, tuple[str, ...]], changed: list[str]) -> set[str]:
    """The filter names dorny would set to `true` for this changed-file list."""
    return {
        name
        for name, patterns in filters.items()
        if any(pattern_to_regex(q).match(p) for q in patterns for p in changed)
    }


class HighRiskRecoveryPathFilterTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = staticmethod(cache(Workflow))
        cls.addClassCleanup(cls.workflow.cache_clear)
        cls.addClassCleanup(workflow_files.cache_clear)
        cls.filters = cls.workflow(WORKFLOW_PATH).lane_filters()

    def test_image_outbox_children_trigger_high_risk_lane(self) -> None:
        for path in (
            "src/services/message_outbox/attachments.rs",
            "src/server/outbox_worker.rs",
            "src/server/outbox_worker/claim.rs",
        ):
            with self.subTest(path=path):
                self.assertIn(LANE, select(self.filters, [path]))

    def test_lane_and_workflow_scan_share_filters_across_jobs(self) -> None:
        text = (
            "jobs:\n"
            "  first:\n"
            "    steps:\n"
            "      - uses: dorny/paths-filter@v3\n"
            "        with: {filters: 'docs: [README.md]'}\n"
            "  second:\n"
            "    steps:\n"
            "      - uses: dorny/paths-filter@v3\n"
            "        with: {filters: 'high_risk_recovery: [src/**]'}\n"
        )
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "paths.yaml"
            path.write_text(text, encoding="utf-8")
            with mock.patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse:
                self.assertEqual(select(self.workflow(path).lane_filters(), ["src/lib.rs"]), {LANE})
                self.assertEqual(list(self.workflow(path).filter_blocks), [{"docs": ["README.md"]}, {LANE: ["src/**"]}])
            self.assertCountEqual(
                [call.args[0] for call in parse.call_args_list],
                [text, "docs: [README.md]", "high_risk_recovery: [src/**]"],
            )

    def test_no_pattern_is_negated_in_any_workflow(self) -> None:
        """#5232 is a defect class, not one file -- `ci-main.yml` carried the
        same `!` line. Walk the directory so new workflows are covered too."""
        blocks = [
            (wf.name, b)
            for wf in workflow_files()
            for b in self.workflow(wf).filter_blocks
        ]
        negated = [
            (wf, n, q) for wf, b in blocks for n, ps in b.items() for q in ps
            if q.startswith("!")
        ]
        self.assertEqual(negated, [], "a leading `!` re-opens the #5232 defect")
        self.assertIn("ci-pr.yml", {wf for wf, _ in blocks})

    def test_the_lane_selects_for_every_one_hop_import_of_its_suts(self) -> None:
        """`ci-pr.yml` gates this lane on a path list, so the list has to reach
        every module its SUTs import; a miss skips the lane silently."""
        for path in ONE_HOP_IMPORTS:
            with self.subTest(path=path):
                self.assertIn(LANE, select(self.filters, [path]))

    def test_ci_main_runs_the_lane_on_cache_miss(self) -> None:
        """High-risk recovery runs whenever verified evidence is unavailable."""
        workflow = self.workflow(WORKFLOW_DIR / "ci-main.yml")
        main = yaml.load(workflow.text, Loader=yaml.BaseLoader)
        self.assertIn("main", main["on"]["push"]["branches"])
        self.assertIn("workflow_dispatch", main["on"])
        self.assertEqual(main["jobs"]["rust_build"]["needs"], "reuse_pr_sweep")
        self.assertEqual(main["jobs"]["rust_build"]["if"], "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}")
        for name in ("rust_tests", "test_evidence"):
            self.assertNotIn("needs.changes", main["jobs"][name]["if"])
        self.assertEqual(workflow.filter_blocks, ())

    def test_release_gates_doc_agrees_with_ci_main_gating(self) -> None:
        """Nothing read `docs/ci/release-gates.md`, so the commit above left
        it still describing a `needs: changes` gate on main. A reader who
        trusts the doc restores that `if:` -- which is #5232 re-opening.
        Anchor both directions on the job's own `name`, not on prose."""
        job = self.workflow(WORKFLOW_DIR / "ci-main.yml").jobs["rust_build"]
        _, heading, rest = GATES_DOC.read_text(encoding="utf-8").partition(ALWAYS_ON)
        self.assertTrue(heading, f"release-gates.md: `{ALWAYS_ON}` section is gone")
        self.assertEqual(
            job["needs"] == "reuse_pr_sweep" and "needs.changes" not in job["if"],
            job["name"] in rest.split("\n###", 1)[0],
            "ci-main gating and the release-gates.md always-on list disagree",
        )

    def test_every_pattern_stays_inside_the_reimplemented_dialect(self) -> None:
        """Same scope as the `!` guard: a pattern `pattern_to_regex` cannot
        reproduce would make every `select()` assertion above meaningless."""
        for wf in workflow_files():
            for block in self.workflow(wf).filter_blocks:
                for name, patterns in block.items():
                    for q in patterns:
                        with self.subTest(workflow=wf.name, filter=name, pattern=q):
                            body = q[: -len("/**")] if q.endswith("/**") else q
                            self.assertNotIn("**", body, "`**` only trails")
                            for segment in body.split("/"):
                                self.assertRegex(segment, SUPPORTED_SEGMENT)

    def test_accepted_turn_provider_inputs_select_regressions(self) -> None:
        for path in (
            "src/services/codex_tmux_wrapper.rs", "src/services/gemini.rs",
            "src/services/provider.rs",
            "src/services/provider/cancel_watchdog.rs",
            "src/services/process.rs", "src/services/process/stream_child.rs",
            "src/services/stream_json_cli/runner.rs",
        ):
            with self.subTest(path=path):
                self.assertIn(LANE, select(self.filters, [path]))

    def test_provider_launch_and_session_host_paths_select_the_lane(self) -> None:
        for path in (
            "src/services/claude.rs", "src/services/claude/tui_session_launch.rs",
            "src/services/codex.rs", "src/services/codex/followup_reader.rs",
            "src/services/session_host.rs", "src/services/session_host/resolve.rs",
        ):
            with self.subTest(path=path):
                self.assertIn(LANE, select(self.filters, [path]))

    def test_unrelated_documentation_change_does_not_select_the_lane(self) -> None:
        changed = ["docs/architecture/relay.md", "README.md", "AGENTS.md"]
        self.assertNotIn(LANE, select(self.filters, changed))

    def test_recovery_code_and_shared_dependencies_select_the_lane(self) -> None:
        for path in (
            "src/high_risk_recovery.rs",
            "src/services/hang_forensics.rs",
            "src/services/discord/relay_recovery.rs",
            "src/services/discord/placeholder_live_events/mod.rs",
            "Cargo.toml",
            "migrations/postgres/0101_canonical_discord_session_identity.sql",
            "policies/ci-recovery.js",
            "policies/default-pipeline.yaml",
        ):
            with self.subTest(path=path):
                self.assertIn(LANE, select(self.filters, [path]))

    def test_workflow_and_check_configuration_changes_select_the_lane(self) -> None:
        for path in (
            ".github/workflows/ci-pr.yml",
            "scripts/ci/postgres-service.sh",
        ):
            with self.subTest(path=path):
                self.assertIn(LANE, select(self.filters, [path]))

    def test_multi_area_pull_request_selects_the_union_of_its_lanes(self) -> None:
        areas = [
            ["dashboard/src/app.tsx"],
            ["src/services/discord/relay_recovery.rs"],
            ["migrations/postgres/0102_example.sql"],
            ["docs/architecture/relay.md"],
        ]
        union = set().union(*(select(self.filters, area) for area in areas))
        self.assertEqual(select(self.filters, [p for a in areas for p in a]), union)
        self.assertLessEqual({"dashboard", LANE, "rust_or_policy"}, union)


class WorkflowFixtureTests(unittest.TestCase):
    def test_pr_checks_share_one_parse_and_explicit_paths_are_fresh(self):
        workflow = """jobs:
  changes:
    steps:
      - uses: dorny/paths-filter@v3
        with:
          filters: 'other: [README.md]'
      - uses: dorny/paths-filter@v3
        with:
          filters: 'high_risk_recovery: [.github/workflows/ci-pr.yml, scripts/ci/postgres-service.sh]'
"""
        suite = unittest.TestSuite([
            HighRiskRecoveryPathFilterTests("test_workflow_and_check_configuration_changes_select_the_lane"),
            HighRiskRecoveryPathFilterTests("test_no_pattern_is_negated_in_any_workflow"),
        ])
        with mock.patch(f"{__name__}.workflow_files", return_value=[WORKFLOW_PATH]), \
                mock.patch.object(Path, "read_text", return_value=workflow), \
                mock.patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse:
            result = suite.run(unittest.TestResult())
        self.assertTrue(result.wasSuccessful(), result.errors + result.failures)
        self.assertEqual(parse.call_args_list.count(mock.call(workflow)), 1)

        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "ci-pr.yaml"
            for changed, expected in (("first.rs", {LANE}), ("second.rs", set())):
                path.write_text(workflow.replace(".github/workflows/ci-pr.yml", changed))
                self.assertEqual(select(load_filters(path), ["first.rs"]), expected)


if __name__ == "__main__":
    unittest.main()
