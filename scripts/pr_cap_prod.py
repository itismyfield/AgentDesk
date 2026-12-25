#!/usr/bin/env python3
"""Report a PR's prod size: files with a code change and net code lines (code added minus code deleted). The only cap is net +5000 code lines; there is no file cap.

usage: pr_cap_prod.py <base> <head> [--repo <path>]
Blank and comment-only lines, tests, fixtures, generated files and docs are not counted.
Data files matching a full row of scripts/cap_generated_data.tsv are tool output, not review surface: listed apart as GENERATED_DATA.
Added lines take the head file's class and deleted lines the base file's, so turning a test into a tool is not offset.
Rust files also skip the lines inside `#[cfg(test)] mod x { ... }` blocks; a top-of-file `mod tests;` or test helper does not hide the prod lines below it.
"""
import argparse
import ast
import fnmatch
import re
import subprocess
import sys

NET = 5000
SLASH_COMMENTS = (".rs", ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".go", ".swift", ".kt", ".java", ".c", ".h", ".cpp")
HASH_COMMENTS = (".py", ".sh", ".bash", ".zsh", ".yml", ".yaml", ".toml", ".rb")
EXCLUDE = (
    "tests/*", "*/tests/*", "*/fixtures/*", "*/testdata/*",
    "*.snap", "docs/*", "*.md", "scripts/lib_test_inventory_manifest.txt", "scripts/pg_test_lane_manifest.txt",
    "scripts/sql_execution_surface_inventory.json",
    "*/generated/*",
)
RUST_TEST_PATH = re.compile(r"(^|/)(tests?(/|\.rs$)|tests_[^/]*\.rs$|(benches|examples)/)|_tests?\.rs$|(^|[/_])test_support[/_.]")
# A test_*.py name alone is not a test; tool code without test definitions counts as prod.
PY_TEST_NAMES = ("*/test_*.py", "test_*.py")
# Rows are glob<TAB>generation command<TAB>verification command, read from the head commit.
GENERATED_LIST = "scripts/cap_generated_data.tsv"
# Only data outside source trees may leave the count; the commands are printed for review, never run.
DATA_EXTENSIONS = (".json", ".jsonl", ".tsv", ".csv", ".txt")
SOURCE_DIR = re.compile(r"^(?:src|crates/[^/]+/src)/")
HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
CFG_TEST = re.compile(r"^\s*#\[cfg\(test\)\]")
ATTR = re.compile(r"^\s*#\[")
MOD_BLOCK = re.compile(r"^(\s*)(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{\s*$")
BATCH_HEADER = re.compile(rb"[0-9a-f]{40}(?:[0-9a-f]{24})? (blob|tree|commit|tag) ([0-9]+)\n")


def git(repo, *args):
    return subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True, errors="replace", check=True).stdout


def excluded(path):
    return any(fnmatch.fnmatch(path, pat) for pat in EXCLUDE) or (path.endswith(".rs") and bool(RUST_TEST_PATH.search(path)))


def file_lines(batch, rev, path):
    request = f"{rev}:{path}".encode("utf-8")
    batch.stdin.write(request + b"\n")
    batch.stdin.flush()
    header = batch.stdout.readline()
    if header == request + b" missing\n":
        return []
    match = BATCH_HEADER.fullmatch(header)
    if not match:
        raise ValueError(f"invalid git cat-file header for {rev}:{path}")
    size = int(match[2])
    data = batch.stdout.read(size + 1)
    if len(data) != size + 1 or data[-1:] != b"\n":
        raise ValueError(f"incomplete git cat-file data for {rev}:{path}")
    if match[1] == b"tree":
        return []
    return data[:-1].decode("utf-8", errors="replace").splitlines()


def code_lines(lines, path):
    """1-based numbers of the lines that hold code: not blank and not only a comment."""
    slash, hashed = path.endswith(SLASH_COMMENTS), path.endswith(HASH_COMMENTS)
    code, in_block = set(), False
    for n, line in enumerate(lines, 1):
        s = line.strip()
        if in_block or (slash and s.startswith("/*")):
            body = s if in_block else s[2:]
            in_block = "*/" not in body
            rest = "" if in_block else body.split("*/", 1)[1].strip()
            if rest and not rest.startswith("//"):
                code.add(n)
        elif s and not (slash and s.startswith("//")) and not (hashed and s.startswith("#") and not s.startswith("#!")):
            code.add(n)
    if path.endswith(".rs"):
        code -= test_block_lines(lines)
    return code


def code_delta(repo, base, head, path, head_lines, base_lines):
    new, old = code_lines(head_lines, path), code_lines(base_lines, path)
    adds = dels = 0
    for line in git(repo, "diff", "-U0", "--no-renames", base, head, "--", path).splitlines():
        m = HUNK.match(line)
        if m:
            o, oc, h, hc = int(m.group(1)), int(m.group(2) or 1), int(m.group(3)), int(m.group(4) or 1)
            dels += sum(1 for k in range(o, o + oc) if k in old)
            adds += sum(1 for k in range(h, h + hc) if k in new)
    return adds, dels


def test_block_lines(lines):
    """1-based line numbers inside inline `#[cfg(test)] mod x {` blocks; rustfmt closes each at the mod's indent."""
    inside, i = set(), 0
    while i < len(lines):
        if CFG_TEST.match(lines[i]):
            j = i + 1
            while j < len(lines) and (ATTR.match(lines[j]) or not lines[j].strip()):
                j += 1
            m = MOD_BLOCK.match(lines[j]) if j < len(lines) else None
            if m:
                close = m.group(1) + "}"
                end = next((k for k in range(j + 1, len(lines)) if lines[k].rstrip() == close), len(lines) - 1)
                inside.update(range(i + 1, end + 2))
                i = end + 1
                continue
        i += 1
    return inside


