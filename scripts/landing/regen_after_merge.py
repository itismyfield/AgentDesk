#!/usr/bin/env python3
"""Regenerate merged outputs, preserving manual text and recording review evidence."""
from __future__ import annotations

import argparse
import difflib
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

from merge_autoresolve import generated_block

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from list_merge import LISTS, REASONS, comments, merge_text, parse, render
from nextest_removal import REMOVAL_DIR, landed_rows
from wait_allow_entries import dropped_entry_files

BLOCKS = {
    "ARCHITECTURE.md": ("SRC TREE", "TOP LEVEL MODULE MAP"),
    "docs/agent-maintenance/change-surfaces.md": ("GIANT PATHS",),
}
FEATURE_MAP = "docs/user-feature-map.md"
FEATURE_MAP_COMMAND = ("scripts/generate_user_feature_map.py", "--write", "--base-ref", "HEAD")
MERGED_BASELINES = ("scripts/dead_code_allow_occurrences.json",
                    "scripts/dead_code_inner_allow_occurrences.json", "scripts/error_string_baseline.json")
MERGED_PRUNES = (("scripts/check_dead_code_allow_ratchet.py", "--prune"),
                 ("scripts/check_error_string_ratchet.py", "--prune"))
WHOLE_FILES = ("docs/generated/route-inventory.md", "docs/generated/worker-inventory.md",
               "docs/generated/env-reference.md", "docs/generated/cli-reference.md", FEATURE_MAP,
               "scripts/crate_cfg_test_baseline.txt", "scripts/cfg_not_test_baseline.json", *MERGED_BASELINES)
MIXED_JSON = {"docs/e2e-continuous/bundles.schema1.json": ("scenario_catalog",)}
OUTPUTS = (*BLOCKS, *WHOLE_FILES, *MIXED_JSON)
COMMANDS = (
    ("scripts/generate_inventory_docs.py", "--review-docs-only", "--sync-giant-docs"),
    ("scripts/generate_env_reference.py",),
    ("scripts/generate_cli_reference.py",),
    ("scripts/e2e/generate_continuous_catalog.py", "--write"),
    FEATURE_MAP_COMMAND,
    ("scripts/check_crate_cfg_test.py", "--prune"),
    ("scripts/check_cfg_not_test_ratchet.py", "--prune"),
    *MERGED_PRUNES,
)
CONFLICT = re.compile(rb"^(?:<{7,}|={7}|>{7,}|\|{7,})(?: |\r?$)", re.MULTILINE)


def git(root: Path, *args: str) -> bytes:
    return subprocess.run(["git", "-C", str(root), *args], check=True,
                          capture_output=True).stdout


def merged_lists(root: Path, parents: list[str], *, check_head: bool = False, pr_head: bool = False) -> dict[str, bytes | None]:
    if len(parents) != 2:
        return {}
    try:
        bases = git(root, "merge-base", "--all", *parents).decode().splitlines()
    except subprocess.CalledProcessError as error:
        if error.returncode == 1:
            return {}
        raise
    if len(bases) != 1:
        return {}
    base = bases[0]
    refs = (*parents, "HEAD") if check_head else parents
    changed = {REASONS} if not pr_head and (root / REASONS).is_file() else set()
    for ref in refs:
        changed.update(git(root, "diff", "--name-only", "-z", base, ref, "--", *LISTS).decode().split("\0"))
    lists = {path: merge_text(path, *(git(root, "show", f"{ref}:{path}").decode() for ref in (base, *parents)))
             for path in LISTS if path in changed}
    if REASONS in lists and (not pr_head or lists[REASONS].encode() != git(root, "show", f"HEAD:{REASONS}")):
        text = lists[REASONS]
        rows = parse(REASONS, text, REASONS)
        pattern = f":(glob){Path(REASONS).parent}/{REMOVAL_DIR}/*.txt"
        paths = git(root, "ls-files", "-z", "--", pattern).decode().split("\0")
        pieces = {path: parse(REASONS, (root / path).read_text("utf-8"), path)
                  for path in paths if path and (root / path).is_file()}
        landed = landed_rows(rows | {k: v for piece in pieces.values() for k, v in piece.items()}, root, base, root)
        lists[REASONS] = render(comments(text), {k: v for k, v in rows.items() if k not in landed})
        for path, piece in pieces.items():
            if piece and piece.keys() <= landed:
                lists[path] = None
    return {path: text.encode() if text is not None else None for path, text in lists.items()}


