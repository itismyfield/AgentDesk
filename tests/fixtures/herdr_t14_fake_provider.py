#!/usr/bin/python3
"""Offline native-stdin provider for the isolated T14 client acceptance fixture."""
import base64
import datetime
import hashlib
import json
import os
import pathlib
import re
import select
import shlex
import subprocess
import sys
import termios
import time
import traceback
import tty
import urllib.parse
import urllib.request
import uuid

ROOT = pathlib.Path(__ROOT__).resolve()
CASE = pathlib.Path(__CASE__).resolve()
PROVIDER = __PROVIDER__
SCRIPT_PROVIDER = pathlib.Path(sys.argv[0]).name

def append(path, value):
    data = (json.dumps(value, separators=(",", ":")) + "\n").encode()
    with open(path, "ab", buffering=0) as f:
        f.write(data)
        os.fsync(f.fileno())

def atomic(path, value):
    temp = pathlib.Path(str(path) + ".tmp")
    with open(temp, "w") as f:
        json.dump(value, f)
        f.flush()
        os.fsync(f.fileno())
    os.replace(temp, path)

def provider_error(kind, value, trace):
    atomic(CASE / "provider-error.json", {"type": kind.__name__, "message": str(value),
        "traceback": "".join(traceback.format_exception(kind, value, trace))})
    sys.__excepthook__(kind, value, trace)

sys.excepthook = provider_error

def wait_file(path):
    end = time.monotonic() + 90
    while not pathlib.Path(path).is_file():
        if time.monotonic() >= end:
            raise RuntimeError("T14 missing owned control/release: " + str(path))
        time.sleep(0.025)

def wait_dialog_release(path):
    while not path.is_file():
        if select.select([0], [], [], 0.025)[0] and not path.is_file():
            append(CASE / "early-inputs.jsonl", {"at": stamp(), "provider": PROVIDER})
            raise RuntimeError("input before release")

def stamp():
    return datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")

def record_input(prompt, **fields):
    frame = re.search(r"^\[User: ", prompt, re.MULTILINE)
    current = prompt[frame.start():] if frame else prompt
    append(CASE / "provider-inputs.jsonl", dict({"at": stamp()}, **fields, pid=os.getpid(), prompt=prompt, current=current))
    return current

if PROVIDER == "antigravity":
    if sys.argv[1:] == ["--version"]:
        print("agy 1.2.0")
        raise SystemExit(0)
    if sys.argv[1:] == ["usage", "--json"]:
        bucket = {"id": "gemini-5h", "remaining_fraction": 1}
        print(json.dumps({"command": {"data": {"groups": [{"buckets": [bucket]}]}}}))
        raise SystemExit(0)
    assert sys.argv[1] == "acp"
    executable = pathlib.Path(sys.argv[0]).resolve()
    assert executable == ROOT / "bin/agy"
    append(CASE / "provider-starts.jsonl", {"pid": os.getpid(), "script": str(executable), "at": stamp()})
    steps = json.loads((CASE / "script.json").read_text())["steps"]
    session = str(uuid.uuid4())
    pending = None
    for line in sys.stdin:
        frame = json.loads(line)
        method = frame["method"]
        if method == "initialize":
            result = {"protocolVersion": 1, "agentCapabilities": {}}
        elif method == "session/new":
            result = {"sessionId": session}
        elif method == "session/cancel":
            assert frame["params"]["sessionId"] == session and pending is not None
            print(json.dumps({"jsonrpc": "2.0", "id": pending, "result": {"stopReason": "cancelled"}}), flush=True)
            pending = None
            continue
        else:
            assert method == "session/prompt" and frame["params"]["sessionId"] == session
            prompt = frame["params"]["prompt"][0]["text"]
            current = record_input(prompt)
            step = next(step for marker, step in steps.items() if marker in current)
            if "thought" in step:
                update = {"sessionUpdate": "agent_thought_chunk",
                          "content": {"type": "text", "text": step["thought"]}}
                print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                                  "params": {"sessionId": session, "update": update}}), flush=True)
            if "release_after_thought" in step:
                tool = {"sessionUpdate": "tool_call", "toolCallId": "fixture-inspection",
                        "kind": "execute", "status": "in_progress", "title": "Inspect fixture"}
                print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                                  "params": {"sessionId": session, "update": tool}}), flush=True)
                wait_file(CASE / step["release_after_thought"])
                tool = {"sessionUpdate": "tool_call_update", "toolCallId": "fixture-inspection",
                        "status": "completed"}
                print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                                  "params": {"sessionId": session, "update": tool}}), flush=True)
            if "hold_tool" in step:
                assert pending is None
                pending = frame["id"]
                update = {"sessionUpdate": "tool_call", "toolCallId": step["hold_tool"], "kind": "execute",
                          "status": "in_progress", "title": step["hold_tool"]}
                print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                                  "params": {"sessionId": session, "update": update}}), flush=True)
                atomic(CASE / step["hold_tool"], {"session": session, "prompt": pending})
                continue
            answer = step["answer"]
            update = {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": answer}}
            print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                              "params": {"sessionId": session, "update": update}}), flush=True)
            result = {"stopReason": "end_turn"}
        print(json.dumps({"jsonrpc": "2.0", "id": frame["id"], "result": result}), flush=True)
    raise SystemExit(0)

