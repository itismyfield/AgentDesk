"""Machine-local agy cell config, deploy requests and the test instance for one head.

`enabled=false` in the config is the single off switch: nothing is queued, prepared or sent.
Secrets flow only as a pipe from `agent-op read` into the credential writer's stdin.
Deploy, scheduled and HTTP runs share one cell input lock; a holder that died leaves its owner mark,
and the next holder sends nothing until the instance pool lease is confirmed free.
"""
from contextlib import contextmanager, suppress
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

from scripts import release_source
from scripts.dev_instance import lease as pool_lease, manifest
from scripts.dev_instance.files import (AGY_CREDENTIAL_NAMES, AGY_PROVIDER_CREDENTIAL_NAMES, InstanceError, instance_root,
                                        safe_absolute)
from scripts.dev_instance.profile import validate_profile
from scripts.e2e.continuous import channel_lock, companion, inbox, plan, release_host, runner
from scripts.e2e.continuous.release_host import deploying
from scripts.e2e.continuous.store import read_json, write_json

from . import NOT_LIVE_BEFORE_DEADLINE, up_exit_reason

KEYS = {"schema_version", "enabled", "state_dir", "worktree", "profile", "admission", "resources",
        "deploy_lock", "credentials"}
# One file serves the deploy hook and the launchd tick: `runner` holds the E-66 rotation settings.
OPTIONAL = {"runner"}
SHA = re.compile(r"[0-9a-f]{40}")
NO_RESULT_S = 2900
WALL_TIMEOUT_S, STOP_GRACE_S, LIVE_WAIT_S = 500, 20, 150


def load_config(path):
    config = json.loads(Path(path).read_text())
    if not isinstance(config, dict) or not KEYS <= set(config) <= KEYS | OPTIONAL or config["schema_version"] != 1:
        raise InstanceError("agy cell config fields differ from schema 1")
    if type(config["enabled"]) is not bool:
        raise InstanceError("enabled must be an explicit boolean")
    for key in ("state_dir", "worktree", "profile", "admission", "resources"):
        config[key] = safe_absolute(config[key])
    credentials = config["credentials"]
    if (not isinstance(credentials, dict) or set(credentials) - AGY_PROVIDER_CREDENTIAL_NAMES != AGY_CREDENTIAL_NAMES
            or any(not isinstance(ref, str) or not ref.startswith("op://") for ref in credentials.values())):
        raise InstanceError("credentials must map the three agy names, plus an optional Gemini key, to op references")
    if not isinstance(config["deploy_lock"], str) or not os.path.isabs(config["deploy_lock"]):
        raise InstanceError("deploy_lock must be an absolute path")
    return config


def validate_target(config, rotation):
    cell = plan.agy_cell(rotation)
    if cell is None:
        raise InstanceError("the agy deployment needs an E-66 runner cell")
    runner.settings(rotation)
    profile = manifest.read_json(config["profile"])
    validate_profile(profile)
    if (profile["name"] != cell or rotation["resource"]["parents"] != profile["channels"]
            or profile["bots"]["antigravity"] not in rotation["resource"]["bot_set"]):
        raise InstanceError("agy profile and runner must declare the same cell, test channel and bot")
    if cell == "agy-acp" and not profile.get("human_user"):
        raise InstanceError("agy-acp smoke requires a test input author")


def enqueue(config_path, request_id, head):
    """Queue one deploy request; a missing or switched-off config queues nothing."""
    try:
        config = load_config(config_path)
        if not config["enabled"]:
            return {"status": "DISABLED"}
        validate_target(config, runner.resolve_config(config_path, config))
    except (OSError, ValueError, TypeError, channel_lock.LeaseError):
        return {"status": "REJECTED", "reason": "agy cell config, profile or rotation unavailable or invalid"}
    return companion.submit(str(config["state_dir"]), request_id, head)


class Busy(Exception):
    pass


def pool_idle(config, base=None):
    """Fail-closed: the recorded instance has no `up` still holding the pool lease; any doubt is not idle."""
    current = read_json(config["state_dir"] / "instance.json", {})
    if not current.get("instance_id"):
        return True
    try:
        root = instance_root(base or Path.home() / ".adk/dev/instances", current["instance_id"])
        pool_lease.acquire(root, current["instance_id"]).close()
        return True
    except (InstanceError, OSError):
        return False


@contextmanager
def input_authority(state, idle):
    """Hold the cell input lock or raise Busy; yield whether input may start after a dead holder's mark."""
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    with open(state / "drain.lock", "a") as handle:
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise Busy() from None
        mark = state / "input.owner"
        if mark.exists() and not idle():
            yield False
            return
        write_json(mark, {"pid": os.getpid(), "since": time.time()})
        try:
            yield True
        finally:
            mark.unlink(missing_ok=True)


