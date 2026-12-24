"""Antigravity continuous cell: the launchd tick and the E-66 driver the runner spawns.

`tick` drains the newest deploy E-65 request, then runs the supervised runner tick whose due, rolling
budget and channel lease decide whether E-66 runs. `run` is that runner's driver: it sends only while it
holds the cell input lock, and reports zero-input deferrals so the same due is evaluated again.
"""
import argparse
import hashlib
import json
import subprocess
from pathlib import Path
import sys
import time

from scripts.dev_instance.files import InstanceError, safe_absolute
from scripts.e2e.continuous import budget, channel_lock, release_host, runner
from scripts.e2e.continuous.store import write_json

from . import instance, is_startup_reason, scenario

SPEC = Path(__file__).with_name("E-66.yaml")
PROFILES = scenario.AGY_PROFILES


def assertion(name, complete, reasons):
    passed = complete and name not in reasons and (name != "scenario" or not reasons)
    return {"key": f"E-66/{name}", "status": "PASS" if passed else "FAIL", "complete": complete,
            **({"reasons": reasons[name]} if name in reasons else {})}


def report(result, config, run_id, cell=None):
    """Schema-2 runner report: identity of the admitted instance, per-step assertions and the evidence file."""
    sent = result.get("transmissions")
    if result.get("status") in ("DEFERRED_BUSY", "DEFERRED_DEPLOY") and sent == 0:
        return {"schema_version": 2, "status": result["status"], "reason": result.get("reason"), "transmissions": 0}
    value = {"schema_version": 2, "scenario": "E-66", "transmissions": sent,
             "status": result["status"] if result.get("status") in ("PASS", "FAIL") else "UNEVALUABLE",
             "reason": result.get("status")}
    if "instance_id" not in result or "nonce" not in result:
        reasons = result.get("reasons")
        causes = reasons.get("instance") if isinstance(reasons, dict) else None
        if (value["status"] == "FAIL" and sent == 0 and isinstance(causes, list)
                and len(causes) == 1 and is_startup_reason(causes[0])):
            value["reason"] = causes[0]
        return value
    reasons, inputs = result.get("reasons") or {}, result.get("inputs") or {}
    steps = scenario.step_names("E-66", cell == "agy-acp" if cell is not None else "stop_command" in result)
    completed = set(inputs)
    stop = result.get("stop_command")
    if not isinstance(stop, dict) or stop.get("observed") is not True or "stop_followup" not in inputs:
        completed.discard("stop_command")
    for name in ("input_while_busy", "restart_resume"):
        phase = result.get(name)
        if (isinstance(phase, dict) and phase.get("observed") is True and "input_while_busy" in inputs
                and (name != "restart_resume" or "restart_followup" in inputs)):
            completed.add(name)
        else:
            completed.discard(name)
    evidence = config["state_dir"] / "results" / f"e66-{run_id}.json"
    write_json(evidence, result)
    value.update(instance_id=result["instance_id"], boot_id=result["nonce"], head=result.get("head"),
                 binary_sha256=result.get("binary_sha256"),
                 profile_hash=hashlib.sha256(config["profile"].read_bytes()).hexdigest(), evidence_paths=[str(evidence)],
                 assertions=[assertion(name, set(steps) <= completed if name == "scenario" else name in completed,
                                       reasons) for name in (*steps, "scenario") if name not in ("stop_followup", "restart_followup")])
    if "stop_command" in steps and value["status"] == "PASS" and any(
            item["status"] != "PASS" for item in value["assertions"]):
        value.update(status="FAIL", reason="incomplete_e66_assertions")
    return value


def run(config_path, head, run_id, cell="agy-acp", *, base=None, idle=None, ensure=instance.ensure, live=instance.live_run,
        execute=scenario.execute, inherited=channel_lock.inherited, budget_s=None, clock=time.monotonic):
    """One E-66 under the runner's inherited channel lease; nothing is sent without the cell input lock.

    The admitted instance must declare the profile named by the cell, so a headless instance never answers for ACP.
    `budget_s` counts from this call, as the runner does, so instance preparation and start-up spend it too.
    """
    try:
        inherited()
        config = instance.load_config(config_path)
    except (channel_lock.LeaseError, InstanceError, OSError, ValueError, KeyError):
        return {"schema_version": 2, "status": "UNEVALUABLE", "reason": "PRECONDITION", "transmissions": 0}
    until = None if budget_s is None else clock() + budget_s
    base = base or safe_absolute(Path.home() / ".adk/dev/instances")
    spec = scenario.load_spec(SPEC)

    def action():
        try:
            uuid = ensure(config, head)
            deadline = until

            def scenario_run(uuid, **options):
                return execute(base, uuid, spec, profiles=(cell,), budget_until=deadline, **options)

            if cell == "agy-acp":
                wall_end = clock() + instance.WALL_TIMEOUT_S
                deadline = wall_end if until is None else min(until, wall_end)
                return live(config, uuid, head, scenario_run, agy_acp_restart_once=True)
            return live(config, uuid, head, scenario_run)
        except instance.DeploymentUnavailable as error:
            return {"status": "DEFERRED_DEPLOY", "reason": str(error), "transmissions": 0}
        except (InstanceError, OSError, ValueError, KeyError, subprocess.SubprocessError):
            return {"status": "INSTANCE_UNAVAILABLE", "transmissions": 0}

    result = instance.guarded(config, action, idle)
    if result["status"] == "DISABLED":
        return {"schema_version": 2, "status": "UNEVALUABLE", "reason": "CELL_DISABLED", "transmissions": 0}
    return report(result, config, run_id, cell)