if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.160.0" if SCRIPT_PROVIDER == "codex" else "2.1.81 (Claude Code)")
    raise SystemExit(0)
if SCRIPT_PROVIDER == "codex" and sys.argv[1:] == ["resume", "--help"]:
    print("--dangerously-bypass-hook-trust --no-daemon")
    raise SystemExit(0)
if SCRIPT_PROVIDER != PROVIDER:
    append(CASE / "unexpected-provider.jsonl", {"pid": os.getpid(), "argv": sys.argv})
    raise SystemExit(97)
script_path = CASE / "script.json"
scripted = script_path.is_file()
if scripted:
    script = json.loads(script_path.read_text())
    pane = os.environ[script["pane_env"]]
    assert pane
    executable = pathlib.Path(sys.argv[0]).resolve()
    assert executable == ROOT / "bin" / PROVIDER
    append(CASE / "provider-starts.jsonl", {"pid": os.getpid(), "script": str(executable),
        "at": stamp(), "pane": pane})
    args = sys.argv[1:]
    if PROVIDER == "codex":
        import tomllib
        hooks = tomllib.loads(next(arg for arg in args if arg.startswith("hooks={")))["hooks"]
        session = str(uuid.uuid4())
        now = datetime.datetime.now(datetime.timezone.utc)
        source = pathlib.Path(os.environ["CODEX_HOME"]) / "sessions" / now.strftime("%Y/%m/%d") / (
            now.strftime("rollout-%Y-%m-%dT%H-%M-%S-") + session + ".jsonl")
        assert source.resolve().is_relative_to(ROOT)
        source.parent.mkdir(parents=True, exist_ok=True)
    else:
        flag = "--session-id" if "--session-id" in args else "--resume"
        session = str(uuid.UUID(args[args.index(flag) + 1]))
        project = "".join(c if c.isalnum() else "-" for c in os.getcwd())
        source = pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"]) / "projects" / project / (session + ".jsonl")
        assert source.resolve().is_relative_to(ROOT)
        source.parent.mkdir(parents=True, exist_ok=True)
        source.touch()
        settings = pathlib.Path(args[args.index("--settings") + 1]).resolve(strict=True)
        assert settings.is_relative_to(ROOT)
        hooks = json.loads(settings.read_text())["hooks"]
