#!/usr/bin/env bash
set -euo pipefail
export GIT_TERMINAL_PROMPT=0
exec python3 -IB - "$AGENTDESK_ROOT_DIR/scripts" "$@" <<'PY'
from contextlib import contextmanager, nullcontext
import fcntl
from functools import cache
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import uuid

sys.path.insert(0, str(Path(sys.argv[1]).resolve()))
import release_source as source
import verify_release_artifacts as verify

repo = Path.home() / "adk/agentdesk"
archive_name = "agentdesk-linux-x86_64.tar.gz"
unit = "agentdesk-dcserver.service"
root = Path(os.environ["AGENTDESK_ROOT_DIR"])
binary = root / "bin/agentdesk"
follower = root / "scripts/wsl-follow-release.sh"
files = [binary, source.sidecar(binary), root / "runtime/release-source.json"]
state = root / "runtime/wsl-follow.json"
previous = root / "bin/.wsl-previous"
adapters = root / "acp-agents/node_modules"
node_env = root / "runtime/wsl-node.env"
hub = os.getenv("AGENTDESK_WSL_HUB_URL", "")
macs = os.getenv("AGENTDESK_WSL_MACS", "").split()
node = os.getenv("AGENTDESK_WSL_NODE_ID", "")
notify_socket = os.environ.pop("NOTIFY_SOCKET", "")


def run(*cmd, cwd=None, timeout=45, env=None):
    return subprocess.run(cmd, cwd=cwd, text=True, check=True, stdout=subprocess.PIPE,
                          timeout=timeout, env=env, stderr=subprocess.PIPE).stdout.strip()


def api(path, remote=True):
    env = os.environ.copy()
    env.pop("AGENTDESK_API_URL", None)
    if remote:
        env["AGENTDESK_API_URL"] = hub
    cli = next(path for path in (previous / "saved/bin/agentdesk", previous / binary.name, binary) if path.is_file())
    return json.loads(run(cli, "api", "GET", "/api/" + path, env=env, timeout=15))


def cluster(*, wait=False, registering=False):
    if not node or len(macs) != 2 or len(set(macs + [node])) != 3 or not hub.startswith(("https://", "http://")):
        raise ValueError("configure two Macs, the local node and the hub")
    while True:
        try:
            data = api("cluster/nodes")
        except subprocess.SubprocessError:
            if not (wait or registering):
                raise
            data = {"nodes": []}
        if data.get("session_owner_error"):
            raise ValueError("active session counts unavailable")
        rows = {row["instance_id"]: row for row in data["nodes"]}
        online = [rows[key] for key in macs if rows.get(key, {}).get("status") == "online"]
        commits = [(row.get("running_build") or {}).get("source_sha") for row in online]
        if any(not source.SOURCE.fullmatch(sha or "") for sha in commits):
            raise ValueError("Mac source unverified")
        sha = commits[0] if len(commits) == 2 and commits[0] == commits[1] else None
        if sha or registering:
            return sha, rows.get(node, {})
        if not wait:
            raise ValueError("Mac nodes offline or running different builds")
        notify("--ready")
        time.sleep(10)


def git(*args):
    return run("git", "--no-replace-objects", "-C", repo, *args)


@cache
def on_main(sha):
    git("fetch", "--quiet", "--no-tags", "origin", "+refs/heads/main:refs/remotes/origin/main")
    try:
        git("merge-base", "--is-ancestor", sha, "refs/remotes/origin/main")
    except subprocess.CalledProcessError as error:
        raise ValueError("target is not on main") from error


def slot_timeout(*_):
    raise RuntimeError("pool slot unavailable after 600s")


