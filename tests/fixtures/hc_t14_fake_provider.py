#!/usr/bin/python3
"""Offline native-stdin provider that replays recorded hook, transcript and screen events."""
import base64
import datetime
import errno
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
import threading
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
KINDS = ("create", "hook", "user", "absorbed", "tool", "stream", "join", "wait", "record", "answer",
         "dialog", "mark", "move", "blank", "ready", "background", "hold_tool", "thought", "release_after_thought", "quota")
TURN = ["user", {"hook": "UserPromptSubmit"}, "answer", {"hook": "Stop"}, "ready"]
START = ["create", {"hook": "SessionStart"}]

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
            try:
                data = os.read(0, 1)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b""
            if not data:
                raise SystemExit(0)
            append(CASE / "early-inputs.jsonl", {"at": stamp(), "provider": PROVIDER})
            raise RuntimeError("input before release")

def stamp():
    return datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")

def record_input(prompt, **fields):
    frame = re.search(r"^\[User: ", prompt, re.MULTILINE)
    current = prompt[frame.start():] if frame else prompt
    append(CASE / "provider-inputs.jsonl", dict({"at": stamp()}, **fields, pid=os.getpid(), prompt=prompt, current=current))
    return current

def parse(event):
    if isinstance(event, str):
        return event, {}
    kind, = [key for key in event if key in KINDS]
    return kind, event

def plan(steps, prompt, default):
    matched = [step for _, step in sorted(((prompt.index(marker), step) for marker, step in steps.items()
        if marker in prompt), key=lambda item: item[0])]
    step = matched[0] if matched else {}
    assert set(step) <= {"answer", "events"}, f"unsupported step keys: {step}"
    answer = step.get("answer", "echo:" + (prompt.splitlines() or [""])[-1])
    if len(matched) > 1:
        answer = "\n".join(item["answer"] for item in matched)
    return step.get("events", default), answer

if (SCRIPT_PROVIDER, sys.argv[1:]) in (
    ("claude", ["auth", "status"]),
    ("codex", ["login", "status"]),
    ("agy", ["login", "--status"]),
):
    raise SystemExit(0)

