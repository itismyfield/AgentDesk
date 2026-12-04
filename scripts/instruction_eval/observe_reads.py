#!/usr/bin/env python3
"""Observe Linux file opens/accesses without attributing them to an agent or PID."""
from __future__ import annotations

import argparse
import ctypes
import errno
import json
import os
from pathlib import Path, PurePosixPath
import select
import struct
import sys
import time


IN_ACCESS, IN_OPEN = 0x1, 0x20
IN_MOVED_TO, IN_CREATE = 0x80, 0x100
IN_DELETE_SELF, IN_MOVE_SELF = 0x400, 0x800
IN_Q_OVERFLOW, IN_IGNORED, IN_ISDIR = 0x4000, 0x8000, 0x40000000
IN_ONLYDIR, IN_DONT_FOLLOW = 0x01000000, 0x02000000
EVENT = struct.Struct("iIII")
EXCLUDED = {".git", "__pycache__"}


class Unavailable(RuntimeError):
    pass


def manifest_paths(path: Path | None) -> set[str] | None:
    if path is None:
        return None
    document = json.loads(path.read_text())
    values = document.get("paths") if isinstance(document, dict) else document
    if not isinstance(values, list):
        raise ValueError("document manifest must be a JSON path array or an object with paths")
    result = set()
    for value in values:
        if (not isinstance(value, str) or not value or "\\" in value or "\0" in value
                or PurePosixPath(value).is_absolute() or any(p in {"", ".", ".."} for p in value.split("/"))
                or any(p in EXCLUDED for p in PurePosixPath(value).parts)):
            raise ValueError(f"manifest entry must be a repository-relative file path: {value!r}")
        result.add(value)
    return result


