import re
import subprocess

if __package__:
    from .list_fragments import WAITS as LIST, revision_parts, working_parts
else:
    from list_fragments import WAITS as LIST, revision_parts, working_parts


def parse(sources):
    entries, problems = {}, []
    for label, text in sources:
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
    return entries, problems


def read_tree(repo_root):
    sources, problems = working_parts(repo_root, LIST)
    entries, found = parse(sources)
    return entries, problems + found


def read_rev(repo_root, rev):
    try:
        parts = revision_parts(repo_root, rev, LIST)
    except subprocess.CalledProcessError as error:
        raise ValueError(error.stderr.decode(errors="replace").strip()) from error
    return set(parse(parts)[0]) if parts is not None else None
