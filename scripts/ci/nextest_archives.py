"""Build, list and run one nextest archive per Cargo call.

The root package and its member crates stay in one Cargo call, as before. Each upper test package
(`crates/adk-upper-*`) is archived by a Cargo call of its own: its dev-dependency on the root's
test-support feature then never unifies into the root lib-test build, and the runner-memory sampler
sees one package's rustc per phase.

  archive     build and list every archive; write the merged list, the archive arguments for `plan`
              and one evidence row per Cargo call
  run-worker  run one worker config against every archive its plan names; one exit code, one JUnit
"""

import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import tomllib
import xml.etree.ElementTree as ET

ROOT_STEM = "lib-tests"
UPPER_MANIFESTS = "crates/adk-upper-*/Cargo.toml"
JUNIT_COUNTS = ("tests", "failures", "errors", "skipped")


def archive_groups(root):
    """(archive stem, Cargo package selection); the root archive comes first."""
    uppers = sorted(tomllib.loads(path.read_text("utf-8"))["package"]["name"] for path in root.glob(UPPER_MANIFESTS))
    groups = [(ROOT_STEM, ["--workspace", *(arg for name in uppers for arg in ("--exclude", name))])]
    return groups + [(f"{ROOT_STEM}-{name}", ["-p", name]) for name in uppers]


def plan_archives(identity):
    """The archive files a plan names; plans of one archive carry only its digest."""
    return identity.get("archives") or [{"file": f"{ROOT_STEM}.tar.zst", "sha256": identity["archive_sha256"]}]


def _memory_phase(phase):
    if phase:
        subprocess.run(["bash", "scripts/ci/runner-memory.sh", "begin", phase], check=False)


def merge_list(ci, merged, listing):
    if merged is None:
        return listing
    suites = merged["rust-suites"]
    for key, suite in listing["rust-suites"].items():
        if key in suites:
            raise ci.PlanError(f"binary {key!r} is in more than one archive")
        suites[key] = suite
    merged["test-count"] = merged.get("test-count", 0) + listing.get("test-count", 0)
    return merged


def cmd_archive(ci, args):
    out = Path(args.output).resolve()
    out.mkdir(parents=True, exist_ok=True)
    root = Path.cwd()
    sha = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    list_env = dict(os.environ)
    if os.environ.get("RUNNER_ENVIRONMENT") == "self-hosted":
        list_env["ADK_CARGO_SLOT_HELD"] = "1"
    merged, evidence, archive_args, code = None, [], [], 0
    for stem, selection in archive_groups(root):
        archive = out / f"{stem}.tar.zst"
        argv = ["cargo", "nextest", "archive", "--lib", *selection, "--archive-file", str(archive)]
        _memory_phase(args.memory_phase and f"{args.memory_phase} / {stem}")
        started = time.monotonic()
        code = subprocess.run(argv).returncode
        row = {"sha": sha, "archive": archive.name, "cargo_args": argv[1:], "exit_code": code,
               "elapsed_seconds": round(time.monotonic() - started, 1)}
        evidence.append(row)
        if code:
            break
        listing_argv = ["cargo", "nextest", "list", "--archive-file", str(archive),
                        "--workspace-remap", args.workspace_remap]
        if args.extract_to:
            extract = Path(args.extract_to) / stem
            extract.mkdir(parents=True, exist_ok=True)
            listing_argv += ["--extract-to", str(extract), "--extract-overwrite"]
        listing = json.loads(subprocess.run(listing_argv + ["--ignore-default-filter", "--message-format", "json"],
                                            env=list_env, stdout=subprocess.PIPE, text=True, check=True).stdout)
        row["archive_sha256"] = ci._sha256_file(archive)
        # A binary hash binds the build's memory sample to the archive the workers run; only an
        # extracted binary outlives the list call.
        row["binaries"] = [{"binary_id": suite["binary-id"], "kind": suite.get("kind"),
                            "sha256": ci._sha256_file(path) if args.extract_to and path and Path(path).is_file() else None}
                           for suite in listing["rust-suites"].values() for path in [suite.get("binary-path")]]
        merged = merge_list(ci, merged, listing)
        archive_args += ["--archive", str(archive)]
    _memory_phase(args.memory_phase)
    (out / "archives.json").write_text(json.dumps(evidence, indent=1, sort_keys=True) + "\n")
    if code:
        return code
    (out / "universe.json").write_text(json.dumps(merged) + "\n")
    (out / "archive-args").write_text(
        "".join(f"{arg}\n" for arg in archive_args), encoding="utf-8", newline="\n"
    )
    return 0


