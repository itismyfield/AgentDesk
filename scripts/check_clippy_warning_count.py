#!/usr/bin/env python3
"""Reject Cargo warning diagnostics whose primary spans touch changed lines."""

import argparse
import ast
from collections import defaultdict
import json
import os
from pathlib import Path
import re
import subprocess

COMMAND = "cargo clippy --workspace --all-targets --features adk-base/test-support -- -W clippy::all"
EVENTS = {"compiler-message", "compiler-artifact", "build-script-executed", "build-finished"}
HUNK = re.compile(rb"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def warnings(lines):
    found = []
    finished = False
    for line in lines:
        event = json.loads(line)
        if not isinstance(event, dict) or event.get("reason") not in EVENTS or finished:
            raise ValueError("invalid or post-finish Cargo event")
        if event["reason"] == "compiler-message":
            message = event["message"]
            level = message["level"]
            if level not in {"warning", "note", "help", "failure-note"}:
                raise ValueError("compiler error or invalid diagnostic level")
            if level == "warning":
                found.append(message)
        elif event["reason"] == "build-finished":
            if event.get("success") is not True:
                raise ValueError("unsuccessful build")
            finished = True
    if not finished:
        raise ValueError("missing build-finished")
    return found


def toolchain():
    rustc = subprocess.check_output(["rustc", "-Vv"], text=True)
    clippy = subprocess.check_output(["cargo", "clippy", "-V"], text=True).strip()
    fields = dict(line.split(": ", 1) for line in rustc.splitlines() if ": " in line)
    commit = fields["commit-hash"]
    match = re.fullmatch(r"clippy [0-9.]+ \(([0-9a-f]+) [0-9-]+\)", clippy)
    if not re.fullmatch(r"[0-9a-f]{40}", commit) or not match or not commit.startswith(match[1]):
        raise ValueError("rustc/Clippy toolchain mismatch")
    return dict(toolchain=fields["release"], host=fields["host"], rustc_commit=commit,
                rustc_verbose=rustc, clippy_version=clippy)


def git(*args):
    return subprocess.check_output(["git", *args])


def changed_lines(patch):
    ranges = defaultdict(list)
    path = None
    in_hunk = False
    for line in patch.split(b"\n"):
        if line.startswith(b"diff --git "):
            path = None
            in_hunk = False
        elif not in_hunk and line.startswith(b"+++ "):
            name = line[4:].removesuffix(b"\t")
            if name.startswith(b'"'):
                name = ast.literal_eval("b" + name.decode("ascii"))
            if name == b"/dev/null":
                continue
            if not name.startswith(b"b/"):
                raise ValueError("invalid destination path in git diff")
            path = os.fsdecode(name[2:])
        elif line.startswith(b"@@"):
            in_hunk = True
            match = HUNK.match(line)
            if not match:
                raise ValueError("invalid hunk in git diff")
            start = int(match[1])
            length = int(match[2]) if match[2] else 1
            if length:
                if path is None:
                    raise ValueError("added lines without destination in git diff")
                ranges[path].append((start, start + length - 1))
    return ranges


def comparison(base_ref):
    root = Path(os.fsdecode(git("rev-parse", "--show-toplevel").rstrip(b"\n"))).resolve()
    head = git("rev-parse", "HEAD").decode().strip()
    base = git("rev-parse", "--verify", "--end-of-options", base_ref + "^{commit}").decode().strip()
    merges = git("merge-base", "--all", base, head).decode().splitlines()
    if len(merges) != 1:
        raise ValueError("Clippy comparison needs a unique merge base")
    patch = git("-c", "core.quotePath=true", "diff", "--no-ext-diff", "--no-textconv", "--no-color",
                "--unified=0", "--inter-hunk-context=0", "--find-renames", "--src-prefix=a/",
                "--dst-prefix=b/", merges[0], head, "--")
    return root, head, merges[0], changed_lines(patch)


def changed_warnings(messages, root, ranges):
    findings = []
    for message in messages:
        affected = []
        spans = message["spans"]
        if not isinstance(spans, list):
            raise ValueError("invalid Cargo diagnostic spans")
        for span in spans:
            primary = span["is_primary"]
            if type(primary) is not bool:
                raise ValueError("invalid Cargo diagnostic primary flag")
            if not primary:
                continue
            name, start, end = span["file_name"], span["line_start"], span["line_end"]
            if not isinstance(name, str) or not name or "\0" in name \
                    or type(start) is not int or type(end) is not int or not 0 < start <= end:
                raise ValueError("invalid Cargo diagnostic primary span")
            path = Path(os.path.normpath(root / name))
            if not path.is_relative_to(root) and Path(name).is_absolute():
                path = path.resolve()
            if not path.is_relative_to(root):
                continue
            relative = path.relative_to(root).as_posix()
            if any(left <= end and start <= right for left, right in ranges.get(relative, ())):
                affected.append(dict(file=relative, line_start=start, line_end=end))
        if affected:
            code = message.get("code")
            findings.append(dict(code=code["code"] if code is not None else None,
                                 message=message["message"], spans=affected))
    return findings


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--base-ref", required=True)
    args = parser.parse_args()
    report = dict(valid=False, gate="FAIL", sha=os.getenv("GITHUB_SHA"), runner=os.getenv("RUNNER_OS"),
                  source="ci-pr lint" if os.getenv("GITHUB_EVENT_NAME") == "pull_request" else "ci-main lint", command=COMMAND,
                  transport_command=COMMAND.replace(" -- -W", " --message-format=json -- -W"))
    try:
        report.update(toolchain())
        root, head, base, ranges = comparison(args.base_ref)
        with args.input.open(encoding="utf-8") as diagnostics:
            messages = warnings(diagnostics)
        findings = changed_warnings(messages, root, ranges)
        report.update(valid=True, sha=head, comparison_base=base, warnings=len(messages),
                      changed_warnings=len(findings), findings=findings, gate="FAIL" if findings else "PASS")
        if findings:
            report["error"] = f"{len(findings)} warning(s) touch added or modified lines"
    except (OSError, SyntaxError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        report["error"] = str(error)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report))
    return int(report["gate"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
