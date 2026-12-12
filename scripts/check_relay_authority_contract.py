#!/usr/bin/env python3
"""Enforce the declared relay-authority lane floors against the nextest list the CI run executes."""

from __future__ import annotations

import argparse
import functools
import json
import importlib.util
import os
import re
import shlex
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Sequence

import yaml

DEFAULT_MANIFEST = Path("scripts/relay_authority_contract_targets.json")
PR_WORKFLOW = Path(".github/workflows/ci-pr.yml")
RELAY_AUTHORITY_CONTEXT = "relay-authority-contract"
JUDGE_JOB = "required_contexts"
BUILD_JOB = "rust_build"
RELAY_AUTHORITY_MUTATIONS_JOB = "relay_authority_mutations"
# The judge reads these for the relay context: the single nextest run (N) and the mutation shards.
JUDGE_NEEDS = ("changes", "rust_build", "rust_tests", "test_evidence", RELAY_AUTHORITY_MUTATIONS_JOB)
FLOOR_COMMAND = 'python3 scripts/check_relay_authority_contract.py --nextest-list "$NEXTEST_DIR/universe.json"'
CONDITION3_MUTATION_SCRIPT = Path("scripts/run_relay_authority_mutations.sh")
CONDITION3_MUTATION_COMMAND = f"bash {CONDITION3_MUTATION_SCRIPT}"
RUST_REQUIRED_IF = "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_tests_skip != 'true' }}"
VERIFIED_RUST_SKIP = ("${{ steps.comment_only.outcome == 'success' && "
                      "steps.comment_only.outputs.comment_only == 'true' && "
                      "steps.comment_only.outputs.rust_tests_skip == 'true' && 'true' || 'false' }}")
# An absent filter or wiring output must run mutations; only two explicit falses skip them.
CONDITION3_MUTATION_IF = (
    "steps.mutation_paths.outputs.mutation_sources != 'false'"
    " || steps.mutation_wiring.outputs.wiring_changed != 'false'"
)
MUTATION_FILTER_STEP_ID = "mutation_paths"
ROOT_BINARY = "agentdesk"
PACKAGE_OPTION = "--package="
SURFACE_GUARD_KINDS = ("mutation_row", "named_target", "entry_test", "known_gap")


class ManifestError(ValueError):
    """The checked-in relay-authority lane manifest is invalid."""


@dataclass(frozen=True)
class Lane:
    name: str
    boundary: str
    module: str
    command: tuple[str, ...]
    minimum: int


    @property
    def binary(self) -> str:
        """The lib binary the command tests: `--package=<name>`, else the root package `cargo test` runs."""
        return next((item[len(PACKAGE_OPTION):] for item in self.command if item.startswith(PACKAGE_OPTION)), ROOT_BINARY)

    @property
    def filters(self) -> list[str]:
        return [item for item in self.command[2:] if not item.startswith("-")]


@dataclass(frozen=True)
class LaneResult:
    lane: Lane
    selected: int


WorkflowJob = Callable[[str], dict[str, object]]


def workflow_job_reader(repo_root: Path) -> WorkflowJob:
    @functools.cache
    def jobs() -> object:
        try:
            payload = yaml.safe_load((repo_root / PR_WORKFLOW).read_text(encoding="utf-8"))
        except (OSError, yaml.YAMLError) as error:
            raise ManifestError(f"cannot read workflow {PR_WORKFLOW}: {error}") from error
        return payload.get("jobs") if isinstance(payload, dict) else None

    def job(job_id: str) -> dict[str, object]:
        loaded = jobs()
        found = loaded.get(job_id) if isinstance(loaded, dict) else None
        if not isinstance(found, dict):
            raise ManifestError(f"workflow {PR_WORKFLOW} must contain jobs.{job_id}")
        return found

    return job