def _take_junit(extract, record, stem):
    """Move this archive's report aside so the next archive's run cannot be read for it."""
    workspace = Path(os.environ.get("GITHUB_WORKSPACE", ".")) / "target"
    for base in (extract, workspace):
        found = sorted(base.glob("**/nextest/ci/junit.xml")) if base.is_dir() else []
        if found:
            target = record / f"junit-{stem}.xml"
            shutil.move(found[0], target)
            return target
    return None


def merge_junit(paths, output):
    roots = [ET.parse(path).getroot() for path in paths]
    first = roots[0]
    for other in roots[1:]:
        first.extend(other.findall("testsuite"))
        for key in JUNIT_COUNTS:
            if key in first.attrib or key in other.attrib:
                first.set(key, str(int(first.get(key, 0)) + int(other.get(key, 0))))
    ET.ElementTree(first).write(output, encoding="utf-8", xml_declaration=True)


def cmd_run_worker(ci, args):
    plan_path = Path(args.plan)
    archives = plan_archives(ci.load_plan(plan_path)["identity"])
    record, code, reports = Path(args.record), 0, []
    record.mkdir(parents=True, exist_ok=True)
    # One archive keeps the old guard; with several, a worker may have no test in one of them and
    # the audit, not nextest, proves every planned test ran.
    no_tests = "fail" if len(archives) == 1 else "pass"
    # Archive replay doesn't compile, and the Cargo shim's slot marker would leak into the tests.
    nextest = (["cargo-nextest", "nextest"] if os.environ.get("RUNNER_ENVIRONMENT") == "self-hosted"
               else ["cargo", "nextest"])
    for entry in archives:
        stem = entry["file"].removesuffix(".tar.zst")
        extract = Path(args.extract_to) / stem
        extract.mkdir(parents=True, exist_ok=True)
        print(f"Running cargo nextest run --archive-file {entry['file']} with the verified worker config", flush=True)
        result = subprocess.run([*nextest, "run", "--archive-file", str(plan_path.parent.parent / entry["file"]),
                                 "--workspace-remap", args.workspace_remap, "--extract-to", str(extract),
                                 "--extract-overwrite", "--config-file", args.config, "--profile", "ci",
                                 "--no-tests", no_tests]).returncode
        code = code or result
        report = _take_junit(extract, record, stem)
        if report:
            reports.append(report)
    (record / "exit-code").write_text(f"{code}\n")
    if reports:
        merge_junit(reports, record / "junit.xml")
    return code


def register(sub):
    archive = sub.add_parser("archive")
    archive.add_argument("--output", required=True, help="directory for the archives, universe.json and archive-args")
    archive.add_argument("--workspace-remap", required=True)
    archive.add_argument("--extract-to", help="keep each archive's binaries under <dir>/<archive stem>")
    archive.add_argument("--memory-phase", help="runner-memory step to split per Cargo call")
    run = sub.add_parser("run-worker")
    run.add_argument("--plan", required=True, help="plan/plan.json; the archives sit beside plan/")
    run.add_argument("--config", required=True)
    run.add_argument("--record", required=True)
    run.add_argument("--extract-to", required=True)
    run.add_argument("--workspace-remap", default=os.environ.get("GITHUB_WORKSPACE", "."))
    return {"archive": cmd_archive, "run-worker": cmd_run_worker}
