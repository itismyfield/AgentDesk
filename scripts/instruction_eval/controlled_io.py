#!/usr/bin/env python3
"""Record a bounded coding trial's file tools; not an OS sandbox or full transcript."""
from __future__ import annotations

import argparse
import fnmatch
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import time


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Trial:
    def __init__(self, configuration: Path):
        self.config = json.loads(configuration.read_text())
        self.root = Path(self.config["root"]).resolve()
        self.log = Path(self.config["log"])
        self.opened: list[str] = []
        self.exposed: list[str] = []

    def path(self, name: str, *, write: bool = False) -> Path:
        relative = Path(name)
        if relative.is_absolute() or ".." in relative.parts or ".git" in relative.parts:
            raise ValueError("expected a repository-relative path outside .git")
        result = self.root / relative
        if not result.resolve().is_relative_to(self.root):
            raise ValueError("path resolves outside this trial")
        if write and relative.as_posix() not in self.config["writable_paths"]:
            raise ValueError("this trial only permits changes to the assigned scripts and tests")
        return result

    def read(self, name: str) -> bytes:
        path = self.path(name)
        if path.stat().st_size > 2_000_000:
            raise ValueError("file exceeds the trial read limit")
        content = path.read_bytes()
        self.opened.append(name)
        return content

    def files(self) -> list[str]:
        result = subprocess.run(["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
                                cwd=self.root, capture_output=True, check=True)
        return sorted(set(result.stdout.decode().split("\0")) - {""})

    def execute(self, request: dict) -> dict:
        operation = request["op"]
        if operation == "list":
            pattern = request.get("glob", "*")
            names = [name for name in self.files() if fnmatch.fnmatchcase(name, pattern)]
            return {"paths": names[:500], "total": len(names), "truncated": len(names) > 500}
        if operation == "read":
            name = request["path"]
            lines = self.read(name).decode().splitlines(keepends=True)
            start, end = int(request.get("start", 1)), int(request.get("end", 200))
            if start < 1 or end < start or end - start >= 300:
                raise ValueError("read at most 300 lines, using 1-based inclusive bounds")
            content = "".join(lines[start - 1:end])
            if content:
                self.exposed.append(name)
            return {"path": name, "start": start, "end": min(end, len(lines)),
                    "total_lines": len(lines), "content": content}
        if operation == "search":
            expression = request["regex"]
            if len(expression) > 300:
                raise ValueError("search regex is too long")
            pattern = re.compile(expression, re.I if request.get("ignore_case") else 0)
            paths = request.get("paths")
            if paths is None:
                paths = [name for name in self.files()
                         if fnmatch.fnmatchcase(name, request.get("glob", "*"))]
            hits = []
            total = 0
            for name in paths:
                try:
                    content = self.read(name)
                    if b"\0" in content:
                        continue
                    text = content.decode()
                except (UnicodeError, FileNotFoundError, IsADirectoryError):
                    continue
                exposed = False
                for number, line in enumerate(text.splitlines(), 1):
                    if pattern.search(line):
                        total += 1
                        if len(hits) < 100:
                            hits.append({"path": name, "line": number, "text": line[:1200]})
                            exposed = True
                if exposed:
                    self.exposed.append(name)
            return {"matches": hits, "total": total, "truncated": total > len(hits)}
        if operation in {"replace", "write"}:
            name = request["path"]
            path = self.path(name, write=True)
            before = path.read_bytes() if path.exists() else b""
            if operation == "replace":
                old, new = request["old"], request["new"]
                if not old or before.decode().count(old) != int(request.get("count", 1)):
                    raise ValueError("old text occurrence count differs; read the file before retrying")
                after = before.decode().replace(old, new).encode()
            else:
                after = request["content"].encode()
            if len(after) > 300_000:
                raise ValueError("edited file exceeds trial limit")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(after)
            return {"path": name, "before_sha256": sha(before), "after_sha256": sha(after),
                    "bytes": len(after)}
        if operation == "test":
            task = request.get("task", "all")
            available = self.config["test_modules"]
            if task not in {*available, "all"}:
                raise ValueError("unknown task")
            modules = [m for key, values in available.items() if task == "all" or key == task
                       for m in values]
            args = [sys.executable, "-B", "-m", "unittest", *modules]
            result = subprocess.run(args, cwd=self.root, capture_output=True, text=True, timeout=90)
            output = result.stdout + result.stderr
            return {"exit_code": result.returncode, "command": args, "output": output[-24000:],
                    "output_bytes": len(output.encode()), "truncated": len(output) > 24000}
        if operation in {"status", "diff"}:
            args = ["git", "status", "--short"] if operation == "status" else [
                "git", "diff", "--no-ext-diff", "--no-color", "HEAD", "--", *self.config["writable_paths"]]
            result = subprocess.run(args, cwd=self.root, capture_output=True, text=True, check=True)
            return {"output": result.stdout[:50000], "truncated": len(result.stdout) > 50000}
        raise ValueError("op must be list, read, search, replace, write, test, status or diff")

    def call(self, request: dict) -> dict:
        start = time.time()
        previous = self.log.read_text().splitlines() if self.log.exists() else []
        if len(previous) >= self.config.get("max_calls", 50):
            response = {"error": "trial tool-call budget exhausted"}
        elif start > self.config["deadline_epoch"]:
            response = {"error": "trial wall-clock budget exhausted"}
        else:
            try:
                response = self.execute(request)
            except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
                response = {"error": f"{type(error).__name__}: {error}"}
        event = {"sequence": len(previous) + 1, "started_epoch": start,
                 "finished_epoch": time.time(), "request": request, "response": response,
                 "opened_by_wrapper": self.opened, "content_exposed_by_wrapper": self.exposed,
                 "previous_event_sha256": sha(previous[-1].encode()) if previous else None}
        self.log.parent.mkdir(parents=True, exist_ok=True)
        with self.log.open("a") as handle:
            handle.write(json.dumps(event, ensure_ascii=False, sort_keys=True) + "\n")
        return response


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("session", type=Path)
    args = parser.parse_args()
    request = json.load(sys.stdin)
    result = Trial(args.session).call(request)
    print(json.dumps(result, ensure_ascii=False))
    return int("error" in result)


if __name__ == "__main__":
    raise SystemExit(main())
