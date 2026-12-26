#!/usr/bin/env python3
import argparse
import importlib.util
import hashlib
import fnmatch
import fcntl
import json
import os
from pathlib import Path
import re
import shlex
import signal
import subprocess
import stat
import sys
import tempfile
import time
import uuid
from datetime import datetime, timezone
from lane_accounts import _id, _instant, _number
from lane_session import REASON, read as load


FIELDS = (
    "id", "kind", "enabled", "relogin", "work", "weekly_pct", "session_pct",
    "weekly_reset_at", "session_reset_at", "work_weekly_cap", "work_session_cap",
)
SEAT_S = 8
LINGER_S = 60
TARGET_CHANGED = 73
LIST_MERGE = Path(__file__).resolve().parent / "ci" / "list_merge.py"


def absolute(value):
    path = Path(value)
    if not path.is_absolute():
        raise ValueError("registration path must be absolute")
    return path


class Unobservable(ValueError):
    pass


def save(path, data):
    temp = path.with_name(path.name + "." + uuid.uuid4().hex + ".part")
    with temp.open("x") as out:
        json.dump(data, out)
        out.flush()
        os.fsync(out.fileno())
    temp.replace(path)
    fd = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def helper(path):
    spec = importlib.util.spec_from_file_location("registered_lane_helper", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def physical_host():
    platform = os.uname()
    if platform.sysname == "Darwin":
        return "mac"
    kernel = (platform.release + " " + platform.version).lower()
    if platform.sysname == "Linux" and ("microsoft" in kernel or "wsl" in kernel):
        return "wsl"
    return None


def require_engine(args, provider):
    if not args.engine or not args.engine.is_file():
        raise ValueError("missing registered foreground engine")
    if provider == "codex" and not (args.codex_bin and args.codex_bin.is_file()):
        raise ValueError("missing registered Codex launcher")


def ask_seat(command):
    with tempfile.TemporaryFile("w+", encoding="utf-8", errors="replace") as said:
        try:
            child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=said,
                                     stderr=subprocess.STDOUT, start_new_session=True)
        except OSError as error:
            return False, f"seat command did not start: {error.strerror}"
        try:
            code = child.wait(timeout=SEAT_S)
        except subprocess.TimeoutExpired:
            os.killpg(child.pid, signal.SIGKILL)
            child.wait()
            return False, f"seat command gave no answer in {SEAT_S}s"
        said.seek(0)
        lines = said.read(65536).split("\n")
    spoken = [line.strip() for line in lines if line.strip()]
    return code == 0, spoken[-1][:256] if spoken else f"seat command exited {code}"


def supply_capacity(args, call):
    names = {"provider": call["provider"], "role": args.role or get_role(call), "host": args.machine}
    command = [part.format(**names) for part in shlex.split(args.seat_cmd)]
    absolute(command[0])
    available, reason = ask_seat(command)
    now = datetime.now(timezone.utc).isoformat()
    try:
        source = load(args.snapshot_file)
    except FileNotFoundError:
        source = {"available": True}
    if "accounts" not in source:
        source["observed_at"] = now
    source["capacity"] = {"available": available, "observed_at": now, "reason": reason}
    save(args.snapshot_file, source)
    return available


def snapshot(args, call):
    provider = call["provider"]
    if provider not in ("claude", "codex"):
        raise ValueError("unregistered provider")
    require_engine(args, provider)
    if not args.snapshot_file:
        raise ValueError("missing registered host snapshot")
    if args.seat_cmd and not supply_capacity(args, call):
        return {"host": args.machine, "available": False, "accounts": []}
    source = load(args.snapshot_file)
    observed = _instant(source.get("observed_at"))
    now = datetime.now(timezone.utc)
    if observed is None or not 0 <= (now - observed).total_seconds() <= 300:
        raise ValueError("host snapshot is not fresh")
    capacity = source.get("capacity", {})
    available = source.get("available") is True and capacity.get("available", True) is True
    if provider == "codex":
        ready = available
        return {"host": args.machine, "available": ready,
                "accounts": [{"id": provider, "kind": "unmanaged",
                              "enabled": ready, "relogin": False, "work": False}]}
    records = source["accounts"]
    clean = []
    for record in records:
        selected = {}
        for key in FIELDS:
            value = record.get(key)
            valid = (
                _id(value) if key == "id" else
                value in ("subscription", "api_key") if key == "kind" else
                type(value) is bool if key in ("enabled", "relogin", "work") else
                value is None or _instant(value) is not None if key.endswith("_at") else
                _number(value)
            )
            if valid:
                selected[key] = value
        clean.append(selected)
    if not all(_id(record.get("id")) for record in clean) or len({record["id"] for record in clean}) != len(clean):
        raise ValueError("invalid or duplicate account ID")
    result = {"host": args.machine, "available": available, "accounts": clean}
    if "order" in source:
        if not all(_id(item) for item in source["order"]):
            raise ValueError("invalid account order")
        result["order"] = source["order"]
    if type(source.get("live_cap")) is int and source["live_cap"] > 0:
        result["live_cap"] = source["live_cap"]
    if "coordinator_running" in source:
        running = source["coordinator_running"]
        if not all(_id(key) and type(value) is int and value >= 0 for key, value in running.items()):
            raise ValueError("invalid coordinator counts")
        result["coordinator_running"] = running
    return result