else:
    expected_isolation = {
        "PATH": str(ROOT / "bin") + ":/usr/bin:/bin",
        "HOME": str(CASE / "home"),
        "CODEX_HOME": str(CASE / ("home/.adk/profiles/codex/t14-empty" if PROVIDER == "codex" else "codex-home")),
        "CLAUDE_CONFIG_DIR": str(CASE / "claude-config"),
        "XDG_CONFIG_HOME": str(CASE / "home/xdg"),
        "XDG_STATE_HOME": str(CASE / "state"),
        "XDG_DATA_HOME": str(CASE / "data"),
        "XDG_CACHE_HOME": str(CASE / "cache"),
        "XDG_RUNTIME_DIR": str(CASE / "run"),
        "TMPDIR": str(CASE / "tmp"),
        "SHELL": "/bin/bash",
    }
    isolation = {key: os.environ.get(key) for key in expected_isolation}
    atomic(CASE / "provider-isolation.json", {"pid": os.getpid(), "expected": expected_isolation,
        "isolation": isolation, "matches": isolation == expected_isolation})
    assert isolation == expected_isolation, "T14 actual provider exec environment must remain sealed"
    context = pathlib.Path(os.environ["AGENTDESK_BINDING_CONTEXT"]).resolve(strict=True)
    assert context.is_relative_to(ROOT), "T14 context must be in the owned scratch"
    herdr_all_env = {k: v for k, v in os.environ.items() if k.startswith("HERDR_")}
    herdr_env = {k: os.environ[k] for k in ("HERDR_ENV", "HERDR_PANE_ID")}
    assert herdr_env["HERDR_ENV"] == "1" and herdr_env["HERDR_PANE_ID"], "T14 provider requires pane identity"
    assert herdr_all_env == herdr_env, "T14 provider must inherit only Herdr pane identity"
    seen = {"pid": os.getpid(), "pgid": os.getpgrp(), "ppid": os.getppid(),
            "provider": PROVIDER, "script": str(pathlib.Path(sys.argv[0]).resolve()),
            "argv": sys.argv, "context": str(context), "context_sha256": hashlib.sha256(context.read_bytes()).hexdigest(),
            "herdr_env": herdr_env, "herdr_all_env": herdr_all_env, "interpreter": sys.executable,
            "isolation": isolation}
    atomic(CASE / "context-seen.json", seen)
    append(CASE / "provider-starts.jsonl", seen)
    wait_file(CASE / "control.json")
    control = json.loads((CASE / "control.json").read_text())
    assert control["provider"] == PROVIDER
    assert len(control["prompts"]) == len(control["answers"]) == 3
    assert hashlib.sha256(context.read_bytes()).hexdigest() == seen["context_sha256"]
    context_data = json.loads(context.read_text())
    assert context_data["provider"] == PROVIDER
    # BindingContext.host identifies the execution node; the actual pane proves its backend.
    assert context_data["host"] == control["execution_node"]
    assert context_data["launch_mode"] == "fresh"
    args = sys.argv[1:]
    assert not any(arg in ("resume", "continue") or arg.startswith(("--resume", "--continue")) for arg in args)
    if PROVIDER == "claude":
        at = args.index("--session-id")
        assert args[at + 1] == control["session_id"], "T14 native session came from the actual prepared argv"
    if context_data.get("expected_native_session_id") is not None:
        assert context_data["expected_native_session_id"] == control["session_id"]
    uuid.UUID(control["session_id"])
    envelope = control["binding_envelope"]
    decoded = json.loads(base64.urlsafe_b64decode(envelope + "=" * (-len(envelope) % 4)))
    assert decoded["context"]["Captured"] == context_data, "T14 hook header captures this actual exec context"
    source = pathlib.Path(control["transcript_path"]).resolve()
    assert source.is_relative_to(ROOT)
    source.parent.mkdir(parents=True, exist_ok=True)
    assert not source.exists(), "T14 provider alone creates its native source"
    parsed = urllib.parse.urlparse(control["hook_url"])
    assert parsed.scheme == "http" and parsed.hostname == "127.0.0.1" and parsed.port != 8791
    assert parsed.path in ("", "/") and not parsed.query and not parsed.fragment
    session = control["session_id"]
    logical = json.loads(context.read_text())["tmux_session"]

