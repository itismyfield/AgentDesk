#!/usr/bin/env python3
"""Check selected docs/statecharts TLA+ configs with plain TLC against per-model expectations.

Each config is run until no rule breaks: a broken rule is recorded, dropped from
the config and the model is run again. TLC stops at the first violation and
`-continue` still stops at a deadlock, so this is the only way to get the full
set. Any TLC end that is not a named rule breaking or a clean finish fails.
"""

from __future__ import annotations

import argparse
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass, field
from collections import Counter
from collections.abc import Iterable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ROOT = REPO_ROOT / "docs/statecharts"
FAIRNESS_HELPER = Path(__file__).with_name("StatechartFairness.java")
DEADLOCK = "NoDeadlock"
STATECHARTS_PATH = Path("docs/statecharts")
EXPECTED_DIR = Path("expected")
EXPECTED_REPO_PATH = STATECHARTS_PATH / EXPECTED_DIR
CHECKER_PATHS = {
    "scripts/ci/statecharts_tlc.py", "scripts/ci/StatechartFairness.java",
    ".github/workflows/statecharts-tlc.yml",
}
CONFIG_TIMEOUTS = {
    "campaign-execution/CampaignVerificationClaimKept.cfg": (
        600.0, "Full claim state space: nine invariants and five liveness properties require "
        "eight TLC runs plus fairness validation; keep every rule and state."),
}

TLC_THREAD_BUDGET = 9
JVM_THREAD_CAPS = (
    ("TLC_ACTIVE_PROCESSOR_COUNT", "-XX:ActiveProcessorCount", 1, 1),
    ("TLC_JIT_THREADS", "-XX:CICompilerCount", 2, 2),
)


# tlc2.output.EC message codes and tlc2.TLC exit codes (tla2tools 1.7.4).
MSG_INVARIANT_INITIAL = 2107
MSG_INVARIANT_BEHAVIOR = 2110
MSG_DEADLOCK = 2114
MSG_TEMPORAL_VIOLATION = 2116
MSG_TEMPORAL_CHECK = 2192
MSG_TEMPORAL_DONE = 2267
MSG_SUCCESS = 2193
EXIT_OK, EXIT_DEADLOCK, EXIT_SAFETY, EXIT_LIVENESS = 0, 11, 12, 13

CFG_KEYWORDS = {
    "CONSTANT", "CONSTANTS", "CONSTRAINT", "CONSTRAINTS", "ACTION_CONSTRAINT",
    "ACTION_CONSTRAINTS", "INVARIANT", "INVARIANTS", "INIT", "NEXT", "VIEW",
    "SYMMETRY", "SPECIFICATION", "PROPERTY", "PROPERTIES", "TYPE",
    "TYPE_CONSTRAINT", "CHECK_DEADLOCK", "POSTCONDITION", "ALIAS",
}
CFG_TOKEN = re.compile(
    r'(?P<comment>\\\*[^\n]*)|(?P<block>\(\*)|(?P<string>"(?:[^"\\\n]|\\[^\n])*")|(?P<quote>")'
    r"|(?P<word>[A-Za-z_][A-Za-z0-9_]*)|(?P<other>\S)"
)
# Characters refused outside comments: TLC 1.7.4 reads the rest of the file as the end at `;`, `?`,
# a backtick, control characters and non-ASCII, so only printable ASCII without those is accepted.
UNREADABLE = re.compile(r"[^\t\n\x20-\x3a\x3c-\x3e\x40-\x5f\x61-\x7e]")
# Inside a block comment TLC sees neither strings nor line comments, only these marks.
BLOCK_MARK = re.compile(r"\(\*|\*\)")
TOOL_MESSAGE = re.compile(r"@!@!@STARTMSG (\d+):\d+ @!@!@\n(.*?)@!@!@ENDMSG \1 @!@!@", re.S)
VIOLATED = re.compile(r"Invariant (\w+) is violated")


class CheckError(Exception):
    """A config or a TLC run that cannot give a trustworthy rule set."""


@dataclass
class Config:
    text: str
    invariants: list[str]
    properties: list[str]
    check_deadlock: bool
    cut: list[tuple[int, int]]

    def rules(self) -> list[str]:
        return self.invariants + self.properties + ([DEADLOCK] if self.check_deadlock else [])

    def render(self, invariants: list[str], check_deadlock: bool, properties: list[str] | None = None) -> str:
        """The config with only the given rules checked."""
        parts, start = [], 0
        for begin, end in self.cut:
            parts.append(self.text[start:begin])
            start = end
        parts.append(self.text[start:])
        body = "".join(parts).rstrip() + "\n"
        if invariants:
            body += f"INVARIANT {' '.join(invariants)}\n"
        if properties:
            body += f"PROPERTY {' '.join(properties)}\n"
        return body + f"CHECK_DEADLOCK {'TRUE' if check_deadlock else 'FALSE'}\n"