def native_uuid(value):
    return str(uuid.UUID(value)) == value


def identity(folder, provider, args):
    if provider == "claude":
        logs = [folder / "native.log"]
        pattern = re.compile(r"^# session=([0-9a-f-]{36})(?: |$)")
    else:
        logs = [folder / "native.log"]
        pattern = re.compile(r"^session id: ([0-9a-f-]{36})$")
    found = set()
    for log in logs:
        if not log.is_file() or log.is_symlink():
            continue
        with log.open(encoding="utf-8", errors="replace") as source:
            for _ in range(64):
                line = source.readline(65536)
                if not line or len(line) >= 65536:
                    break
                line = line.rstrip("\r\n")
                match = pattern.match(line)
                if match:
                    found.add(match[1])
                    break
                if provider == "claude" and not line.startswith("#"):
                    break
                if provider != "claude" and line.strip() in ("user", "assistant", "exec"):
                    break
    return next(iter(found)) if len(found) == 1 and native_uuid(next(iter(found))) else None


def strict_records(registry, native, provider):
    def entries(parent, parts):
        if not parts:
            try:
                return stat.S_ISREG(parent.stat().st_mode)
            except (FileNotFoundError, NotADirectoryError):
                return False
        part, rest = parts[0], parts[1:]
        if not any(mark in part for mark in "*?["):
            return entries(parent / part, rest)
        try:
            with os.scandir(parent) as items:
                children = [Path(item.path) for item in items if fnmatch.fnmatchcase(item.name, part)]
        except (FileNotFoundError, NotADirectoryError):
            return False
        return any(entries(child, rest) for child in children)

    return any(entries(registry.HOME, Path(pattern.format(native)).parts)
               for pattern in registry.RECORDS[provider])


def resume_snapshot(args, call, view):
    if "previous_session" not in call and "previous_session_dir" not in call:
        return view
    session = call["previous_session"]
    folder = absolute(call["previous_session_dir"])
    if not native_uuid(session) or folder.name != session or folder.parent.name != ".sessions" or folder.resolve() != folder:
        raise ValueError("unverified previous session")
    def settled_store():
        info, lock = folder.lstat(), (folder / "lock").lstat()
        if (not stat.S_ISDIR(info.st_mode) or not stat.S_ISREG(lock.st_mode)
                or any(item.st_uid != os.getuid() or item.st_mode & 0o022 for item in (info, lock))):
            raise ValueError("unverified previous session store")
    settled_store()
    try:
        prior = load(folder / "native.json")
    except FileNotFoundError:
        settled_store()
        view["resumable"] = False
        return view
    if prior["host"] != args.machine or prior["provider"] != call["provider"]:
        raise ValueError("previous session registration mismatch")
    actual = identity(Path(prior["generation"]), call["provider"], args)
    native = prior.get("native") or actual
    if native is None or prior.get("refused"):
        view["resumable"] = False
        return view
    if not native_uuid(native) or (actual and actual != native):
        raise ValueError("previous native session unconfirmed")
    registry = helper(args.host_helper)
    view["resumable"] = strict_records(registry, native, call["provider"])
    return view


def git(cwd, *command):
    return subprocess.run(["git", "-C", cwd, *command], check=True,
                          capture_output=True, text=True, timeout=30).stdout.strip()


