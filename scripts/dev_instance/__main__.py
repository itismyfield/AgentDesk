"""Declare instances and run their explicitly bounded, non-ready supervisor."""

import argparse
import json
import os
import sys
import uuid
from pathlib import Path

from .config import BlockedAgyLogin, BlockedClaudeLogin, BlockedCodexLogin, discover_agy_login, host_claude_login, host_codex_login
from .down import remove
from .files import BlockedBinary, InstanceError, instance_root, safe_absolute, write_credential
from .manifest import child_environment, prepare, read_json, validate
from .profile import Unevaluable, require_preconditions
from .lease import LeaseBusy
from .lifecycle import CleanupPending, supervise


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise InstanceError("invalid command arguments; inline credentials are forbidden")


def main(argv=None):
    parser = Parser(description="Declare and supervise isolated test instances")
    commands = parser.add_subparsers(dest="command", required=True, parser_class=Parser)
    create = commands.add_parser("prepare")
    create.add_argument("worktree")
    create.add_argument("--profile", required=True)
    create.add_argument("--instance", default=None)
    create.add_argument("--api-port", type=int)
    create.add_argument("--pg-port", type=int)
    create.add_argument("--claude-login", action="store_true",
                        help="macOS: the active personal login; Linux: the dedicated test slot directory")
    create.add_argument("--claude-slot", type=int, default=2, help="Linux test login slot (2 or 3)")
    create.add_argument("--codex-login", action="store_true", help="Use a dedicated Codex test login")
    create.add_argument("--codex-slot", type=int, choices=(1, 2, 3), default=1)
    create.add_argument("--codex-cli", metavar="PATH", help="Absolute path to the native Codex executable for --codex-login")
    create.add_argument("--agy-login", action="store_true", help="Run agy from the dedicated ~/.adk/dev/agy-login home")
    inspect = commands.add_parser("validate")
    inspect.add_argument("--instance", required=True)
    inspect.add_argument("--require-credentials", action="store_true")
    inspect.add_argument("--witness")
    credential = commands.add_parser("credential", help="Read one root credential from stdin")
    credential.add_argument("--instance", required=True)
    credential.add_argument("--name", required=True)
    observe = commands.add_parser("observe-agy-acp", help="Read human steering, one owned restart and its delivery evidence")
    for field in ("instance", "original", "steering", "marker"):
        observe.add_argument("--" + field, required=True)
    observe.add_argument("--timeout", type=float, default=600)
    down = commands.add_parser("down", help="Stop and remove one isolated instance")
    down.add_argument("--instance", required=True)
    down.add_argument("--if-idle", action="store_true", help="Remove only with an idle pool and stopped owners")
    up = commands.add_parser("up")
    measure = commands.add_parser("measure")
    for run in (up, measure):
        run.add_argument("--instance", required=True)
        run.add_argument("--head", required=True)
        run.add_argument("--binary-sha256", required=True)
        run.add_argument("--wall-timeout", type=float, required=True)
        run.add_argument("--stop-grace", type=float, required=True)
        run.add_argument("--resources", required=run is measure, help="Resource specification JSON")
    up.add_argument("--max-gateway", type=int, default=1)
    up.add_argument("--agy-acp-restart-once", action="store_true")
    for name in ("source", "scenario", "cache", "key"):
        measure.add_argument("--" + name, required=True)
    measure.add_argument("--before")
    args = None
    try:
        args = parser.parse_args(argv)
        base = safe_absolute(Path.home() / ".adk/dev/instances")
        if args.command == "prepare":
            if args.codex_cli is not None and not args.codex_login:
                raise InstanceError("--codex-cli requires --codex-login")
            profile = read_json(Path(args.profile).absolute())
            instance_id = args.instance or str(uuid.uuid4())
            result = prepare(base, instance_id, Path(args.worktree).absolute(), profile, os.environ,
                             args.api_port, args.pg_port, host_claude_login(Path.home(), args.claude_slot) if args.claude_login else None,
                             discover_agy_login(Path.home(), instance_root(base, instance_id)) if args.agy_login else None,
                             host_codex_login(Path.home(), args.codex_slot, instance_root(base, instance_id),
                                              args.codex_cli) if args.codex_login else None)
        elif args.command == "down":
            result = remove(base, args.instance, os.environ, if_idle=args.if_idle)
        elif args.command == "observe-agy-acp":
            from .driver import observe_agy_acp
            result = observe_agy_acp(base, args.instance, args.original, args.steering, args.marker, args.timeout,
                                     ready=lambda frame: print(json.dumps(frame, sort_keys=True), flush=True))
            print(json.dumps(result, sort_keys=True))
            return 0 if result["status"] == "OBSERVED" else 3
        elif args.command in ("up", "measure"):
            result = supervise(base, args.instance, os.environ, binary_sha256=args.binary_sha256,
                               head=args.head, wall_timeout=args.wall_timeout,
                               stop_grace=args.stop_grace, max_gateway=getattr(args, "max_gateway", 1),
                               resources=read_json(safe_absolute(args.resources)) if args.resources else None,
                               control_stream=sys.stdin if args.command == "up" and args.resources else None,
                               measurement=args if args.command == "measure" else None,
                               agy_acp_restart_once=getattr(args, "agy_acp_restart_once", False))
            for line in result.pop("evidence", ()):
                print(line)
            if result["status"] == "UNEVALUABLE":
                print(json.dumps(result, sort_keys=True))
                return 3
        else:
            result = validate(base, args.instance, os.environ,
                              require_credentials=getattr(args, "require_credentials", False))
            if args.command == "credential":
                write_credential(instance_root(base, args.instance), args.name, sys.stdin.buffer)
                result = {"status": "CREDENTIAL_WRITTEN", "instance_id": args.instance}
            elif args.witness:
                require_preconditions(result, read_json(Path(args.witness).absolute()))
                result = {"status": "PRECONDITIONS_CONFIRMED", "live_ready": False}
            else:
                child_environment(result, os.environ)
                result = {"status": "DECLARATION_VALID", "live_ready": False, "instance_id": args.instance}
        print(json.dumps(result, sort_keys=True))
        return 6 if result.get("status") == "HOLD" else 7 if result.get("status") in {"FAILED", "TIMEOUT"} else 0
    except BlockedBinary:
        print(json.dumps({"status": "BLOCKED_BINARY"}))
        return 4
    except (BlockedClaudeLogin, BlockedCodexLogin) as blocked:
        print(json.dumps({"status": "BLOCKED", "reason": str(blocked), "login": blocked.login, "live_ready": False}))
        return 4
    except BlockedAgyLogin:
        print(json.dumps({"status": "BLOCKED", "reason": "agy login home MCP state is not empty", "live_ready": False}))
        return 4
    except LeaseBusy:
        print(json.dumps({"status": "DEFERRED_BUSY", "live_ready": False}))
        return 5
    except CleanupPending:
        print(json.dumps({"status": "HOLD", "live_ready": False}))
        return 6
    except Unevaluable:
        print(json.dumps({"status": "UNEVALUABLE(precondition)"}))
        return 3
    except (InstanceError, OSError, ValueError, TypeError) as error:
        if getattr(args, "command", None) == "measure":
            print(json.dumps({"status": "UNEVALUABLE", "live_ready": False}))
            return 3
        reason = str(error) or "invalid isolated instance declaration"
        print(json.dumps({"status": "REJECTED", "reason": reason}))
        return 2


if __name__ == "__main__":
    sys.exit(main())
