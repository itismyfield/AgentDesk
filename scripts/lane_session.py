import ctypes
import fcntl
import json
import math
import os
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from contextlib import ExitStack, contextmanager, suppress
from datetime import datetime, timedelta, timezone
from pathlib import Path

from lane_accounts import pick


LIMIT = 4 * 1024 * 1024
WAIT_S = 600
GRACE_S = 2
ADOPT_ORPHANS = 36
TARGET_CHANGED = 73
REASON = "lane adapter: "


class Unobserved(Exception):
    pass


class Stopped(Exception):
    pass


def key(value):
    if not isinstance(value, str) or str(uuid.UUID(value)) != value:
        raise ValueError("invalid identity")
    return value


def instant():
    return datetime.now(timezone.utc)


def timestamp(value):
    return value.isoformat(timespec="seconds").replace("+00:00", "Z")


def directory(path):
    path.mkdir(mode=0o700, exist_ok=True)
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o022:
        raise Unobserved()
    return path


def write(path, contents):
    fd, name = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            output.write(contents)
            output.flush()
            os.fsync(output.fileno())
        os.replace(name, path)
        folder = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(folder)
        finally:
            os.close(folder)
    finally:
        Path(name).unlink(missing_ok=True)


def save(path, value):
    write(path, json.dumps(value, ensure_ascii=False, allow_nan=False))


def finite(text):
    value = float(text)
    if not math.isfinite(value):
        raise ValueError("nonfinite JSON number")
    return value


def read(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > LIMIT:
            raise ValueError("invalid record")
        raw = source.read(LIMIT + 1)
        if len(raw) > LIMIT:
            raise ValueError("oversize record")
        return decode(raw)


def decode(raw):
    try:
        value = json.loads(raw, parse_constant=finite, parse_float=finite)
    except RecursionError as exc:
        raise ValueError("JSON exceeds nesting limit") from exc
    stack = [iter((value,))]
    while stack:
        try:
            node = next(stack[-1])
        except StopIteration:
            stack.pop()
            continue
        if isinstance(node, (list, dict)):
            if len(stack) > 96:
                raise ValueError("JSON exceeds nesting limit")
            stack.append(iter(node.values() if isinstance(node, dict) else node))
    return value


def optional(path):
    try:
        return read(path)
    except FileNotFoundError:
        return None


@contextmanager
def locked(path, block=True):
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | (0 if block else fcntl.LOCK_NB))
        except BlockingIOError:
            yield None
        else:
            yield fd
    finally:
        os.close(fd)


def event(folder, what, turn, detail=""):
    flags = os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK
    with suppress(OSError):
        fd = os.open(folder / "run.log", flags | (os.O_CREAT if what == "dispatch" else 0), 0o600)
        with os.fdopen(fd, "wb") as log:
            if stat.S_ISREG(os.fstat(fd).st_mode):
                log.write(f"{timestamp(instant())} {what} turn={turn}{detail}\n".encode())


PUBLIC_EVENT = re.compile(
    rb"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ (?:dispatch|refused|exit|inspect|cancelled) turn=[1-9]\d{0,8}(?: code=-?\d{1,3})?"
)