def guarded(config, action, idle=None):
    """Run one input-sending action only while the cell is on, no deploy holds its lock and this process holds input."""
    if not config["enabled"]:
        return {"status": "DISABLED", "transmissions": 0}
    if deploying(config["deploy_lock"]):
        return {"status": "DEFERRED_DEPLOY", "transmissions": 0}
    try:
        with input_authority(config["state_dir"], lambda: (idle or pool_idle)(config)) as free:
            return action() if free else {"status": "DEFERRED_BUSY", "reason": "CELL_NOT_IDLE", "transmissions": 0}
    except Busy:
        return {"status": "DEFERRED_BUSY", "transmissions": 0}


def drain(config, run_request, now=None, idle=None):
    """Run only the newest pending request; older ones are superseded, stale ones have no result."""
    if not config["enabled"]:
        return {"status": "DISABLED"}
    try:
        with input_authority(config["state_dir"], lambda: (idle or pool_idle)(config)) as free:
            return _drain(config, run_request, now, free)
    except Busy:
        return {"status": "DEFERRED_BUSY"}


def _drain(config, run_request, now, free):
    state = config["state_dir"]
    if deploying(config["deploy_lock"]):
        return {"status": "DEFERRED_DEPLOY"}
    newest, older, _ = inbox.pending(state)
    if newest is None:
        return {"status": "IDLE"}
    now = time.time() if now is None else now
    updates = {request: f"SUPERSEDED({newest['request_id']})" for request in older}
    # An expired request closes without input even while a dead holder's instance is not confirmed idle.
    if now - newest["submitted_at"] > NO_RESULT_S:
        result = {"status": "FAIL", "reasons": {"request": ["NO_RESULT"]}, "transmissions": 0}
    elif not free:
        return {"status": "DEFERRED_NOT_IDLE", "request_id": newest["request_id"], "transmissions": 0}
    else:
        result = run_request(newest)
    outcome = result.get("status")
    if outcome in ("DEFERRED_BUSY", "DEFERRED_DEPLOY") and result.get("transmissions") == 0:
        return {**result, "request_id": newest["request_id"]}
    skipped = outcome == "SKIPPED" and result.get("transmissions") == 0
    status = outcome if outcome == "PASS" or skipped else f"FAIL({outcome})"
    write_json(state / "results" / f"{newest['request_id']}.json",
               {**result, "request_id": newest["request_id"], "head": newest["deploy_sha"],
                "verdict": status, "completed_at": now})
    inbox.record(state, {**updates, newest["request_id"]: status})
    return {"status": status, "request_id": newest["request_id"], "superseded": sorted(updates),
            "transmissions": result.get("transmissions"), **({"reason": result["reason"]} if "reason" in result else {})}


def _execute(argv, timeout, env=None, cwd=None):
    result = subprocess.run([str(part) for part in argv], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                            timeout=timeout, env=env, cwd=cwd, check=False)
    if result.returncode != 0:
        raise InstanceError(f"{Path(str(argv[0])).name} {argv[1] if len(argv) > 1 else ''} failed")
    return result.stdout


def _pipe(source, sink, env):
    """Connect source stdout to sink stdin; this process never reads the bytes in between."""
    path = os.pathsep.join((str(Path(env["HOME"]) / "bin"), os.environ.get("PATH") or os.defpath))
    producer = subprocess.Popen(source, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                env={"HOME": env["HOME"], "PATH": path})
    try:
        consumer = subprocess.Popen([str(part) for part in sink], stdin=producer.stdout, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL, env=env)
        producer.stdout.close()
        if consumer.wait(timeout=60) != 0 or producer.wait(timeout=60) != 0:
            raise InstanceError("credential pipe failed")
    finally:
        if producer.poll() is None:
            producer.kill()
            producer.wait()


def instance_env(config):
    home = Path.home()
    paths = [Path(config["worktree"]) / "target/debug", Path(sys.executable).parent]
    tool_dirs = (Path("/opt/homebrew/bin"), Path("/opt/homebrew/opt/postgresql@17/bin"),
                 home / ".local/bin", home / "bin", Path("/usr/local/bin"))
    paths.extend(path for path in tool_dirs if path.is_dir())
    paths.extend((Path("/usr/bin"), Path("/bin")))
    return {"PATH": os.pathsep.join(map(str, dict.fromkeys(paths))), "HOME": str(home), "LC_ALL": "C"}


class DeploymentUnavailable(InstanceError):
    pass


