"""Parse and match base-diff test removal justifications."""

from bisect import bisect_left
from io import BytesIO
from pathlib import Path
import re
import subprocess
import tarfile
from tempfile import TemporaryDirectory

PLATFORMS = ("linux", "macos", "windows")
REMOVAL_DIR = "test-removals"
REMOVAL_KINDS = ("removed", "runnable->ignored")
# IDs outside this alphabet would need unverified filterset escaping.
ID_RE = re.compile(r"^[A-Za-z0-9_:.\-]+$")


class PlanError(ValueError):
    pass


def check_id(binary_id, test_name):
    if any(not isinstance(part, str) or not ID_RE.fullmatch(part) for part in (binary_id, test_name)):
        raise PlanError(f"unsupported characters in test ID {binary_id!r} {test_name!r}")
    return (binary_id, test_name)


def _targets(test):
    yield test
    for end in range(test.index(" ") + 2, len(test.removesuffix("*")) + 1):
        yield test[:end] + "*"


def justification_lines(path):
    seen = set()
    for source in (path, *sorted((path.parent / REMOVAL_DIR).glob("*.txt"))):
        lines = source.read_text(encoding="utf-8").splitlines()
        for n, line in enumerate(lines, 1):
            if line not in seen:
                yield source, n, line
        seen.update(lines)


def load_justifications(path, base=None, inherited=None):
    previous = {line for _, _, line in justification_lines(Path(base))} if base else set()
    return _parse_lines(justification_lines(Path(path)), previous, inherited)


def parse_justifications(text, path, base=None, inherited=None):
    previous = set(base.splitlines()) if base is not None else None
    return _parse_lines(((path, n, line) for n, line in enumerate(text.splitlines(), 1)), previous, inherited)


def _parse_lines(lines, previous, inherited):
    rows = {}
    covered = set()
    for path, n, line in lines:
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        parts = [part.strip() for part in line.split("|")]
        if len(parts) != 3 or parts[1] not in REMOVAL_KINDS or not parts[2] or len(parts[0].split(" ")) != 2:
            raise PlanError(f"{path}:{n}: need `<binary-id> <test> | removed|runnable->ignored | [platform=<os>] <reason>` (scope optional)")
        target, kind, reason = parts
        binary, name = target.split(" ")
        stem = name.removesuffix("*")
        check_id(binary, stem)
        if name != stem and (kind != "removed" or not re.fullmatch(r"[^:]+(?:::[^:]+)*(?:::)?", stem)):
            raise PlanError(f"{path}:{n}: prefixes must use `<name-prefix>* | removed`")
        platform = None
        if reason.startswith("[platform="):
            marker, separator, reason = reason.partition("] ")
            platform = marker.removeprefix("[platform=")
            if kind != "removed" or platform not in PLATFORMS or not separator or not reason.strip():
                raise PlanError(f"{path}:{n}: only removed rows may name platform=linux, platform=macos or platform=windows")
        key = (target, kind, platform)
        if name != stem and previous is None:
            key += (reason,)
        elif name != stem and line in previous:
            if inherited is not None:
                inherited.add(key)
            continue
        scopes = PLATFORMS + (None,) if platform is None else (None, platform)
        ancestors = tuple(_targets(target)) if previous is not None else ()
        if key in rows or any((t, kind, scope) in rows for t in ancestors for scope in scopes) or any(
                (target, kind, scope) in covered for scope in scopes):
            raise PlanError(f"{path}:{n}: {target} {kind} is listed twice (overlapping justifications)")
        covered.update((t, kind, platform) for t in ancestors)
        rows[key] = reason
    return rows


def _presence_targets(ids, prefixes):
    tests = {f"{binary} {name}" for binary, name in ids}
    if prefixes:
        ordered = sorted(tests)
        for prefix in prefixes:
            start = bisect_left(ordered, prefix[:-1])
            if start < len(ordered) and ordered[start].startswith(prefix[:-1]):
                tests.add(prefix)
    return tests