def public_log(folder):
    with suppress(OSError):
        fd = os.open(folder / "run.log", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as log:
            info = os.fstat(fd)
            if stat.S_ISREG(info.st_mode):
                offset = max(0, info.st_size - 8192)
                log.seek(offset)
                lines = log.read(8192).split(b"\n")[int(offset > 0):-1]
                entries = (line.partition(b" reason=")[0] for line in lines)
                return [line.decode("ascii") for line in entries if PUBLIC_EVENT.fullmatch(line)][-24:]
    return []


def owns_group(group, lock):
    if type(group) is not int or group < 2 or group == os.getpgrp():
        return False
    if Path("/proc/self/fd").is_dir():
        for proc in Path("/proc").iterdir():
            if not proc.name.isdecimal():
                continue
            try:
                if os.getpgid(int(proc.name)) == group:
                    if any(os.path.realpath(fd) == str(lock) for fd in (proc / "fd").iterdir()):
                        return True
            except (PermissionError, FileNotFoundError, ProcessLookupError):
                continue
        return False
    result = subprocess.run(
        ["/usr/sbin/lsof", "-nP", "-a", f"-g{group}", "-Fp", "--", str(lock)],
        capture_output=True, check=False, timeout=5,
    )
    return result.returncode == 0 and any(s.startswith(b"p") for s in result.stdout.splitlines())


def interrupt(*_):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    raise Stopped()


def descendants(groups):
    command = ["/bin/ps", "-A", "-o", "pid=,ppid=,pgid=,uid=,stat="]
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True, start_new_session=True) as ps:
        listed = [line.split() for line in ps.stdout]
    if ps.returncode:
        raise OSError("process list unavailable")
    rows = [tuple(map(int, row[:4])) for row in listed if row[4][0] != "Z" and int(row[0]) != ps.pid]
    family = {os.getpid()}
    while grown := {pid for pid, parent, *_ in rows if parent in family} - family:
        family |= grown
    groups &= {group for _, _, group, _ in rows}
    groups |= {group for pid, _, group, _ in rows if pid in family}
    return {pid for pid, _, group, uid in rows if group in groups and uid == os.getuid()} - {os.getpid()}


def clear(groups):
    deadline, asked = time.monotonic() + GRACE_S, set()
    while left := descendants(groups):
        force = time.monotonic() >= deadline
        for pid in left if force else left - asked:
            with suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL if force else signal.SIGTERM)
        asked |= left
        time.sleep(0.05)


def finished(folder, turn, said, code):
    said.seek(0)
    lines = said.read(LIMIT).decode("utf-8", "replace").splitlines()
    reason = next((line.removeprefix(REASON) for line in reversed(lines) if line.startswith(REASON)), None)
    kind, detail = ("exit", "") if reason is None else ("refused", f" reason={reason}")
    event(folder, kind, turn, f" code={code}{detail}")


def attend(command, active, fds, groups, said):
    adopts = sys.platform == "linux" and ctypes.CDLL(None).prctl(ADOPT_ORPHANS, 1, 0, 0, 0) == 0
    try:
        child = subprocess.Popen(command, cwd=active, pass_fds=fds, stderr=said)
    except OSError:
        return 126
    while True:
        pid, status = os.waitpid(-1, 0 if adopts else os.WNOHANG)
        if pid == child.pid:
            child.returncode = os.waitstatus_to_exitcode(status)
            return child.returncode
        if not pid:
            with suppress(OSError):
                descendants(groups)
            time.sleep(1)


def supervise(folder, number, fds, command):
    folder, number = Path(folder), int(number)
    active, groups = folder / f"turn-{number}", set()
    signal.signal(signal.SIGTERM, interrupt)
    try:
        save(active / "owner.json", {"pgid": os.getpgrp()})
        with tempfile.TemporaryFile() as said:
            rc = -signal.SIGTERM if (folder / "cancel").exists() else attend(command, active, fds, groups, said)
            clear(groups)
            with suppress(OSError):
                finished(folder, number, said, rc)
        save(folder / "exit.json", {"turn": number, "code": rc, "at": timestamp(instant())})
    except Stopped:
        clear(groups)
        event(folder, "cancelled", number)


def observation(command, request, cwd=None, env=None):
    with tempfile.TemporaryFile() as stdout:
        done = subprocess.run(
            command, input=json.dumps(request).encode(), cwd=cwd, env=env,
            stdout=stdout, stderr=subprocess.DEVNULL, timeout=12, check=False,
        )
        if done.returncode or stdout.tell() > LIMIT:
            raise Unobserved()
        stdout.seek(0)
        observation = decode(stdout.read(LIMIT + 1))
    if not isinstance(observation, dict):
        raise Unobserved()
    return observation


