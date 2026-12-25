"""Unbounded-wait allowlist rows: the legacy list plus one file per row, read alike from a tree or a git rev.

A row in its own file lets two PRs drop different rows without touching the same file. Each entry file holds
one repo path and is named after it (`/` becomes `__`, plus `.txt`); `#` comments may not name issue numbers.
"""

import re
import subprocess

LIST = "scripts/ci/test_wait_allowlist.txt"
ENTRY_DIR = "scripts/ci/test_wait_allowlist.d"


def entry_name(rel):
    return rel.replace("/", "__") + ".txt"


def _rows(label, text, entries, problems):
    for number, line in enumerate(text.splitlines(), 1):
        row = line.strip()
        if not row:
            continue
        if row.startswith("#"):
            if re.search(r"#\d+", row):
                problems.append(f"{label}:{number} comment names an issue number")
            continue
        if row in entries:
            problems.append(f"{label}:{number} duplicate entry {row}")
        entries.setdefault(row, label)
        yield row, line


def parse(sources):
    """{path: label} and problems of [(label, text, is_entry_file)]; label is the file the row lives in."""
    entries, problems = {}, []
    for label, text, is_entry in sources:
        rows = [row for row, _ in _rows(label, text, entries, problems)]
        name = label.rsplit("/", 1)[-1]
        if is_entry and (len(rows) != 1 or entry_name(rows[0]) != name):
            problems.append(f"{label} must hold exactly one path and be named after it ({rows or 'empty'})")
    return entries, problems


def parse_list(contents):
    """(every row of the legacy list in order, duplicates kept, problems)."""
    problems = []
    return [row for row, _ in _rows(LIST, contents, {}, problems)], problems


def parse_merge_rows(contents):
    problems = []
    return dict(_rows(LIST, contents, {}, problems)), problems


def read_tree(repo_root):
    """Rows of a checkout; an absent list or directory has none. Only regular files count, as in a git tree."""
    sources, problems = [], []
    if _linked(repo_root, LIST):
        problems.append(f"{LIST} must be a regular file")
    elif (repo_root / LIST).is_file():
        sources.append((LIST, (repo_root / LIST).read_text("utf-8"), False))
    folder = repo_root / ENTRY_DIR
    if _linked(repo_root, ENTRY_DIR):
        problems.append(f"{ENTRY_DIR} must be a regular directory")
    for path in sorted(folder.iterdir()) if folder.is_dir() and not _linked(repo_root, ENTRY_DIR) else ():
        label = f"{ENTRY_DIR}/{path.name}"
        if path.is_symlink() or not path.is_file():
            problems.append(f"{label} must be a regular file")
            continue
        sources.append((label, path.read_text("utf-8"), True))
    entries, found = parse(sources)
    return entries, problems + found


def _linked(repo_root, rel):
    """Whether `rel` or a directory on the way to it is a symlink; git stores those as links, never followed."""
    parts = rel.split("/")
    return any((repo_root.joinpath(*parts[:n])).is_symlink() for n in range(1, len(parts) + 1))


def read_rev(repo_root, rev):
    """Row paths at git `rev`; None when neither the list nor the directory exists there (first introduction).
    Symlinks and nested paths are skipped, matching what read_tree accepts."""
    git = ["git", "-C", str(repo_root)]
    listed = subprocess.run(git + ["ls-tree", "-r", "-z", rev, "--", LIST, ENTRY_DIR],
                            capture_output=True, text=True, check=False)
    if listed.returncode:
        raise ValueError(listed.stderr.strip() or f"git ls-tree {rev} failed")
    tree = [line.split("\t", 1) for line in listed.stdout.split("\0") if line]
    if not tree:
        return None
    paths = sorted(path for meta, path in tree if meta.split()[0] in ("100644", "100755")
                   and (path == LIST or path.rsplit("/", 1)[0] == ENTRY_DIR))
    if not paths:
        return set()
    blobs = subprocess.run(git + ["cat-file", "--batch"], input="".join(f"{rev}:{p}\n" for p in paths).encode(),
                           capture_output=True, check=False)
    if blobs.returncode:
        raise ValueError(blobs.stderr.decode().strip() or f"git cat-file {rev} failed")
    sources, out = [], blobs.stdout
    for path in paths:
        header, out = out.split(b"\n", 1)
        size = int(header.split()[2])
        sources.append((path, out[:size].decode("utf-8"), path != LIST))
        out = out[size + 1:]
    return set(parse(sources)[0])


def dropped_entry_files(repo_root, parents, check_head=False):
    """Entry files of a two-parent merge whose row the merge base had and either parent removed.
    A removal wins as in the list merge driver, so a row moved into a file on one side and dropped on the other goes."""
    if len(parents) != 2:
        return []
    found = subprocess.run(["git", "-C", str(repo_root), "merge-base", "--all", *parents],
                           capture_output=True, text=True, check=False)
    bases = found.stdout.split()
    if found.returncode or len(bases) != 1:
        return []
    had = read_rev(repo_root, bases[0]) or set()
    kept = set.intersection(*((read_rev(repo_root, ref) or set()) for ref in parents))
    # --check judges HEAD, so a file still there counts even after the worktree lost it; a regeneration only
    # deletes and stages what the worktree or index still holds.
    listing = ["ls-tree", "--name-only", "HEAD"] if check_head else ["ls-files"]
    tracked = subprocess.run(["git", "-C", str(repo_root), *listing, "--", f"{ENTRY_DIR}/"],
                             capture_output=True, text=True, check=False).stdout.split()
    return [path for path in (f"{ENTRY_DIR}/{entry_name(row)}" for row in sorted(had - kept))
            if (repo_root / path).is_file() or path in tracked]
