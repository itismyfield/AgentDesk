#!/usr/bin/env bash
set -euo pipefail
export GH_HOST=github.com GH_PROMPT_DISABLED=1 GIT_TERMINAL_PROMPT=0
exec python3 -IB - "$(dirname "$0")" <<'PY'
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid

sys.path.insert(0, str(Path(sys.argv[1]).resolve()))
import install_runtime_assets as assets
import release_source as source
import verify_release_artifacts as verify

repo = "itismyfield/AgentDesk"
unit = "agentdesk-dcserver.service"
root = Path(os.environ["AGENTDESK_ROOT_DIR"])
binary = root / "bin/agentdesk"
manifest = root / "runtime/release-source.json"
files = [binary, source.sidecar(binary), manifest]
ledger = root / "runtime/install-assets.json"
state = root / "runtime/wsl-follow.json"
previous = root / "bin/.wsl-previous"
hub = os.getenv("AGENTDESK_WSL_HUB_URL", "")
macs = os.getenv("AGENTDESK_WSL_MACS", "").split()
node = os.getenv("AGENTDESK_WSL_NODE_ID", "")
notify_socket = os.environ.pop("NOTIFY_SOCKET", "")
released = False
unavailable = (subprocess.SubprocessError, ValueError, KeyError, TypeError)


def run(*cmd, body=None, timeout=45, env=None):
    return subprocess.run(cmd, input=body, text=True, check=True, stdout=subprocess.PIPE,
                          timeout=timeout, env=env, stderr=subprocess.PIPE).stdout.strip()


def api(path, remote=True):
    env = os.environ.copy()
    env.pop("AGENTDESK_API_URL", None)
    if remote:
        env["AGENTDESK_API_URL"] = hub
    saved = previous / "bin/agentdesk"
    cli = saved if saved.exists() else binary
    return json.loads(run(cli, "api", "GET", "/api/" + path, env=env, timeout=15))


def snapshot(require_target=True, remote=True):
    if not node or len(macs) != 2 or len(set(macs + [node])) != 3 or not hub.startswith(("https://", "http://")):
        raise ValueError("configure two Macs, the local node and the hub")
    data = api("cluster/nodes", remote)
    if data.get("session_owner_error"):
        raise ValueError("active session counts unavailable")
    rows = {row["instance_id"]: row for row in data["nodes"]}
    if not require_target:
        return None, rows.get(node, {})
    commits = {rows[key]["running_build"]["source_sha"] for key in macs if rows[key]["status"] == "online"}
    if len(commits) != 1 or any(rows[key]["status"] != "online" for key in macs):
        raise ValueError("Mac nodes offline or running different builds")
    sha = commits.pop()
    if not source.SOURCE.fullmatch(sha or ""):
        raise ValueError("Mac source unverified")
    return sha, rows.get(node, {})


def cluster():
    for attempt in range(6):
        try:
            return snapshot()
        except unavailable:
            ready()
            if attempt == 5:
                raise
            time.sleep(5)


def github(path, **payload):
    cmd = ["gh", "api", "-H", "X-GitHub-Api-Version: 2026-03-10", f"repos/{repo}/{path}"]
    if payload:
        return json.loads(run(*cmd, "-X", "POST", "--input", "-", body=json.dumps(payload)))
    return json.loads(run(*cmd))


def cleanup():
    if not state.exists():
        return
    record = json.loads(state.read_text())
    branch = record.get("branch")
    if not branch:
        return
    sha = record["sha"]
    if not source.SOURCE.fullmatch(sha) or not re.fullmatch(r"wsl-follow-[0-9a-f]{32}-" + sha, branch):
        raise ValueError("unrecognized temporary branch")
    ref = "refs/heads/" + branch
    refs = github("git/matching-refs/heads/" + branch)
    if any(r["ref"] == ref and r["object"]["sha"] == sha for r in refs):
        with tempfile.TemporaryDirectory() as bare:
            run("git", "init", "--quiet", "--bare", bare)
            run("git", "-C", bare, "-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential",
                "push", "--force-with-lease=" + ref + ":" + sha, f"https://github.com/{repo}.git", ":" + ref)
    record.pop("run_id", None)
    record.pop("branch")
    source.write(state, record)


def eligible(row, sha):
    return (row["repository"]["full_name"] == row["head_repository"]["full_name"] == repo
            and row["path"] == ".github/workflows/release.yml" and row["name"] == "Release"
            and row["event"] in ("workflow_dispatch", "push") and row["head_sha"] == sha
            and row["status"] == "completed" and row["conclusion"] == "success"
            and type(row["id"]) is int and row["id"] > 0)


