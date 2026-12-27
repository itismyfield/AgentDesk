#!/usr/bin/env python3
"""Check keyed lists against their three source trees, then check order.

Local API: --base SHA --ours SHA --theirs SHA --merged WORKTREE_OR_TREE [--repo DIR].
Exit codes: 0 PASS, 1 list/three-way violation, 2 invalid or unreadable inputs.
--ci binds PR inputs to the checked-out candidate and its validated parents.
Legacy MERGE_BASE OURS THEIRS [--repo DIR] [--result REF] remains supported.
--normalize sorts a working result only after all semantic checks pass.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
import io
import os
from pathlib import Path
import re
import subprocess
import sys

from list_merge import LISTS, REASONS, GuardError, comments, key_order, merge_rows, merge_text, parse, render
from merge_candidate import pr_comparison_base
from nextest_removal import PlanError, landed_rows, parse_justifications
from rust_test_relocations import RELOCATIONS, RELOCATION_DIR, parse_relocation_records, read_relocation_files
from statecharts_tlc import CheckError, EXPECTED_REPO_PATH, is_expected_file, parse_expected_files, read_expected


EXPECTATIONS = EXPECTED_REPO_PATH.as_posix()


class InputError(Exception):
    """Arguments, Git provenance or result inputs cannot be trusted."""


def git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, check=True).stdout


def ci_inputs(repo: Path) -> list[str]:
    if (os.environ.get("GFP_EVENT_NAME") or os.environ.get("GITHUB_EVENT_NAME")) != "pull_request":
        return ["HEAD", "HEAD", "HEAD"]
    def event_oid(name: str, label: str) -> str:
        value = os.environ.get(name)
        if not value:
            raise InputError(f"PR list guard needs its {label} SHA")
        return git(repo, "rev-parse", "--verify", f"{value}^{{commit}}").strip()
    candidate = event_oid("GFP_CANDIDATE_SHA", "candidate")
    if candidate != git(repo, "rev-parse", "HEAD").strip():
        raise InputError("candidate SHA is not checked-out HEAD")
    event_base = event_oid("GFP_BASE_SHA", "base")
    head = event_oid("GFP_HEAD_SHA", "head")
    parents = git(repo, "rev-list", "--parents", "-n1", candidate).split()
    try:
        ours = pr_comparison_base(candidate, event_base, head, parents, lambda *args: git(repo, *args))
    except RuntimeError as error:
        raise InputError(str(error)) from error
    return [git(repo, "merge-base", ours, head).strip(), ours, head]


def check_result(wanted: dict, actual: dict, source: str) -> None:
    missing, extra = wanted.keys() - actual.keys(), actual.keys() - wanted.keys()
    if missing or extra:
        raise GuardError(f"{source}: missing keys={sorted(missing, key=key_order)!r}; "
                         f"unexpected keys={sorted(extra, key=key_order)!r}")
    changed = [key for key in wanted if wanted[key] != actual[key]]
    if changed:
        raise GuardError(f"{source}: merged rows differ for {sorted(changed, key=key_order)!r}")


def relocation_files_at(repo: Path, ref: str) -> dict[str, str]:
    paths = git(repo, "ls-tree", "-rz", "--name-only", ref, "--", f"{RELOCATION_DIR}/").split("\0")
    return {path.removeprefix(f"{RELOCATION_DIR}/"): git(repo, "show", f"{ref}:{path}")
            for path in paths if path}


@contextmanager
def blob_batch(repo: Path, requests: list[str]) -> Iterator[io.BytesIO]:
    result = subprocess.run(["git", "-C", str(repo), "cat-file", "--batch"],
                            input="".join(f"{request}\n" for request in requests).encode("ascii"),
                            capture_output=True, check=True)
    with io.BytesIO(result.stdout) as batch:
        yield batch
        if batch.read(1):
            raise InputError("unexpected trailing git cat-file output")


def read_blob(batch: io.BytesIO, source: str, oid: str | None = None) -> str:
    header = re.fullmatch(rb"([0-9a-f]{40}|[0-9a-f]{64}) blob ([0-9]+)\n", batch.readline())
    if not header or not header[1].strip(b"0") or (oid is not None and header[1] != oid.encode("ascii")):
        raise InputError(f"{source}: expected git cat-file blob {oid or source}")
    try:
        size = int(header[2])
        body = batch.read(size)
    except (ValueError, OverflowError) as error:
        raise InputError(f"{source}: invalid git cat-file size") from error
    if len(body) != size or batch.read(1) != b"\n":
        raise InputError(f"{source}: incomplete git cat-file blob {oid or source}")
    with io.TextIOWrapper(io.BytesIO(body)) as text:
        return text.read()


def expectation_blobs(repo: Path, entries: list[tuple[str, str]]) -> list[tuple[str, str]]:
    with blob_batch(repo, [oid for _, oid in entries]) as batch:
        return [(source, read_blob(batch, source, oid)) for source, oid in entries]


def expectations_at(repo: Path, ref: str) -> dict[str, tuple[str, set[str]]]:
    tree = git(repo, "ls-tree", "-rz", ref, "--", EXPECTATIONS)
    if tree and not tree.endswith("\0"):
        raise InputError(f"{ref}: incomplete git ls-tree output")
    entries = []
    for record in tree.split("\0")[:-1]:
        metadata, _, path = record.partition("\t")
        if not path:
            raise InputError(f"{ref}: invalid git ls-tree entry")
        if is_expected_file(path):
            blob = re.fullmatch(r"[0-7]{6} blob ([0-9a-f]{40}|[0-9a-f]{64})", metadata)
            if not blob:
                raise InputError(f"{ref}:{path}: expected a git ls-tree blob")
            entries.append((f"{ref}:{path}", blob[1]))
    return parse_expected_files(expectation_blobs(repo, entries)) if entries else {}


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("legacy", nargs="*", metavar="REF")
    parser.add_argument("--base", help="unique merge-base of --ours and --theirs")
    parser.add_argument("--ours", help="actual first-parent commit of the merge")
    parser.add_argument("--theirs", help="second-parent commit of the merge")
    parser.add_argument("--merged", help="result worktree directory or Git tree-ish in --repo")
    parser.add_argument("--ci", action="store_true", help="resolve fixed GFP PR provenance or check current HEAD")
    parser.add_argument("--repo", type=Path, default=Path("."))
    parser.add_argument("--result", help="read the result from this ref instead of the working tree")
    parser.add_argument("--normalize", action="store_true", help="sort the working result after semantic validation")
    args = parser.parse_args(argv)
    named = [args.base, args.ours, args.theirs, args.merged]
    if args.ci:
        if args.legacy or any(named) or args.result:
            parser.error("--ci cannot be combined with explicit merge inputs")
    elif args.legacy:
        if len(args.legacy) != 3 or any(named):
            parser.error("use three legacy refs or the complete named local API")
    elif not all(named):
        parser.error("local API needs --base, --ours, --theirs and --merged")
    if args.merged and args.result:
        parser.error("--merged and --result are alternatives")
    repo = args.repo.resolve()
    try:
        inputs = ci_inputs(repo) if args.ci else args.legacy or named[:3]
        refs = [git(repo, "rev-parse", "--verify", f"{ref}^{{commit}}").strip() for ref in inputs]
        common = git(repo, "merge-base", "--all", refs[1], refs[2]).splitlines()
        if common != [refs[0]]:
            raise InputError(f"merge-base must be the unique common ancestor: got {refs[0]}, want {common}")
        result_root, result_ref = repo, args.result
        if args.merged:
            if Path(args.merged).is_dir():
                result_root = Path(args.merged).resolve()
            else:
                result_ref = args.merged
        if result_ref:
            result_ref = git(repo, "rev-parse", "--verify", f"{result_ref}^{{tree}}").strip()
            if args.normalize:
                raise InputError("--normalize needs a working tree result")
        updates = {}
        list_refs = dict.fromkeys([*refs, result_ref] if result_ref else refs)
        requests = [f"{ref}:{path}" for path in LISTS for ref in list_refs]
        with blob_batch(repo, requests) as batch:
            for path in LISTS:
                blobs = {ref: read_blob(batch, f"{ref}:{path}") for ref in list_refs}
                result = blobs[result_ref] if result_ref else (result_root / path).read_text(encoding="utf-8")
                rows = parse(path, result, f"result:{path}")
                wanted = parse(path, merge_text(path, *(blobs[ref] for ref in refs)), f"expected:{path}")
                if path == REASONS:
                    parse_justifications(result, path, blobs[refs[1]])
                    if missing := wanted.keys() - rows.keys():
                        for key in missing & landed_rows(wanted, repo, refs[0], result_root, result_ref):
                            del wanted[key]
                check_result(wanted, rows, path)
                canonical = render(comments(result), rows)
                if result != canonical and not args.normalize:
                    raise GuardError(f"{path}: not sorted (comments belong in the header); run with --normalize")
                updates[path] = canonical
        records = relocation_files_at(repo, result_ref) if result_ref else read_relocation_files(result_root)
        relocations = {ref: relocation_files_at(repo, ref) for ref in dict.fromkeys(refs)}
        wanted = merge_rows(*(relocations[ref] for ref in refs), RELOCATION_DIR)
        check_result(wanted, records, RELOCATION_DIR)
        try:
            parse_relocation_records(updates[RELOCATIONS], records)
        except ValueError as error:
            raise GuardError(str(error)) from error
        expectation_dir = result_root / EXPECTATIONS
        if result_ref:
            actual_expected = expectations_at(repo, result_ref)
        else:
            actual_expected = read_expected(expectation_dir) if expectation_dir.exists() else {}
        parent_expectations = {ref: expectations_at(repo, ref) for ref in dict.fromkeys(refs)}
        wanted_expected = merge_rows(*(parent_expectations[ref] for ref in refs), EXPECTATIONS)
        check_result(wanted_expected, actual_expected, EXPECTATIONS)
        if args.normalize:
            for path, text in updates.items():
                (result_root / path).write_text(text, encoding="utf-8", newline="\n")
    except (GuardError, CheckError, PlanError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    except (InputError, OSError, UnicodeError, subprocess.CalledProcessError) as error:
        detail = f"git: {error.stderr.strip()}" if isinstance(error, subprocess.CalledProcessError) else str(error)
        print(f"FAIL input: {detail}", file=sys.stderr)
        return 2
    print(f"LIST_MERGE_GUARD_OK lists={len(LISTS)} merge_base={refs[0]} ours={refs[1]} theirs={refs[2]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