class Observer:
    def __init__(self, root: Path, output: Path, selected: set[str] | None, controls: set[Path]):
        if not sys.platform.startswith("linux"):
            raise Unavailable("Linux inotify is unavailable on this platform")
        self.root = root.resolve()
        self.selected = selected
        self.controls = {p.absolute() for p in controls} | {output.absolute()}
        self.directories: dict[int, Path] = {}
        self.events = 0
        self.overflows = 0
        self.coverage_lost = False
        self.libc = ctypes.CDLL(None, use_errno=True)
        try:
            self.libc.inotify_init1.argtypes = [ctypes.c_int]
            self.libc.inotify_init1.restype = ctypes.c_int
            self.libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
            self.libc.inotify_add_watch.restype = ctypes.c_int
        except AttributeError as error:
            raise Unavailable("libc does not expose inotify") from error
        self.fd = self.libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
        if self.fd < 0:
            code = ctypes.get_errno()
            if code in {errno.ENOSYS, errno.EPERM, errno.EACCES}:
                raise Unavailable(f"inotify_init1: {os.strerror(code)}")
            raise OSError(code, os.strerror(code))
        try:
            output.parent.mkdir(parents=True, exist_ok=True)
            self.output = output.open("w", encoding="utf-8")
        except BaseException:
            os.close(self.fd)
            raise

    def emit(self, kind: str, **fields) -> None:
        self.output.write(json.dumps({"type": kind, "time_ns": time.time_ns(),
                                      "monotonic_ns": time.monotonic_ns(), **fields}, sort_keys=True) + "\n")
        self.output.flush()

    def add_tree(self, start: Path) -> None:
        for parent, children, _files in os.walk(start, followlinks=False):
            parent_path = Path(parent)
            children[:] = [name for name in children if name not in EXCLUDED
                           and not (parent_path / name).is_symlink()]
            mask = (IN_OPEN | IN_ACCESS | IN_CREATE | IN_MOVED_TO | IN_DELETE_SELF
                    | IN_MOVE_SELF | IN_ONLYDIR | IN_DONT_FOLLOW)
            wd = self.libc.inotify_add_watch(self.fd, os.fsencode(parent_path), mask)
            if wd < 0:
                code = ctypes.get_errno()
                raise OSError(code, f"watch {parent_path}: {os.strerror(code)}")
            self.directories[wd] = parent_path

    def drain(self) -> None:
        while True:
            try:
                data = os.read(self.fd, 65536)
            except BlockingIOError:
                return
            if not data:
                return
            offset = 0
            while offset < len(data):
                if len(data) - offset < EVENT.size:
                    raise RuntimeError("truncated inotify event")
                wd, mask, cookie, length = EVENT.unpack_from(data, offset)
                offset += EVENT.size
                name = os.fsdecode(data[offset:offset + length].split(b"\0", 1)[0])
                offset += length
                if offset > len(data):
                    raise RuntimeError("truncated inotify event name")
                if mask & IN_Q_OVERFLOW:
                    self.overflows += 1
                    self.coverage_lost = True
                    self.emit("queue_overflow", pid=None)
                    continue
                directory = self.directories.get(wd)
                if directory is None:
                    continue
                path = directory / name if name else directory
                if mask & IN_IGNORED:
                    self.directories.pop(wd, None)
                    continue
                if mask & IN_MOVE_SELF:
                    self.coverage_lost = True
                    self.emit("coverage_lost", path=directory.relative_to(self.root).as_posix(),
                              reason="watched directory moved; existing watch paths may be stale")
                if mask & IN_ISDIR or not name:
                    if mask & (IN_CREATE | IN_MOVED_TO) and name not in EXCLUDED and not path.is_symlink():
                        try:
                            self.add_tree(path)
                            self.emit("new_directory_watch", path=path.relative_to(self.root).as_posix(),
                                      best_effort=True)
                        except OSError as error:
                            self.coverage_lost = True
                            self.emit("coverage_lost", path=str(path), reason=str(error))
                    continue
                relative = path.relative_to(self.root).as_posix()
                if (path.absolute() in self.controls or any(p in EXCLUDED for p in PurePosixPath(relative).parts)
                        or path.suffix == ".pyc" or self.selected is not None and relative not in self.selected):
                    continue
                for bit, event in ((IN_OPEN, "open"), (IN_ACCESS, "access")):
                    if mask & bit:
                        self.events += 1
                        self.emit("file_event", path=relative, event=event, pid=None, cookie=cookie)

    def run(self, ready: Path, stop: Path) -> int:
        self.add_tree(self.root)
        self.drain()
        self.emit("observer_ready", root=str(self.root), watched_directories=len(self.directories),
                  selected_paths=len(self.selected) if self.selected is not None else None,
                  pid_available=False, new_directories_best_effort=True,
                  limitations=["No process attribution; events may be coalesced by the kernel.",
                               "Open/access events do not prove content reached the model.",
                               "Git objects, other workspaces, network and pre-existing descriptors are not covered."])
        ready.parent.mkdir(parents=True, exist_ok=True)
        temporary = ready.with_name(ready.name + ".tmp")
        temporary.write_text(json.dumps({"ready": True, "watched_directories": len(self.directories),
                                         "pid_available": False}) + "\n")
        temporary.replace(ready)
        while not stop.exists():
            readable, _, _ = select.select([self.fd], [], [], 0.25)
            if readable:
                self.drain()
        self.drain()
        self.emit("observer_stopped", events=self.events, queue_overflows=self.overflows,
                  coverage_lost=self.coverage_lost, complete=not self.coverage_lost)
        return 2 if self.coverage_lost else 0

    def close(self) -> None:
        self.output.close()
        os.close(self.fd)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--ready", required=True, type=Path)
    parser.add_argument("--stop", required=True, type=Path)
    parser.add_argument("--doc-manifest", type=Path)
    args = parser.parse_args(argv)
    observer = None
    try:
        if not args.root.is_dir():
            raise ValueError("root must be an existing directory")
        if args.ready.exists() or args.stop.exists():
            raise ValueError("ready/stop sentinels must not already exist")
        paths = [p.resolve() for p in (args.output, args.ready, args.stop)]
        if len(set(paths)) != 3:
            raise ValueError("output, ready and stop must be different paths")
        selected = manifest_paths(args.doc_manifest)
        observer = Observer(args.root, args.output, selected, {args.ready, args.stop, args.ready.with_name(args.ready.name + ".tmp")})
        return observer.run(args.ready, args.stop)
    except Unavailable as error:
        print(f"UNAVAILABLE: {error}", file=sys.stderr)
        return 77
    except (OSError, ValueError, RuntimeError) as error:
        if observer is not None:
            observer.emit("observer_error", error=str(error), complete=False)
        print(f"ERROR: read observer: {error}", file=sys.stderr)
        return 2
    finally:
        if observer is not None:
            observer.close()


if __name__ == "__main__":
    raise SystemExit(main())