if PROVIDER == "antigravity":
    if sys.argv[1:] == ["--version"]:
        print("agy 1.2.0")
        raise SystemExit(0)
    if sys.argv[1:] == ["usage", "--json"]:
        bucket = {"id": "gemini-5h", "remaining_fraction": 1}
        print(json.dumps({"command": {"data": {"groups": [{"buckets": [bucket]}]}}}))
        raise SystemExit(0)
    workspace = ROOT / "work"
    assert pathlib.Path.cwd() == workspace
    assert sys.argv[1] == "--settings"
    assert json.loads(sys.argv[2]) == {"trustedWorkspaces": [str(workspace)]}
    assert sys.argv[3] == "acp"
    assert not any(arg.split("=", 1)[0] == "--settings" for arg in sys.argv[4:])
    executable = pathlib.Path(sys.argv[0]).resolve()
    assert executable == ROOT / "bin/agy"
    import sqlite3
    home = pathlib.Path(os.environ["HOME"]).resolve()
    assert home == ROOT / "home"
    conversations = home / ".gemini/antigravity-acp/conversations"
    assert conversations.resolve() == conversations
    conversations.mkdir(parents=True, exist_ok=True)
    append(CASE / "provider-starts.jsonl", {"pid": os.getpid(), "script": str(executable), "at": stamp()})
    steps = json.loads((CASE / "script.json").read_text())["steps"]
    session = str(uuid.uuid4())
    pending = None

    def send_update(update):
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                          "params": {"sessionId": session, "update": update}}), flush=True)

    for line in sys.stdin:
        frame = json.loads(line)
        method = frame["method"]
        if method == "initialize":
            result = {"protocolVersion": 1, "agentCapabilities": {}}
        elif method == "session/new":
            result = {"sessionId": session}
        elif method == "session/cancel":
            assert frame["params"]["sessionId"] == session and pending is not None
            atomic(CASE / "cancelled.json", {"session": session, "prompt": pending})
            print(json.dumps({"jsonrpc": "2.0", "id": pending, "result": {"stopReason": "cancelled"}}), flush=True)
            pending = None
            continue
        else:
            assert method == "session/prompt" and frame["params"]["sessionId"] == session
            events, answer = plan(steps, record_input(frame["params"]["prompt"][0]["text"]), ["answer"])
            for kind, event in map(parse, events):
                if kind == "quota":
                    path = conversations / (session + ".db")
                    assert path.resolve() == path
                    with sqlite3.connect(path) as db:
                        db.execute("CREATE TABLE IF NOT EXISTS steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                        db.execute("INSERT INTO steps SELECT COALESCE(max(idx), -1) + 1, 17, ? FROM steps",
                                   (b"RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 145h16m40s",))
                    db.close()
                    continue
                if kind == "thought":
                    update = {"sessionUpdate": "agent_thought_chunk",
                              "content": {"type": "text", "text": event["thought"]}}
                elif kind == "release_after_thought":
                    send_update({"sessionUpdate": "tool_call", "toolCallId": "fixture-inspection",
                                 "kind": "execute", "status": "in_progress", "title": "Inspect fixture"})
                    wait_file(CASE / event["release_after_thought"])
                    update = {"sessionUpdate": "tool_call_update", "toolCallId": "fixture-inspection",
                              "status": "completed"}
                elif kind == "hold_tool":
                    assert pending is None
                    pending = frame["id"]
                    update = {"sessionUpdate": "tool_call", "toolCallId": event["hold_tool"], "kind": "execute",
                              "status": "in_progress", "title": event["hold_tool"]}
                else:
                    assert kind == "answer"
                    update = {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": answer}}
                send_update(update)
                if kind == "hold_tool":
                    atomic(CASE / event["hold_tool"], {"session": session, "prompt": pending})
            if pending == frame["id"]:
                continue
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
resumed = False
if scripted:
    script = json.loads(script_path.read_text())
    assert not os.environ.get("TMUX_PANE"), "new thread must not run in tmux"
    nonce = pathlib.Path(os.environ["AGENTDESK_BINDING_CONTEXT"]).stem
    assert nonce
    executable = pathlib.Path(sys.argv[0]).resolve()
    assert executable == ROOT / "bin" / PROVIDER
    args = sys.argv[1:]
    launch = {"pid": os.getpid(), "script": str(executable),
        "at": stamp(), "nonce": nonce, "ppid": os.getppid()}
    if PROVIDER == "codex" and (ROOT / "home/.codex/models_cache.json").is_file():
        launch["model"] = args[args.index("-m") + 1] if "-m" in args else None
        launch["effort"] = next((arg.split("=", 1)[1].strip('"') for arg in args
            if arg.startswith("model_reasoning_effort=")), None)
    append(CASE / "provider-starts.jsonl", launch)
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
        resumed = "--resume" in args and "--session-id" not in args
        session = str(uuid.UUID(args[args.index("--resume" if resumed else "--session-id") + 1]))
        project = "".join(c if c.isalnum() else "-" for c in os.getcwd())
        source = pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"]) / "projects" / project / (session + ".jsonl")
        assert source.resolve().is_relative_to(ROOT)
        source.parent.mkdir(parents=True, exist_ok=True)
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
    seen = {"pid": os.getpid(), "pgid": os.getpgrp(), "ppid": os.getppid(),
            "provider": PROVIDER, "script": str(pathlib.Path(sys.argv[0]).resolve()),
            "argv": sys.argv, "context": str(context), "context_sha256": hashlib.sha256(context.read_bytes()).hexdigest(),
            "interpreter": sys.executable,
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

    def t14_step(index, answer):
        echo = [{"hook": "UserPromptSubmit"}] if index == 1 else []
        opening = START if PROVIDER == "codex" and index == 0 else []
        return {"answer": answer, "events": opening + ["user"] + echo
                + [{"wait": "answer-" + str(index + 1) + ".release"}] + echo + ["answer", "ready"]}
    script = {"startup": [] if PROVIDER == "codex" else START,
              "steps": {prompt: t14_step(index, answer)
                        for index, (prompt, answer) in enumerate(zip(control["prompts"], control["answers"]))}}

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
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=10) as response:
        assert response.status == 202, "T14 actual hook ingress must accept"
        response.read()
    append(CASE / "hook-receipts.jsonl", {"event": event, "url": url, "payload": payload, "status": 202})

def detached(name, fields, delay_ms):
    failures = []
    def deliver():
        try:
            if delay_ms:
                time.sleep(delay_ms / 1000)
            hook(name, fields)
        except BaseException as error:
            failures.append(error)
    thread = threading.Thread(target=deliver)
    thread.start()
    return thread, failures

def create():
    if PROVIDER == "codex":
        append(source, {"timestamp": stamp(), "type": "session_meta", "payload": {
            "id": session, "session_id": session, "timestamp": stamp(), "cwd": os.getcwd(), "originator": "codex-tui",
            "cli_version": "0.160.0", "source": "cli"}})
        return
    with open(source, "ab") as f:
        f.flush()
        os.fsync(f.fileno())

DIALOG = ("Approval required\r\n› 1. Yes\r\n  2. No\r\n\r\n  gpt-5.5 · Fast off · Context 100% left"
          if PROVIDER == "codex" else "Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\nEsc to cancel")

ASKS = "[ ! ] Action Required | "

def read_frame(raw):
    bracket = False
    while True:
        chunk = os.read(0, 1)
        if not chunk:
            raise RuntimeError("T14 stdin ended before its three real inputs")
        if chunk in (b"\x13", b"\x15") and not bracket:
            raw.clear()
            continue
        raw.extend(chunk)
        if raw.endswith(b"\x1b[200~"):
            bracket = True
        elif raw.endswith(b"\x1b[201~"):
            bracket = False
        if chunk != b"\r" or bracket:
            continue
        return bytes(raw[:-1]).replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"").decode("utf-8")

