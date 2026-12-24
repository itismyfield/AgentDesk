from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import uuid
from pathlib import Path
from time import monotonic

from . import assertions, feature_accounting
from . import cli_cell_posts as posts
from . import cli_cell_session as sessions


class SmokeFailure(RuntimeError):
    pass


def _receipt(value, expected):
    if not isinstance(value, dict) or any(
        value.get(key) != item or type(value.get(key)) is not type(item)
        for key, item in expected.items()
    ):
        raise SmokeFailure("CLI receipt does not match the selected test cell or operation")
    return value


def _invoke(ctx, argv, trace, runner, timeout, guard, refusal):
    ctx.verify()
    if guard is not None:
        guard()
    command = {"command": argv[0], "timeout_s": timeout, "exit_code": None}
    trace.append(command)
    started = monotonic()
    try:
        child = runner(
            [str(ctx.binary), "--json", *argv], cwd=ctx.root, env=ctx.environment,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout, check=False,
        )
    except subprocess.TimeoutExpired:
        raise SmokeFailure("CLI timed out; delivery unknown, not retried") from None
    except OSError:
        raise SmokeFailure("verified test CLI could not be executed") from None
    finally:
        command["elapsed_ms"] = round((monotonic() - started) * 1000)
    command["exit_code"] = child.returncode
    if refusal is not None:
        if child.returncode != 1 or child.stderr.decode("utf-8", "replace").strip() != f"Error: {refusal}":
            raise SmokeFailure("CLI did not return the documented refusal; not retried")
        command["refusal"] = refusal
        return None
    if child.returncode:
        raise SmokeFailure("CLI returned a nonzero exit code; not retried")
    try:
        value = json.loads(child.stdout)
    except (TypeError, UnicodeError, ValueError):
        raise SmokeFailure("CLI response is not JSON") from None
    if type(value) is not dict:
        raise SmokeFailure("CLI response is not an object")
    receipt = {}
    for field, pattern in (("channel_id", r"[0-9]{1,20}"), ("message_id", r"[0-9]{1,20}"),
                           ("turn_id", r"discord:[0-9]{1,20}:[0-9]{1,20}")):
        item = value.get(field)
        if isinstance(item, str) and re.fullmatch(pattern, item):
            receipt[field] = item
    for field in ("ok", "prefixed", "queue_preserved"):
        if type(value.get(field)) is bool:
            receipt[field] = value[field]
    command["receipt"] = receipt
    return value


def _post(ctx, invoke, marker, expect_reply, timeout, quiet):
    channel = ctx.channel_id
    after = posts.read_anchor(ctx.discord, channel)
    if expect_reply is None:
        expected = posts.long_content(marker)
        response = _receipt(invoke([
            "send", "--target", f"channel:{channel}", "--bot", "notify", "--content", expected,
        ]), {"ok": True, "channel_id": channel, "target": f"channel:{channel}", "bot": "notify", "delivery": "chunked"})
        bot = ctx.notify_bot_id
    else:
        response = _receipt(invoke(posts.handoff_args(ctx, marker, expect_reply)), {
            "to_agent_id": ctx.to_agent, "channel_id": channel, "channel_kind": ctx.channel_kind,
            "bot": "command", "prefixed": True,
        })
        expected = posts.handoff_content(ctx.from_agent, ctx.to_agent, marker, expect_reply)
        bot = ctx.command_bot_id
    message_id = response.get("message_id")
    if type(message_id) is not str or not message_id.isascii() or not message_id.isdecimal():
        raise SmokeFailure("CLI response has no Discord message ID")
    return posts.observe_posts(
        ctx.discord, channel_id=channel, after_id=after, marker=marker, bot_id=bot,
        receipt_id=message_id, content=expected, chunked=expect_reply is None,
        timeout_s=timeout, quiet_s=quiet,
    )