def deployed_image(config, head):
    rotation = config.get("runner", {})
    host = rotation.get("release_host", {}) if isinstance(rotation, dict) else None
    if not isinstance(host, dict):
        raise DeploymentUnavailable("DEPLOYED_HEAD_UNAVAILABLE")
    if "base_url" in host:
        try:
            if not isinstance(host["base_url"], str):
                raise ValueError()
            observed = release_host.deployed_head(release_host.detail(host["base_url"]))
            if not isinstance(observed, str) or not SHA.fullmatch(observed):
                raise ValueError()
        except (OSError, ValueError, KeyError, TypeError):
            raise DeploymentUnavailable("DEPLOYED_HEAD_UNAVAILABLE") from None
        if observed != head:
            raise DeploymentUnavailable("DEPLOYED_HEAD_MISMATCH")
    location = host.get("binary", str(Path.home() / ".adk/release/bin/agentdesk"))
    if not isinstance(location, str) or not location:
        raise DeploymentUnavailable("DEPLOYED_BINARY_UNAVAILABLE")
    binary = Path(location)
    if not binary.is_file() or binary != binary.resolve() or not os.access(binary, os.X_OK):
        raise DeploymentUnavailable("DEPLOYED_BINARY_UNAVAILABLE")
    proof = release_source.verified(release_source.sidecar(binary), binary)
    if proof is None:
        raise DeploymentUnavailable("DEPLOYED_BINARY_UNVERIFIED")
    if proof["source_sha"] != head:
        raise DeploymentUnavailable("DEPLOYED_HEAD_MISMATCH")
    return binary, proof["sha256"]


def stage_image(binary, digest, target):
    target = safe_absolute(target)
    if (target.is_file() and target.stat().st_nlink == 1 and os.access(target, os.X_OK)
            and release_source.digest(target) == digest):
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=target.parent, delete=False) as handle:
        staged = Path(handle.name)
    try:
        shutil.copyfile(binary, staged)
        if release_source.digest(staged) != digest:
            raise DeploymentUnavailable("DEPLOYED_BINARY_CHANGED")
        staged.chmod(0o755)
        os.replace(staged, target)
    except FileNotFoundError:
        raise DeploymentUnavailable("DEPLOYED_BINARY_CHANGED") from None
    finally:
        staged.unlink(missing_ok=True)


def ensure(config, head, *, execute=_execute, pipe=_pipe):
    """Prepare the worktree, binary and a validated instance for exactly this head."""
    if not isinstance(head, str) or not SHA.fullmatch(head):
        raise InstanceError("ensure needs a full lowercase head")
    release, digest = deployed_image(config, head)
    worktree, state = config["worktree"], config["state_dir"]
    script, env = worktree / "scripts/dev-instance.sh", instance_env(config)
    # References only, never values: a changed reference set needs a freshly written instance.
    # The profile file decides agy-headless vs agy-acp, so a changed profile also needs a new instance.
    profile = hashlib.sha256(config["profile"].read_bytes()).hexdigest()
    references = hashlib.sha256(json.dumps([config["credentials"], profile], sort_keys=True).encode()).hexdigest()
    current = read_json(state / "instance.json", {})
    if execute(["git", "-C", worktree, "rev-parse", "HEAD"], 30).strip() != head:
        execute(["git", "-C", worktree, "fetch", "origin"], 120)
        execute(["git", "-C", worktree, "checkout", "--detach", head], 60)
    if (execute(["git", "-C", worktree, "rev-parse", "HEAD"], 30).strip() != head
            or execute(["git", "-C", worktree, "status", "--porcelain"], 30).strip()):
        raise InstanceError("agy cell worktree is not the clean requested head")
    stage_image(release, digest, worktree / "target/debug/agentdesk")
    if current.get("head") == head and current.get("credentials") == references and current.get("binary_sha256") == digest:
        return current["instance_id"]
    instance_id = json.loads(execute([script, "prepare", worktree, "--profile", config["profile"], "--agy-login"],
                                     120, env=env))["instance_id"]
    for name in sorted(config["credentials"]):
        pipe(["agent-op", "read", config["credentials"][name]],
             [script, "credential", "--instance", instance_id, "--name", name], env)
    if json.loads(execute([script, "validate", "--instance", instance_id], 60, env=env))["status"] != "DECLARATION_VALID":
        raise InstanceError("prepared agy instance did not validate")
    stale = [item for item in current.get("stale_instances", []) if item.get("instance_id") != instance_id]
    record = {"head": head, "instance_id": instance_id, "credentials": references, "binary_sha256": digest}
    write_json(state / "instance.json", {**record, **({"stale_instances": stale} if stale else {})})
    previous = current.get("instance_id")
    if previous and previous != instance_id:
        try:
            execute([script, "down", "--instance", previous], 120, env=env)
        except (InstanceError, subprocess.SubprocessError) as error:
            # The old root stays for a manual `down` (it cannot start without its own admission); keep it visible.
            stale.append({"instance_id": previous, "reason": f"{type(error).__name__}: {error}"[:200]})
            print(f"agy cell: down of previous instance {previous} failed; left for manual cleanup", file=sys.stderr)
            write_json(state / "instance.json", {**record, "stale_instances": stale})
    return instance_id