def advance(tree, base, expected, issue):
    if git(tree, "status", "--porcelain"):
        git(tree, "add", "--all")
        git(tree, "commit", "-m", f"WIP Refs #{issue}" if issue else "WIP")
    driver = []
    if LIST_MERGE.is_file():
        command = shlex.join([sys.executable, "-B", str(LIST_MERGE)]).replace("%", "%%")
        driver = ["-c", f"merge.agentdesk-list.driver={command} %O %A %B %P"]
    try:
        git(tree, *driver, "merge", "--no-edit", expected)
    except subprocess.SubprocessError:
        conflicts = git(tree, "diff", "--name-only", "--diff-filter=U").splitlines()
        git(tree, "merge", "--abort")
        raise ValueError(f"could not merge {base}; conflicts: {', '.join(conflicts) or 'none'}") from None


def private_root(path):
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = path.lstat()
    if path.resolve() != path or not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o022:
        raise ValueError("untrusted registered worktree root")
    return path


def worktree(args, call, role):
    assignment = call["assignment"]
    repo = assignment["repo"].split("/")[-1].lower()
    if not re.fullmatch(r"[a-z0-9][a-z0-9_.-]*", repo):
        raise ValueError("invalid repository name")
    clone = args.clone_root / repo
    root = private_root(args.workspace_root)
    branch = assignment.get("branch") if role == "implementation" else None
    base = assignment.get("base") or "origin/main"
    if (branch and (not isinstance(branch, str) or branch.startswith("-"))) or not isinstance(base, str) or base.startswith("-"):
        raise ValueError("invalid branch or base")
    if clone.resolve() != clone or not clone.is_dir():
        raise ValueError("untrusted registered clone")
    origin = git(clone, "remote", "get-url", "origin")
    match = re.fullmatch(r"(?:https?://|ssh://(?:git@)?|git@)([^/:]+)[:/](.+)", origin)
    if not match or match[1].lower() != args.repo_host.lower() or match[2].removesuffix(".git").lower() != assignment["repo"].lower():
        raise ValueError("registered clone origin mismatch")
    common = Path(git(clone, "rev-parse", "--path-format=absolute", "--git-common-dir")).resolve()
    tree = root / args.session
    lease = None
    if branch:
        git(clone, "check-ref-format", "refs/heads/" + branch)
        writer = "writer-" + hashlib.sha256((assignment["repo"].lower() + ":" + branch).encode()).hexdigest()
        tree = root / writer
        lease = os.open(root / (writer + ".lock"), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
    if tree.is_symlink():
        raise ValueError("untrusted worktree alias")
    if not tree.exists():
        helper(args.host_helper).checkout(clone, tree, branch, base)
    if (not tree.is_dir() or tree.resolve() != tree or
            Path(git(tree, "rev-parse", "--show-toplevel")).resolve() != tree or
            Path(git(tree, "rev-parse", "--path-format=absolute", "--git-common-dir")).resolve() != common):
        raise ValueError("worktree does not belong to registered clone")
    head = git(tree, "rev-parse", "HEAD")
    expected = git(clone, "rev-parse", "--verify", base + "^{commit}")
    actual_branch = git(tree, "rev-parse", "--abbrev-ref", "HEAD")
    if branch:
        if actual_branch != branch:
            raise ValueError("registered worktree branch mismatch")
        if args.action == "start":
            advance(tree, base, expected, call["run"]["item"]["issue"])
    elif actual_branch != "HEAD":
        raise ValueError("registered detached worktree branch mismatch")
    elif head != expected:
        if args.action == "start" or git(tree, "status", "--porcelain"):
            raise ValueError("registered detached worktree revision mismatch")
        git(tree, "checkout", "--detach", expected)
        if git(tree, "rev-parse", "HEAD") != expected:
            raise ValueError("registered detached worktree revision not advanced")
    return tree, lease


def output_contract(call):
    submit = call.get("run", {}).get("submit") or {}
    if "outputs" in submit:
        return submit["outputs"], False
    candidates = submit.get("candidates")
    if isinstance(candidates, list) and candidates:
        return candidates[0]["outputs"], True
    return None, False


def get_role(call):
    outputs = output_contract(call)[0] or {}
    if "commit" in outputs.values():
        return "implementation"
    return "design" if outputs else "review"


def lock_fds():
    fds = os.environ.get("ADK_LANE_LOCK_FDS", "")
    return tuple(int(fd) for fd in fds.split(",") if fd)


def verify_result(args, cwd, tree, call):
    path = cwd / "result.json"
    if not path.is_file() or path.is_symlink():
        return
    try:
        data = load(path)
        if data.get("status") != "ok":
            return
        required, multi = output_contract(call)
        if required is None:
            return
        candidates = data["candidates"] if multi else [data]
        if not isinstance(candidates, list) or not candidates:
            raise ValueError("missing candidate outputs")
        for candidate in candidates:
            made = candidate.get("outputs") or {}
            if set(made) != set(required):
                raise ValueError("candidate outputs mismatch")
            verify_outputs(args, cwd, tree, call, required, made)
            candidate["outputs"] = made
        temp = cwd / "verified-result.json"
        save(temp, data)
        temp.replace(path)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError):
        path.rename(cwd / "invalid-submission.json")