def cfg_tokens(text: str) -> list[re.Match[str]]:
    """Tokens outside comments, refusing what TLC would read past without a word.

    TLC nests block comments, and both an unclosed comment and an unclosed string
    silently swallow the rest of the file, so rewriting such a config could drop
    every rule it checks. A character TLC cannot lex and any backslash in a string
    are refused too: TLC reads the rest of the file as the end at them.
    """
    tokens, pos = [], 0
    while match := CFG_TOKEN.search(text, pos):
        comment = match.group("comment") or match.group("block")
        if bad := UNREADABLE.search(text, pos, match.start() if comment else match.end()):
            raise CheckError(f"character {bad.group()!r} outside a comment is not supported")
        pos = match.end()
        if match.group("quote"):
            raise CheckError("string not closed on its line")
        if "\\" in (match.group("string") or ""):
            raise CheckError("escaped string literals are not supported")
        if match.group("block"):
            mark = BLOCK_MARK.search(text, pos)
            if not mark:
                raise CheckError("block comment not closed")
            if mark.group() == "(*":
                raise CheckError("nested block comments are not supported")
            pos = mark.end()
        elif not match.group("comment"):
            tokens.append(match)
    if bad := UNREADABLE.search(text, pos):
        raise CheckError(f"character {bad.group()!r} outside a comment is not supported")
    return tokens


def parse_config(text: str) -> Config:
    tokens = cfg_tokens(text)
    invariants: list[str] = []
    properties: list[str] = []
    specifications: list[list[str]] = []
    init_next, symmetry = False, False
    check_deadlock, seen_check_deadlock = True, False
    cut: list[tuple[int, int]] = []
    i = 0
    while i < len(tokens):
        word = tokens[i].group("word")
        if word not in CFG_KEYWORDS:
            i += 1
            continue
        j = i + 1
        while j < len(tokens) and tokens[j].group("word") not in CFG_KEYWORDS:
            j += 1
        args = tokens[i + 1:j]
        end = tokens[j].start() if j < len(tokens) else len(text)
        if word in ("INVARIANT", "INVARIANTS", "PROPERTY", "PROPERTIES"):
            if not args or any(not t.group("word") for t in args):
                raise CheckError(f"{word} must list rule names")
            names = invariants if word in ("INVARIANT", "INVARIANTS") else properties
            names += [t.group("word") for t in args]
            cut.append((tokens[i].start(), end))
        elif word == "SPECIFICATION":
            specifications.append([t.group("word") or "" for t in args])
        elif word in ("INIT", "NEXT"):
            init_next = True
        elif word == "SYMMETRY":
            symmetry = True
        elif word == "CHECK_DEADLOCK":
            if seen_check_deadlock:
                raise CheckError("CHECK_DEADLOCK appears twice; TLC refuses that config")
            seen_check_deadlock = True
            values = [t.group(0) for t in args]
            if values not in (["TRUE"], ["FALSE"]):
                raise CheckError(f"CHECK_DEADLOCK must be TRUE or FALSE, got {values}")
            check_deadlock = values == ["TRUE"]
            cut.append((tokens[i].start(), end))
        i = j
    rules = invariants + properties
    if len(set(rules)) != len(rules) or DEADLOCK in rules:
        raise CheckError(f"rule names must be unique and not {DEADLOCK}: {rules}")
    if properties and (len(specifications) != 1 or len(specifications[0]) != 1
                       or not specifications[0][0] or init_next):
        raise CheckError("liveness PROPERTY requires SPECIFICATION with fairness, without INIT/NEXT")
    if properties and symmetry:
        raise CheckError("SYMMETRY cannot be used with liveness PROPERTY")
    return Config(text, invariants, properties, check_deadlock, cut)