def hook(event, extra):
    payload = {"hook_event_name": event, "session_id": session, "cwd": os.getcwd(), "transcript_path": str(source)}
    payload.update(extra)
    if scripted:
        command = shlex.split(hooks[event][0]["hooks"][0]["command"])
        assert pathlib.Path(command[0]).resolve() == pathlib.Path(script["agentdesk"])
        assert command[1] == PROVIDER + "-hook-relay"
        assert command[command.index("--endpoint") + 1] == script["endpoint"]
        result = subprocess.run(command, input=json.dumps(payload).encode(), capture_output=True, timeout=5)
        append(CASE / "hook-receipts.jsonl", {"event": event, "at": stamp(), "code": result.returncode,
            "error": result.stderr.decode(errors="replace")})
        result.check_returncode()
        return
    url = control["hook_url"].rstrip("/") + "/hooks/" + PROVIDER + "/" + event + "?session_id=" + urllib.parse.quote(logical)
    request = urllib.request.Request(url, json.dumps(payload).encode(),
        {"content-type": "application/json", "x-agentdesk-binding-context": control["binding_envelope"]}, method="POST")
    # Empty proxies make the actual HTTP request local even if a caller's environment is unusual.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=10) as response:
        assert response.status == 202, "T14 actual hook ingress must accept"
        response.read()
    append(CASE / "hook-receipts.jsonl", {"event": event, "url": url, "payload": payload, "status": 202})

def startup():
    if PROVIDER == "codex":
        append(source, {"timestamp": stamp(), "type": "session_meta", "payload": {
            "id": session, "session_id": session, "timestamp": stamp(), "cwd": os.getcwd(), "originator": "codex-tui",
            "cli_version": "0.160.0", "source": "cli"}})
    else:
        with open(source, "xb") as f:
            f.flush()
            os.fsync(f.fileno())
    hook("SessionStart", {"source": "startup"})

DIALOG = ("Approval required\r\n› 1. Yes\r\n  2. No\r\n\r\n  gpt-5.5 · Fast off · Context 100% left"
          if PROVIDER == "codex" else "Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\nEsc to cancel")

def read_frame(raw):
    bracket = False
    while True:
        chunk = os.read(0, 1)
        if not chunk:
            raise RuntimeError("T14 stdin ended before its three real inputs")
        raw.extend(chunk)
        if raw.endswith(b"\x1b[200~"):
            bracket = True
        elif raw.endswith(b"\x1b[201~"):
            bracket = False
        if chunk != b"\r" or bracket:
            continue
        return bytes(raw[:-1]).replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"").decode("utf-8")

def joined_input(turn):
    ready("✻ Working… (esc to interrupt)")
    prompt = read_frame(bytearray())
    received = stamp()
    prompt_id = str(uuid.uuid4())
    append(source, {"timestamp": stamp(), "sessionId": session, "type": "user", "uuid": prompt_id,
        "message": {"role": "user", "content": prompt}})
    hook("UserPromptSubmit", {"prompt": prompt, "prompt_id": prompt_id})
    record_input(prompt, at=received, turn=turn)

def ready(answer=""):
    if PROVIDER == "codex":
        text = answer + "\r\n\r\n›\r\n\r\n  gpt-5.5 xhigh · " + os.getcwd()
    else:
        line = "────────────────────────────────────────────────────"
        text = answer + "\r\n" + line + "\r\n❯ \r\n" + line + "\r\n  🤖 Opus(H) │ 7% │ MCP: 2"
    os.write(1, ("\x1b[2J\x1b[H\x1b[?2004h" + text).encode())