def verify_outputs(args, cwd, tree, call, required, made):
    for name, kind in required.items():
        value = made.get(name)
        if kind == "commit":
            branch = call["assignment"]["branch"]
            remote = subprocess.run(["git", "-C", tree, "ls-remote", "--", "origin", "refs/heads/" + branch],
                                    capture_output=True, text=True, timeout=30, check=True).stdout
            if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{40}", value) or remote.split() != [value, "refs/heads/" + branch]:
                raise ValueError("commit output does not match the remote branch tip")
        elif kind == "file":
            if not args.artifact_cli or not args.artifact_agent:
                raise ValueError("missing file artifact registration")
            file = cwd / value
            physical = file.resolve()
            outputs = cwd / "outputs"
            if outputs.resolve() != outputs or outputs not in physical.parents or not physical.is_file() or file.absolute() != physical:
                raise ValueError("file artifact escaped this turn")
            put = subprocess.run([args.artifact_cli, "project", "artifact", "put",
                                  "--agent", args.artifact_agent, physical], capture_output=True,
                                 text=True, timeout=120, check=True)
            hash_value = json.loads(put.stdout)["artifact"]["hash"]
            if hash_value != "sha256:" + file_hash(physical):
                raise ValueError("stored artifact did not match submitted file")
            made[name] = hash_value


def exact_launch(cwd, args, model, effort):
    if args.provider != "claude":
        return True
    with (cwd / "native.log").open(encoding="utf-8", errors="replace") as log:
        launched = log.readline().strip()
    return all(re.search(r"(?:^| )" + name + "=" + re.escape(value) + r"(?: |$)", launched)
               for name, value in (("acct", args.account), ("model", model), ("effort", effort))
               if value is not None)



def report_shape(cwd, call):
    try:
        data = load(cwd / "result.json")
        if not isinstance(data, dict) or data.get("status") not in ("ok", "failed", "pending", "needs_decision", "exception"):
            return False
        required, multi = output_contract(call)
        if data["status"] != "ok" or required is None:
            return True
        candidates = data["candidates"] if multi else [data]
        return bool(candidates) and all(set(candidate.get("outputs", {})) == set(required) for candidate in candidates)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False

def attend(child, cwd, call):
    while True:
        try:
            return child.wait(timeout=1)
        except subprocess.TimeoutExpired:
            if report_shape(cwd, call) and time.time() - (cwd / "result.json").stat().st_mtime >= LINGER_S:
                child.terminate()
                return 0