@contextmanager
def slot():
    capacity = Path("/etc/adk/cargo_slots")
    slots = (int(capacity.read_text()) if capacity.exists() else 7) - 2
    take = runpy.run_path(str(Path.home() / "adk/bin/pool_slot.py"))["take"]
    handler = signal.signal(signal.SIGALRM, slot_timeout)
    signal.alarm(600)
    try:
        fd, number = take("/tmp/wsl-local-", slots, mem_min=24, wait=True)
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, handler)
    with os.fdopen(fd, "r+"):
        yield dict(CARGO_TARGET_DIR=str(Path.home() / f"adk/wt/wsl-local-{number}/target"),
                   CARGO_BUILD_JOBS=str(max(1, (os.cpu_count() or 4) // slots)), CARGO_INCREMENTAL="0")


def build(work, sha, pool):
    home = Path.home()
    tree, old = work / "candidate", work / "previous"
    previous_sha = verify.PREVIOUS_COMMIT
    if sha == previous_sha or git("merge-base", previous_sha, sha) != previous_sha:
        raise ValueError("invalid comparison ancestor")
    hc = shutil.copyfile(home / ".local/bin/hc", work / "hc")
    if verify.sha256(hc) != "10efdba04b80f46be9c13a68fc28f9293084456f778f60c49f1ed0e4e6eedbee":
        raise ValueError("expected pinned herdr-core 0.1.23")
    hc.chmod(0o700)
    path = [node_bin(), str(home / ".cargo/bin"), str(home / ".local/bin"), os.defpath]
    env = dict(pool, HOME=str(home), PATH=os.pathsep.join(filter(None, path)), LANG="C.UTF-8", TMPDIR=str(work),
               GIT_TERMINAL_PROMPT="0", GIT_NO_REPLACE_OBJECTS="1")
    python = work / "venv/bin/python"
    rid = "wsl-" + uuid.uuid4().hex

    def low(*cmd, cwd=work, timeout=600):
        with tempfile.TemporaryFile(mode="w+", dir=work, errors="replace") as output:
            result = subprocess.run(("nice", "-n", "15", "ionice", "-c", "3", "timeout", "-k", "30", str(timeout), *cmd),
                                    cwd=cwd, env=env, stdout=output, stderr=subprocess.DEVNULL)
            output.seek(0)
            if result.returncode:
                labels = re.findall(r"^\[([123]/3)\]|^\S+ \S+ (\w+) running$", output.read(), re.MULTILINE)
                phase = "".join(labels[-1]) if labels else Path(cmd[0]).name
                stage = {"1/3": "cargo", "2/3": "dashboard", "3/3": "package"}.get(phase, phase)
                raise RuntimeError(f"{cwd.name} {stage} exit={result.returncode}")
            return output.read().strip()

    low(sys.executable, "-m", "venv", python.parents[1])
    low(python, "-m", "pip", "--isolated", "install", "--only-binary=:all:", "PyYAML==6.0.3", "aiohttp==3.12.15")
    for checkout, commit in ((tree, sha), (old, previous_sha)):
        low("git", "clone", "--quiet", "--shared", "--no-checkout", repo, checkout)
        low("git", "checkout", "--quiet", "--detach", commit, cwd=checkout)
        if checkout == old:
            shutil.copytree(tree / "dashboard/dist", old / "dashboard/dist")
        low("bash", "scripts/build-release.sh", "--target", verify.LINUX, "--profile", "release-fast",
            *(["--prebuilt-dashboard"] if checkout == old else []), cwd=checkout, timeout=3600)
    version = tomllib.loads((tree / "Cargo.toml").read_text())["package"]["version"]
    rollback = low(python, "-B", "-c", "from verify_release_candidate import rollback_commit; "
                   "import sys; print(rollback_commit(sys.argv[1]))", sha, cwd=tree / "scripts")
    digest = verify.sha256(old / "dist" / archive_name)
    low("unshare", "--map-current-user", "--keep-caps", "--net", "bash", "-ec",
        'ip link set lo up; exec setpriv --no-new-privs --ambient-caps=-all --inh-caps=-all --bounding-set=-all "$@"',
        "_", "env", "-i", "PATH=/usr/bin:/bin", f"GITHUB_RUN_ID={rid}", f"ADK_TEST_HC_BIN={hc}",
        python, "-B", "scripts/verify_release_candidate.py", "dist", "--commit", sha,
        "--version", version, "--target", verify.LINUX, "--previous", old / "dist", cwd=tree)
    return tree / "dist", version, rid, digest, rollback


class BuildFailure(Exception):
    pass


def verified_archive(sha):
    record = json.loads(state.read_text()) if state.exists() else {}
    failures = record.get("build_failures", {})
    if sha in failures:
        raise BuildFailure(failures[sha])
    # A slot timeout precedes the build. Recheck cached artifacts on installation retries.
    with (nullcontext() if sha in releases else slot()) as pool:
        try:
            if pool is not None:
                releases[sha] = build(Path(tempfile.mkdtemp(dir=workspace)), sha, pool)
            packed, version, rid, digest, rollback = releases[sha]
            archive = packed / archive_name
            os.environ.update(GITHUB_RUN_ID=rid, PREVIOUS_SHA256=digest, ROLLBACK_COMMIT=rollback)
            checked = verify._verify_archive(archive, sha, version, profile="release-fast")
            verify.verify_results(packed, [checked], sha, version)
            return archive
        except Exception as error:
            failures[sha] = f"build failed: {error}"
            source.write(state, dict(sha=sha, build_failures=failures, reason=failures[sha], attempts=1))
            raise BuildFailure(failures[sha]) from error


def stage(directory, sha, archive):
    unpacked = directory / "unpacked"
    unpacked.mkdir()
    bundle = unpacked / archive.name.removesuffix(".tar.gz")
    with tarfile.open(archive) as tar:
        for member in tar:
            path = Path(member.name)
            if (not path.is_relative_to(bundle.name) or str(path) != member.name or "\\" in member.name
                    or ".." in path.parts or ".git" in path.parts):
                raise ValueError("unsafe release member")
        tar.extractall(unpacked, filter="data")
    candidate = bundle / binary.name
    record = source.verified(source.sidecar(candidate), candidate)
    if not record or record["source_sha"] != sha or record["target"] != verify.LINUX:
        raise ValueError("unverified Linux binary")
    candidate.chmod(0o755)
    run("sync", "-f", bundle)
    return bundle, record["sha256"]


@cache
def node_bin():
    home = Path.home()
    managers = ("adk/tools/node22/bin", ".local/bin", "bin", ".volta/bin", ".asdf/shims", ".local/share/mise/shims", ".local/share/rtx/shims")
    candidates = [*map(Path, os.get_exec_path()), *(home / folder for folder in managers),
                  *sorted(home.glob(".nvm/versions/node/*/bin")),
                  *sorted(home.glob(".cache/*node*/node-v*-linux-x64/bin"))]
    for folder in dict.fromkeys(candidates):
        if folder.is_absolute() and os.pathsep not in str(folder) and (folder / "node").is_file():
            try:
                version = run(folder / "node", "--version", timeout=5)
            except (OSError, subprocess.SubprocessError):
                continue
            if (match := re.fullmatch(r"v(\d+)\.\d+\.\d+", version)) and int(match[1]) >= 22:
                return str(folder)


def node_setting():
    if folder := node_bin():
        return "AGENTDESK_WSL_NODE_BIN=" + json.dumps(folder, ensure_ascii=False) + "\n"
    return "AGENTDESK_WSL_NODE_MISSING=1\n"


def acp(bundle, prepared=None):
    if adapters.parent.is_symlink() or (adapters.parent / "sets").is_symlink():
        raise ValueError("ACP install directory is linked")
    if adapters.exists() and not adapters.is_symlink():
        raise ValueError("ACP node_modules is not a managed link")
    path = os.pathsep.join(dict.fromkeys([node_bin(), *os.get_exec_path()]))
    env = dict(os.environ, PATH=path, REPO=str(bundle), ADK_REL=str(root), AGENTDESK_DEPLOY_SKIP_FRESHNESS="0")
    script = '. "$REPO/scripts/lib/deploy_source.sh"; . "$REPO/scripts/lib/deploy_assets.sh"; '
    if prepared is None:
        script += '_stage_release_acp_agents >&2; printf %s "$ACP_AGENTS_SET"'
    else:
        env["ACP_AGENTS_SET"] = prepared
        script += '_link_release_acp_agents'
    try:
        return run("bash", "-euc", script, env=env, timeout=600)
    except subprocess.CalledProcessError as error:
        code = re.search(r"npm (?:error|ERR!) code ([A-Z0-9_]+)", error.stderr)
        reason = "link" if prepared else "npm ci or initialize"
        raise RuntimeError(f"ACP {reason} failed" + (f" ({code[1]})" if code else "")) from error


def server_running():
    return int(run("systemctl", "--user", "show", "--property=MainPID", "--value", unit, timeout=120)) != 0


@cache
def notify(*args):
    if notify_socket:
        run("systemd-notify", *args, env=dict(os.environ, NOTIFY_SOCKET=notify_socket))


def start_server(restart=False):
    notify("--ready")
    run("systemctl", "--user", "restart" if restart else "start", unit, timeout=120)


class SchemaAhead(Exception):
    pass


def check_schema(path):
    status = run(path, "dcserver", "--check-schema")
    if status == "schema_ahead":
        raise SchemaAhead("schema ahead of candidate" if path != binary else "schema ahead of installed binary")
    if status != "compatible":
        raise ValueError("unknown database migration status")


def start_installed(restart=False):
    try:
        check_schema(binary)
    except (OSError, subprocess.SubprocessError, ValueError, SchemaAhead) as error:
        print(f"WSL skipped starting installed binary: {error}", file=sys.stderr)
        return
    start_server(restart)


@cache
def compatible(base, target):
    if base == target:
        return True
    on_main(target)
    ahead = git("merge-base", base, target) == base
    paths = git("diff", "--name-only", "-z", "--no-renames", base, target).split("\0")
    return ahead and len(paths) <= 300 and not any(path.startswith("migrations/postgres/") for path in paths)


def wait_idle(sha=None):
    while True:
        for _ in range(2):
            target, local = cluster(wait=sha is not None)
            if sha and not compatible(sha, target):
                return None
            running = server_running()
            status = local.get("status")
            if (local.get("capabilities") or {}).get("startup_failure") == "schema_ahead":
                if status == "offline":
                    continue
                if status == "online":
                    break
            if running and status != "online":
                raise RuntimeError("running WSL server is not registered with hub")
            if (status == "online") != running or local.get("active_session_count", 0) != 0:
                break
            if running:
                health = api("health/detail", remote=False)
                if (health["global_active"] != 0 or health["global_finalizing"] != 0 or health.get("turn_presence_unknown")
                        or any(not p["runtime_state_complete"] or p["active_turns"] != 0 for p in health["providers"])):
                    break
        else:
            return running, (local.get("running_build") or {}).get("boot_id")
        time.sleep(10)


def restore():
    for kind in ("missing", "saved"):
        base = previous / kind
        for path in sorted(base.rglob("*"), key=lambda p: root / p.relative_to(base) == follower):
            if path.is_file() or path.is_symlink():
                dest = root / path.relative_to(base)
                if kind == "saved":
                    path.replace(dest)
                else:
                    dest.unlink(missing_ok=True)
    for dest in files:
        saved = previous / dest.name
        if saved.exists():
            saved.replace(dest)
        elif (previous / (dest.name + ".absent")).exists():
            dest.unlink(missing_ok=True)
    run("sync", "-f", root)
    shutil.rmtree(previous)
    start_installed(restart=server_running())


def activate(directory, bundle, sha, digest, running, old_boot, prepared):
    staged = directory / "assets"
    installer = runpy.run_path(str(bundle / "scripts/install_runtime_assets.py"))
    manifest = json.loads((bundle / "release-manifest.json").read_bytes())
    installed = installer["install"](bundle, root, history=manifest["asset_history"], stage=staged)
    (staged / node_env.relative_to(root)).write_text(node_setting())
    user_config = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
    dropin = user_config / "systemd/user" / (unit + ".d") / "agentdesk-wsl-node.conf"
    config = directory / "wsl-node.conf"
    config.write_text(f"[Service]\nEnvironmentFile=-{str(node_env).replace('%', '%%')}\n")
    installer["atomic_write"](dropin, config)
    run("systemctl", "--user", "daemon-reload")
    changes = {root / p.relative_to(staged): p for p in staged.rglob("*") if p.is_file()}
    changes.update({root / p: None for p, value in installed.items() if value is None})
    changes.update({dest: bundle / str(dest.relative_to(root)).removeprefix("bin/") for dest in files})
    if prepared:
        changes[adapters] = None
    backup = directory / "backup"
    for dest in changes:
        exists = dest.is_symlink() or dest.exists()
        saved = backup / ("saved" if exists else "missing") / dest.relative_to(root)
        saved.parent.mkdir(parents=True, exist_ok=True)
        if exists:
            os.link(dest, saved, follow_symlinks=False)
        else:
            saved.touch()
    backup.rename(previous)
    try:
        run("sync", "-f", previous)
    except BaseException:
        previous.rename(backup)
        raise
    try:
        for dest in sorted(changes, key=lambda path: path != follower):
            dest.parent.mkdir(parents=True, exist_ok=True)
            if dest == adapters:
                acp(bundle, prepared)
            elif changes[dest] is None:
                dest.unlink(missing_ok=True)
            else:
                changes[dest].replace(dest)
        start_server(restart=running)
        for _ in range(30):
            target, local = cluster(registering=True)
            build = local.get("running_build") or {}
            if target and not compatible(sha, target):
                raise ValueError("incompatible target during restart")
            if (local.get("status") == "online" and build.get("source_sha") == sha
                    and build.get("target") == verify.LINUX and build.get("boot_id") and build["boot_id"] != old_boot):
                try:
                    health = api("health/detail", remote=False)
                except subprocess.CalledProcessError:
                    health = {}
                if (health.get("boot_incarnation") == build["boot_id"]
                        and health["running_binary"]["binary_digest"] == digest):
                    break
            time.sleep(2)
        else:
            raise RuntimeError("new WSL boot did not register")
    except BaseException:
        restore()
        raise
    try:
        run("sync", "-f", root)
    except (OSError, subprocess.SubprocessError) as error:
        print(f"WSL registered but sync failed: {error}")
    previous.rename(backup)
    return sha


def follow(sha, current):
    if current and not server_running():
        start_installed()
    on_main(sha)
    if current and current != sha and git("merge-base", current, sha) != current:
        raise ValueError("refusing downgrade")
    archive = verified_archive(sha)
    if not compatible(sha, cluster(wait=True)[0]):
        return
    with tempfile.TemporaryDirectory(dir=binary.parent) as tmp:
        bundle, digest = stage(Path(tmp), sha, archive)
        prepared = acp(bundle) if node_bin() else None
        if before := wait_idle(sha):
            check_schema(bundle / binary.name)
            return activate(Path(tmp), bundle, sha, digest, *before, prepared)


def main(lock, refresh):
    refresh = refresh or (not previous.exists() and (not node_env.exists() or node_env.read_text() != node_setting()))
    if previous.exists():
        if server_running():
            wait_idle()
        restore()
    current = (source.verified(source.sidecar(binary), binary) or {}).get("source_sha")
    sha, local = cluster()
    running = (local.get("running_build") or {}).get("source_sha")
    if not current and local.get("status") == "online" and source.SOURCE.fullmatch(running or ""):
        current = running
    failed_sha = None
    while sha != current or refresh:
        try:
            installed = follow(sha, current)
        except BuildFailure:
            target = cluster()[0]
            if target == sha:
                raise
            sha = target
            continue
        except Exception as error:
            record = json.loads(state.read_text()) if state.exists() else {}
            source.write(state, dict(record, sha=sha, reason=str(error), attempts=2 if failed_sha == sha else 1))
            if failed_sha == sha or previous.exists() or isinstance(error, (PermissionError, SchemaAhead)):
                raise
            failed_sha = sha
        else:
            if installed:
                current = installed
                os.utime(lock.fileno())
            refresh, failed_sha = False, None
        sha = cluster(wait=True)[0]
    if state.exists():
        record = json.loads(state.read_text())
        if not record.get("build_failures"):
            state.unlink()
        elif "reason" in record:
            source.write(state, dict(build_failures=record["build_failures"]))


refresh_assets = sys.argv[2:] == ["--refresh-assets"]
state.parent.mkdir(exist_ok=True)
with state.with_suffix(".lock").open("a") as lock, tempfile.TemporaryDirectory() as workspace:
    releases = {}
    # Only a completed installation satisfies refresh requests queued behind it.
    generation = os.fstat(lock.fileno()).st_mtime_ns
    try:
        fcntl.flock(lock, fcntl.LOCK_EX if refresh_assets else fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        notify("--ready")
        sys.exit(0)
    try:
        main(lock, refresh_assets and generation == os.fstat(lock.fileno()).st_mtime_ns)
        notify("--ready")
    except Exception as error:
        status = json.loads(state.read_text()) if state.exists() else {}
        source.write(state, dict(status, reason=str(error)))
        notify("--status=WSL update failed: " + str(error))
        sys.exit(str(error))
PY