def classify(status: int, output: str, invariants: list[str], check_deadlock: bool,
             property_name: str | None = None) -> str | None:
    """None when every checked rule holds, the broken rule's name, or CheckError."""
    messages = [(int(code), body) for code, body in TOOL_MESSAGE.findall(output)]
    violated = [name for code, body in messages if code in (MSG_INVARIANT_INITIAL, MSG_INVARIANT_BEHAVIOR)
                for name in VIOLATED.findall(body)]
    deadlocks = sum(code == MSG_DEADLOCK for code, _ in messages)
    temporal = sum(code == MSG_TEMPORAL_VIOLATION for code, _ in messages)
    temporal_check = any(code == MSG_TEMPORAL_CHECK for code, _ in messages)
    temporal_done = any(code == MSG_TEMPORAL_DONE for code, _ in messages)
    success = any(code == MSG_SUCCESS for code, _ in messages)
    if (status == EXIT_OK and success and not violated and not deadlocks and not temporal
            and (property_name is None or (temporal_check and temporal_done))):
        return None
    if (status == EXIT_LIVENESS and property_name is not None and temporal_check
            and temporal == 1 and not success and not violated and not deadlocks):
        return property_name
    if (status == EXIT_SAFETY and not success and not deadlocks and not temporal
            and len(violated) == 1 and violated[0] in invariants):
        return violated[0]
    if status == EXIT_DEADLOCK and not success and not violated and not temporal and deadlocks == 1 and check_deadlock:
        return DEADLOCK
    tail = "\n".join(output.strip().splitlines()[-25:])
    raise CheckError(f"TLC ended without a clean finish or one named rule breaking (exit {status}):\n{tail}")


@dataclass
class Result:
    cfg: str
    expected: set[str]
    broken: set[str] = field(default_factory=set)
    rules: list[str] = field(default_factory=list)
    runs: int = 0
    seconds: float = 0.0
    error: str | None = None

    def problems(self) -> list[str]:
        if self.error:
            return [f"{self.cfg}: {self.error}"]
        unknown = self.expected - set(self.rules)
        if unknown:
            return [f"{self.cfg}: expectations name rules the config does not check: {', '.join(sorted(unknown))}"]
        out = [f"{self.cfg}: {rule}: newly broken (not in expectations)" for rule in sorted(self.broken - self.expected)]
        out += [f"{self.cfg}: {rule}: now holds but expectations still list it (remove it)"
                for rule in sorted(self.expected - self.broken)]
        return out


def run_java(java: str, jar: Path, workdir: Path, cfg_name: str, arguments: list[str],
             deadline: float) -> tuple[int, str]:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise CheckError("timed out")
    jtmp = workdir / f"{cfg_name}.tmp"
    jtmp.mkdir()
    cmd = [java, *JVM_THREAD_FLAGS, f"-Djava.io.tmpdir={jtmp}", "-cp", str(jar), *arguments]
    proc = subprocess.Popen(cmd, cwd=workdir, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, start_new_session=True)
    try:
        output, _ = proc.communicate(timeout=remaining)
    except subprocess.TimeoutExpired:
        os.killpg(proc.pid, signal.SIGKILL)
        proc.communicate()
        raise CheckError("timed out") from None
    return proc.returncode, output


def jvm_thread_policy(environ: dict[str, str]) -> tuple[list[str], int]:
    flags, slots = ["-XX:+UseSerialGC"], 0
    for name, flag, default, minimum in JVM_THREAD_CAPS:
        text = environ.get(name, "").strip() or str(default)
        try:
            value = int(text)
        except ValueError:
            value = 0
        if not re.fullmatch(r"[0-9]+", text) or value < minimum:
            raise CheckError(f"{name} must be an integer >= {minimum}, got {text!r}")
        flags.append(f"{flag}={value}")
        slots += value
    if slots > TLC_THREAD_BUDGET:
        raise CheckError(f"TLC_ACTIVE_PROCESSOR_COUNT + TLC_JIT_THREADS must be at most {TLC_THREAD_BUDGET}, got {slots}")
    return flags, TLC_THREAD_BUDGET // slots


JVM_THREAD_FLAGS = jvm_thread_policy({})[0]


def run_tlc(java: str, jar: Path, workdir: Path, module: str, cfg_name: str, deadline: float) -> tuple[int, str]:
    arguments = ["tlc2.TLC", "-tool", "-workers", "1", "-fp", "0",
                 "-metadir", str(workdir / f"{cfg_name}.meta"), "-config", cfg_name, f"{module}.tla"]
    return run_java(java, jar, workdir, cfg_name, arguments, deadline)


def check_fairness(java: str, jar: Path, workdir: Path, module: str, cfg_name: str, deadline: float) -> None:
    status, output = run_java(java, jar, workdir, cfg_name, [str(FAIRNESS_HELPER), module, cfg_name], deadline)
    checked = re.findall(r"^STATECHART_FAIRNESS_OK assumptions=([1-9][0-9]*) properties=([1-9][0-9]*)$",
                         output, re.M)
    if status != EXIT_OK or len(checked) != 1:
        tail = "\n".join(output.strip().splitlines()[-25:])
        raise CheckError(f"fairness precheck failed (exit {status}):\n{tail}")