class Lane:
    def __init__(self, job, run, host, command, root):
        self.job, self.run, self.host, self.command, self.root = job, run, host, command, root
        self.task = job["assignment"]
        self.provider = self.task["provider"]
        if not isinstance(self.provider, str) or not self.provider:
            raise ValueError("no provider")
        self.address = {"host": host, "provider": self.provider, "run_id": key(run["run_id"])}
        self.settings = {name: self.task.get(name) for name in ("model", "effort")}
        if any(v is not None and not isinstance(v, str) for v in self.settings.values()):
            raise ValueError("invalid setting")
        self.folder = directory(root / self.address["run_id"])
        self.lock = self.folder / "lock"
        self.note = self.folder / "session.json"
        self.ask = key(job["ask_id"]) if job.get("mode") == "ask" else None

    def handle(self):
        fields = {k: self.state[k] for k in ("session", "account", "turn", "blocked")}
        return {**self.address, **fields, "log": public_log(self.folder)}

    def report(self, status, **fields):
        reply = {"status": status, **fields, "handle": self.handle()}
        if self.ask in self.state["asks"]:
            reply["ask_id"] = self.ask
        return reply

    def save(self, **fields):
        self.state.update(fields)
        save(self.note, self.state)

    def load(self):
        self.state = optional(self.note)
        hint = self.run.get("handle") or {}
        if self.state is None:
            if hint.get("session") or (self.folder / "exit.json").exists() or any(self.folder.glob("turn-*")):
                raise Unobserved()
            self.state = {**self.address, **self.settings, "session": None, "account": None,
                          "turn": 0, "blocked": {}, "asks": []}
            self.save()
        if any(self.state.get(k) != v for k, v in {**self.address, **self.settings}.items()):
            raise Unobserved()
        if any(hint.get(k) not in (None, self.state.get(k)) for k in (*self.address, "session")):
            raise Unobserved()

    def prior(self):
        other = self.task.get("previous_handle") or {}
        if not other.get("session") or any(other.get(k) != self.address[k] for k in ("host", "provider")):
            return None
        previous = key(self.task["previous_run_id"])
        if other.get("run_id") != previous or previous == self.run["run_id"]:
            raise Unobserved()
        note = optional(self.root / previous / "session.json")
        if note is None:
            return None
        if any(note.get(k) != other.get(k) for k in ("run_id", "host", "provider", "session")):
            raise Unobserved()
        return key(note["session"])

    def view(self, session):
        check = {"previous_session": session, "previous_session_dir": str(self.root / ".sessions" / session)} if session else {}
        view = observation([*self.command, "snapshot"], {"host": self.host, "provider": self.provider, "run": self.run, **check})
        if view.get("host", self.host) != self.host:
            raise Unobserved()
        resumable = view.get("resumable", True)
        if type(resumable) is not bool:
            raise Unobserved()
        return view, resumable

    def select(self, current, previous):
        view, resumable = self.view(previous)
        if view.get("available", True) is not True:
            return None, None, False
        now = instant()
        excluded = {k for k, expiry in self.state["blocked"].items()
                    if datetime.fromisoformat(expiry.replace("Z", "+00:00")) > now}
        account = pick(self.provider, view, self.job["accounts"], excluded, now=now)
        return account, current or (previous if resumable else None), account is None

    def launch(self, action, fd):
        if self.job["mode"] == "finish":
            return self.report("cancelled", reason="마무리 중에는 새 회차를 시작하지 않습니다.")
        current = self.state["session"]
        previous = self.prior() if not current else None
        sessions = directory(self.root / ".sessions")
        with ExitStack() as locks:
            prior_fd = None
            if previous:
                prior_fd = locks.enter_context(locked(sessions / previous / "lock", block=False))
                if prior_fd is None:
                    raise Unobserved()
            account, sid, limited = self.select(current, previous)
            if account is None:
                return self.report("pending", started=False, limited=limited, check_after_s=WAIT_S,
                                   reason="사용 가능한 계정 또는 레인 자리가 없습니다.")
            reuse = sid is not None
            sid = sid or str(uuid.uuid4())
            store = directory(sessions / sid)
            identity = prior_fd if previous == sid else locks.enter_context(locked(store / "lock", block=False))
            if identity is None:
                raise Unobserved()
            turn = self.state["turn"] + 1
            accepted = self.state["asks"] + ([self.ask] if self.ask and self.ask not in self.state["asks"] else [])
            self.save(turn=turn, session=sid, account=account, asks=accepted)
            active = self.folder / f"turn-{turn}"
            active.mkdir(mode=0o700)
            directory(active / "outputs")
            request = {"assignment": self.task, "run": self.run, "say": self.job.get("say")}
            save(active / "input.json", request)
            write(active / "assignment.md",
                  f"Write the final JSON submission to this exact file: {active / 'result.json'}. "
                  f"Put produced files under {active / 'outputs'}. The working tree is separate. "
                  "Use the supplied submit form. For commit outputs give the pushed branch tip; for file "
                  "outputs give the path under the stated outputs directory. Do not include credentials.\n\n"
                  + json.dumps(request, ensure_ascii=False, indent=2))
            args = [*self.command, action if action == "ask" else ("resume" if reuse else "start"),
                    "--host", self.host, "--provider", self.provider, "--session", sid, "--account", account]
            for k, v in self.settings.items():
                if v:
                    args.extend((f"--{k}", v))
            fds = f"{fd},{identity}"
            env = {**os.environ, "ADK_LANE_LOCK_FDS": fds, "ADK_LANE_SESSION_DIR": str(store)}
            detached = [sys.executable, "-B", str(Path(__file__).resolve()), "--supervise",
                        str(self.folder), str(turn), fds, *args]
            event(self.folder, "dispatch", turn)
            subprocess.Popen(
                detached, cwd=active, env=env, pass_fds=(fd, identity), start_new_session=True,
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
        return self.report("pending")

    def exit_code(self, end):
        code = end["code"]
        if code == 71:
            sid = key(self.state["session"])
            args = [*self.command, "inspect", "--host", self.host, "--provider", self.provider,
                    "--session", sid, "--account", self.state["account"]]
            for k, v in self.settings.items():
                if v:
                    args.extend((f"--{k}", v))
            active = self.folder / f"turn-{self.state['turn']}"
            env = {**os.environ, "ADK_LANE_SESSION_DIR": str(self.root / ".sessions" / sid)}
            code = observation(args, {}, cwd=active, env=env).get("code")
            if type(code) is not int or code not in (0, 1, 65, TARGET_CHANGED, 75):
                raise Unobserved()
            save(self.folder / "exit.json", {**end, "code": code})
            event(self.folder, "inspect", end["turn"], f" code={code}")
        return code

    def stop(self, fd):
        marker = self.folder / "cancel"
        was = marker.is_file()
        if not was:
            save(marker, {"turn": self.state["turn"]})
        if fd is not None:
            return self.report("cancelled", reason="세션이 더 이상 실행 중이지 않습니다.")
        owner = optional(self.folder / f"turn-{self.state['turn']}" / "owner.json") or {}
        group = owner.get("pgid")
        if owns_group(group, self.lock):
            try:
                supervised = os.getpgid(group) == group
            except ProcessLookupError:
                supervised = False
            try:
                os.killpg(group, signal.SIGKILL if was and not supervised else signal.SIGTERM)
            except ProcessLookupError:
                pass
        return self.report("pending", check_after_s=5)

    def output(self, turn):
        try:
            output = read(self.folder / f"turn-{turn}" / "result.json")
        except (OSError, ValueError, UnicodeError):
            output = None
        if not isinstance(output, dict) or output.get("status") not in (
            "ok", "failed", "needs_decision", "pending", "exception"
        ):
            return self.report("invalid_result", reason="종료됐지만 올바른 result.json이 없습니다.")
        output = {k: v for k, v in output.items() if k not in ("handle", "started", "limited", "ask_id")}
        if output["status"] == "pending":
            delay = output.get("check_after_s", 60)
            if type(delay) is not int or not 1 <= delay <= 2**32 - 1:
                return self.report("invalid_result", reason="결과의 확인 간격이 올바르지 않습니다.")
            reply = self.report("pending", started=False, check_after_s=delay,
                                reason=str(output.get("reason", ""))[:256])
            if "risk_tier" in output:
                if output["risk_tier"] not in ("risk-low", "risk-mid"):
                    return self.report("invalid_result", reason="결과의 risk_tier는 risk-low나 risk-mid여야 합니다.")
                reply["risk_tier"] = output["risk_tier"]
            reply["handle"]["deferred_turn"] = turn
            return reply
        return {**self.report(output["status"]), **output}

    def run_once(self):
        with locked(self.folder / "request.lock"):
            self.load()
            with locked(self.lock, block=False) as fd:
                if self.job["mode"] == "cancel" or (self.folder / "cancel").exists():
                    return self.stop(fd)
                if fd is None:
                    return self.report("pending")
                turn = self.state["turn"]
                if not turn:
                    if self.ask:
                        raise Unobserved()
                    return self.launch("start", fd)
                exit_note = optional(self.folder / "exit.json") or {}
                if exit_note.get("turn") == turn:
                    code = self.exit_code(exit_note)
                elif self.view(key(self.state["session"]))[1]:
                    code = 65
                else:
                    return self.report("orphaned", reason="잠금이 풀렸지만 종료 기록도, 다시 물을 세션도 없습니다.")
                if code == 75:
                    if self.state.get("quota_turn") != turn:
                        until = datetime.fromisoformat(exit_note["at"].replace("Z", "+00:00")) + timedelta(hours=1)
                        blocked = {**self.state["blocked"], self.state["account"]: timestamp(until)}
                        self.save(quota_turn=turn, blocked=blocked)
                    return self.launch("ask" if self.ask and self.ask not in self.state["asks"] else "resume", fd)
                if code == TARGET_CHANGED:
                    return self.report("errored", reason="심사하는 동안 대상 파일이 바뀌어 결과를 받지 않았습니다. 새로 심사합니다.")
                if code not in (0, 65):
                    return self.report("errored", reason=f"레인 실행이 종료 코드 {code}로 끝났습니다.")
                if self.ask and self.ask not in self.state["asks"]:
                    return self.launch("ask", fd)
                if code == 65:
                    return self.report("invalid_result", reason="세션은 종료됐지만 올바른 제출이 없습니다.")
                reply = self.output(turn)
                hint = self.run.get("handle") or {}
                if reply["handle"].get("deferred_turn") == turn and hint.get("deferred_turn") == turn:
                    return self.launch("resume", fd)
                return reply


def main():
    os.umask(0o077)
    if sys.argv[1:2] == ["--supervise"]:
        folder, turn, numbers, *args = sys.argv[2:]
        supervise(folder, turn, tuple(map(int, numbers.split(","))), args)
        return
    host, program, location, *args = sys.argv[1:]
    if host not in ("mac", "wsl") or not Path(program).is_absolute() or not Path(location).is_absolute():
        raise ValueError("invalid registered lane")
    root = directory(Path(location)).resolve()
    raw = sys.stdin.buffer.read(LIMIT + 1)
    if len(raw) > LIMIT:
        raise ValueError("oversize request")
    job = decode(raw)
    if job.get("mode") not in ("run", "ask", "finish", "cancel") or len(job["runs"]) != 1:
        raise ValueError("invalid lane request")
    run = job["runs"][0]
    results = {}
    try:
        results[key(run["run_id"])] = Lane(job, run, host, [program, *args], root).run_once()
    except (Unobserved, OSError, KeyError, TypeError, ValueError, AttributeError, subprocess.TimeoutExpired):
        pass
    json.dump({"results": results}, sys.stdout, allow_nan=False)


if __name__ == "__main__":
    main()