def watch(sha, branch, rid):
    if type(rid) is not int or rid < 1:
        raise ValueError("invalid release run ID")
    ready()
    try:
        run("gh", "run", "watch", str(rid), "--repo", repo, "--interval", "20", "--exit-status", timeout=10800)
    except subprocess.SubprocessError:
        if github(f"actions/runs/{rid}")["status"] == "completed":
            cleanup()
        raise
    row = github(f"actions/runs/{rid}")
    cleanup()
    if not (eligible(row, sha) and row["id"] == rid and row["head_branch"] == branch
            and row["event"] == "workflow_dispatch"):
        raise ValueError("release run mismatch")
    return rid


def release(sha):
    record = json.loads(state.read_text()) if state.exists() else {}
    if record.get("run_id") and record["sha"] == sha:
        return watch(sha, record["branch"], record["run_id"])
    cleanup()
    workflow = "actions/workflows/release.yml"
    artifact = "agentdesk-" + verify.LINUX
    for row in github(f"{workflow}/runs?head_sha={sha}&status=success")["workflow_runs"]:
        if eligible(row, sha):
            items = github(f"actions/runs/{row['id']}/artifacts?name={artifact}")["artifacts"]
            if any(item["name"] == artifact and not item["expired"] for item in items):
                return row["id"]
    branch = f"wsl-follow-{uuid.uuid4().hex}-{sha}"
    source.write(state, dict(sha=sha, branch=branch))
    try:
        try:
            github("git/refs", ref="refs/heads/" + branch, sha=sha)
        except subprocess.CalledProcessError as error:
            if "HTTP 403" in error.stderr or "HTTP 422" in error.stderr:
                source.write(state, dict(sha=sha))
                if "HTTP 403" in error.stderr:
                    raise PermissionError("cannot create branch with existing gh login (check contents write)") from error
            raise
        dispatch = github(workflow + "/dispatches", ref=branch, inputs=dict(publish=False, linux_only=True))
        rid = dispatch["workflow_run_id"]
        if type(rid) is not int or rid < 1:
            raise ValueError("invalid release run ID")
        source.write(state, dict(sha=sha, branch=branch, run_id=rid))
    except BaseException:
        cleanup()
        raise
    return watch(sha, branch, rid)


def stage(directory, sha, rid):
    run("gh", "run", "download", str(rid), "--repo", repo, "--name", "agentdesk-" + verify.LINUX,
        "--dir", directory, timeout=600)
    report = json.loads((directory / f"candidate-{verify.LINUX}.json").read_text())
    archive = directory / "agentdesk-linux-x86_64.tar.gz"
    checked = verify._verify_archive(archive, sha, report["version"], profile="release-fast")
    os.environ.update(GITHUB_RUN_ID=str(rid), PREVIOUS_SHA256=report["previous"]["sha256"],
                      ROLLBACK_COMMIT=report["rollback_commit"])
    verify.verify_results(directory, [checked], sha, report["version"])
    with tarfile.open(archive) as tar:
        for member in tar:
            if member.isfile():
                dest = directory / member.name
                dest.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(member) as data, dest.open("xb") as out:
                    shutil.copyfileobj(data, out)
                dest.chmod(0o755 if member.mode & 0o111 else 0o644)
    unpacked = directory / "agentdesk-linux-x86_64"
    candidate = unpacked / binary.name
    record = source.verified(source.sidecar(candidate), candidate)
    if not record or record["source_sha"] != sha or record["target"] != verify.LINUX:
        raise ValueError("unverified Linux binary")
    candidate.chmod(0o755)
    return unpacked, record["sha256"]


def service(*args):
    return run("systemctl", "--user", *args, unit, timeout=120)


def notify(*args):
    if notify_socket:
        run("systemd-notify", *args, env=dict(os.environ, NOTIFY_SOCKET=notify_socket))


def ready():
    global released
    if not released:
        notify("--ready")
        released = True


def idle(local, remote):
    if local.get("active_session_count", 0) != 0 or api("decision-inbox?status=open&limit=1", remote)["open_count"] != 0:
        return False
    health = api("health/detail", remote=False)
    return (health["global_active"] == health["global_finalizing"] == 0
            and not health.get("turn_presence_unknown")
            and all(p["runtime_state_complete"] and p["active_turns"] == 0 for p in health["providers"]))


def wait_idle(sha=None):
    failures = 0
    while True:
        try:
            if sha is None and int(service("show", "--property=MainPID", "--value")) == 0:
                return False, None
            target, local = snapshot(require_target=sha is not None, remote=sha is not None)
            if sha and target != sha:
                return None
            boot = (local.get("running_build") or {}).get("boot_id")
            if sha and local.get("status") != "online":
                return False, boot
            ready()
            if idle(local, remote=sha is not None):
                return True, boot
            failures = 0
        except unavailable:
            ready()
            failures += 1
            if failures == 6:
                raise
        time.sleep(10)


def restart(online):
    starting = not released
    ready()
    if online:
        run(binary, "restart-dcserver", timeout=60)
    else:
        service("start" if starting else "restart")