def test_function(node):
    return isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_")


def py_test_file(path, lines):
    """A test_*.py file is a test only when its syntax tree defines a test function or a TestCase class; unparsable files count."""
    if not any(fnmatch.fnmatch(path, pat) for pat in PY_TEST_NAMES):
        return False
    try:
        tree = ast.parse("\n".join(lines))
    except (SyntaxError, ValueError, RecursionError, MemoryError):
        return False
    for node in tree.body:
        if isinstance(node, ast.ClassDef):
            bases = (b.attr if isinstance(b, ast.Attribute) else getattr(b, "id", "") for b in node.bases)
            if any(name.endswith("TestCase") for name in bases) or any(map(test_function, node.body)):
                return True
        elif test_function(node):
            return True
    return False


def generated_rules(lines):
    return [tuple(p.strip() for p in line.split("\t")) for line in lines
            if line.strip() and not line.lstrip().startswith("#")]


def generated_verdict(path, rules):
    """(row, None) for listed data left out of the count, (None, reason) for a matching row that is refused."""
    rule = next((r for r in rules if fnmatch.fnmatch(path, r[0])), None)
    if rule is None:
        return None, None
    if path == GENERATED_LIST:
        return None, "list-file"
    if len(rule) != 3 or not all(rule):
        return None, "missing-fields"
    if not path.endswith(DATA_EXTENSIONS):
        return None, "not-data-extension"
    if SOURCE_DIR.match(path):
        return None, "source-path"
    return rule, None


def measure(repo, base, head):
    with subprocess.Popen(["git", "-C", repo, "cat-file", "--batch"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as batch:
        try:
            result = measure_files(repo, base, head, batch)
            batch.stdin.close()
            if batch.stdout.read(1):
                raise ValueError("unexpected trailing git cat-file output")
            if batch.wait():
                raise subprocess.CalledProcessError(batch.returncode, batch.args)
            return result
        finally:
            if batch.returncode is None:
                batch.kill()


def measure_files(repo, base, head, batch):
    """prod maps a path to (code adds, code dels, raw adds, raw dels), or None for a binary file.
    generated maps a listed data path to (raw adds, generation command, verification command); rejected maps a path to the reason."""
    prod, other, generated, rejected = {}, {}, {}, {}
    lists = {rev: file_lines(batch, rev, GENERATED_LIST) for rev in dict.fromkeys((head, base))}
    rules, base_rules = generated_rules(lists[head]), generated_rules(lists[base])

    def source_lines(rev, path, rule):
        if rule:
            return []
        return lists[rev] if path == GENERATED_LIST else file_lines(batch, rev, path)

    for row in git(repo, "diff", "--numstat", "--no-renames", base, head).splitlines():
        a, d, path = row.split("\t", 2)
        if a == "-":
            prod[path] = None
            continue
        a, d = int(a), int(d)
        if excluded(path):
            other[path] = (a, d)
            continue
        rule, reason = generated_verdict(path, rules)
        if rule:
            generated[path] = (a, rule[1], rule[2])
        elif reason:
            rejected[path] = reason
        base_rule, _ = generated_verdict(path, base_rules)
        head_lines, base_lines = source_lines(head, path, rule), source_lines(base, path, base_rule)
        head_prod = not rule and not py_test_file(path, head_lines)
        base_prod = not base_rule and not py_test_file(path, base_lines)
        ca, cd = code_delta(repo, base, head, path, head_lines, base_lines) if head_prod or base_prod else (0, 0)
        ca, cd = ca * head_prod, cd * base_prod
        if ca or cd:
            prod[path] = (ca, cd, a * head_prod, d * base_prod)
        if a - ca and not rule:
            other[path + "#noncode" if head_prod else path] = (a - ca, 0)
    return prod, other, generated, rejected


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("base")
    ap.add_argument("head")
    ap.add_argument("--repo", default=".")
    args = ap.parse_args()
    # Measure what the PR adds, as GitHub does: a base that moved on must not count its own commits.
    base = git(args.repo, "merge-base", args.base, args.head).strip()
    if base != git(args.repo, "rev-parse", args.base).strip():
        print(f"base {args.base} advanced; measuring from merge-base {base[:10]}")
    try:
        prod, other, generated, rejected = measure(args.repo, base, args.head)
    except (OSError, OverflowError, ValueError, subprocess.SubprocessError) as exc:
        print(f"production measurement failed: {exc}", file=sys.stderr)
        return 2
    binary = [p for p, v in prod.items() if v is None]
    rows = [v for v in prod.values() if v is not None]
    ca, cd = sum(r[0] for r in rows), sum(r[1] for r in rows)
    ra, rd = sum(r[2] for r in rows), sum(r[3] for r in rows)
    net = ca - cd
    print(f"prod {len(prod)} files net {net:+d} code (+{ca}/-{cd} code lines; raw +{ra}/-{rd}); "
          f"not counted {len(other)} entries +{sum(a for a, _ in other.values())}")
    if generated:
        print(f"GENERATED_DATA {len(generated)} files +{sum(v[0] for v in generated.values())} lines not counted (셈 밖 데이터):")
        for p, (a, gen, ver) in sorted(generated.items()):
            print(f"  {p} +{a} generate: {gen} verify: {ver}")
    for p, reason in sorted(rejected.items()):
        print(f"GENERATED_DATA_REJECTED {p} {reason}")
    if binary:
        print(f"CAP: FAIL (binary prod files: {', '.join(binary)})")
        return 1
    if net > NET:
        print(f"CAP: FAIL (limit net +{NET} code; blank and comment-only lines not counted)")
        return 1
    print(f"CAP: PASS (limit net +{NET}; {len(prod)} files/{net:+d} net code)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