def check_cfg(root: Path, cfg: str, module: str, expected: set[str], java: str, jar: Path,
              timeout: float) -> Result:
    result = Result(cfg, expected)
    started = time.monotonic()
    deadline = started + timeout
    path = root / cfg
    try:
        config = parse_config(path.read_text(encoding="utf-8"))
        result.rules = config.rules()
        if not (path.parent / f"{module}.tla").is_file():
            raise CheckError(f"module {module}.tla not found next to the config")
        with tempfile.TemporaryDirectory(prefix="statecharts-tlc-") as tmp:
            workdir = Path(tmp)
            for spec in path.parent.glob("*.tla"):
                shutil.copy(spec, workdir)
            if config.properties:
                name = "fairness.cfg"
                (workdir / name).write_text(config.render([], False, config.properties), encoding="utf-8")
                check_fairness(java, jar, workdir, module, name, deadline)

            def check_rules(invariants: list[str], check_deadlock: bool, property_name: str | None = None) -> str | None:
                result.runs += 1
                name = f"run{result.runs}.cfg"
                properties = [property_name] if property_name is not None else []
                (workdir / name).write_text(config.render(invariants, check_deadlock, properties), encoding="utf-8")
                status, output = run_tlc(java, jar, workdir, module, name, deadline)
                return classify(status, output, invariants, check_deadlock, property_name)

            invariants, check_deadlock = list(config.invariants), config.check_deadlock
            while True:
                broke = check_rules(invariants, check_deadlock)
                if broke is None:
                    break
                result.broken.add(broke)
                if broke == DEADLOCK:
                    check_deadlock = False
                else:
                    invariants.remove(broke)
            # TLC's temporal violation has no name, so attribute only a singleton PROPERTY run.
            for property_name in config.properties:
                if broke := check_rules([], False, property_name):
                    result.broken.add(broke)
    except (CheckError, OSError) as error:
        result.error = f"{error} (limit {timeout:g} s per config)" if str(error) == "timed out" else str(error)
    result.seconds = time.monotonic() - started
    return result


def parse_expected(text: str, source: str) -> dict[str, tuple[str, set[str]]]:
    rows: dict[str, tuple[str, set[str]]] = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) not in (3, 4) or not fields[0] or not fields[1]:
            raise CheckError(f"{source}:{number}: want 3 or 4 tab-separated fields: cfg, module, safety, [liveness]")
        rules: set[str] = set()
        for names in fields[2:]:
            listed = set() if names.strip() in ("", "-") else {r.strip() for r in names.split(",")}
            if "" in listed or fields[0] in listed:
                raise CheckError(f"{source}:{number}: bad rule list {names!r}")
            rules.update(listed)
        if fields[0] in rows:
            raise CheckError(f"{source}:{number}: {fields[0]} listed twice")
        rows[fields[0]] = (fields[1], rules)
    return rows


def read_expected(directory: Path) -> dict[str, tuple[str, set[str]]]:
    if not directory.is_dir():
        raise CheckError(f"{directory}: expected a directory")
    return parse_expected_files((path.relative_to(directory).as_posix(), path.read_text(encoding="utf-8"))
                                for path in sorted(directory.rglob("*.tsv")))


def parse_expected_files(files: Iterable[tuple[str, str]]) -> dict[str, tuple[str, set[str]]]:
    rows = {}
    for source, text in files:
        entries = parse_expected(text, source)
        if duplicates := rows.keys() & entries.keys():
            raise CheckError(f"{source}: {', '.join(sorted(duplicates))} listed twice")
        rows.update(entries)
    return rows


def expected_rows(text: str) -> dict[str, str]:
    return {line.split("\t", 1)[0]: line for line in text.splitlines()
            if line.strip() and not line.startswith("#")}


def is_expected_file(path: str) -> bool:
    return path.endswith(".tsv") and Path(path).is_relative_to(EXPECTED_REPO_PATH)


