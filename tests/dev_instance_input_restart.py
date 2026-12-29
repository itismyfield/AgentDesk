import re
import signal
import sys
import time
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
name = sys.argv[1] if len(sys.argv) > 1 else "input-restart"
phase = "arguments"
deadline = time.monotonic() + 78

def timeout(*_):
    raise TimeoutError()

def require(check):
    if not check:
        raise ValueError()

def wait_for(check, interval=0.7):
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(min(interval, max(0, deadline - time.monotonic())))
    timeout()

def run(instance):
    global phase
    from scripts.dev_instance import driver, host, keeper, resources
    from scripts.dev_instance.discord_rest import Client
    from scripts.dev_instance.driver_admission import admit
    from scripts.dev_instance.profile import PROFILE_NAME
    base = Path.home() / ".adk/dev/instances"
    provider = "codex" if name.endswith("codex") else "claude"
    phase = "admission"
    admitted = admit(base, instance, deadline)
    manifest = admitted.manifest
    root = Path(manifest["root"])
    require(manifest["profile"]["name"] == PROFILE_NAME and provider + "_login" in manifest)
    bots = manifest["profile"]["bots"]
    bot = bots[provider]
    client = Client(admitted, deadline)
    parent = client.select_parent(provider)
    thread = None
    try:
        if name.endswith("thread"):
            phase = "thread"
            thread = client.create_thread(parent)
        targets = [parent] + ([thread] if thread else [])
        keys = {target: [f"R{uuid.uuid4().hex[:15]}" for _ in range(4)] for target in targets}
        direct = name.endswith("claude")
        start = {}
        before = {}
        offset = driver.log_end(manifest)

        def events():
            text = driver.instance_log(manifest, start=offset).decode(errors="replace")
            return re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)

        def active(log, target, desired):
            changes = re.findall(rf"\[turn_presence\] activity channel={target} from=\w+ to=(\w+)", log)
            return changes and changes[-1] == desired

        def post(target, at):
            prompt = driver.reply_prompt(keys[target][at], instance)
            if at == 0:
                prompt = f"DISPATCH:{instance}\nThink for several seconds. Do not use tools. Reply only with {keys[target][0]}."
            return client.send_prompt(target, prompt)

        def observe(count, restarted=False):
            log = events()
            complete = True
            for target in targets:
                rows = client.messages(target, start[target])
                require(len(rows) < 100)
                own = [r for r in rows if r.get("author", {}).get("id") == bot]
                notices = {r["id"]: r["content"] for r in own if checks.DIRECT_INPUT_NOTICE.match(r.get("content") or "")}
                for other in targets:
                    if other != target:
                        require(not any(k in (r.get("content") or "") or k in (checks.author_relay_body(r, bot) or "")
                                        for r in rows for k in keys[other]))
                ids = []
                for i in range(count):
                    key = keys[target][i]
                    matches = driver.response_ids(checks, rows, bot, target, start[target], key)
                    require(len(matches) <= 1 and sum((checks.author_relay_body(r, bot) or "").count(key) for r in own) <= 1)
                    complete &= len(matches) == 1
                    ids.extend(matches)
                if direct and count >= 3:
                    found = [v for v in notices.values() if keys[target][2] in v]
                    require(len(found) <= 1)
                    complete &= len(found) == 1
                if restarted:
                    old, old_notices = before[target]
                    require(ids[:len(old)] == old and notices == old_notices)
                elif count == (3 if direct else 2):
                    before[target] = (ids, notices)
                complete &= bool(active(log, target, "idle"))
            return complete

        with driver.load_assertions(bots) as checks:
            phase = "busy-followup"
            for target in targets:
                start[target] = post(target, 0)
                wait_for(lambda: active(events(), target, "busy"), 0.1)
                post(target, 1)
            phase = "two-replies"
            wait_for(lambda: observe(2), 1.3)
            if direct:
                phase = "terminal-input"
                labels = dict(adk_provider=provider, adk_channel=parent)
                terminals = resources.live_terminals(manifest, labels, deadline)
                require(len(terminals) == 1 and labels.items() <= terminals[0]["labels"].items()
                        and not terminals[0]["labels"].get("adk_parent"))
                owner = resources.read_json(root / host.OWNER_FILE)
                endpoint = host.hc_endpoint(manifest)
                require(owner["instance_id"] == instance and owner["endpoint"] == endpoint)
                host.hc_request(endpoint["socket"], owner["daemon"], "terminal.send",
                    {"terminal":terminals[0]["address"], "text":"Reply only with "+keys[parent][2], "force":True}, deadline)
                wait_for(lambda: observe(3), 1.3)
            phase = "restart"
            restart = keeper.restart(root)
            current = admit(base, instance, deadline)
            require(restart["old_pid"] == admitted.run["pid"] and restart["new_pid"] == current.run["pid"]
                    and restart["new_pid"] != restart["old_pid"] and current.manifest == manifest)
            client.admission = current
            phase = "after-restart"
            offset = driver.log_end(manifest)
            count = 3 if direct else 2
            for target in targets:
                post(target, count)
            wait_for(lambda: observe(count + 1, True), 1.3)
            phase = "typing-quiet"
            quiet_at = driver.log_end(manifest)
            time.sleep(10.2)
            tail = driver.instance_log(manifest, start=quiet_at).decode(errors="replace")
            for target in targets:
                require(f"typing_sent channel={target} status=2xx" not in tail)
                require(f"activity channel={target} from=idle to=busy" not in tail)
            require(observe(count + 1, True))
    finally:
        if thread:
            client.archive_thread(thread)

if __name__ == "__main__":
    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(79)
    try:
        require(name in ("input-restart-claude", "input-restart-codex", "input-restart-thread"))
        require(len(sys.argv) == 3 and bool(sys.argv[2]))
        run(sys.argv[2])
    except Exception as error:
        print(f"FAIL {name} {phase} {type(error).__name__}")
        sys.exit(1)
    print(f"PASS {name} busy-followup restart once idle")
