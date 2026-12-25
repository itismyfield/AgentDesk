from __future__ import annotations

import ast
import hashlib
import json
import os
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

from scripts.ci.merge_candidate import pr_comparison_base

RUFF = "scripts/ci/ruff-baseline.json"
HOOKS = "dashboard/eslint-baseline.json"
INITIAL = {
    RUFF: "7ba1e2d03962735546946c8b947b64112d383c417caf5962f5478720af8e2f10",
    HOOKS: "33e9bc78b635fa6d701abe86e6476c2252a565251a1423140baec6c30ec8d590",
}
TYPED = (
    "scripts/ci/script_check_registry.py",
    "scripts/ci/script_check_inputs.py",
    "tests/test_ci_script_checks_registry.py",
    "scripts/ci/python_source_quality.py",
)
TEMPLATE = "tests/fixtures/herdr_t14_fake_provider.py"


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], text=True).rstrip("\n")


def comparison_base() -> str:
    event = os.environ.get("GFP_EVENT_NAME")
    if not event:
        if os.environ.get("GITHUB_ACTIONS"):
            raise ValueError("missing candidate evidence")
        return git("rev-parse", "--verify", "origin/main")
    candidate = git("rev-parse", "HEAD")
    if os.environ.get("GFP_CANDIDATE_SHA") != candidate:
        raise ValueError("wrong checkout for candidate")
    if event == "pull_request":
        base, head = os.environ["GFP_BASE_SHA"], os.environ["GFP_HEAD_SHA"]
        if not re.fullmatch("[0-9a-f]{40}", base):
            raise ValueError("invalid PR base")
        parents = git("rev-list", "--parents", "-n1", candidate).split()
        return pr_comparison_base(candidate, base, head, parents, git)
    if event not in {"push", "workflow_dispatch"}:
        raise ValueError(f"unsupported candidate event: {event}")
    return git("rev-parse", "--verify", "HEAD^1")


def baseline(raw: bytes) -> Counter[str]:
    rows = json.loads(raw)
    if not isinstance(rows, list) or not all(
        isinstance(row, str) and re.fullmatch(r"[^:\n]+:[^:\n]+:[0-9a-f]{64}", row) for row in rows
    ):
        raise ValueError("malformed source quality baseline")
    return Counter(rows)


def approved(base: str) -> Counter[str]:
    paths = git("ls-tree", "--name-only", base, "--", *INITIAL).splitlines()
    current = {path: Path(path).read_bytes() for path in INITIAL}
    for path, raw in current.items():
        rows = baseline(raw)
        if paths:
            previous = baseline(subprocess.check_output(["git", "show", f"{base}:{path}"]))
            if rows - previous:
                raise ValueError(f"{path} added diagnostics: {rows - previous}")
        elif hashlib.sha256(raw).hexdigest() != INITIAL[path]:
            raise ValueError(f"{path} differs from initial base diagnostics")
    return baseline(current[RUFF])


def diagnostics(files: list[str]) -> list[tuple[str, str]]:
    options = []
    if files == [TEMPLATE]:
        options = ["--config", 'builtins=["__ROOT__", "__CASE__", "__PROVIDER__"]']
    result = subprocess.run([
        sys.executable, "-m", "ruff", "check", "--config", "scripts/ci/ruff.toml",
        "--ignore-noqa", "--no-cache", "--output-format=json", *options, "--", *files,
    ], stdout=subprocess.PIPE)
    rows = json.loads(result.stdout)
    if not isinstance(rows, list) or result.returncode != int(bool(rows)):
        raise ValueError("invalid Ruff report or exit status")
    found = []
    for row in rows:
        path = Path(row["filename"]).relative_to(Path.cwd())
        line, code, message = row["location"]["row"], row["code"], row["message"]
        if (path.as_posix() not in files or type(line) is not int or line < 1
                or not isinstance(message, str) or not message or code != "F401"):
            raise ValueError(f"{path}:{line}: {code} {message}")
        text = path.read_text(encoding="utf-8")
        scope = ".".join(node.name for node in ast.walk(ast.parse(text))
                         if isinstance(node, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef))
                         and node.lineno <= line <= (node.end_lineno or node.lineno))
        source = text.split("\n")[line - 1].strip()
        key = hashlib.sha256(f"{scope}\n{message}\n{source}".encode()).hexdigest()
        found.append((f"{path.as_posix()}:{code}:{key}", f"{path}:{line}: {code} {message}"))
    return found


def scan(files: list[str]) -> list[tuple[str, str]]:
    regular = [path for path in files if path != TEMPLATE]
    if not regular:
        raise ValueError("no tracked Python sources")
    for path in files:
        compile(Path(path).read_bytes(), path, "exec")
    found = diagnostics(regular)
    if TEMPLATE in files:
        found.extend(diagnostics([TEMPLATE]))
    return found


def check_types() -> None:
    if not TYPED:
        raise ValueError("empty mypy scope")
    output = subprocess.check_output([
        sys.executable, "-m", "mypy", "--config-file", "scripts/ci/mypy.ini",
        "--no-incremental", "--cache-dir", os.devnull, *TYPED,
    ], text=True)
    if output.strip() != f"Success: no issues found in {len(TYPED)} source files":
        raise ValueError(f"unexpected mypy report: {output}")
    print(output.strip())


def main() -> None:
    allowed = approved(comparison_base())
    files = git("ls-files", "-z", "--", "scripts/*.py", "tests/*.py").split("\0")[:-1]
    found = scan(files)
    errors = []
    for key, reason in found:
        if allowed[key] > 0:
            allowed[key] -= 1
        else:
            errors.append(reason)
    if +allowed:
        errors.append(f"remove stale entries from {RUFF}: {+allowed}")
    if errors:
        raise ValueError("\n".join(errors))
    print(f"Ruff: {len(files)} files, {len(found)} existing diagnostics")
    check_types()


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(error.output or str(error))
    except (OSError, ValueError, SyntaxError) as error:
        sys.exit(str(error))