def preserve(unpacked, backup):
    prior = json.loads(ledger.read_text()) if ledger.exists() else {}
    targets = list(files) + [ledger]
    for name in assets.asset_files(unpacked):
        dest = root / name
        if assets.linked_path(root, Path(name)):
            continue
        if not dest.exists() or (dest.is_file() and assets.sha256(dest) == prior.get(name)):
            targets.append(dest)
    paths = {}
    for dest in targets:
        relative = dest.relative_to(root)
        if assets.linked_path(root, relative):
            raise ValueError("linked release destination")
        saved = backup / relative
        if dest.exists():
            saved.parent.mkdir(parents=True, exist_ok=True)
            os.link(dest, saved)
        paths[str(relative)] = None if dest in files or dest == ledger else assets.sha256(unpacked / relative)
    source.write(backup / "paths.json", paths)
    backup.rename(previous)


def discard_backup():
    with tempfile.TemporaryDirectory(dir=binary.parent) as tmp:
        previous.rename(Path(tmp) / "done")


def restore():
    wait_idle()
    for name, digest in json.loads((previous / "paths.json").read_text()).items():
        saved = previous / name
        dest = root / name
        if Path(name).is_absolute() or ".." in Path(name).parts or assets.linked_path(root, Path(name)):
            raise ValueError("invalid restore destination")
        if digest and dest.is_file() and assets.sha256(dest) != digest:
            continue
        if saved.exists():
            assets.atomic_copy(saved, dest)
        else:
            dest.unlink(missing_ok=True)
    restart(wait_idle()[0])
    discard_backup()


def registered(sha, digest, old_boot):
    for _ in range(30):
        try:
            _, local = snapshot(False)
            build = local.get("running_build") or {}
            if (local.get("status") == "online" and build.get("source_sha") == sha
                    and build.get("target") == verify.LINUX and build.get("boot_id") and build["boot_id"] != old_boot):
                health = api("health/detail", remote=False)
                if health["boot_incarnation"] == build["boot_id"] and health["running_binary"]["binary_digest"] == digest:
                    return
        except unavailable:
            pass
        time.sleep(2)
    raise RuntimeError("new WSL boot did not register")


def activate(unpacked, sha, digest):
    if wait_idle(sha) is None:
        return False
    preserve(unpacked, unpacked.parent / "backup")
    try:
        assets.install(unpacked, root)
        for dest in files:
            (unpacked / str(dest.relative_to(root)).removeprefix("bin/")).replace(dest)
        before = wait_idle(sha)
        if before is None:
            raise ValueError("target changed before restart")
        online, old_boot = before
        restart(online)
        registered(sha, digest, old_boot)
    except BaseException:
        restore()
        raise
    discard_backup()
    return True


def follow(sha, current):
    if github(f"compare/{sha}...main")["status"] not in ("identical", "ahead"):
        raise ValueError("target is not on main")
    if current and github(f"compare/{current}...{sha}")["status"] != "ahead":
        raise ValueError("refusing downgrade")
    rid = release(sha)
    with tempfile.TemporaryDirectory(dir=binary.parent) as tmp:
        if cluster()[0] != sha:
            return False
        unpacked, digest = stage(Path(tmp), sha, rid)
        return activate(unpacked, sha, digest)


def main():
    if previous.exists():
        restore()
    record = json.loads(state.read_text()) if state.exists() else {}
    if not record.get("run_id"):
        cleanup()
    current = (source.verified(source.sidecar(binary), binary) or {}).get("source_sha")
    sha, local = cluster()
    running = (local.get("running_build") or {}).get("source_sha")
    if not current and local.get("status") == "online" and source.SOURCE.fullmatch(running or ""):
        current = running
    visited = set()
    failures = 0
    while sha != current:
        if sha in visited:
            raise ValueError("refusing repeated target")
        try:
            if follow(sha, current):
                current = sha
            else:
                visited.add(sha)
        except Exception as error:
            failures += 1
            record = json.loads(state.read_text()) if state.exists() else {}
            record.setdefault("sha", sha)
            source.write(state, dict(record, reason=str(error), attempts=failures))
            if (failures == 2 or previous.exists() or isinstance(error, PermissionError)
                    or (record.get("branch") and not record.get("run_id"))):
                raise
        latest, _ = cluster()
        if latest != sha:
            visited.add(sha)
            sha, failures = latest, 0
    cleanup()
    state.unlink(missing_ok=True)


state.parent.mkdir(exist_ok=True)
with state.with_suffix(".lock").open("a") as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        notify("--ready")
        sys.exit(0)
    try:
        main()
        ready()
    except Exception as error:
        status = json.loads(state.read_text()) if state.exists() else {}
        source.write(state, dict(status, reason=str(error)))
        notify("--status=WSL update failed: " + str(error))
        sys.exit(str(error))
PY