def validate_workflow_contract(
    repo_root: Path,
    lanes: Sequence[Lane],
    mutations_present: bool,
    workflow_job: WorkflowJob | None = None,
) -> None:
    workflow_job = workflow_job or workflow_job_reader(repo_root)
    changes = workflow_job("changes")
    if not isinstance(changes.get("outputs"), dict) or changes["outputs"].get("rust_tests_skip") != VERIFIED_RUST_SKIP:
        raise ManifestError("workflow verified Rust skip output must fail closed")
    judge = workflow_job(JUDGE_JOB)
    needs = judge.get("needs") if isinstance(judge.get("needs"), list) else []
    sys.path.insert(0, str(Path(__file__).resolve().parent / "ci"))
    import nextest_required as required
    # One native job judges every context, the relay one included, and runs even after a failed need.
    if (
        judge.get("if") != "${{ always() }}"
        or "continue-on-error" in judge
        or "strategy" in judge
        or judge.get("name") != required.GATE
        or not set(JUDGE_NEEDS) <= set(needs)
        or RELAY_AUTHORITY_CONTEXT not in required.CONTEXTS
    ):
        raise ManifestError(
            f"workflow jobs.{JUDGE_JOB} must always judge {RELAY_AUTHORITY_CONTEXT} over the Rust tests and mutations"
        )
    mutation_job = workflow_job(RELAY_AUTHORITY_MUTATIONS_JOB)
    if ("continue-on-error" in mutation_job or mutation_job.get("needs") != "changes"
            or mutation_job.get("if") != RUST_REQUIRED_IF):
        raise ManifestError(f"workflow jobs.{RELAY_AUTHORITY_MUTATIONS_JOB} must use the verified skip gate")

    # The named lanes run inside the single nextest run; the build job proves their floors on its list.
    build = workflow_job(BUILD_JOB)
    floor_steps = [
        step for step in build.get("steps") or []
        if isinstance(step, dict) and FLOOR_COMMAND in [line.strip() for line in str(step.get("run", "")).splitlines()]
    ]
    if len(floor_steps) != 1 or any(key in floor_steps[0] for key in ("if", "continue-on-error")):
        raise ManifestError(
            f"workflow jobs.{BUILD_JOB} must run exactly one unconditional, fail-closed relay floor check on its nextest list"
        )

    if not mutations_present:
        return
    mutation_job = workflow_job(RELAY_AUTHORITY_MUTATIONS_JOB)
    strategy = mutation_job.get("strategy")
    if strategy != {"fail-fast": False, "matrix": {"shard": [0, 1, 2, 3, 4, 5, 6]}}:
        raise ManifestError(
            f"workflow jobs.{RELAY_AUTHORITY_MUTATIONS_JOB} must execute all seven mutation shards"
        )
    steps = mutation_job.get("steps")
    if not isinstance(steps, list):
        raise ManifestError(f"workflow jobs.{RELAY_AUTHORITY_MUTATIONS_JOB}.steps must be an array")
    mutation_steps = [
        step for step in steps
        if isinstance(step, dict)
        and step.get("run") == CONDITION3_MUTATION_COMMAND
        and step.get("if", CONDITION3_MUTATION_IF) == CONDITION3_MUTATION_IF
        and not step.get("continue-on-error")
    ]
    if len(mutation_steps) != 1:
        raise ManifestError(
            f"condition3_mutations_present is true but workflow "
            f"jobs.{RELAY_AUTHORITY_MUTATIONS_JOB} must contain exactly one unconditional "
            f"run step invoking {CONDITION3_MUTATION_COMMAND}, or one guarded by "
            f"exactly {CONDITION3_MUTATION_IF!r}"
        )
    env = mutation_job.get("env")
    if (
        not isinstance(env, dict)
        or env.get("RELAY_AUTHORITY_MUTATION_SHARD_INDEX") != "${{ matrix.shard }}"
        or str(env.get("RELAY_AUTHORITY_MUTATION_SHARD_TOTAL")) != "7"
    ):
        raise ManifestError("workflow mutation job must pass its shard index and total")