def file_hash(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_state(tree):
    listed = subprocess.run(["git", "-C", tree, "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
                            check=True, capture_output=True, timeout=30).stdout
    state = hashlib.sha256(git(tree, "rev-parse", "HEAD").encode())
    for name in sorted(set(listed.split(b"\0")) - {b""}):
        path = tree / os.fsdecode(name)
        inside = path.rglob("*") if path.is_dir() and not path.is_symlink() else ()
        for file in (path, *sorted(each for each in inside if ".git" not in each.relative_to(path).parts)):
            try:
                mode = file.lstat().st_mode
                held = os.readlink(file) if stat.S_ISLNK(mode) else file_hash(file) if stat.S_ISREG(mode) else ""
            except (FileNotFoundError, NotADirectoryError):
                mode, held = 0, ""
            state.update(ascii((str(file), mode, held)).encode())
    return state.hexdigest()


def target_changed(args, note):
    if not note.exists():
        return False
    try:
        return load(note)["state"] != tree_state(args.workspace_root / args.session)
    except (OSError, ValueError, subprocess.SubprocessError):
        return True


def refuse(binding):
    save(binding, {**load(binding), "refused": True})
    return TARGET_CHANGED


def inspect(args):
    cwd = Path.cwd()
    if args.host != args.machine or not native_uuid(args.session):
        return 71
    binding = absolute(os.environ["ADK_LANE_SESSION_DIR"]) / "native.json"
    if target_changed(args, cwd.parent / "reviewed.json"):
        print(json.dumps({"code": refuse(binding)}))
        return 0
    prior = load(binding)
    receipt = load(cwd / "native-completion.json")
    if (prior["host"], prior["provider"], prior["generation"], prior["account"]) != (
            args.machine, args.provider, str(cwd), args.account):
        return 71
    if receipt["code"] != 0 or receipt["session"] != args.session or receipt["account"] != args.account:
        return 71
    native = identity(cwd, args.provider, args)
    if not native or prior.get("native") not in (None, native) or not strict_records(helper(args.host_helper), native, args.provider):
        return 71
    if not exact_launch(cwd, args, receipt["model"], receipt["effort"]):
        return 71
    required, multi = output_contract(load(cwd / "input.json"))
    if required and any(kind != "data" for kind in required.values()):
        return 71
    data = load(cwd / "result.json")
    if (not isinstance(data, dict) or data.get("status") not in ("ok", "failed", "pending", "needs_decision", "exception")):
        return 71
    if data["status"] == "ok" and required is not None:
        candidates = data["candidates"] if multi else [data]
        if not candidates or any(set(candidate.get("outputs", {})) != set(required) for candidate in candidates):
            return 71
    print(json.dumps({"code": 0}))
    return 0


def quota_cursor(args, registered, native):
    if args.provider != "claude":
        return None
    try:
        from lane_quota import before
        return before(registered.records(native, args.provider) if native else [])
    except (ImportError, OSError, ValueError, TypeError):
        return None


def quota_verified(args, registered, native, cursor, start_at):
    if cursor is None or not native:
        return False
    try:
        from lane_quota import exhausted
        return exhausted(registered.records(native, args.provider), cursor, native, start_at)
    except (ImportError, OSError, ValueError, TypeError):
        return False

def run(args):
    if args.host != args.machine or args.provider not in ("claude", "codex"):
        raise Unobservable("unregistered host or provider")
    require_engine(args, args.provider)
    if not native_uuid(args.session) or not _id(args.account):
        raise ValueError("invalid session or account")
    cwd = Path.cwd()
    binding = absolute(os.environ["ADK_LANE_SESSION_DIR"]) / "native.json"
    binding.parent.mkdir(parents=True, exist_ok=True)
    registered = helper(args.host_helper)
    current = {"host": args.machine, "provider": args.provider}
    native = None
    if args.action == "start":
        if binding.exists() or binding.is_symlink():
            raise Unobservable("logical session already reserved")
    else:
        try:
            prior = load(binding)
            if any(prior.get(key) != value for key, value in current.items()):
                raise Unobservable("native session belongs to another host/provider")
            source_native = identity(Path(prior["generation"]), args.provider, args)
            native = prior.get("native") or source_native
            if source_native and native != source_native:
                raise Unobservable("native session identity conflict")
            if not native or not registered.records(native, args.provider):
                raise Unobservable("native session unconfirmed; no replacement launch")
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            raise Unobservable("native session binding unconfirmed") from None
    call = load(cwd / "input.json")
    role = args.role or get_role(call)
    if role not in ("implementation", "design", "review"):
        raise ValueError("unregistered lane role")
    reviewed = cwd.parent / "reviewed.json"
    if target_changed(args, reviewed):
        return refuse(binding)
    if reviewed.exists():
        call["assignment"]["base"] = load(reviewed)["head"]
    tree, lease = worktree(args, call, role)
    if role == "review" and not reviewed.exists():
        save(reviewed, {"head": git(tree, "rev-parse", "HEAD"), "state": tree_state(tree)})
    env = dict(os.environ)
    for key in ("LEG_RESUME", "LEG_RESUME_ACCT", "DRY", "LEG_DRY_RUN", "TMUX", "TMUX_PANE"):
        env.pop(key, None)
    env.update(LEG_HOST=args.machine, LEG_RESUME_ACCT=args.account,
               LEG_KEY=cwd.parent.name, DESIGN_SEND_KEY=cwd.parent.name,
               ADK_WORKER_SANDBOX="1")
    cmd = ["bash", args.engine, "run", args.provider, cwd / "assignment.md",
           cwd / ("result.json" if args.provider == "claude" else "last.txt"), tree,
           "--log", cwd / "native.log", "--host", args.machine, "--role", role]
    for key, value in (("model", args.model), ("effort", args.effort)):
        if value is not None:
            cmd += ["--" + key, value]
    if args.provider == "claude":
        cmd += ["--acct", args.account]
    else:
        cmd += ["--bin", args.codex_bin]
    if native:
        cmd += ["--resume", native]
    save(binding, {**current, "generation": str(cwd), "account": args.account, "native": native})
    cursor = quota_cursor(args, registered, native)
    start_at = datetime.now(timezone.utc)
    fds = lock_fds() + ((lease,) if lease is not None else ())
    args.provider_attempted = True
    child = subprocess.Popen(cmd, cwd=tree, env=env, stdin=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, pass_fds=fds)
    code = attend(child, cwd, call)
    save(cwd / "native-completion.json", {"code": code, "session": args.session,
                                           "account": args.account, "model": args.model, "effort": args.effort})
    actual = identity(cwd, args.provider, args)
    if actual and native and actual != native:
        return 71
    if actual and registered.records(actual, args.provider):
        save(binding, {**current, "generation": str(cwd), "account": args.account, "native": actual})
    if actual and not exact_launch(cwd, args, args.model, args.effort):
        return 71
    if code == 255:
        return 71
    if target_changed(args, reviewed):
        return refuse(binding)
    if code and quota_verified(args, registered, actual, cursor, start_at):
        return 75
    if code:
        return 65 if actual and registered.records(actual, args.provider) and not report_shape(cwd, call) else 1
    if not actual or not registered.records(actual, args.provider):
        return 71
    verify_result(args, cwd, tree, call)
    return 0


def explain(error):
    if isinstance(error, subprocess.CalledProcessError):
        words = [str(word) for word in error.cmd]
        named = "git " + words[3] if words[:2] == ["git", "-C"] else Path(words[0]).name
        text = f"{named} exited {error.returncode}"
    elif isinstance(error, subprocess.TimeoutExpired):
        text = "command timed out"
    else:
        text = getattr(error, "strerror", None) or str(error)
    print(REASON + " ".join(f"{type(error).__name__}: {text}".split())[:512], file=sys.stderr)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--machine", choices=("mac", "wsl"), required=True)
    for key in ("engine", "codex-bin", "host-helper", "snapshot-file", "clone-root", "workspace-root", "artifact-cli"):
        p.add_argument("--" + key, type=absolute)
    p.add_argument("--artifact-agent")
    p.add_argument("--seat-cmd")
    p.add_argument("--repo-host", default="github.com")
    p.add_argument("action", choices=("snapshot", "start", "resume", "ask", "inspect"))
    for key in ("host", "provider", "session", "account", "model", "effort", "role"):
        p.add_argument("--" + key)
    args = p.parse_args()
    args.provider_attempted = False
    try:
        if physical_host() != args.machine:
            return 71
        if args.action == "snapshot":
            call = json.load(sys.stdin)
            if call["host"] != args.machine or call["provider"] not in ("claude", "codex"):
                raise ValueError("unregistered host or provider")
            print(json.dumps(resume_snapshot(args, call, snapshot(args, call))))
            return 0
        if args.action == "inspect":
            return inspect(args)
        if not (args.host_helper and args.workspace_root and args.clone_root):
            raise ValueError("missing host worktree registration")
        return run(args)
    except Unobservable as error:
        explain(error)
        return 71
    except (OSError, ValueError, KeyError, TypeError, AttributeError, SystemExit, subprocess.SubprocessError) as error:
        explain(error)
        return 71 if args.action in ("snapshot", "inspect") or args.provider_attempted else 66


if __name__ == "__main__":
    sys.exit(main())