def joined_input(turn):
    ready("✻ Working… (esc to interrupt)", status="working")
    prompt = read_frame(bytearray())
    received = stamp()
    codex = PROVIDER == "codex"
    prompt_id = turn if codex else str(uuid.uuid4())
    for row in user_rows(prompt, prompt_id)[-2:]:
        append(source, stamped(row))
    hook("UserPromptSubmit", {"prompt": prompt, ("turn_id" if codex else "prompt_id"): prompt_id})
    record_input(prompt, at=received, turn=turn)

def report(status):
    if os.isatty(1):
        app = "claude-code" if PROVIDER == "claude" else PROVIDER
        os.write(1, f"\x1b]7501;state={status}:app={app}\x1b\\".encode())

def title(state=""):
    if state == ASKS:
        report("blocked:kind=permission")
    if PROVIDER == "codex":
        os.write(1, ("\x1b]0;" + state + (pathlib.Path.cwd().name or "/") + "\x07").encode())

def ready(answer="", *, status="idle"):
    title()
    if PROVIDER == "codex":
        text = answer + "\r\n\r\n›\r\n\r\n  gpt-5.5 xhigh · " + os.getcwd()
    else:
        line = "────────────────────────────────────────────────────"
        text = answer + "\r\n" + line + "\r\n❯ \r\n" + line + "\r\n  🤖 Opus(H) │ 7% │ MCP: 2"
    os.write(1, ("\x1b[2J\x1b[H\x1b[?2004h" + text).encode())
    report(status)

def background_turn(options):
    wait_file(CASE / "background")
    turn = str(uuid.uuid4())
    def message(role, text, stop=None):
        body = {"role": role, "content": text}
        if role == "assistant":
            body.update(id=str(uuid.uuid4()), stop_reason=stop, content=[{"type": "text", "text": text}])
        append(source, {"timestamp": stamp(), "sessionId": session, "type": role,
            "uuid": str(uuid.uuid4()), "apiBlockIndex": 0, "message": body})
    message("user", options.get("prompt", "<task-notification>background complete</task-notification>"))
    message("assistant", "working9884")
    ready("✻ Working… (esc to interrupt)", status="working")
    atomic(CASE / "streaming.json", {"turn": turn})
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

state = {"turn": None, "prompt": "", "answer": ""}

def hook_fields(name):
    if name == "SessionStart":
        return {"source": "resume" if resumed else "startup"}
    if name == "UserPromptSubmit":
        return {"prompt": state["prompt"], ("turn_id" if PROVIDER == "codex" else "prompt_id"): state["turn"]}
    if name == "Stop":
        return {"stop_hook_active": False, "last_assistant_message": state["answer"]}
    return {}