def module_dependencies(text: str) -> set[str]:
    """Read EXTENDS lists and INSTANCE names, excluding strings and nested comments."""
    first_line = text.lstrip().partition("\n")[0].rstrip()
    if not re.fullmatch(r"-{4,}[ \t]+MODULE[ \t]+[A-Za-z0-9_]+[ \t]+-{4,}", first_line):
        raise CheckError("dependency selection requires a MODULE header on the first nonblank line; "
                         "module preambles are not supported")
    token = re.compile(r'\\\*[^\n]*|\(\*|"(?:[^"\\\n]|\\[^\n])*"|[A-Za-z0-9_]+|\S')
    word = re.compile(r"[A-Za-z0-9_]+\Z")
    tokens, pos = [], 0
    while match := token.search(text, pos):
        value, pos = match.group(), match.end()
        if value == "(*":
            depth = 1
            while depth:
                mark = BLOCK_MARK.search(text, pos)
                if mark is None:
                    raise CheckError("TLA+ block comment not closed")
                depth += 1 if mark.group() == "(*" else -1
                pos = mark.end()
        elif value == '"':
            raise CheckError("TLA+ string not closed on its line; cannot select dependencies safely")
        elif not value.startswith(('\\*', '"')):
            tokens.append(value)
    names = set()
    for i, value in enumerate(tokens):
        if value not in ("EXTENDS", "INSTANCE"):
            continue
        j = i + 1
        while j < len(tokens) and word.fullmatch(tokens[j]):
            names.add(tokens[j])
            if value == "INSTANCE" or j + 1 == len(tokens) or tokens[j + 1] != ",":
                break
            j += 2
    return names


def configs_on_disk(root: Path) -> set[str]:
    return {path.relative_to(root).as_posix() for path in root.rglob("*.cfg")}


def select_configs(root: Path, expected: dict[str, tuple[str, set[str]]],
                   changed_paths: list[str] | None,
                   previous_expected: dict[str, str] | None = None, *,
                   on_disk: set[str] | None = None) -> list[str]:
    """Select existing configs from repository-relative changed paths; None means all."""
    if on_disk is None:
        on_disk = configs_on_disk(root)
    configs = on_disk.intersection(expected)
    if changed_paths is None or CHECKER_PATHS.intersection(changed_paths):
        return sorted(configs)
    changed = set()
    for path in changed_paths:
        try:
            changed.add(Path(path).relative_to(STATECHARTS_PATH))
        except ValueError:
            continue
    selected = {cfg for cfg in configs if Path(cfg) in changed}
    expectation_changes = [path for path in changed_paths if is_expected_file(path)]
    if expectation_changes:
        if previous_expected is None:
            return sorted(configs)
        for change in expectation_changes:
            path = root / Path(change).relative_to(STATECHARTS_PATH)
            if path.is_file():
                rows = expected_rows(path.read_text(encoding="utf-8"))
                selected.update(cfg for cfg in configs & rows.keys() if rows[cfg] != previous_expected.get(cfg))
    changed_modules = {p for p in changed if p.suffix == ".tla"}
    if not changed_modules:
        return sorted(selected)
    sources = {p.relative_to(root) for p in root.rglob("*.tla")}
    known = sources | changed_modules
    by_name: dict[str, set[Path]] = {}
    for path in known:
        by_name.setdefault(path.stem, set()).add(path)
    consumers: dict[Path, set[Path]] = {}
    for path in sources:
        try:
            names = module_dependencies((root / path).read_text(encoding="utf-8"))
        except CheckError as error:
            raise CheckError(f"{path}: {error}") from error
        for name in names:
            local = path.with_name(f"{name}.tla")
            for dependency in {local} if local in known else by_name.get(name, set()):
                consumers.setdefault(dependency, set()).add(path)
    affected, pending = set(changed_modules), list(changed_modules)
    while pending:
        for consumer in consumers.get(pending.pop(), set()) - affected:
            affected.add(consumer)
            pending.append(consumer)
    selected.update(cfg for cfg in configs if Path(cfg).parent / f"{expected[cfg][0]}.tla" in affected)
    return sorted(selected)


def _selection_git(*arguments: str, data: bytes | None = None) -> bytes:
    result = subprocess.run(["git", "-C", str(REPO_ROOT), *arguments], input=data, capture_output=True, check=False)
    if result.returncode:
        raise CheckError(f"git selection failed: {result.stderr.decode('utf-8', errors='replace').strip()}")
    return result.stdout