def _started(record, previous):
    try:
        run = read_json(record, {})
    except json.JSONDecodeError:
        # The instance updates the owned inode in place.
        return False
    return (run.get("verified") is True and run.get("live_ready") is True and type(run.get("pid")) is int
            and isinstance(run.get("nonce"), str) and run["nonce"] != previous)


def up_status(output):
    output.seek(0)
    for line in reversed(output.read().decode(errors="replace").splitlines()):
        try:
            value = json.loads(line)
        except ValueError:
            continue
        if not isinstance(value, dict):
            break
        status, reason = value.get("status"), value.get("reason")
        return (status if isinstance(status, str) else None, reason if isinstance(reason, str) else None)
    return None, None


def _send_frame(child, frame, *, admission=False):
    try:
        child.stdin.write(frame)
        child.stdin.flush()
    except BrokenPipeError:
        with suppress(BrokenPipeError):
            child.stdin.close()
        if not admission or child.poll() is None:
            raise


def _start_failure(reason):
    return {"status": "FAIL", "reasons": {"instance": [reason]}, "transmissions": 0}


def live_run(config, instance_id, head, scenario, *, popen=subprocess.Popen, clock=time.monotonic, sleep=time.sleep,
             agy_acp_restart_once=False):
    """Run `up` with the admission frame on stdin, wait for its verified run, then stop it.

    An `up` that exits first reports why on stdout; a busy instance pool stays a zero-input DEFERRED_BUSY.
    A record left by an earlier run (another nonce, or no longer live) never counts as this run's start.
    """
    worktree = config["worktree"]
    prepared = read_json(config["state_dir"] / "instance.json", {})
    digest = prepared.get("binary_sha256")
    if (prepared.get("instance_id") != instance_id or prepared.get("head") != head
            or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)):
        raise DeploymentUnavailable("DEPLOYED_BINARY_UNVERIFIED")
    frame = json.dumps(json.loads(config["admission"].read_text()), separators=(",", ":")) + "\n"
    if agy_acp_restart_once:
        profile = read_json(config["profile"], {})
        agy_acp_restart_once = profile.get("name") == "agy-acp" and bool(profile.get("human_user"))
    record = Path.home() / ".adk/dev/instances" / instance_id / "runtime/instance-run.json"
    previous = read_json(record, {}).get("nonce")
    with (
        tempfile.TemporaryFile() as output,
        popen([str(worktree / "scripts/dev-instance.sh"), "up", "--instance", instance_id, "--head", head,
               "--binary-sha256", digest, "--wall-timeout", str(WALL_TIMEOUT_S), "--stop-grace", str(STOP_GRACE_S),
               "--resources", str(config["resources"]), *(["--agy-acp-restart-once"] if agy_acp_restart_once else [])],
              stdin=subprocess.PIPE, stdout=output, stderr=subprocess.DEVNULL,
              env=instance_env(config), text=True) as child,
    ):
        requested = False

        def restart(frame):
            nonlocal requested
            if requested:
                raise InstanceError("restart already requested")
            requested = True
            _send_frame(child, json.dumps(frame, separators=(",", ":")) + "\n")

        try:
            _send_frame(child, frame, admission=True)
            deadline = clock() + LIVE_WAIT_S
            while child.poll() is None:
                if _started(record, previous):
                    options = {"restart": restart} if agy_acp_restart_once else {}
                    result = scenario(instance_id, **options)
                    if child.poll() is not None:
                        status, reason = up_status(output)
                        result.setdefault("reasons", {})["instance"] = [up_exit_reason(status, reason)]
                        result["status"] = "FAIL"
                    return result
                if clock() >= deadline:
                    return _start_failure(NOT_LIVE_BEFORE_DEADLINE)
                sleep(1)
            status, reason = up_status(output)
            if status == "DEFERRED_BUSY":
                return {"status": "DEFERRED_BUSY", "transmissions": 0}
            return _start_failure(up_exit_reason(status, reason))
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=STOP_GRACE_S + 20)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
