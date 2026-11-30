#!/usr/bin/env python3
"""Static equivalence gate for one crate-split slice (standard library only).

    python3 scripts/crate_split/equiv_check.py --base <sha> --head <sha> [--repo .]
        [--skip-cargo] [--windows auto|always|never] [--require move|vis|cfg]
        [--exclude GLOB ...] [--allow-added-tests] [--log-dir DIR]

The first output line is the verdict, `EQUIV_OK class=<move|vis|cfg|C>` or
`EQUIV_FAIL <item>[,<item>...]`, followed by a detail table and line evidence.

  a cargo     `cargo check --workspace --all-targets` at head; when the diff touches a
              unix/windows cfg (on the line, or a changed line inside a multi-line platform
              cfg, cfg_attr or an item one gates) also `cargo check --lib --tests --target x86_64-pc-windows-gnu`
              in target-win (EQUIV_WIN_TARGET_DIR), with mingw headers for bindgen.
  b class     move: every changed line is a whole item moved at item level
              (`git diff --color-moved=blocks`; statements reordered inside a body are not),
              a use/mod item that binds no existing name to another path, a path-only
              rewrite whose changed paths name moved items, a comment or generated docs
              (Cargo.lock included). vis: units are the same Rust tokens once visibility
              groups are removed, macro input and narrowing aside (equiv_class.py). cfg: a cfg predicate's `test` atom
              reads `any(test, feature = "test-support")` (or back) in a package that declares no
              `test-support` feature. C: anything else, any Cargo.toml
              edit included; string literals are compared whole. Each C line is printed as
              evidence. Fails only with --require.
  c tests     the static list of test function names is the same before and after
              (moved tests are listed with their old and new file).
  d features  every `feature = "..."` in a file that received moved code is
              declared in the `[features]` of that file's nearest Cargo.toml.
  e logtarget strings naming a moved-from module's `<crate>::<module>` log target
              in non-Rust files or Rust string literals that the move would stop
              matching, when the moved code logs.
  f macros    path-sensitive macros in code moved across files (include_str!,
              include_bytes!, env!("CARGO_MANIFEST_DIR"), file!, module_path!, type_name).

Module paths come from file paths; `#[path]` overrides are not followed.
"""

from __future__ import annotations

import argparse
import collections
import fnmatch
import os
import re
import subprocess
import sys
from dataclasses import dataclass, field

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import equiv_class  # noqa: E402

try:
    import tomllib
except ModuleNotFoundError:  # Python < 3.11 falls back to a [features] key scan.
    tomllib = None

GENERATED = ("ARCHITECTURE.md", "docs/generated/*", "Cargo.lock", "*/Cargo.lock")
# A manifest edit (default features, dependencies) changes what compiles: never move/vis (KR-C1 review P2-1).
MANIFESTS = ("Cargo.toml", "*/Cargo.toml")
WINDOWS_TARGET = "x86_64-pc-windows-gnu"
MINGW_INCLUDE = "/opt/homebrew/opt/mingw-w64/toolchain-x86_64/x86_64-w64-mingw32/include"
OLD_MOVED, NEW_MOVED = "\x1b[35m", "\x1b[36m"
ANSI = re.compile(r"\x1b\[[0-9;]*m")
HUNK = re.compile(r"^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@")
PLATFORM_WORD = re.compile(r"\b(?:unix|windows|target_os|target_family)\b")
PLATFORM_CFG = re.compile(
    r"cfg!?\s*\(.*\b(?:unix|windows|target_os|target_family)\b|std::os::(?:unix|windows)"
)
TEST_ATTR = re.compile(
    r"^\s*#\[\s*(?:(?:tokio|async_std|sqlx|actix_rt|test_log)::)?(?:test|rstest|test_case)\b"
)
FN_NAME = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:(?:const|async|unsafe)\s+)*fn\s+([A-Za-z_]\w*)"
)
FEATURE = re.compile(r'feature\s*=\s*"([^"]+)"')
LOG_CALL = re.compile(
    r"\b(?:trace|debug|info|warn|error|event|(?:trace|debug|info|warn|error)_span|span)!\s*[(\[{]"
    r"|#\[\s*(?:tracing::)?instrument\b|\btracing::|\blog::"
)
PATH_MACRO = re.compile(
    r'\binclude_str!|\binclude_bytes!|\benv!\s*\(\s*"CARGO_MANIFEST_DIR"|\bfile!\s*\('
    r"|\bmodule_path!\s*\(|\btype_name\b"
)