def user_rows(prompt, turn):
    if PROVIDER == "claude":
        return [{"type": "user", "uuid": turn, "message": {"role": "user", "content": prompt}}]
    return [
        {"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn, "root_turn_id": turn}},
        {"type": "turn_context", "payload": {"turn_id": turn, "root_turn_id": turn,
            "sandbox_policy": {"type": "danger-full-access"}}},
        {"type": "response_item", "payload": {"id": str(uuid.uuid4()),
            "type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}],
            "internal_chat_message_metadata_passthrough": {"turn_id": turn, "create_time": time.time(), "content_item_kinds": ["user.text"]}}},
        {"type": "event_msg", "payload": {"type": "item_completed", "turn_id": turn, "item": {
            "type": "UserMessage", "id": str(uuid.uuid4()), "content": [{"type": "text", "text": prompt, "text_elements": []}]}}},
    ]

def tool_rows(tool):
    if PROVIDER == "codex":
        return ({"type": "response_item", "payload": {"id": str(uuid.uuid4()), "type": "function_call",
                    "name": "shell_command", "arguments": "{}", "call_id": tool}},
                {"type": "response_item", "payload": {"id": str(uuid.uuid4()), "type": "function_call_output",
                    "call_id": tool, "output": "fixture result"}})
    return ({"type": "assistant", "uuid": str(uuid.uuid4()), "apiBlockIndex": 0, "message": {"id": str(uuid.uuid4()),
                "role": "assistant", "stop_reason": "tool_use", "content": [{"type": "tool_use", "id": tool,
                "name": "Read", "input": {"file_path": "fixture.txt"}}]}},
            {"type": "user", "uuid": str(uuid.uuid4()), "message": {"role": "user", "content": [{"type": "tool_result",
                "tool_use_id": tool, "content": "fixture result"}]}})

def stream_row(text):
    if PROVIDER == "codex":
        return {"type": "response_item", "payload": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant",
                "phase": "commentary", "content": [{"type": "output_text", "text": text}]}}
    return {"type": "assistant", "uuid": str(uuid.uuid4()), "apiBlockIndex": 0, "message": {"id": str(uuid.uuid4()),
            "role": "assistant", "stop_reason": None, "content": [{"type": "text", "text": text}]}}

def answer_rows(answer, turn):
    if PROVIDER == "codex":
        return [{"type": "response_item", "payload": {"id": str(uuid.uuid4()), "type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": answer}]}},
                {"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn, "last_agent_message": answer}}]
    return [{"type": "assistant", "uuid": "t14-" + str(uuid.uuid4()), "apiBlockIndex": 0, "message": {
                "id": str(uuid.uuid4()), "role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": answer}]}},
            {"type": "system", "subtype": "stop_hook_summary", "hookCount": 1, "hasOutput": True},
            {"type": "system", "subtype": "turn_duration"}]

def stamped(record):
    record = dict(record, timestamp=stamp())
    if PROVIDER == "claude":
        record["sessionId"] = session
    return record

cold_claude = PROVIDER == "claude" and [row[0] for row in script.get("observed_binding", [])[:2]] == [
    "pending", "resolved"]
detached_hooks = []

def finish_detached():
    while detached_hooks:
        thread, failures = detached_hooks.pop(0)
        thread.join()
        if failures:
            raise failures[0]

