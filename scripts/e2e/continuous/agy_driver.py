"""Daily E-66 on the production Antigravity test channel: stop mid-answer, then steer a running answer."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

from . import channel_lock, plan, release_host, runner, smoke_driver
from .store import write_json
from .. import provider_quota
from ..tui_relay import http_auth, preflight_evidence

CELL, AGENT = plan.AGY_CELLS[0], "adk-agy-e2e"
INTERVAL_S = 82_800
HARNESS_S = 420
RESERVED_S = 480
STEPS = {"stop_command": ("STOP_DONE", "AFTER_STOP"), "input_while_busy": ("BUSY_DONE", "RESUMED")}
ASSERTIONS = [f"{plan.AGY_SCENARIO}/{name}" for name in (*STEPS, "scenario")]


def channel(base_url):
    url = f"{base_url.rstrip('/')}/api/agents/{urllib.parse.quote(AGENT, safe='')}/session-evidence"
    request = urllib.request.Request(url, headers=http_auth.request_headers(base_url, {}))
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            value = json.load(response)
    except urllib.error.HTTPError as error:
        with error:
            if error.code == 404:
                return None
        raise
    value = value if isinstance(value, dict) else {}
    found = value.get("channel_id")
    if value.get("provider") != "antigravity" or not isinstance(found, str) or not found.isdigit():
        raise ValueError(f"{AGENT} has no antigravity channel")
    return found


def settings(config_path, config, channel_id):
    return {
        "cell": CELL, "state_dir": str(Path(config["state_dir"]) / "agy"),
        "rotation_interval_s": INTERVAL_S, "core_interval_s": None, "max_run_s": RESERVED_S,
        "resource": {**config["resource"], "parents": [channel_id], "scope": channel_lock.SINGLE_PARENT},
        "driver": [sys.executable, "-m", "scripts.e2e.continuous.agy_driver", "--config", str(config_path),
                   "--channel-id", channel_id],
        "budget": {"agy": {"rolling_requests": 2, "rolling_time_s": 2 * RESERVED_S}},
        "reservation": {"R1": {"agy": {"requests": 1, "time_s": RESERVED_S}}},
        "required_assertions": {plan.AGY_SCENARIO: ASSERTIONS},
    }


class Inputs:
    def __init__(self):
        self.count = 0

    def before_send(self, _content):
        self.count += 1


def judged(row, counts, status):
    checks = [item for item in row.get("assertions") or [] if isinstance(item, dict)]
    labels = {marker.rstrip("]").rsplit(":", 1)[-1]: count for marker, count in counts.items()}
    result = []
    for name, (unfinished, answered) in STEPS.items():
        absent = next((item.get("passed") for item in checks if isinstance(item.get("spec"), dict)
                       and f":{unfinished}]" in str(item["spec"].get("marker_absent"))), None)
        passed = absent is True and labels.get(answered) == 1
        result.append({"key": f"{plan.AGY_SCENARIO}/{name}", "status": "PASS" if passed else "FAIL",
                       "complete": absent is not None})
    return result + [{"key": f"{plan.AGY_SCENARIO}/scenario", "status": status, "complete": status != "UNEVALUABLE"}]


def run(args, config, spawn=subprocess.run):
    host, channel_id = config["release_host"], args.channel_id
    report = {"schema_version": 2, "status": "UNEVALUABLE", "transmissions": 0, "answers": 0, "evidence_paths": []}

    def deferred(status, reason):
        return {"schema_version": 2, "status": status, "reason": reason, "transmissions": 0}

    channel_lock.inherited()
    try:
        before = release_host.detail(host["base_url"])
        report.update(release_host.identity(host, before))
    except (OSError, ValueError, KeyError, TypeError):
        return deferred("DEFERRED_BUSY", "SERVER_UNOBSERVABLE")
    if report["head"] != args.deploy_sha or release_host.deploying(host["deploy_lock"]):
        return deferred("DEFERRED_DEPLOY", "SERVER_CHANGED_BEFORE_RUN")
    quota = provider_quota.exhausted(host["base_url"], "antigravity", channel_id)
    if quota:
        return deferred("DEFERRED_BUSY", f"PROVIDER_QUOTA_EXHAUSTED: {quota}")
    target = ["--base-url", host["base_url"], "--cell", args.cell, "--channel-id", channel_id,
              "--queue-runtime-root", host["runtime_root"]]
    idle = spawn([sys.executable, str(smoke_driver.REPO / "scripts/e2e/post_deploy_turn_smoke.py"), "preflight",
                  "--failure-json", *target], cwd=smoke_driver.REPO, capture_output=True, text=True)
    if idle.returncode != 0:
        try:
            failure = preflight_evidence.bounded(json.loads(idle.stdout or ""))
        except ValueError:
            failure = None
        return deferred("DEFERRED_BUSY", "CELL_NOT_IDLE: " + (failure or {"stage": "preflight"})["stage"])
    smoke, _compare = smoke_driver._smoke()  # noqa: SLF001
    run_id = f"{args.run_id}-{args.scenario}-{args.cell}"
    markers = smoke.expected_markers(smoke_driver.SCENARIOS, args.scenario, run_id, args.cell)
    out = Path(config["state_dir"]) / "agy" / "outputs" / "e2e" / args.run_id / f"{args.scenario}.{args.cell}"
    write_json(out / "plan.json", {"run_id": run_id, "markers": markers, "channel_id": channel_id})
    inputs = Inputs()
    driver_rc = smoke_driver._harness(smoke.cell_driver, inputs, out / "relay.log", [  # noqa: SLF001
        *target, "--scenarios", str(smoke_driver.SCENARIOS), "--filter", args.scenario, "--run-id", run_id,
        "--no-reset-before-each", "--phase-deadline-s", str(HARNESS_S), "--output", str(out),
        "--required-agent-mode", "real_live", "--required-coverage-class", "live"])
    shown = smoke._load_report(out / f"report.{args.cell}.json")  # noqa: SLF001
    outcome = smoke.classify(report=shown, scenario_id=args.scenario, cell=args.cell, channel_id=channel_id,
                             run_id=run_id, driver_rc=driver_rc, markers=markers)
    rows = shown.get("scenarios") if isinstance(shown, dict) else None
    row = rows[0] if isinstance(rows, list) and len(rows) == 1 and isinstance(rows[0], dict) else {}
    status, reason = smoke_driver.observation(outcome, row)
    try:
        if release_host.identity(host, release_host.detail(host["base_url"])) != release_host.identity(host, before):
            status, reason = ("FAIL" if status == "FAIL" else "UNEVALUABLE"), "SERVER_CHANGED_DURING_RUN"
    except (OSError, ValueError, KeyError, TypeError):
        status, reason = ("FAIL" if status == "FAIL" else "UNEVALUABLE"), "SERVER_UNOBSERVABLE"
    counts = row.get("marker_counts") if isinstance(row.get("marker_counts"), dict) else {}
    counts = {marker: count for marker, count in counts.items() if type(count) is int}
    report.update(status=status, transmissions=inputs.count, answers=sum(counts.get(marker, 0) > 0 for marker in markers),
                  assertions=judged(row, counts, status),
                  evidence_paths=[str(out / name) for name in (f"report.{args.cell}.json", "relay.log")])
    if reason:
        report["reason"] = reason
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("--config", "--channel-id", "--scenario", "--cell", "--run-id", "--profile", "--budget", "--deploy-sha"):
        parser.add_argument(name, required=True)
    args = parser.parse_args(argv)
    print(json.dumps(run(args, runner.load_config(args.config)), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