def background_turn(modal):
    wait_file(CASE / "background")
    turn = str(uuid.uuid4())
    def message(role, text, stop=None):
        body = {"role": role, "content": text}
        if role == "assistant":
            body.update(id=str(uuid.uuid4()), stop_reason=stop, content=[{"type": "text", "text": text}])
        append(source, {"timestamp": stamp(), "sessionId": session, "type": role,
            "uuid": str(uuid.uuid4()), "apiBlockIndex": 0, "message": body})
    message("user", "<task-notification>background complete</task-notification>")
    message("assistant", "working9884")
    ready("✻ Working… (esc to interrupt)")
    atomic(CASE / "streaming.json", {"turn": turn})
    if modal:
        os.write(1, ("\x1b[2J\x1b[H" + DIALOG).encode())
        atomic(CASE / "blocked.json", {"turn": turn})
        wait_dialog_release(CASE / "release")
        ready("✻ Working… (esc to interrupt)")
    frame = bytearray()
    while not (CASE / "finish-background").exists():
        if not select.select([0], [], [], 0.025)[0]:
            continue
        chunk = os.read(0, 1)
        if not chunk:
            raise EOFError("background stdin")
        frame.extend(chunk)
        if frame.endswith(b"\x1b[201~\r"):
            prompt = bytes(frame[:-1]).replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"").decode()
            frame.clear()
            record_input(prompt, turn=turn)
            message("user", prompt)
            hook("UserPromptSubmit", {"prompt": prompt, "prompt_id": str(uuid.uuid4())})
    message("assistant", "done9884", "end_turn")
    for subtype in ("stop_hook_summary", "turn_duration"):
        append(source, {"timestamp": stamp(), "sessionId": session, "type": "system", "subtype": subtype})
    hook("Stop", {"stop_hook_active": False, "last_assistant_message": "done9884"})
    ready("done9884")
    atomic(CASE / "idle.json", {"turn": turn})