def _previous_expected(comparison_base: str, changed: set[str]) -> dict[str, str]:
    tree = _selection_git("ls-tree", "-rz", comparison_base, "--", EXPECTED_REPO_PATH.as_posix()).decode("utf-8")
    if tree and not tree.endswith("\0"):
        raise CheckError(f"{comparison_base}: incomplete git ls-tree output")
    blobs = {}
    for record in tree.split("\0")[:-1]:
        metadata, _, path = record.partition("\t")
        if not path:
            raise CheckError(f"{comparison_base}: invalid git ls-tree entry")
        if path in changed:
            blob = re.fullmatch(r"[0-7]{6} blob ([0-9a-f]{40}|[0-9a-f]{64})", metadata)
            if not blob:
                raise CheckError(f"{comparison_base}:{path}: expected a git ls-tree blob")
            blobs[path] = blob[1].encode("ascii")
    if not blobs:
        return {}

    paths = sorted(blobs)
    requests = b"".join(blobs[path] + b"\n" for path in paths)
    batch = io.BytesIO(_selection_git("cat-file", "--batch", data=requests))
    previous = {}
    for path in paths:
        source = f"{comparison_base}:{path}"
        header = re.fullmatch(rb"([0-9a-f]+) blob ([0-9]+)\n", batch.readline())
        if not header or header[1] != blobs[path]:
            raise CheckError(f"{source}: invalid git cat-file blob header")
        try:
            size = int(header[2])
            body = batch.read(size)
        except (ValueError, OverflowError) as error:
            raise CheckError(f"{source}: invalid git cat-file size") from error
        if len(body) != size or batch.read(1) != b"\n":
            raise CheckError(f"{source}: incomplete git cat-file blob")
        try:
            text = body.decode("utf-8")
        except UnicodeDecodeError as error:
            raise CheckError(f"{source}: {error}") from error
        parse_expected(text, source)
        previous.update(expected_rows(text))
    if batch.read(1):
        raise CheckError(f"{comparison_base}: unexpected trailing git cat-file output")
    return previous


def git_selection(base: str, head: str) -> tuple[list[str] | None, dict[str, str]]:
    def git(*arguments: str) -> str:
        return _selection_git(*arguments).decode("utf-8")

    try:
        comparison_base = git("merge-base", base, head).strip()
        if not comparison_base:
            raise CheckError("git merge-base returned no commit")
    except (CheckError, OSError) as error:
        print(f"FULL_FALLBACK: cannot determine PR merge-base; checking all configs: {error}", file=sys.stderr)
        return None, {}
    # Disable rename detection to retain both the old and new dependency paths.
    paths = git("diff", "--name-only", "--no-renames", "-z", f"{comparison_base}..{head}", "--").split("\0")
    previous = {}
    if not CHECKER_PATHS.intersection(paths):
        changed = {path for path in paths if is_expected_file(path)}
        if changed:
            previous = _previous_expected(comparison_base, changed)
    return [path for path in paths if path], previous


def shard_configs(selected: list[str], index: int, count: int) -> list[str]:
    """Round-robin a sorted selection, including configs added after this code."""
    return sorted(selected)[index::count]


def config_timeout(cfg: str, default: float) -> float:
    return max(default, CONFIG_TIMEOUTS.get(cfg, (default, ""))[0])


def coverage_problems(selected: list[str], results: list[dict], pending: list[str] = ()) -> list[str]:
    problems = []
    if Counter([row["cfg"] for row in results] + list(pending)) != Counter(selected):
        problems.append("config coverage mismatch: missing, duplicate or unexpected results")
    problems += [f"{row['cfg']}: no TLC runs recorded" for row in results if row["runs"] < 1]
    return problems


def aggregate_reports(directory: Path, selected: list[str], count: int) -> dict:
    identities, latest = Counter(), {}
    identity_error = attempt_error = None
    for path in sorted(directory.rglob("*.json")):
        report = json.loads(path.read_text(encoding="utf-8"))
        try:
            index, attempt = report["shard_index"], report["run_attempt"]
            identities[index, attempt] += 1
        except (KeyError, TypeError) as error:
            if identity_error is None:
                identity_error = error.with_traceback(None)
        else:
            try:
                if index not in latest or attempt > latest[index]["run_attempt"]:
                    latest[index] = report
            except TypeError as error:
                if attempt_error is None:
                    attempt_error = error.with_traceback(None)
        del report
    if identity_error is not None:
        raise identity_error
    if any(copies != 1 for copies in identities.values()):
        raise CheckError("duplicate shard reports for the same run attempt")
    if attempt_error is not None:
        raise attempt_error
    reports = list(latest.values())
    if Counter(r["shard_index"] for r in reports) != Counter(range(count)):
        raise CheckError("shard coverage mismatch: missing, duplicate or unexpected reports")
    results, pending, problems = [], [], []
    for report in reports:
        if report["shard_count"] != count or report["selected"] != selected:
            raise CheckError("shards disagree with the current config selection or shard count")
        problems += report["problems"]
        problems += coverage_problems(shard_configs(selected, report["shard_index"], count),
                                      report["results"], report["pending"])
        results.extend(report["results"])
        pending.extend(report["pending"])
    problems += coverage_problems(selected, results, pending)
    problems += [f"INCOMPLETE {cfg}: TLC did not finish before the shard stopped" for cfg in sorted(pending)]
    started = min(r["started"] for r in reports)
    return {"results": results, "pending": pending, "problems": problems, "selected": selected,
            "seconds": max(r["started"] + r["seconds"] for r in reports) - started}