def run(ctx, *, driver, timeout=60.0, runner=subprocess.run, quiet_s=3.0):
    nonce = uuid.uuid4().hex
    steps = {}
    timeout = max(1.0, min(float(timeout), 180.0))

    def step(name, action):
        marker = f"ADK-CLI-{nonce}-{name}"
        entry = steps[name] = {"marker": marker, "cli": [], "status": "fail"}
        def invoke(argv, *, guard=None, refusal=None):
            return _invoke(ctx, argv, entry["cli"], runner, timeout, guard, refusal)

        try:
            entry["observed"] = action(marker, invoke)
            entry["status"] = "pass"
        except (OSError, ValueError, KeyError, TypeError, RuntimeError, assertions.AssertionError) as error:
            entry["reason"] = (
                str(error) if isinstance(error, (SmokeFailure, sessions.SessionEvidenceError, posts.ObservationError))
                else type(error).__name__
            )

    step("start-turn", lambda marker, cli: sessions.observe_start(driver, ctx, marker, cli, timeout))
    step("force-kill", lambda marker, cli: sessions.refused_kill(driver, ctx, marker, cli, timeout))
    for name, reply in (("expect-true", True), ("expect-false", False), ("long-send", None)):
        step(name, lambda marker, cli: _post(ctx, cli, marker, reply, timeout, quiet_s))
    return {
        "status": "pass" if all(result["status"] == "pass" for result in steps.values()) else "fail",
        "instance_id": ctx.instance_id, "channel_id": ctx.channel_id,
        "source_channel_id": ctx.from_channel_id, "steps": steps,
        "assertions": [{"name": name, "status": entry["status"]} for name, entry in steps.items()],
    }


def add_arguments(parser):
    parser.add_argument("--cli-cell-smoke", action="store_true", help="Run only the isolated CLI send/kill-refusal scenario.")
    parser.add_argument("--dev-instance-base", type=Path, help="Private dev-instance parent directory for CLI smoke.")
    parser.add_argument("--dev-instance-id", help="Canonical UUID of the verified Full instance for CLI smoke.")


def main(args, driver, *, admit=None, run=run) -> int:
    sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
    from . import cli_cell_context

    scenario = cli_cell_context.SCENARIO
    if driver.cell_runtime(args.cell) != "herdr" or args.filter or args.herdr_restart_observe_only:
        print("[e2e] CLI smoke is a standalone Herdr cell scenario", file=sys.stderr)
        return 2
    if args.dry_run:
        print(f"[e2e] would run {scenario} cell={args.cell}: command true/false, long send, start-turn, refused Herdr force-kill")
        return 0
    if not args.allow_destructive or os.environ.get("AGENTDESK_E2E_ALLOW_DESTRUCTIVE") != "1":
        print("[e2e] CLI smoke requires both destructive opt-ins", file=sys.stderr)
        return 2

    import fcntl
    from scripts.dev_instance.files import InstanceError, _open_dir

    provider = driver.cell_provider(args.cell)
    output_dir = driver.resolve_output_dir(args.output, args.cell)
    try:
        context = (admit or cli_cell_context.admit_cli_cell)(
            args, provider=provider, kind=driver.cell_channel_kind(args.cell))
        fd = _open_dir(context.root)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            context.verify()
            result = run(context, driver=driver, timeout=args.turn_start_timeout_s)
        finally:
            os.close(fd)
    except (InstanceError, OSError, ValueError, KeyError, TypeError, RuntimeError) as error:
        reason = str(error) if isinstance(error, InstanceError) else type(error).__name__
        result = {"status": "fail", "reason": reason}
    result = {**result, "id": scenario, "cell": args.cell, "provider": provider}
    summary_path = output_dir / f"report.{args.cell}.json"
    summary_path.write_text(json.dumps({
        "schema_version": feature_accounting.SCHEMA_VERSION,
        "run_id": args.run_id, "cell": args.cell, "provider": provider,
        "runtime": driver.cell_runtime(args.cell), "channel_id": args.channel_id,
        "scenarios": [result], "totals": feature_accounting.totals([result]),
    }, indent=2), encoding="utf-8")
    print(f"[e2e] {scenario}: {result['status']} report → {summary_path}")
    return 0 if result["status"] == "pass" else 1