original = termios.tcgetattr(0)
tty.setraw(0, termios.TCSANOW)
try:
    if scripted and PROVIDER == "codex":
        startup()
    elif scripted:
        if (CASE / "hold-session-start").is_file():
            wait_dialog_release(CASE / "release")
        hook("SessionStart", {"source": "resume" if flag == "--resume" else "startup"})
    elif PROVIDER == "claude":
        startup()
    ready("earlier output")
    atomic(CASE / "provider-ready.json", {"pid": os.getpid(), "provider": PROVIDER})
    raw = bytearray()
    seq = 0
    bracket = False
    absorbing = False
    while scripted or seq < 3:
        if scripted and PROVIDER == "codex" and script["pane_env"] == "TMUX_PANE" and seq == 0:
            prompt = args[-1]
        else:
            prompt = read_frame(raw)
        seq += 1
        if scripted:
            current = record_input(prompt, seq=seq, session_id=session, source=str(source.resolve()))
            steps = [value for _, value in sorted((current.index(marker), value)
                for marker, value in script["steps"].items() if marker in current)]
            step = steps[0] if steps else {}
            if len(steps) > 1:
                step = dict(step, answer="\n".join(item["answer"] for item in steps))
        else:
            assert control["prompts"][seq - 1] in prompt, "T14 actual stdin carries the expected prompt"
            append(CASE / "inputs.jsonl", {"seq": seq, "raw_bytes": list(raw), "prompt": prompt})
        raw.clear()
        if not scripted and PROVIDER == "codex" and seq == 1:
            startup()
        if absorbing:
            for row in [
                {"type": "queue-operation", "operation": "enqueue", "content": prompt},
                {"type": "queue-operation", "operation": "remove", "content": prompt, "reason": "absorbed_mid_turn"},
                {"type": "attachment", "uuid": str(uuid.uuid4()), "attachment": {
                    "type": "queued_command", "prompt": prompt, "commandMode": "prompt", "origin": {"kind": "human"}}},
            ]:
                append(source, dict(row, timestamp=stamp(), sessionId=session))
        else:
            turn = str(uuid.uuid4())
        if PROVIDER == "claude" and not absorbing:
            append(source, {"timestamp": stamp(), "sessionId": session, "type": "user", "uuid": turn,
                "message": {"role": "user", "content": prompt}})
            direct = {"prompt": prompt, "prompt_id": turn}
        elif PROVIDER == "codex":
            for record in [
                {"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}},
                {"type": "turn_context", "payload": {"turn_id": turn}},
                {"timestamp": stamp(), "type": "response_item", "payload": {"id": str(uuid.uuid4()),
                    "type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}],
                    "internal_chat_message_metadata_passthrough": {"turn_id": turn, "create_time": time.time(), "content_item_kinds": ["user.text"]}}},
                {"type": "event_msg", "payload": {"type": "item_completed", "turn_id": turn, "item": {"type": "UserMessage"}}},
            ]:
                if scripted:
                    record["timestamp"] = stamp()
                append(source, record)
            direct = {"prompt": prompt, "turn_id": turn}
        if scripted:
            if not absorbing:
                if step.get("pause_before_hook"):
                    wait_file(CASE / "release")
                hook("UserPromptSubmit", direct)
            absorbing = False
            answer = step.get("answer", "echo:" + (prompt.splitlines() or [""])[-1])
            if "exit" in step:
                raise SystemExit(step["exit"])
            if step.get("silent"):
                wait_file(CASE / "release")
            if step.get("tool"):
                tool = "toolu_" + uuid.uuid4().hex
                if PROVIDER == "codex":
                    append(source, {"timestamp": stamp(), "type": "response_item", "payload": {
                        "id": str(uuid.uuid4()), "type": "function_call", "name": "shell_command", "arguments": "{}", "call_id": tool}})
                    result = {"timestamp": stamp(), "type": "response_item", "payload": {
                        "id": str(uuid.uuid4()), "type": "function_call_output", "call_id": tool, "output": "fixture result"}}
                    append(source, result)
                    if step.get("duplicate_result"):
                        append(source, result)
                else:
                    append(source, {"timestamp": stamp(), "sessionId": session, "type": "assistant",
                        "uuid": str(uuid.uuid4()), "apiBlockIndex": 0, "message": {"id": str(uuid.uuid4()), "role": "assistant",
                        "stop_reason": "tool_use", "content": [{"type": "tool_use", "id": tool,
                        "name": "Read", "input": {"file_path": "fixture.txt"}}]}})
                    result = {"timestamp": stamp(), "sessionId": session, "type": "user", "uuid": str(uuid.uuid4()),
                        "message": {"role": "user", "content": [{"type": "tool_result",
                        "tool_use_id": tool, "content": "fixture result"}]}}
                    append(source, result)
                    if step.get("duplicate_result"):
                        append(source, result)
            if "stream" in step:
                if PROVIDER == "codex":
                    append(source, {"timestamp": stamp(), "type": "response_item", "payload": {
                        "id": str(uuid.uuid4()), "type": "message", "role": "assistant", "phase": "commentary",
                        "content": [{"type": "output_text", "text": step["stream"]}]}})
                else:
                    append(source, {"timestamp": stamp(), "sessionId": session, "type": "assistant",
                        "uuid": str(uuid.uuid4()), "apiBlockIndex": 0, "message": {"id": str(uuid.uuid4()), "role": "assistant",
                        "stop_reason": None, "content": [{"type": "text", "text": step["stream"]}]}})
                screen = step["stream"] + ("\r\n" + DIALOG if step.get("wait_dialog") else "")
                os.write(1, ("\x1b[2J\x1b[H" + screen).encode())
                if step.get("wait_dialog"):
                    atomic(CASE / "blocked.json", {"turn": turn})
                atomic(CASE / "streaming.json", {"turn": turn})
                if step.get("join"):
                    joined_input(turn)
                if step.get("absorb_next"):
                    absorbing = True
                    continue
                (wait_dialog_release if step.get("wait_dialog") else wait_file)(CASE / "release")
        else:
            if seq == 2:
                hook("UserPromptSubmit", direct)
            wait_file(CASE / ("answer-" + str(seq) + ".release"))
            if seq == 2:
                # Same actual hook identity replays after the live claim, before its answer is complete.
                hook("UserPromptSubmit", direct)
            answer = control["answers"][seq - 1]
        if scripted and "replay" in step:
            origin = time.monotonic()
            for entry in step["replay"]:
                deadline = origin + entry["at_ms"] / 1000
                while (remaining := deadline - time.monotonic()) > 0:
                    select.select([], [], [], remaining)
                record = dict(entry["record"], sessionId=session, timestamp=stamp())
                if record["type"] == "assistant":
                    record["parentUuid"] = turn
                append(source, record)
        elif PROVIDER == "claude":
            for record in [
                {"type": "assistant", "uuid": "t14-" + str(uuid.uuid4()), "apiBlockIndex": 0,
                    "message": {"id": str(uuid.uuid4()), "role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": answer}]}},
                {"type": "system", "subtype": "stop_hook_summary", "hookCount": 1, "hasOutput": True},
                {"type": "system", "subtype": "turn_duration"},
            ]:
                if scripted and step.get("usage") and record["type"] == "assistant":
                    record["message"]["usage"] = {"input_tokens": 17, "cache_read_input_tokens": 5,
                                                   "cache_creation_input_tokens": 3, "output_tokens": 9}
                record.update({"timestamp": stamp(), "sessionId": session})
                append(source, record)
        else:
            append(source, {"timestamp": stamp(), "type": "response_item", "payload": {
                "id": str(uuid.uuid4()), "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": answer}]}})
            if scripted and step.get("usage"):
                usage = {"input_tokens": 25, "cached_input_tokens": 5, "output_tokens": 9}
                append(source, {"timestamp": stamp(), "type": "event_msg", "payload": {
                    "type": "token_count", "info": {"last_token_usage": usage}}})
            complete = {"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn, "last_agent_message": answer}}
            if scripted:
                complete["timestamp"] = stamp()
            append(source, complete)
        if scripted:
            hook("Stop", {"stop_hook_active": False, "last_assistant_message": answer})
            if "move_after_stop" in step:
                destination = (ROOT / step["move_after_stop"]).resolve(strict=True)
                assert destination.is_relative_to(ROOT)
                os.chdir(destination)
                atomic(CASE / "moved.json", {"cwd": os.getcwd(), "source": str(source)})
        if scripted and step.get("approval"):
            os.write(1, ("\x1b[2J\x1b[H" + DIALOG).encode())
            atomic(CASE / "blocked.json", {"turn": turn})
            wait_dialog_release(CASE / "release")
        if scripted and step.get("withhold"):
            ready(answer)
            wait_file(CASE / "withhold")
            def readiness(subtype):
                append(source, {"timestamp": stamp(), "sessionId": session, "type": "system", "subtype": subtype})
            if PROVIDER == "claude":
                readiness("init")
            os.write(1, b"\x1b[2J\x1b[H")
            atomic(CASE / "blocked.json", {"turn": turn})
            wait_dialog_release(CASE / "release")
            if PROVIDER == "claude":
                append(source, {"timestamp": stamp(), "sessionId": session, "type": "progress"})
                readiness("turn_duration")
            ready(answer)
            atomic(CASE / "restored.json", {"turn": turn})
            continue
        ready(answer)
        if scripted and step.get("idle_init"):
            wait_file(CASE / "release")
            append(source, {"timestamp": stamp(), "sessionId": session, "type": "system", "subtype": "init"})
            atomic(CASE / "idle.json", {"turn": turn})
        if scripted and step.get("background"):
            background_turn(step.get("background_dialog"))
    # Keep the actual provider and pane identity alive through all post-roundtrip assertions.
    while True:
        extra = os.read(0, 1)
        if not extra:
            break
        append(CASE / "post-inputs.jsonl", {"raw_bytes": list(extra)})
finally:
    termios.tcsetattr(0, termios.TCSANOW, original)