def deploy_run(config, request):
    head = request["deploy_sha"]
    entered = False

    def run_scenario(uuid):
        nonlocal entered
        entered = True
        return scenario.execute(base, uuid, scenario.load_spec(), profiles=PROFILES)

    try:
        base = safe_absolute(Path.home() / ".adk/dev/instances")
        instance_id = instance.ensure(config, head)
        return instance.live_run(config, instance_id, head, run_scenario)
    except instance.DeploymentUnavailable as error:
        return {"status": "SKIPPED", "reason": str(error), "transmissions": 0}
    except (InstanceError, OSError, ValueError, KeyError, subprocess.SubprocessError):
        if entered:
            return {"status": "FAIL", "reasons": {"scenario": ["OBSERVATION_INTERRUPTED"]}, "transmissions": None}
        return {"status": "INSTANCE_UNAVAILABLE", "reasons": {"instance": ["INSTANCE_UNAVAILABLE"]}, "transmissions": 0}


def tick(config_path, now=None, run_request=None, clock=None):
    """Deploy E-65 first (it waits for a released deploy lock), then the scheduled E-66 runner tick.

    The E-66 tick reads the clock again after the drain, so its reservation and due record when it really starts.
    """
    config, clock = runner.load_config(config_path), clock or time.time
    now = clock() if now is None else now
    if config.get("enabled") is not True:
        return release_host.switched_off(config, now)
    cell = instance.load_config(config.get("agy_cell_config", config_path))
    try:
        instance.validate_target(cell, config)
    except (ValueError, OSError, TypeError, channel_lock.LeaseError):
        failure = {"status": "FAIL", "transmissions": 0, "reasons": {"configuration": ["invalid agy cell target"]}}
        return {"status": "REJECTED", "deploy": instance.drain(cell, lambda _: failure, now=now)}
    deploy = instance.drain(cell, run_request or (lambda request: deploy_run(cell, request)), now=now)
    if deploy.get("request_id") and deploy.get("transmissions") != 0 and not deploy["status"].startswith("DEFERRED"):
        # Deploy attempts are tallied beside scheduled ones; only scheduled runs spend the rolling limit.
        state = runner.settings(config)["state_dir"]
        budget.tally(state, f"deploy:{deploy['request_id']}", "deploy", {"agy": {"requests": 1, "time_s": None}}, now)
    scheduled = release_host.tick(config_path, clock())
    return {"status": scheduled.get("status"), "deploy": deploy, "scheduled": scheduled}


def main(argv=None):
    parser = argparse.ArgumentParser(prog="python3 -m scripts.e2e.agy_cell.driver", description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("tick").add_argument("--config", required=True)
    drive = commands.add_parser("run")
    drive.add_argument("--config", required=True)
    for name in ("--scenario", "--cell", "--run-id", "--profile", "--budget", "--deploy-sha"):
        drive.add_argument(name, required=name in ("--scenario", "--run-id", "--deploy-sha"))
    args = parser.parse_args(argv)
    try:
        if args.command == "tick":
            result = tick(args.config)
        elif args.scenario != "E-66" or args.cell not in PROFILES:
            result = {"schema_version": 2, "status": "UNEVALUABLE", "reason": "UNSUPPORTED_OCCURRENCE", "transmissions": 0}
        else:
            granted = json.loads(args.budget) if args.budget else {}
            result = run(args.config, args.deploy_sha, args.run_id, args.cell,
                         budget_s=granted.get("time_s") if type(granted.get("time_s")) in (int, float) else None)
    except channel_lock.LeaseBusy:
        result = {"status": "DEFERRED_LEASE"}
    except (channel_lock.LeaseError, InstanceError, ValueError, OSError, KeyError, TypeError) as error:
        result = {"status": "REJECTED", "reason": f"{type(error).__name__}: {error}"[:200]}
    print(json.dumps(result, sort_keys=True, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