def judge_justifications(rows, losses, removed, present_sources, linux_base, linux_head):
    """Return missing loss platforms and the stale, landed and carried row sets."""
    source_presence = present_sources or {}
    heads = {p: ids - removed[p] for p, ids in source_presence.items()}
    heads.setdefault("linux", set()).update(linux_head)
    prefixes = {target for target, _, _ in rows if target.endswith("*")}
    head_targets = {p: _presence_targets(ids, prefixes) for p, ids in heads.items()}

    matched = set()
    missing = {}
    for (test, kind), platforms in losses.items():
        targets = tuple(_targets(test)) if prefixes and kind == "removed" else (test,)
        for platform in platforms:
            matches = {(t, kind, scope) for t in targets for scope in (None, platform)} & rows.keys()
            matched.update(matches)
            if not matches:
                missing.setdefault((test, kind), set()).add(platform)

    stale = rows.keys() - matched
    # A continuing exclusion retains its scope only while another platform has coverage.
    carried = {row for row in stale if row[2] in source_presence and row[0] not in head_targets[row[2]]
               and any(row[0] in targets for p, targets in head_targets.items() if p != row[2])}
    stale -= carried
    landed = set()
    if {"macos", "windows"} <= source_presence.keys():
        known_tests = linux_base | linux_head | source_presence["macos"] | source_presence["windows"]
        known_targets = _presence_targets(known_tests, prefixes)
        landed = {row for row in stale if row[2] is None and row[0] not in known_targets}
    return missing, stale, landed, carried


def landed_rows(rows, repo, base_ref, result_root, result_ref=None):
    from list_merge import REASONS
    from rust_test_sources import platform_tests

    sources = ("*Cargo.toml", "*.rs")

    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), *args], stderr=subprocess.PIPE)

    def inventory(ref, *, base=False):
        with TemporaryDirectory() as directory:
            with tarfile.open(fileobj=BytesIO(git("archive", ref, "--", *sources))) as archive:
                archive.extractall(directory, filter="data")
            return platform_tests(Path(directory), allow_missing_files=base)[0]

    landed = set()
    try:
        directory = Path(REASONS).parent / REMOVAL_DIR
        files = git("ls-tree", "-z", "--name-only", base_ref, "--", f"{directory}/").decode().split("\0")
        previous = {line for path in [REASONS, *files] if path.endswith(".txt")
                    for line in git("show", f"{base_ref}:{path}").decode().splitlines()}
        landed = {row for row, line in rows.items() if row[0].endswith("*") and line in previous}
        new = inventory(result_ref) if result_ref else platform_tests(result_root)[0]
        refs = (base_ref, result_ref) if result_ref else (base_ref,)
        same = (result_ref or repo == result_root) and not git("diff", "--name-only", *refs, "--", *sources)
        old = new if same else inventory(base_ref, base=True)
    except (OSError, subprocess.CalledProcessError, tarfile.TarError, ValueError):
        return landed
    known = {f"{b} {name}" for tree in (old, new) for p in PLATFORMS for b, name in tree[p][0]}
    return landed | {row for row in rows if not row[0].endswith("*") and row[0] not in known}


def row_text(row):
    test, kind, platform = row
    return f"{test} | {kind}" + (f" | platform={platform}" if platform else "")


def warn_stale(rows, stale, landed, base_sha, *, stream=None, summary=None):
    warnings = [f"WARN justification row matches no loss against {base_sha}: {row_text(row)} | {rows[row]}"
                for row in sorted(stale - landed, key=row_text)]
    if landed:
        warnings.append(f"WARN justification rows: {len(landed)} landed (tests absent from base and head)")
    for warning in warnings:
        print(warning, file=stream)
    if warnings and summary:
        with Path(summary).open("a", encoding="utf-8") as out:
            out.write("\n### Test removal justification warnings\n\n")
            out.writelines(f"- {warning}\n" for warning in warnings)
