"""Keep new Rust test files from splitting an existing directory's tests."""

from pathlib import PurePosixPath
import subprocess


def is_rust_source(path):
    return (path.endswith(".rs") and path.startswith(("src/", "tests/", "crates/", "examples/", "benches/"))
            and "/fixtures/" not in path)


def _git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True, encoding="utf-8").stdout


def _existing_tests(base, candidates, has_test_module):
    for path in candidates:
        if path.name == "tests.rs" or path.name.endswith(("_tests.rs", "_test.rs")):
            return path
    if not candidates:
        return None

    requests = "".join(f"{base}:{path}\0" for path in candidates).encode("utf-8")
    batch = subprocess.run(["git", "cat-file", "--batch", "-z"], input=requests,
                           check=True, capture_output=True).stdout
    offset = 0
    for path in candidates:
        header_end = batch.index(b"\n", offset)
        header = batch[offset:header_end].split()
        if len(header) != 3 or header[1] != b"blob":
            raise RuntimeError(f"git cat-file {base}:{path} did not return a blob")
        start = header_end + 1
        end = start + int(header[2])
        source = batch[start:end].decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")
        if has_test_module(source):
            return path
        offset = end + 1
    return None


def audit_test_files(base, has_test_module):
    if base is None:
        return []
    added = _git("diff", "--name-only", "--no-ext-diff", "--find-renames", "--diff-filter=A", "-z", base, "--", "*.rs")
    untracked = _git("ls-files", "--others", "--exclude-standard", "-z", "--", "*.rs")
    files = sorted({PurePosixPath(path) for path in (added + untracked).split("\0")
                    if path.endswith("_tests.rs") and is_rust_source(path)})
    if not files:
        return []
    scopes = {spec for path in files for spec in (f"{path.parent}/", f"{path.parent}/tests/",
                                                   str(path.parent.with_name(f"{path.parent.name}.rs")))}
    siblings = {}
    for entry in _git("--literal-pathspecs", "ls-tree", "-z", base, "--", *sorted(scopes)).split("\0"):
        meta, _, name = entry.partition("\t")
        if meta.split(" ")[1:2] == ["blob"] and is_rust_source(name):
            path = PurePosixPath(name)
            siblings.setdefault(path.parent, []).append(path)

    existing = {}
    findings = []
    for path in files:
        directory = path.parent
        if directory not in existing:
            candidates = siblings.get(directory, []) + siblings.get(directory / "tests", [])
            if directory.name:
                owner = directory.with_name(f"{directory.name}.rs")
                if owner in siblings.get(owner.parent, []):
                    candidates.append(owner)
            existing[directory] = _existing_tests(base, candidates, has_test_module)
        if existing[directory]:
            findings.append(f"{path}: add cases to existing tests in {existing[directory]} "
                            "(docs/agent-maintenance/test-policy.md rule 14)")
    return findings