def manual_bytes(data: bytes, names: tuple[str, ...]) -> bytes:
    tokens = re.findall(rb"<!-- (?:BEGIN|END) GENERATED[^>]*-->", data)
    expected = {f"<!-- {edge} GENERATED: {name} -->".encode()
                for name in names for edge in ("BEGIN", "END")}
    if set(tokens) != expected:
        raise ValueError("missing or unknown generated markers")
    spans = []
    for name in names:
        start = f"<!-- BEGIN GENERATED: {name} -->".encode()
        end = f"<!-- END GENERATED: {name} -->".encode()
        if (data.count(start) != 1 or data.count(end) != 1
                or len(re.findall(rb"(?m)^" + re.escape(start) + rb"$", data)) != 1
                or len(re.findall(rb"(?m)^" + re.escape(end) + rb"$", data)) != 1):
            raise ValueError(f"expected exactly one marker pair: {name}")
        left, right = data.index(start) + len(start), data.index(end)
        if left > right:
            raise ValueError(f"reversed markers: {name}")
        spans.append((left, right))
    spans.sort()
    if any(right > next_left for (left, right), (next_left, next_right)
           in zip(spans, spans[1:])):
        raise ValueError("nested generated blocks")
    result, cursor = b"", 0
    for left, right in spans:
        result += data[cursor:left]
        cursor = right
    return result + data[cursor:]


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def json_manual_bytes(data: bytes, generated: tuple[str, ...]) -> bytes:
    def unique_object(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON key: {key}")
            result[key] = value
        return result

    value = json.loads(data, object_pairs_hook=unique_object)
    if not isinstance(value, dict) or any(not isinstance(value.get(key), dict) for key in generated):
        raise ValueError("missing or invalid generated JSON object")
    return json.dumps({key: item for key, item in value.items() if key not in generated},
                      sort_keys=True, ensure_ascii=False, allow_nan=False).encode()


def snapshot(root: Path, outputs=OUTPUTS) -> dict[str, bytes | None]:
    """Output bytes; None marks an absent file so it is neither restored as empty nor equal to an empty one."""
    return {path: (root / path).read_bytes() if (root / path).exists() else None
            for path in outputs}


def outside_hashes(root: Path, outputs) -> dict[str, str]:
    paths = git(root, "ls-files", "-z").decode().split("\0")
    buffer = memoryview(bytearray(64 * 1024))
    hashes = {}
    for name in paths:
        path = root / name
        if not name or name in outputs or not path.is_file():
            continue
        sha = hashlib.sha256()
        with path.open("rb", buffering=0) as stream:
            while size := stream.readinto(buffer):
                sha.update(buffer[:size])
        hashes[name] = sha.hexdigest()
    return hashes


def write_diff(path: Path, before: dict[str, bytes | None], after: dict[str, bytes | None]) -> None:
    with path.open("w", encoding="utf-8") as stream:
        for name in after:
            stream.writelines(difflib.unified_diff(
                (before[name] or b"").decode().splitlines(keepends=True),
                (after[name] or b"").decode().splitlines(keepends=True),
                fromfile="/dev/null" if before[name] is None else f"a/{name}",
                tofile="/dev/null" if after[name] is None else f"b/{name}"))


def regenerate(root: Path, artifact: Path, check: bool, check_merge: bool = False, *, pr_head: bool = False) -> int:
    outputs = tuple(path for path in OUTPUTS if not pr_head or path not in MERGED_BASELINES)
    feature_map_output = artifact / "landing-feature-map.md"
    feature_map_command = (*FEATURE_MAP_COMMAND, "--markdown-output", str(feature_map_output))
    commands = tuple(feature_map_command if command == FEATURE_MAP_COMMAND else command
                     for command in COMMANDS if not pr_head or command not in MERGED_PRUNES)
    artifact.mkdir(parents=True, exist_ok=True)
    if any(artifact.iterdir()):
        raise ValueError("artifact directory must be empty (one directory per attempt)")
    before: dict[str, bytes] = {}
    report: dict[str, object] = {"status": "CHECK_FAIL", "commands": commands, "check": check,
                                 "check_merge": check_merge, "pr_head": pr_head}
    result = 2
    try:
        if Path(git(root, "rev-parse", "--show-toplevel").decode().strip()).resolve() != root:
            raise ValueError("--worktree must name a git worktree root")
        report.update(head=git(root, "rev-parse", "HEAD").decode().strip(),
                      head_tree=git(root, "rev-parse", "HEAD^{tree}").decode().strip(),
                      parents=git(root, "show", "-s", "--format=%P", "HEAD").decode().split())
        merge_head = root / git(root, "rev-parse", "--git-path", "MERGE_HEAD").decode().strip()
        pending = merge_head.is_file()
        parents = ["HEAD", *merge_head.read_text(encoding="ascii").split()] if pending else report["parents"]
        lists = {} if check and pending else merged_lists(root, parents, check_head=check, pr_head=pr_head)
        # None deletes a per-row allowlist file whose row one parent removed.
        lists.update(dict.fromkeys(() if check and pending else dropped_entry_files(root, parents, check_head=check)))
        outputs += tuple(lists)
        unresolved = git(root, "diff", "--name-only", "--diff-filter=U", "-z").decode().split("\0")
        unresolved = [path for path in unresolved if path]
        report["raw_conflicts"] = unresolved
        if set(unresolved) - set(outputs):
            raise ValueError(f"manual/unowned conflict: {sorted(set(unresolved) - set(outputs))}")
        for name in outputs:
            if (root / name).resolve() != root / name:
                raise ValueError(f"generated output is a symlink: {name}")
        before = snapshot(root, outputs)
        manual = {name: manual_bytes(before[name] or b"", names) for name, names in BLOCKS.items()}
        json_manual = {name: json_manual_bytes(before[name] or b"", keys) for name, keys in MIXED_JSON.items()}
        resolved = dict(lists)
        for name in BLOCKS:
            lines = generated_block((before[name] or b"").decode().splitlines(keepends=True),
                                    "<!-- BEGIN GENERATED", "<!-- END GENERATED", "GENERATED")
            if lines is None:
                raise ValueError(f"manual region or marker conflict: {name}")
            resolved[name] = "".join(lines).encode()
            if CONFLICT.search(resolved[name]):
                raise ValueError(f"malformed conflict: {name}")
        changed = git(root, "diff", "--name-only", "HEAD", "-z").decode().split("\0")
        for name in changed:
            path = root / name
            if name and name not in outputs and path.is_file() and CONFLICT.search(path.read_bytes()):
                raise ValueError(f"manual conflict markers: {name}")
        outside = outside_hashes(root, outputs)
        for name, data in resolved.items():
            (root / name).unlink(missing_ok=True) if data is None else (root / name).write_bytes(data)
        with (artifact / "generator.log").open("w", encoding="utf-8") as log:
            for command in commands:
                log.write(f"$ {sys.executable} {' '.join(command)}\n")
                log.flush()
                subprocess.run([sys.executable, *command], cwd=root, stdout=log,
                               stderr=subprocess.STDOUT, check=True)
                if command == feature_map_command:
                    data = feature_map_output.read_bytes()
                    if not data:
                        raise ValueError(f"{feature_map_output}: empty feature map output")
                    (root / FEATURE_MAP).write_bytes(data)
        after = snapshot(root, outputs)
        if any(manual_bytes(after[name] or b"", names) != manual[name] for name, names in BLOCKS.items()):
            raise ValueError("generator changed manual regions")
        if any(json_manual_bytes(after[name] or b"", keys) != json_manual[name] for name, keys in MIXED_JSON.items()):
            raise ValueError("generator changed manual JSON fields")
        if outside_hashes(root, outputs) != outside:
            raise ValueError("generator changed an unowned tracked path")
        if any(CONFLICT.search(data) for data in after.values() if data is not None):
            raise ValueError("conflict markers remain after regeneration")
        tracked = set(git(root, "ls-tree", "-r", "--name-only", "-z", "HEAD", "--", *outputs).decode().split("\0"))
        head_before = {name: git(root, "show", f"HEAD:{name}") if name in tracked else None for name in outputs}
        report["head_missing_outputs"] = [name for name in outputs if head_before[name] is None]
        write_diff(artifact / "head.diff", head_before, after)
        required = (*lists, FEATURE_MAP) if pr_head else outputs
        if check and any(head_before[name] != after[name] for name in required):
            report["status"] = "DRIFT"
            result = 1
        else:
            stage = set(unresolved) | (lists.keys() if pending else set())
            if stage and not check and not check_merge:
                git(root, "add", "--", *sorted(stage))
            report["status"] = "REGEN_OK"
            result = 0
        report["manual_regions_preserved"] = True
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        report["error"] = str(error)
        print(f"regeneration failed: {error}", file=sys.stderr)
    finally:
        try:
            if before:
                after = snapshot(root, outputs)
                report["files"] = {
                    name: {"before_sha256": digest(before[name] or b""), "after_sha256": digest(after[name] or b""),
                           "added": sum(1 for line in difflib.ndiff((before[name] or b"").decode().splitlines(),
                                                                   (after[name] or b"").decode().splitlines())
                                        if line.startswith("+ ")),
                           "removed": sum(1 for line in difflib.ndiff((before[name] or b"").decode().splitlines(),
                                                                     (after[name] or b"").decode().splitlines())
                                          if line.startswith("- "))}
                    for name in outputs}
                write_diff(artifact / "regeneration.diff", before, after)
        except (OSError, ValueError) as error:
            report["evidence_errors"] = [str(error)]
            report["status"], result = "CHECK_FAIL", 2
        finally:
            if result == 2:
                for name, data in before.items():
                    try:
                        (root / name).unlink(missing_ok=True) if data is None else (root / name).write_bytes(data)
                    except OSError as error:
                        report.setdefault("restore_errors", {})[name] = str(error)
        report["exit_code"] = result
        try:
            (artifact / "manifest.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        except OSError as error:
            report["status"], result = "CHECK_FAIL", 2
            print(f"manifest write failed: {error}", file=sys.stderr)
    print(f"{report['status']} artifact={artifact}")
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worktree", type=Path, default=Path.cwd())
    parser.add_argument("--artifact-dir", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="exit 1 on generated diff against HEAD; do not stage")
    mode.add_argument("--check-merge", action="store_true",
                      help="validate an isolated merged worktree; preserve the index and record all regeneration diff")
    parser.add_argument("--pr-head", action="store_true",
                        help="validate PR-head regeneration and require a current feature map and merged lists")
    args = parser.parse_args()
    if args.pr_head and not args.check:
        parser.error("--pr-head requires --check")
    try:
        return regenerate(args.worktree.resolve(), args.artifact_dir.resolve(), args.check, args.check_merge,
                          pr_head=args.pr_head)
    except (OSError, ValueError) as error:
        print(f"regeneration failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