def emit_summary(text: str, summary: Path | None) -> None:
    if summary:
        with summary.open("a", encoding="utf-8") as out:
            out.write(text + "\n")
    print(text, flush=True)


def summarize(report: dict, selected_count: int, summary: Path | None) -> None:
    rows = report["results"]
    text = (f"## Statecharts TLC\n\n{'FAIL' if report['problems'] else 'PASS'}: "
            f"{len(rows)}/{selected_count} configs, {len(report['pending'])} incomplete; elapsed {report['seconds']:.1f}s.\n\n"
            "### Slowest 10 configs\n\n| cfg | seconds | limit | TLC runs |\n|---|---:|---:|---:|\n")
    for row in sorted(rows, key=lambda r: (-r["seconds"], r["cfg"]))[:10]:
        text += f"| {row['cfg']} | {row['seconds']:.1f} | {row['limit_seconds']:g} | {row['runs']} |\n"
    emit_summary(text, summary)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__.splitlines()[0],
        epilog="SerialGC is fixed. Set TLC_ACTIVE_PROCESSOR_COUNT or TLC_JIT_THREADS to adjust the JVM limits.",
    )
    parser.add_argument("--java", default=os.environ.get("JAVA", "java"))
    parser.add_argument("--jar", default=os.environ.get("TLA2TOOLS"), help="tla2tools.jar 1.7.4 (env TLA2TOOLS)")
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT)
    parser.add_argument("--timeout", type=float, default=300.0,
                        help="seconds per config (recorded config-specific limits may allow more)")
    parser.add_argument("--base", help="select configs changed from this commit's merge-base with --head")
    parser.add_argument("--head", default="HEAD", help="diff head (default HEAD); model files come from --root")
    parser.add_argument("--jobs", type=int, default=1,
                        help="requested config concurrency (default 1, capped by the JVM thread budget)")
    parser.add_argument("--shard-index", type=int, default=0, help="zero-based shard index")
    parser.add_argument("--shard-count", type=int, default=1, help="number of deterministic config shards")
    parser.add_argument("--report-json", type=Path, help="write timings and coverage for aggregation")
    parser.add_argument("--aggregate-reports", type=Path, help="validate and summarize all shard JSON reports")
    parser.add_argument("--upstream-result", default="success", help="matrix job result; aggregate fails unless success")
    parser.add_argument("--summary", type=Path, help="append elapsed time and slowest ten to a job summary")
    args = parser.parse_args(argv)
    if args.jobs < 1:
        parser.error("--jobs must be at least 1")
    if args.shard_count < 1 or not 0 <= args.shard_index < args.shard_count:
        parser.error("--shard-count must be positive and 0 <= --shard-index < --shard-count")
    global JVM_THREAD_FLAGS
    try:
        JVM_THREAD_FLAGS, jobs_cap = jvm_thread_policy(dict(os.environ))
    except CheckError as error:
        parser.error(str(error))
    root = args.root.resolve()
    wall_started = time.time()
    started = time.monotonic()
    try:
        expected = read_expected(root / EXPECTED_DIR)
        paths, previous = git_selection(args.base, args.head) if args.base else (None, None)
        on_disk = configs_on_disk(root)
        selected = select_configs(root, expected, paths, previous, on_disk=on_disk)
    except (CheckError, OSError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    problems = [f"{cfg}: config not listed in expectations" for cfg in sorted(on_disk - expected.keys())]
    problems += [f"{cfg}: listed in expectations but the file is gone" for cfg in sorted(expected.keys() - on_disk)]
    if not selected and (paths is None or any(
        (is_expected_file(path) or (path.endswith((".tla", ".cfg")) and Path(path).is_relative_to(STATECHARTS_PATH)))
        and (root / Path(path).relative_to(STATECHARTS_PATH)).exists()
        for path in paths
    )):
        problems.append("NO_TARGETS: no configs selected; TLC was not run.")
    skip_summary = "NO_TARGETS(skip): no model inputs changed; TLC was not run."
    if args.aggregate_reports:
        try:
            report = aggregate_reports(args.aggregate_reports, selected, args.shard_count)
            problems += report["problems"]
            if args.upstream_result != "success":
                problems.append(f"TLC matrix result is {args.upstream_result!r}, not success")
            report["problems"] = problems
            if not selected and not problems:
                emit_summary(skip_summary, args.summary)
            else:
                summarize(report, len(selected), args.summary)
        except (CheckError, OSError, ValueError, KeyError, TypeError) as error:
            problems.append(str(error))
        for problem in problems:
            print(f"FAIL {problem}", file=sys.stderr)
        return 1 if problems else 0
    all_selected = selected
    selected = shard_configs(all_selected, args.shard_index, args.shard_count)

    def write_report(rows: list[dict], pending: list[str], report_problems: list[str]) -> dict:
        report = {"shard_index": args.shard_index, "shard_count": args.shard_count,
                  "run_attempt": int(os.environ.get("GITHUB_RUN_ATTEMPT", "1")),
                  "selected": all_selected, "started": wall_started, "seconds": time.monotonic() - started,
                  "results": rows, "pending": pending, "problems": report_problems}
        if args.report_json:
            # Atomic replace: a shard stopped mid-write keeps its last complete report.
            part = args.report_json.with_name(args.report_json.name + ".part")
            part.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            os.replace(part, args.report_json)
        return report

    def finish_shard(rows: list[dict]) -> int:
        report = write_report(rows, [], problems)
        if all_selected:
            summarize(report, len(selected), args.summary)
        elif not problems:
            emit_summary(skip_summary, args.summary)
        for problem in problems:
            print(f"FAIL {problem}", file=sys.stderr)
        return 1 if problems else 0

    print(f"Selected {len(selected)} configs ({'changed' if args.base else 'all'}):", flush=True)
    for cfg in selected:
        print(f"  {cfg}", flush=True)
        if cfg in CONFIG_TIMEOUTS:
            print(f"CONFIG_LIMIT {cfg}: {config_timeout(cfg, args.timeout):g}s; {CONFIG_TIMEOUTS[cfg][1]}", flush=True)
    if not all_selected:
        return finish_shard([])
    if not selected:
        print(f"EMPTY_SHARD: no configs assigned to shard {args.shard_index}/{args.shard_count}; "
              "the aggregate check validates full coverage.", flush=True)
    if not args.jar or not Path(args.jar).is_file():
        parser.error("tla2tools.jar not found: pass --jar or set TLA2TOOLS")

    def row(result: Result, cfg_problems: list[str]) -> dict:
        return {"cfg": result.cfg, "status": "fail" if cfg_problems else "pass", "seconds": result.seconds,
                "runs": result.runs, "limit_seconds": config_timeout(result.cfg, args.timeout)}

    lock, finished, base_problems = threading.Lock(), [], list(problems)
    write_report([], list(selected), base_problems)

    def check(cfg: str) -> tuple[Result, dict, list[str]]:
        module, rules = expected[cfg]
        result = check_cfg(root, cfg, module, rules, args.java, Path(args.jar).resolve(), config_timeout(cfg, args.timeout))
        cfg_problems = result.problems()
        result_row = row(result, cfg_problems)
        with lock:
            finished.append((cfg, result_row, cfg_problems))
            done = sorted(finished, key=lambda item: item[0])
            names = {name for name, _, _ in done}
            write_report([r for _, r, _ in done], [name for name in selected if name not in names],
                         base_problems + [p for _, _, diagnostics in done for p in diagnostics])
        return result, result_row, cfg_problems

    jobs = min(args.jobs, jobs_cap)
    if selected and jobs < args.jobs:
        print(f"TLC_JOBS_CAPPED requested={args.jobs} effective={jobs} thread_budget={TLC_THREAD_BUDGET}", flush=True)
    results, rows = [], []
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        for result, result_row, cfg_problems in pool.map(check, selected):
            status = "FAIL" if cfg_problems else "ok"
            print(f"{status:4} {result.cfg} runs={result.runs} {result.seconds:.1f}s broken={','.join(sorted(result.broken)) or '-'}",
                  flush=True)
            results.append(result)
            rows.append(result_row)
            problems += cfg_problems
    print("\n| cfg | expected to break | broken | seconds |\n|---|---|---|---|")
    for r in results:
        actual = "ERROR" if r.error else (", ".join(sorted(r.broken)) or "-")
        print(f"| {r.cfg} | {', '.join(sorted(r.expected)) or '-'} | {actual} | {r.seconds:.1f} |")
    print(f"\ntotal {time.monotonic() - started:.1f}s, {len(results)} configs")
    problems += coverage_problems(selected, rows)
    return finish_shard(rows)


if __name__ == "__main__":
    sys.exit(main())