def validate_condition3_script(mutation_script: Path) -> None:
    # This proves only that the checked path is a non-symlink, non-empty,
    # executable regular file. It does not prove that the script mutates the
    # intended contract or that its assertions are effective.
    if mutation_script.is_symlink():
        raise ManifestError(
            f"{CONDITION3_MUTATION_SCRIPT} must not be a symlink"
        )
    if not mutation_script.is_file():
        raise ManifestError(
            f"condition3_mutations_present is true but {CONDITION3_MUTATION_SCRIPT} is missing"
        )
    if mutation_script.stat().st_size == 0:
        raise ManifestError(f"{CONDITION3_MUTATION_SCRIPT} must not be empty")
    if not os.access(mutation_script, os.X_OK):
        raise ManifestError(f"{CONDITION3_MUTATION_SCRIPT} must be executable")
    commands = [
        line.strip()
        for line in mutation_script.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    if commands == ["exit 0"]:
        raise ManifestError(
            f"{CONDITION3_MUTATION_SCRIPT} must not be an exit-0-only placeholder"
        )


def load_active_lanes(
    path: Path,
    repo_root: Path | None = None,
    workflow_job: WorkflowJob | None = None,
) -> tuple[list[Lane], list[dict[str, object]]]:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ManifestError(f"cannot read manifest {path}: {error}") from error

    if payload.get("schema_version") != 1 or not isinstance(payload.get("lanes"), list):
        raise ManifestError("manifest must contain schema_version=1 and a lanes array")

    mutations_present = payload.get("condition3_mutations_present")
    if not isinstance(mutations_present, bool):
        raise ManifestError("manifest condition3_mutations_present must be boolean")
    if repo_root is not None:
        mutation_script = repo_root / CONDITION3_MUTATION_SCRIPT
        script_path_present = mutation_script.exists() or mutation_script.is_symlink()
        if mutations_present:
            validate_condition3_script(mutation_script)
        elif script_path_present:
            raise ManifestError(
                f"condition3_mutations_present is false but {CONDITION3_MUTATION_SCRIPT} exists"
            )

    active: list[Lane] = []
    gaps: list[dict[str, object]] = []
    names: set[str] = set()
    for index, raw in enumerate(payload["lanes"]):
        if not isinstance(raw, dict):
            raise ManifestError(f"lane {index} must be an object")
        name = raw.get("name")
        status = raw.get("status")
        if not isinstance(name, str) or not name:
            raise ManifestError(f"lane {index} has no non-empty name")
        if name in names:
            raise ManifestError(f"duplicate lane name: {name}")
        names.add(name)
        if status == "gap":
            if not isinstance(raw.get("reason"), str) or not raw["reason"]:
                raise ManifestError(f"gap lane {name} must state a reason")
            gaps.append(raw)
            continue
        if status != "active":
            raise ManifestError(f"lane {name} has unsupported status {status!r}")

        command = raw.get("command")
        minimum = raw.get("minimum")
        module = raw.get("module")
        boundary = raw.get("boundary")
        if (
            not isinstance(command, list)
            or not command
            or not all(isinstance(item, str) and item for item in command)
        ):
            raise ManifestError(f"active lane {name} must have a non-empty command array")
        if command[:2] != ["cargo", "test"]:
            raise ManifestError(f"active lane {name} command must begin with cargo test")
        if "--lib" not in command or "--all-targets" in command:
            raise ManifestError(f"active lane {name} must select --lib and may not use --all-targets")
        if "--" in command:
            raise ManifestError(f"active lane {name} command must omit the libtest separator")
        if any(item in ("-p", "--package") for item in command):
            raise ManifestError(f"active lane {name} must name its package as {PACKAGE_OPTION}<name>")
        filters = [item for item in command[2:] if not item.startswith("-")]
        if not filters:
            raise ManifestError(f"active lane {name} must contain an explicit test filter")
        if not isinstance(minimum, int) or isinstance(minimum, bool) or minimum < 1:
            raise ManifestError(f"active lane {name} minimum must be an integer >= 1")
        if not isinstance(module, str) or not module:
            raise ManifestError(f"active lane {name} must name its source module")
        if not isinstance(boundary, str) or not boundary:
            raise ManifestError(f"active lane {name} must name its boundary")
        active.append(Lane(name, boundary, module, tuple(command), minimum))

    if not active:
        raise ManifestError("manifest must declare at least one active lane")
    if repo_root is not None:
        validate_workflow_contract(repo_root, active, mutations_present, workflow_job)
    return active, gaps


def script_mutation_files(script: str) -> set[str]:
    """The MUTATION_FILES array as the mutation script declares it."""
    constants = dict(re.findall(r'^readonly ([A-Z0-9_]+)="([^"]+)"$', script, re.M))
    body = re.search(r"^readonly -a MUTATION_FILES=\(\n(.*?)^\)$", script, re.M | re.S)
    if body is None:
        raise ManifestError(f"{CONDITION3_MUTATION_SCRIPT} must declare a MUTATION_FILES array")
    names = re.findall(r'"\$([A-Z0-9_]+)"', body.group(1))
    if not names or any(name not in constants for name in names):
        raise ManifestError(f"{CONDITION3_MUTATION_SCRIPT} MUTATION_FILES must name readonly path constants")
    return {constants[name] for name in names}


def mutation_filter_patterns(workflow_job: WorkflowJob) -> set[str]:
    job = workflow_job(RELAY_AUTHORITY_MUTATIONS_JOB)
    for step in job.get("steps") or []:
        if isinstance(step, dict) and step.get("id") == MUTATION_FILTER_STEP_ID:
            filters = yaml.safe_load(str((step.get("with") or {}).get("filters", "")))
            if isinstance(filters, dict) and isinstance(filters.get("mutation_sources"), list):
                return set(filters["mutation_sources"])
    raise ManifestError(f"workflow jobs.{RELAY_AUTHORITY_MUTATIONS_JOB} must keep its {MUTATION_FILTER_STEP_ID} filter")


@functools.cache
def compiled_tests(repo_root: Path, package: str | None = None) -> frozenset[str]:
    """Lib tests a linux `cargo test --lib` (or `-p package`) compiles, read from the sources."""
    sys.path.insert(0, str(Path(__file__).resolve().parent / "ci"))
    import rust_test_sources as sources
    return frozenset(sources.compiled_lib_tests(repo_root, package=package))


def lib_test_ids(repo_root: Path) -> set[str]:
    """Lib tests a linux `cargo test --lib` compiles, read from the sources src/lib.rs reaches."""
    try:
        return set(compiled_tests(repo_root))
    except (OSError, ValueError) as error:
        raise ManifestError(f"cannot read the lib test sources: {error}") from error


def validate_authority_surface(
    payload: dict[str, object],
    repo_root: Path,
    workflow_job: WorkflowJob | None = None,
) -> int:
    """Each declared authority path must exist and name guards that resolve, and every mutation row
    and active lane must be declared. Authority cannot be read off a path, so new files enter by review."""
    surface = payload.get("authority_surface")
    if surface is None and payload.get("condition3_mutations_present") is not True:
        return 0
    if not isinstance(surface, list) or not surface:
        raise ManifestError("manifest must declare a non-empty authority_surface")
    rows = {row.get("name"): row for row in payload.get("condition3_mutations") or [] if isinstance(row, dict)}
    lanes = {lane.get("name"): lane for lane in payload.get("lanes") or [] if isinstance(lane, dict)}
    test_ids: set[str] | None = None
    declared_rows: list[str] = []
    named: set[str] = set()
    paths: set[str] = set()
    for index, entry in enumerate(surface):
        path = entry.get("path") if isinstance(entry, dict) else None
        guards = entry.get("guards") if isinstance(entry, dict) else None
        if not isinstance(path, str) or not path or not isinstance(entry.get("decides"), str) or not entry["decides"]:
            raise ManifestError(f"authority_surface entry {index} needs a path and what it decides")
        if path in paths:
            raise ManifestError(f"authority_surface declares {path} twice")
        paths.add(path)
        source = repo_root / path
        if source.is_symlink() or not source.is_file():
            raise ManifestError(f"authority_surface path {path} is not a regular file; reclassify it")
        if not isinstance(guards, list) or not guards:
            raise ManifestError(f"authority_surface {path} must name at least one guard")
        for guard in guards:
            kind, _, value = str(guard).partition(":")
            if kind not in SURFACE_GUARD_KINDS or not value:
                raise ManifestError(f"authority_surface {path} has unknown guard {guard!r}")
            if kind == "mutation_row":
                if rows.get(value, {}).get("file") != path:
                    raise ManifestError(f"authority_surface {path}: mutation row {value} does not mutate it")
                declared_rows.append(value)
            elif kind == "named_target":
                if lanes.get(value, {}).get("status") != "active":
                    raise ManifestError(f"authority_surface {path}: {value} is not an active lane")
                named.add(value)
            elif kind == "entry_test":
                test_ids = lib_test_ids(repo_root) if test_ids is None else test_ids
                if value not in test_ids:
                    raise ManifestError(f"authority_surface {path}: entry test {value} is not a linux lib test")
            elif not re.fullmatch(r"#[1-9][0-9]*", value):
                raise ManifestError(f"authority_surface {path}: known_gap must cite an issue as #<number>")

    if sorted(declared_rows) != sorted(name for name in rows if isinstance(name, str)):
        raise ManifestError("authority_surface must declare every condition3 mutation row exactly once")
    undeclared_lanes = sorted(name for name, lane in lanes.items() if lane.get("status") == "active" and name not in named)
    if undeclared_lanes:
        raise ManifestError(f"authority_surface does not declare active lanes {undeclared_lanes}")
    mutated = {row["file"] for row in rows.values()}
    script = (repo_root / CONDITION3_MUTATION_SCRIPT).read_text(encoding="utf-8")
    if script_mutation_files(script) != mutated:
        raise ManifestError(f"{CONDITION3_MUTATION_SCRIPT} MUTATION_FILES must equal the condition3 row files")
    judges = {row.get("judge") for row in rows.values()}
    if not all(isinstance(judge, str) and (repo_root / judge).is_file() for judge in judges):
        raise ManifestError("every condition3 mutation row must name an existing judge file")
    missing = sorted((mutated | judges) - mutation_filter_patterns(workflow_job or workflow_job_reader(repo_root)))
    if missing:
        raise ManifestError(f"mutation path filter must select every mutated and judging file; missing {missing}")
    return len(surface)


def _nextest_ci():
    path = Path(__file__).parent / "ci/nextest_ci.py"
    spec = importlib.util.spec_from_file_location("nextest_ci", path)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot import the nextest list reader: {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault(spec.name, module)
    spec.loader.exec_module(module)
    return module


def nextest_test_names(path: Path) -> list[tuple[str, str]]:
    """Runnable (binary, name) IDs from an unfiltered `cargo nextest list --message-format json`."""
    reader = _nextest_ci()
    try:
        runnable, _ignored = reader.load_universe(path)
    except reader.PlanError as error:
        raise ManifestError(str(error)) from error
    return sorted(runnable)


def select_lane(lane: Lane, names: Sequence[str | tuple[str, str]]) -> LaneResult:
    """libtest selection in the binary the command builds: a test runs when its name contains any filter.
    A bare name belongs to the root binary."""
    ids = [(ROOT_BINARY, item) if isinstance(item, str) else item for item in names]
    selected = [name for binary, name in ids
                if binary == lane.binary and any(item in name for item in lane.filters)]
    return LaneResult(lane, len(selected))


def lane_source_failures(lanes: Sequence[Lane], repo_root: Path) -> list[str]:
    """Each declared command, run as written, must compile at least its floor of tests from the sources."""
    failures = []
    for lane in lanes:
        try:
            names = compiled_tests(repo_root, None if lane.binary == ROOT_BINARY else lane.binary)
        except (OSError, ValueError, KeyError) as error:
            failures.append(f"lane {lane.name}: cannot read the lib test sources: {error}")
            continue
        filters = lane.filters
        selected = 0
        for name in names:
            if any(item in name for item in filters):
                selected += 1
                if selected >= lane.minimum:
                    break
        result = LaneResult(lane, selected)
        failures += [f"lane {lane.name} ({shell_join(lane.command)}): {failure}" for failure in failures_for(result)]
    return failures


def failures_for(result: LaneResult) -> list[str]:
    failures: list[str] = []
    if result.selected == 0:
        failures.append("selected 0 tests")
    if result.selected < result.lane.minimum:
        failures.append(
            f"selected {result.selected} below declared minimum {result.lane.minimum}"
        )
    return failures


def shell_join(command: Sequence[str]) -> str:
    return shlex.join(command)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[1],
    )
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument(
        "--check-manifest",
        action="store_true",
        help="validate declarations without a nextest list",
    )
    parser.add_argument("--nextest-list", type=Path, help="unfiltered nextest list JSON of the executed run")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    repo_root = args.repo_root.resolve()
    manifest = args.manifest
    if not manifest.is_absolute():
        manifest = repo_root / manifest

    try:
        workflow_job = workflow_job_reader(repo_root)
        lanes, gaps = load_active_lanes(manifest, repo_root, workflow_job)
        surface = validate_authority_surface(json.loads(manifest.read_text(encoding="utf-8")), repo_root, workflow_job)
    except ManifestError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2

    print(
        f"relay-authority manifest: active={len(lanes)} gaps={len(gaps)} surface={surface} "
        f"path={manifest.relative_to(repo_root) if manifest.is_relative_to(repo_root) else manifest}"
    )
    for gap in gaps:
        print(
            f"GAP boundary={gap['boundary']} lane={gap['name']} "
            f"module={gap['module']}: {gap['reason']}"
        )
    if args.check_manifest:
        if (repo_root / "Cargo.toml").is_file():
            failures = lane_source_failures(lanes, repo_root)
            for failure in failures:
                print(f"ERROR: {failure}", file=sys.stderr)
            if failures:
                return 1
        return 0
    if args.nextest_list is None:
        print("ERROR: --nextest-list is required unless --check-manifest", file=sys.stderr)
        return 2
    try:
        names = nextest_test_names(args.nextest_list)
    except ManifestError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2

    failed = False
    for lane in lanes:
        result = select_lane(lane, names)
        failures = failures_for(result)
        print(
            f"selection boundary={lane.boundary} lane={lane.name} "
            f"selected={result.selected} minimum={lane.minimum} "
            f"command={shell_join(lane.command)}"
        )
        if failures:
            failed = True
            print(
                f"ERROR: lane {lane.name}: {'; '.join(failures)}",
                file=sys.stderr,
            )
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