def run(events):
    previous = 0
    started = time.monotonic()
    for kind, event in map(parse, events):
        at = event.get("at_ms", previous)
        deadline = started + (at - previous) / 1000
        previous = at
        while (remaining := deadline - time.monotonic()) > 0:
            select.select([], [], [], remaining)
        started = time.monotonic()
        turn, answer = state["turn"], state["answer"]
        if kind == "create":
            if cold_claude and detached_hooks:
                continue
            create()
        elif kind == "hook":
            name = event["hook"]
            fields = dict(hook_fields(name), **event.get("fields", {}))
            if event.get("detached"):
                detached_hooks.append(detached(name, fields, event.get("delay_ms", 0)))
            else:
                finish_detached()
                hook(name, fields)
        elif kind == "user":
            for row in user_rows(state["prompt"], state["turn"]):
                append(source, stamped(row))
        elif kind == "absorbed":
            prompt = state["prompt"]
            for row in [
                {"type": "queue-operation", "operation": "enqueue", "content": prompt},
                {"type": "queue-operation", "operation": "remove", "content": prompt, "reason": "absorbed_mid_turn"},
                {"type": "attachment", "uuid": str(uuid.uuid4()), "attachment": {
                    "type": "queued_command", "prompt": prompt, "commandMode": "prompt", "origin": {"kind": "human"}}},
            ]:
                append(source, stamped(row))
        elif kind == "tool":
            call, result = map(stamped, tool_rows("toolu_" + uuid.uuid4().hex))
            for row in [call, result] + [result] * bool((event.get("tool") or {}).get("duplicate")):
                append(source, row)
        elif kind == "stream":
            append(source, stamped(stream_row(event["stream"])))
            modal = event.get("modal")
            title(ASKS if modal else "")
            os.write(1, ("\x1b[2J\x1b[H" + event["stream"] + ("\r\n" + DIALOG if modal else "")).encode())
            if modal:
                atomic(CASE / "blocked.json", {"turn": turn})
            atomic(CASE / "streaming.json", {"turn": turn})
        elif kind == "join":
            joined_input(turn)
        elif kind == "wait":
            (wait_dialog_release if event.get("modal") else wait_file)(CASE / event["wait"])
            title()
            if event.get("modal") and turn:
                report("working")
        elif kind == "interrupt":
            ready("• Working (1s • esc to interrupt)" if PROVIDER == "codex" else "· Actioning… (4m 7s · esc to interrupt)", status="working")
            atomic(CASE / "blocked.json", {"turn": turn})
            assert os.read(0, 1) == b"\x1b"
            report("idle")
            atomic(CASE / "interrupted.json", {"turn": turn})
        elif kind == "record":
            row = stamped(event["record"])
            if PROVIDER == "claude" and row["type"] == "assistant":
                row["parentUuid"] = turn
            append(source, row)
        elif kind == "answer":
            rows = answer_rows(answer, turn)
            if event.get("usage"):
                if PROVIDER == "codex":
                    usage = {"input_tokens": 25, "cached_input_tokens": 5, "output_tokens": 9}
                    rows.insert(1, {"type": "event_msg", "payload": {
                        "type": "token_count", "info": {"last_token_usage": usage}}})
                else:
                    rows[0]["message"]["usage"] = {"input_tokens": 17, "cache_read_input_tokens": 5,
                                                   "cache_creation_input_tokens": 3, "output_tokens": 9}
            for index, row in enumerate(rows):
                append(source, stamped(row))
                if index == 0 and event.get("wait_after_body"):
                    wait_file(CASE / event["wait_after_body"])
        elif kind == "dialog":
            title(ASKS)
            os.write(1, ("\x1b[2J\x1b[H" + DIALOG).encode())
            atomic(CASE / "blocked.json", {"turn": turn})
        elif kind == "mark":
            atomic(CASE / event["mark"], {"turn": turn, "at": stamp()})
        elif kind == "move":
            destination = (ROOT / event["move"]).resolve(strict=True)
            assert destination.is_relative_to(ROOT)
            os.chdir(destination)
            atomic(CASE / "moved.json", {"cwd": os.getcwd(), "source": str(source)})
        elif kind == "blank":
            os.write(1, b"\x1b[2J\x1b[H")
            report("idle")
        elif kind == "ready":
            ready(event.get("ready", answer))
        else:
            assert kind == "background", kind
            background_turn(event.get("background") or {})

original = termios.tcgetattr(0)
tty.setraw(0, termios.TCSANOW)
try:
    steps = script["steps"]
    run(script.get("startup", START))
    finish_detached()
    ready("earlier output")
    atomic(CASE / "provider-ready.json", {"pid": os.getpid(), "provider": PROVIDER})
    raw = bytearray()
    seq = 0
    while scripted or seq < len(steps):
        prompt = read_frame(raw)
        report("working")
        seq += 1
        if scripted:
            current = record_input(prompt, seq=seq, session_id=session, source=str(source.resolve()),
                                   transcript_exists=source.exists())
        else:
            current = control["prompts"][seq - 1]
            assert current in prompt, "T14 actual stdin carries the expected prompt"
            append(CASE / "inputs.jsonl", {"seq": seq, "raw_bytes": list(raw), "prompt": prompt})
        raw.clear()
        events, state["answer"] = plan(steps, current, TURN)
        state["prompt"] = prompt
        if events[:1] != ["absorbed"]:
            state["turn"] = str(uuid.uuid4())
        run(events)
        finish_detached()
    while True:
        extra = os.read(0, 1)
        if not extra:
            break
        append(CASE / "post-inputs.jsonl", {"raw_bytes": list(extra)})
finally:
    if os.isatty(0):
        try:
            termios.tcsetattr(0, termios.TCSANOW, original)
        except termios.error as error:
            if error.args[0] != errno.EIO:
                raise