class GitError(RuntimeError):
    pass


@dataclass
class Line:
    side: str  # "-" (base) or "+" (head)
    path: str
    lineno: int
    text: str
    moved: bool
    kind: str = ""


def git(repo: str, *args: str, check: bool = True) -> str:
    proc = subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True)
    if check and proc.returncode:
        raise GitError(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc.stdout if proc.returncode == 0 else ""


class Tree:
    """File contents at one commit, read lazily."""

    def __init__(self, repo: str, sha: str):
        self.repo, self.sha, self.cache = repo, sha, {}

    def text(self, path: str):
        if path not in self.cache:
            proc = subprocess.run(
                ["git", "-C", self.repo, "cat-file", "-p", f"{self.sha}:{path}"],
                capture_output=True,
            )
            self.cache[path] = proc.stdout.decode("utf-8", "replace") if proc.returncode == 0 else None
        return self.cache[path]

    def lines(self, path: str) -> list:
        text = self.text(path)
        return text.splitlines() if text is not None else []


def matches(path: str, globs) -> bool:
    return any(fnmatch.fnmatch(path, g) for g in globs)


def changed_files(repo: str, base: str, head: str, exclude) -> list:
    out = git(repo, "diff", "--no-renames", "--name-status", base, head)
    rows = [line.split("\t", 1) for line in out.splitlines() if line]
    return [(status, path) for status, path in rows if not matches(path, exclude)]


def diff_lines(repo: str, base: str, head: str, paths) -> list:
    """Every changed line with whether git's moved-block detection marked it."""
    if not paths:
        return []
    colors = {
        "color.diff.oldMoved": "magenta", "color.diff.newMoved": "cyan",
        "color.diff.oldMovedAlternative": "magenta", "color.diff.newMovedAlternative": "cyan",
        "color.diff.old": "red", "color.diff.new": "green",
    }
    config = [arg for key, value in colors.items() for arg in ("-c", f"{key}={value}")]
    out = subprocess.run(
        ["git", "-C", repo, *config, "diff", "--no-renames", "--no-ext-diff", "--no-relative",
         "--src-prefix=a/", "--dst-prefix=b/", "--color=always", "--color-moved=blocks",
         "--color-moved-ws=allow-indentation-change", "-U0", base, head, "--", *paths],
        capture_output=True, text=True, errors="replace",
    )
    if out.returncode:
        raise GitError(out.stderr.strip())
    result, old_path, new_path, in_header, old_no, new_no = [], "", "", False, 0, 0
    for raw in out.stdout.splitlines():
        plain = ANSI.sub("", raw)
        if plain.startswith("diff --git "):
            in_header = True
            continue
        if in_header:
            if plain.startswith("--- "):
                old_path = plain[6:] if plain.startswith("--- a/") else ""
            elif plain.startswith("+++ "):
                new_path = plain[6:] if plain.startswith("+++ b/") else ""
            elif plain.startswith("@@"):
                in_header = False
            if in_header:
                continue
        hunk = HUNK.match(plain)
        if hunk:
            old_no, new_no = int(hunk.group(1)), int(hunk.group(2))
            result.append(None)  # run boundary
            continue
        if plain.startswith("-"):
            result.append(Line("-", old_path, old_no, plain[1:], raw.startswith(OLD_MOVED)))
            old_no += 1
        elif plain.startswith("+"):
            result.append(Line("+", new_path, new_no, plain[1:], raw.startswith(NEW_MOVED)))
            new_no += 1
    return result


def known_crates(tree: Tree, paths) -> set:
    """Crate names a path may start with: std's, and every dependency and package of the nearest manifests."""
    names = set(equiv_class.STD_CRATES)
    for path in {nearest_manifest(tree, p) for p in paths} | {"Cargo.toml"}:
        text = tree.text(path) if path else None
        if not text:
            continue
        for table in ("dependencies", "dev-dependencies", "build-dependencies", "package", "workspace"):
            data = manifest_table(text, table)
            if table == "package":
                names.add(str(data.get("name", "")).replace("-", "_"))
            elif table == "workspace":
                names.update(k.replace("-", "_") for k in data.get("dependencies", {}))
            else:
                names.update(k.replace("-", "_") for k in data)
    return names - {""}


def declares_test_support(tree: Tree, path: str) -> bool:
    """Whether the package a file belongs to declares a `test-support` feature (then `cfg` is not `vis`-safe)."""
    manifest = nearest_manifest(tree, path)
    text = tree.text(manifest) if manifest else None
    return bool(text) and "test-support" in manifest_table(text, "features")


def plain_tokio(value) -> bool:
    """Whether a manifest names `tokio` only as the plain crates.io dependency (no rename, path, git or patch)."""
    if isinstance(value, list):
        return all(map(plain_tokio, value))
    if not isinstance(value, dict):
        return True
    if value.get("package") == "tokio" or value.get("name") == "tokio":
        return False
    for key, inner in value.items():
        if key.split(":")[0].split("@")[0] == "tokio" and isinstance(inner, dict) and \
                not inner.keys() <= {"version", "features", "default-features", "optional", "workspace"}:
            return False
        if not plain_tokio(inner):
            return False
    return True


NAMES = {}  # blob -> equiv_class.FileNames


def tokio_dependency(tree: Tree):
    """path -> whether `tokio` in that file is proved to be the tokio crate (equiv_class.tokio_is_dependency)."""
    rows = [(*meta.split(), path) for meta, path in (
        row.split("\t", 1) for row in git(tree.repo, "ls-tree", "-r", "-z", tree.sha).split("\0") if row)]
    manifests = {path for *_, path in rows if path.rpartition("/")[2] == "Cargo.toml"}
    configs = [path for *_, path in rows if re.search(r"(?:^|/)\.cargo/config(?:\.toml)?$", path)]
    sources = {path: blob for mode, _, blob, path in rows if path.endswith(".rs")}
    readable = {path: blob for mode, _, blob, path in rows if mode in ("100644", "100755")}
    # Without a TOML reader, or with a linked source or an override of sources, nothing is proved.
    if tomllib is None or any(mode == "120000" for mode, *_, path in rows if path.endswith(".rs")) or \
            any(re.search(r"tokio|^\s*(?:paths\s*=|\[(?:patch|source)\b)", tree.text(p), re.M) for p in configs):
        return lambda path: False
    try:
        if not all(plain_tokio(tomllib.loads(tree.text(p))) for p in manifests):
            return lambda path: False
    except tomllib.TOMLDecodeError:
        return lambda path: False
    todo, names = dict(sources), {}
    while todo:
        blobs = sorted(set(todo.values()) - set(NAMES))
        out = subprocess.run(["git", "-C", tree.repo, "cat-file", "--batch"], input="\n".join(blobs).encode(),
                             capture_output=True).stdout
        start = 0
        for blob in blobs:
            line = out.index(b"\n", start)
            start = line + 2 + int(out[start:line].split()[2])
            try:
                NAMES[blob] = equiv_class.file_names(out[line + 1:start - 1].decode("utf-8"))
            except UnicodeDecodeError:
                NAMES[blob] = equiv_class.FileNames(tainted=True)
        names.update({path: NAMES[blob] for path, blob in todo.items()})
        # What an `include!` reads is code wherever it lies and whatever it is called.
        wanted = {os.path.normpath(os.path.join(os.path.dirname(path), file))
                  for path in todo for file in names[path].included}
        if not wanted <= readable.keys():
            return lambda path: False
        todo = {path: readable[path] for path in wanted - names.keys()}
    modules = {}
    for path in sources:
        parts = path.split("/")
        for n in range(len(parts)):  # spare nearest_manifest a git call per directory
            manifest = "/".join([*parts[:n], "Cargo.toml"])
            if manifest not in manifests:
                tree.cache[manifest] = None
        root = next(("/".join(parts[:n]) for n in range(len(parts) - 1, -1, -1)
                     if "/".join([*parts[:n], "Cargo.toml"]) in manifests), None)
        under = path[len(root) + 1 if root else 0:]
        if root is not None and under.startswith("src/") and not under.startswith("src/bin/"):
            modules[path] = tuple(module_of(tree, path).split("::"))

    def proved(path):
        manifest = tomllib.loads(tree.text(nearest_manifest(tree, path) or "") or "")
        targets = [manifest.get("lib", {}), *(t for kind in ("bin", "test", "example", "bench")
                                              for t in manifest.get(kind, []))]
        # Another crate root under src would give its files other parents.
        return "tokio" in manifest.get("dependencies", {}) and \
            all(re.fullmatch(r"src/(?:lib|main)\.rs|src/bin/.*|(?!src/|\.).*", t.get("path", "")) for t in targets) and \
            equiv_class.tokio_is_dependency(path, modules, names)
    return proved


def classify(repo, files, base: Tree, head: Tree) -> "equiv_class.Verdict":
    """The allow-list class (equiv_class.py) of the Rust files, and C for any manifest or other file."""
    rust = [p for _, p in files if p.endswith(".rs")]
    modules = {(side, p): tuple(module_of(tree, p).split("::")) for side, tree in (("-", base), ("+", head))
               for p in rust}
    crates = known_crates(base, rust) | known_crates(head, rust)
    proofs = {}

    def tokio(side, path):
        if side not in proofs:
            proofs[side] = tokio_dependency(base if side == "-" else head)
        return proofs[side](path)
    verdict = equiv_class.classify({p: base.text(p) for p in rust}, {p: head.text(p) for p in rust}, modules, crates,
                                   {p for p in rust if not declares_test_support(base, p)
                                    and not declares_test_support(head, p)}, tokio)
    for status, path in files:
        if path.endswith(".rs") or matches(path, GENERATED):
            continue
        kind = "manifest" if matches(path, MANIFESTS) else "non-Rust file"
        verdict.c(path, 0, f"{kind} changed ({status})")
        verdict.klass = "C"
    return verdict


def test_names(tree: Tree, path: str) -> list:
    lines, names = tree.lines(path), []
    for i, line in enumerate(lines):
        if TEST_ATTR.match(line):
            for follow in lines[i + 1 : i + 16]:
                found = FN_NAME.match(follow)
                if found:
                    names.append(found.group(1))
                    break
    return names


def check_tests(files, base: Tree, head: Tree):
    before, after = collections.defaultdict(list), collections.defaultdict(list)
    for status, path in files:
        if not path.endswith(".rs"):
            continue
        if status != "A":
            for name in test_names(base, path):
                before[name].append(path)
        if status != "D":
            for name in test_names(head, path):
                after[name].append(path)
    removed = sorted(n for n in before if len(after.get(n, [])) < len(before[n]))
    added = sorted(n for n in after if len(before.get(n, [])) < len(after[n]))
    moved = sorted(
        (n, ",".join(sorted(before[n])), ",".join(sorted(after[n])))
        for n in before
        if n in after and sorted(before[n]) != sorted(after[n])
    )
    count = (sum(map(len, before.values())), sum(map(len, after.values())))
    return removed, added, moved, count


def nearest_manifest(tree: Tree, path: str):
    parts = path.split("/")[:-1]
    while True:
        candidate = "/".join(parts + ["Cargo.toml"])
        if tree.text(candidate) is not None:
            return candidate
        if not parts:
            return None
        parts.pop()


def manifest_table(text: str, table: str) -> dict:
    if tomllib is not None:
        return tomllib.loads(text).get(table, {})
    section = re.search(rf"^\[{table}\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    keys = re.findall(r'^\s*"?([\w-]+)"?\s*=', section.group(1), re.M) if section else []
    return dict.fromkeys(keys, "")


def check_features(dest_files, head: Tree):
    missing = []
    for path in sorted(dest_files):
        manifest = nearest_manifest(head, path)
        declared = manifest_table(head.text(manifest), "features") if manifest else {}
        for feature in sorted(set(FEATURE.findall(head.text(path) or ""))):
            if feature not in declared:
                missing.append((path, feature, manifest or "(no Cargo.toml)"))
    return missing


def crate_name(tree: Tree, path: str) -> str:
    manifest = nearest_manifest(tree, path)
    package = manifest_table(tree.text(manifest), "package") if manifest else {}
    return str(package.get("name", "crate")).replace("-", "_")


def module_of(tree: Tree, path: str) -> str:
    manifest = nearest_manifest(tree, path) or "Cargo.toml"
    root = os.path.dirname(manifest)
    rel = os.path.relpath(path, os.path.join(root, "src") if root else "src")
    parts = rel[:-3].split(os.sep)
    if parts[-1] == "mod" or (len(parts) == 1 and parts[0] in ("lib", "main")):
        parts = parts[:-1]
    return "::".join([crate_name(tree, path), *parts])


def in_string(text: str, index: int) -> bool:
    return text[:index].count('"') % 2 == 1


def check_log_targets(repo, head_sha, entries, base: Tree, head: Tree, touched):
    moved = [e for e in entries if e is not None and e.moved]
    sources = sorted({module_of(base, e.path) for e in moved if e.side == "-"})
    dests = sorted({module_of(head, e.path) for e in moved if e.side == "+"})
    logs = sum(1 for e in moved if e.side == "+" and LOG_CALL.search(e.text))
    refs = []
    for source in sources:
        if all(dest == source for dest in dests):
            continue
        grep = git(repo, "grep", "-n", "-I", "-F", source, head_sha, check=False)
        for row in grep.splitlines():
            _, path, lineno, text = row.split(":", 3)
            for found in re.finditer(re.escape(source) + r"(?![A-Za-z0-9_])", text):
                if path.endswith(".rs") and not in_string(text, found.start()):
                    continue
                exact = text[found.end() : found.end() + 1] == '"'
                broken = any(not (dest + "::").startswith(source + "::") for dest in dests)
                risky = broken or exact
                refs.append((path, lineno, source, "risky" if risky else "covered", path in touched))
    # Touching the filter file proves nothing: a reference left on the old module is checked as is (P2-3).
    failing = [r for r in refs if r[3] == "risky"] if logs else []
    return sources, dests, logs, refs, failing


def check_macros(entries):
    """Path-sensitive macro lines moved in; each must be matched by the same line moved out of the same file
    (a swap between two files no longer passes on the file set alone, KR-C1 review P2-2)."""
    moved = [e for e in entries if e is not None and e.moved]
    origin = collections.Counter((e.path, e.text.strip()) for e in moved if e.side == "-")
    hits = [e for e in moved if e.side == "+" and PATH_MACRO.search(e.text)]
    failing = []
    for e in hits:
        key = (e.path, e.text.strip())
        if origin[key]:
            origin[key] -= 1
        else:
            failing.append(e)
    return failing, hits


def close_of(text: str, start: int):
    """Index of the bracket closing text[start] (one of `([{`); strings are skipped."""
    pairs, stack, i = {"(": ")", "[": "]", "{": "}"}, [], start
    while i < len(text):
        lit = re.match(r'b?r(#*)"[\s\S]*?"\1|b?"(?:\\.|[^"\\])*"', text[i:]) if text[i] in 'br"' else None
        if lit and lit.end():
            i += lit.end()
            continue
        if text[i] in pairs:
            stack.append(pairs[text[i]])
        elif stack and text[i] == stack[-1]:
            stack.pop()
            if not stack:
                return i
        i += 1
    return None


def platform_lines(text: str) -> set:
    """1-based lines inside a platform cfg (`#[cfg(..)]`, `#[cfg_attr(..)]`, `cfg!(..)` naming unix, windows,
    target_os or target_family), including the whole item an attribute gates (KR-C1 review P2-4)."""
    out, line_at = set(), lambda pos: text.count("\n", 0, pos) + 1
    for m in re.finditer(r"#(!?)\[\s*cfg(?:_attr)?\s*\(|\bcfg!\s*\(", text):
        end = close_of(text, m.end() - 1)
        if end is None or not PLATFORM_WORD.search(text[m.end():end]):
            continue
        if m.group(1) == "!":
            return set(range(1, line_at(len(text)) + 1))
        last = end
        if m.group(0).startswith("#"):
            j = (close_of(text, m.start() + 1) or end) + 1
            while True:
                j += len(text[j:]) - len(text[j:].lstrip())
                if not text.startswith("#[", j):
                    break
                j = (close_of(text, j + 1) or j) + 1
            depth, last = 0, len(text) - 1
            for k in range(j, len(text)):
                if text[k] in "([":
                    depth += 1
                elif text[k] in ")]":
                    depth -= 1
                elif depth == 0 and text[k] in ";{":
                    last = k if text[k] == ";" else (close_of(text, k) or k)
                    break
        out.update(range(line_at(m.start()), line_at(last) + 1))
    return out


def windows_needed(lines: list, base: Tree, head: Tree) -> bool:
    cache = {}
    for e in lines:
        if not e.path.endswith(".rs"):
            continue
        if PLATFORM_CFG.search(e.text):
            return True
        key = (e.side, e.path)
        if key not in cache:
            cache[key] = platform_lines((base if e.side == "-" else head).text(e.path) or "")
        if e.lineno in cache[key]:
            return True
    return False


def run_cargo(repo, head_sha, log_dir, targets):
    results = []
    actual = git(repo, "rev-parse", "HEAD").strip()
    dirty = git(repo, "status", "--porcelain", "--untracked-files=no").strip()
    if actual != head_sha or dirty:
        return [("host", None, f"worktree is not a clean checkout of {head_sha[:10]} (HEAD {actual[:10]})", 0)]
    os.makedirs(log_dir, exist_ok=True)
    for target in targets:
        cmd, env, name = ["cargo", "check", "--workspace", "--all-targets"], dict(os.environ), "host"
        if target:
            # Same command and cache as the prepush Windows cross check; bindgen needs the mingw headers.
            cmd, name = ["cargo", "check", "--lib", "--tests", "--target", target], target
            env.setdefault("CARGO_TARGET_DIR", env.get("EQUIV_WIN_TARGET_DIR", os.path.join(repo, "target-win")))
            if os.path.isdir(MINGW_INCLUDE):
                env.setdefault("BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu", f"-I{MINGW_INCLUDE}")
        log = os.path.join(log_dir, f"cargo-check-{name}.log")
        with open(log, "w") as handle:
            rc = subprocess.run(cmd, cwd=repo, env=env, stdout=handle, stderr=subprocess.STDOUT).returncode
        with open(log, errors="replace") as handle:
            warnings = sum(1 for line in handle if line.startswith("warning"))
        results.append((name, rc, log, warnings))
    return results


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--repo", default=".")
    parser.add_argument("--skip-cargo", action="store_true")
    parser.add_argument("--windows", choices=("auto", "always", "never"), default="auto")
    parser.add_argument("--require", choices=("move", "vis", "cfg"))
    parser.add_argument("--exclude", action="append", default=[])
    parser.add_argument("--allow-added-tests", action="store_true")
    parser.add_argument("--log-dir")
    args = parser.parse_args(argv)
    repo = os.path.abspath(args.repo)
    try:
        base_sha = git(repo, "rev-parse", "--verify", f"{args.base}^{{commit}}").strip()
        head_sha = git(repo, "rev-parse", "--verify", f"{args.head}^{{commit}}").strip()
        files = changed_files(repo, base_sha, head_sha, args.exclude)
        base, head = Tree(repo, base_sha), Tree(repo, head_sha)
        entries = diff_lines(repo, base_sha, head_sha, [p for _, p in files])
    except GitError as err:
        print(f"EQUIV_FAIL git ({err})")
        return 2
    lines = [e for e in entries if e is not None]
    verdict = classify(repo, files, base, head)
    klass = verdict.klass
    removed, added, moved_tests, test_count = check_tests(files, base, head)
    dest_files = {e.path for e in lines if e.moved and e.side == "+" and e.path.endswith(".rs")}
    dest_files |= {p for s, p in files if s == "A" and p.endswith(".rs")}
    missing = check_features(dest_files, head)
    touched = {p for _, p in files}
    sources, dests, logs, refs, risky_refs = check_log_targets(repo, head_sha, entries, base, head, touched)
    macro_fail, macro_hits = check_macros(entries)

    windows = args.windows == "always" or (args.windows == "auto" and windows_needed(lines, base, head))
    rows, failed = [], []
    if args.skip_cargo:
        rows.append(("a cargo", "NOT_RUN", f"--skip-cargo (windows target {'needed' if windows else 'not needed'})"))
        failed.append("a")
    else:
        log_dir = args.log_dir or os.path.join(repo, "target", "equiv_check")
        results = run_cargo(repo, head_sha, log_dir, [None] + ([WINDOWS_TARGET] if windows else []))
        ok = all(rc == 0 for _, rc, _, _ in results)
        detail = "; ".join(
            f"{name} rc={rc} warning_lines={warn} log={log}" if rc is not None else log
            for name, rc, log, warn in results
        )
        rows.append(("a cargo", "PASS" if ok else "FAIL", detail))
        if not ok:
            failed.append("a")
    class_ok = args.require is None or klass == args.require
    rows.append(("b class", klass if class_ok else f"FAIL ({klass}, required {args.require})",
                 f"units moved={verdict.moved} inplace={verdict.inplace} vis={verdict.vis} cfg={verdict.cfg} "
                 f"paths={verdict.paths} "
                 f"uses={verdict.uses} moddecl={verdict.moddecls} | C={len(verdict.reasons)}"))
    if not class_ok:
        failed.append("b")
    tests_ok = not removed and (args.allow_added_tests or not added)
    rows.append(("c tests", "PASS" if tests_ok else "FAIL",
                 f"changed-file tests base={test_count[0]} head={test_count[1]} moved={len(moved_tests)}"
                 f" removed={removed or 0} added={added or 0}"))
    if not tests_ok:
        failed.append("c")
    rows.append(("d features", "FAIL" if missing else "PASS",
                 f"files={len(dest_files)} missing={[(p, f) for p, f, _ in missing] or 0}"))
    if missing:
        failed.append("d")
    rows.append(("e logtarget", "FAIL" if risky_refs else "PASS",
                 f"from={sources or '-'} to={dests or '-'} moved_log_calls={logs} refs={len(refs)} risky={len(risky_refs)}"))
    if risky_refs:
        failed.append("e")
    rows.append(("f macros", "FAIL" if macro_fail else "PASS",
                 f"in_moved_lines={len(macro_hits)} cross_file={len(macro_fail)}"))
    if macro_fail:
        failed.append("f")

    print(f"EQUIV_FAIL {','.join(failed)}" if failed else f"EQUIV_OK class={klass}")
    print(f"base={base_sha} head={head_sha} files={len(files)}")
    print("| check | result | detail |\n|---|---|---|")
    for check, result, detail in rows:
        print(f"| {check} | {result} | {detail} |")
    if verdict.reasons:
        print("\n## b. why not move/vis (file:line, reason)")
        for path, lineno, why in verdict.reasons:
            print(f"C       {path}:{lineno} {why}")
    for title, items in (
        ("c. moved tests (name, from, to)", moved_tests),
        ("d. missing features (file, feature, manifest)", missing),
        ("e. log target references (file, line, target, status, touched)", refs),
        ("f. path-sensitive macros in moved lines", [(e.path, e.lineno, e.text.strip()) for e in macro_hits]),
    ):
        if items:
            print(f"\n## {title}")
            for item in items:
                print("  " + " | ".join(map(str, item)))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
