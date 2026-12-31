#!/usr/bin/env python3
import argparse
import json
import os
import re
import subprocess
from itertools import chain
from pathlib import Path

COMMAND = "cargo clippy --workspace --all-targets --features adk-base/test-support -- -W clippy::all"
TRANSPORT_COMMAND = COMMAND.replace(" -- -W", " --message-format=json -- -W")


def measure(text):
    return measure_lines(text.splitlines())


def measure_lines(lines, on_warning=None):
    warnings = 0
    finished = False
    for line in lines:
        event = json.loads(line)
        if not isinstance(event, dict) or event.get("reason") not in {"compiler-message", "compiler-artifact", "build-script-executed", "build-finished"} or finished:
            raise ValueError("invalid or post-finish Cargo event")
        if event["reason"] == "compiler-message":
            message = event["message"]
            level = message["level"]
            if level not in {"warning", "note", "help", "failure-note"}:
                raise ValueError("compiler error or invalid diagnostic level")
            if level == "warning":
                warnings += 1
                if on_warning is not None:
                    on_warning(event)
        elif event["reason"] == "build-finished":
            if event.get("success") is not True:
                raise ValueError("unsuccessful build")
            finished = True
    if not finished:
        raise ValueError("missing build-finished")
    return warnings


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


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--diff-base", required=True, help="exact base of the checked-out candidate for the zero-warning diff gate")
    args = parser.parse_args()
    report = dict(valid=False, diff_gate="FAIL", sha=os.getenv("GITHUB_SHA"), runner=os.getenv("RUNNER_OS"),
                  source="ci-pr lint" if os.getenv("GITHUB_EVENT_NAME") == "pull_request" else "ci-main lint", command=COMMAND,
                  transport_command=TRANSPORT_COMMAND)
    try:
        report.update(toolchain())
        if __package__:
            from .ci.clippy_diff import ClippyDiff
        else:
            from ci.clippy_diff import ClippyDiff
        root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
        diff = ClippyDiff(root, args.diff_base)
        with Path(args.input).open() as diagnostics:
            lines = chain.from_iterable(map(str.splitlines, diagnostics))
            report.update(valid=True, warnings=measure_lines(lines, diff.add_warning))
        report.update(diff_base=diff.base, diff_warnings=len(diff.hits), diff_gate="FAIL" if diff.hits else "PASS")
        for file, line, lint in sorted(diff.hits):
            print(f"CLIPPY_DIFF_WARN {file}:{line} [{lint}]")
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        report.update(error=str(error), diff_gate="FAIL")
    Path(args.output).write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report))
    return 0 if report["diff_gate"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
