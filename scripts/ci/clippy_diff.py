from bisect import bisect_right
from collections import Counter
from functools import cache
from pathlib import Path
import re
import subprocess

try:
    from ci.rust_test_sources import production_tokens, walk
    from rust_cfg import file_is_test_only
except ModuleNotFoundError:
    from scripts.ci.rust_test_sources import production_tokens, walk
    from scripts.rust_cfg import file_is_test_only

HUNK = re.compile(r"^@@ -[0-9]+(?:,[0-9]+)? \+([0-9]+)(?:,([0-9]+))? @@")
COMMIT = re.compile(r"[0-9a-f]{40}")
DIFF_FLAGS = ("--no-color", "--no-ext-diff", "--no-textconv")


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), "--literal-pathspecs", *args])


def hunk_ranges(patch):
    return tuple(
        (int(hunk[1]), int(hunk[1]) + int(hunk[2] or 1))
        for line in patch.split(b"\n")
        if (hunk := HUNK.match(line.decode("utf-8", errors="replace")))
    )


def changed_paths(root, base, head):
    data = git(root, "diff", *DIFF_FLAGS, "--find-renames", "--name-status", "-z",
               "--diff-filter=ACMRT", base, head)
    fields = iter(data.decode("utf-8").split("\0")[:-1])
    paths = {}
    for status in fields:
        before = next(fields)
        after = next(fields) if status.startswith(("R", "C")) else before
        if after.endswith(".rs"):
            paths[after] = before
    return paths


def renamed_counts(root, base, counts):
    moves = {old: new for new, old in changed_paths(root, base, "HEAD").items() if old != new}
    result = Counter()
    for key, count in counts.items():
        path = key if isinstance(key, str) else key[0]
        new = moves.get(path, path)
        result[new if isinstance(key, str) else (new, *key[1:])] += count
    return result


def path_in_checkout(root, value, directory):
    path = directory / value
    try:
        return path.resolve().relative_to(root).as_posix()
    except ValueError:
        return None


@cache
def inherited_test_only(root, target_source, manifest_dir, relative):
    return file_is_test_only(target_inventory(root, target_source, manifest_dir)
                             .file_cfg_texts.get(root / relative))


@cache
def target_inventory(root, target_source, manifest_dir):
    return walk(root / target_source, root, manifest_dir=manifest_dir)


def uncovered_code(source, ranges, start, end):
    for left, right in ranges:
        if right <= start:
            continue
        if left >= end:
            break
        if source[start:left].strip():
            return True
        start = max(start, right)
    return bool(source[start:end].strip())


class ClippyDiff:
    def __init__(self, root, base_ref):
        self.root = root.resolve()
        self.base = git(root, "rev-parse", "--verify", "--end-of-options", base_ref + "^{commit}").decode().strip()
        self.head = git(root, "rev-parse", "HEAD").decode().strip()
        if not COMMIT.fullmatch(self.base) or not COMMIT.fullmatch(self.head):
            raise ValueError("Clippy diff needs full commit IDs")
        if subprocess.run(["git", "-C", str(root), "merge-base", "--is-ancestor", self.base, self.head],
                          capture_output=True).returncode:
            raise ValueError("Clippy diff base is not an ancestor of the checked-out head")
        self.paths = changed_paths(root, self.base, self.head)
        self.hits = set()

    @cache
    def changed_lines(self, relative):
        before = self.paths[relative]
        if before != relative:
            patch = git(self.root, "diff", *DIFF_FLAGS, "--text", "--unified=0", "--inter-hunk-context=0",
                        f"{self.base}:{before}", f"{self.head}:{relative}")
        else:
            patch = git(self.root, "diff", *DIFF_FLAGS, "--text", "--unified=0", "--inter-hunk-context=0",
                        self.base, self.head, "--", relative)
        return hunk_ranges(patch)

    @cache
    def source_lines(self, relative):
        path = self.root / relative
        raw = path.read_bytes()
        if raw != git(self.root, "show", f"{self.head}:{relative}"):
            raise ValueError(f"Clippy diff source differs from checked-out head: {relative}")
        source = raw.decode("utf-8").replace("\r\n", "\n")
        ranges = []
        production_tokens(path, raw=source, test_ranges=ranges)
        starts = [0, *(match.end() for match in re.finditer("\n", source))]
        return source, starts, ranges

    def add_warning(self, event):
        message = event["message"]
        code = message["code"]
        if code is None:
            return
        lint = code["code"]
        if not isinstance(lint, str):
            raise ValueError("invalid Cargo lint code")
        if not lint.startswith("clippy::"):
            return
        spans = message["spans"]
        if not isinstance(spans, list):
            raise ValueError("invalid Cargo lint spans")
        target, manifest = event["target"], event["manifest_path"]
        kinds, target_source = target["kind"], target["src_path"]
        if not isinstance(kinds, list) or not all(isinstance(kind, str) for kind in kinds):
            raise ValueError("invalid Cargo target kinds")
        if not isinstance(target_source, str) or not isinstance(manifest, str):
            raise ValueError("invalid Cargo target source or manifest")
        if {"test", "bench"}.intersection(kinds):
            return
        manifest_dir = (self.root / manifest).resolve().parent
        target_source = path_in_checkout(self.root, target_source, manifest_dir)
        for span in spans:
            if type(span["is_primary"]) is not bool:
                raise ValueError("invalid Cargo lint span role")
            if not span["is_primary"]:
                continue
            hit = self.location(span, target_source, manifest_dir)
            if hit:
                self.hits.add((*hit, lint))

    def location(self, span, target_source, manifest_dir):
        while span is not None:
            name = span["file_name"]
            if not isinstance(name, str):
                raise ValueError("invalid Cargo lint span path")
            relative = path_in_checkout(self.root, name, self.root)
            if not Path(name).is_absolute() and not (self.root / name).is_file():
                relative = path_in_checkout(self.root, name, manifest_dir)
            if relative in self.paths:
                first, last, left, right = (span[key] for key in
                                            ("line_start", "line_end", "column_start", "column_end"))
                if (any(type(value) is not int or value < 1 for value in (first, last, left, right))
                        or (last, right) < (first, left)):
                    raise ValueError("invalid Cargo lint span location")
                line = self.changed_production_line(relative, target_source, manifest_dir,
                                                    first, last, left, right)
                if line is not None:
                    return relative, line
            expansion = span.get("expansion")
            span = expansion["span"] if expansion is not None else None
        return None

    def changed_production_line(self, relative, target_source, manifest_dir, first, last, left, right):
        intervals = self.changed_lines(relative)
        if not any(begin <= last and first < end for begin, end in intervals):
            return None
        source, starts, ranges = self.source_lines(relative)
        if target_source and relative != target_source and inherited_test_only(
            self.root, target_source, manifest_dir, relative
        ):
            return None
        if last > len(starts):
            raise ValueError(f"Cargo lint line is outside {relative}")
        for begin, end in intervals:
            for line in range(max(first, begin), min(last + 1, end)):
                line_start = starts[line - 1]
                line_end = starts[line] - 1 if line < len(starts) else len(source)
                start = line_start + left - 1 if line == first else line_start
                stop = line_start + right - 1 if line == last else line_end
                if not line_start <= start <= stop <= line_end:
                    raise ValueError(f"Cargo lint column is outside {relative}:{line}")
                if start == stop:
                    if line != first:
                        continue
                    region = bisect_right(ranges, (start, len(source))) - 1
                    if region < 0 or start >= ranges[region][1]:
                        return line
                elif uncovered_code(source, ranges, start, stop):
                    return line
        return None
