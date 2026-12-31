import re
import signal
import sys
import time
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))


def timeout(*_):
    raise TimeoutError()


def require(check):
    if not check:
        raise ValueError()


def run(name, instance, held):
    global phase
    deadline = time.monotonic() + 78
    from scripts.dev_instance import driver, host, keeper, resources
    from scripts.dev_instance.discord_rest import Client
    from scripts.dev_instance.driver_admission import admit
    from scripts.dev_instance.profile import PROFILE_NAMES

    def wait_for(check, interval):
        while time.monotonic() < deadline:
            if check():
                return
            time.sleep(min(interval, max(0, deadline - time.monotonic())))
        timeout()

    def events(start=0, *, tail=False):
        text = driver.instance_log(manifest, tail=tail, start=start).decode(errors="replace")
        return re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)

    base = Path.home() / ".adk/dev/instances"
    provider = "codex" if name.endswith("codex") else "claude"
    phase = "admission"
    admitted = admit(base, instance, deadline)
    manifest = admitted.manifest
    root = Path(manifest["root"])
    require(manifest["profile"]["name"] in PROFILE_NAMES and provider + "_login" in manifest)
    bots = manifest["profile"]["bots"]
    bot = bots[provider]
    client = Client(admitted, deadline)
    parent = client.select_parent(provider)

    def restart_instance():
        restart = keeper.restart(root)
        current = admit(base, instance, deadline)
        require(restart["old_pid"] == admitted.run["pid"] and restart["new_pid"] == current.run["pid"]
                and restart["new_pid"] != restart["old_pid"] and current.manifest == manifest)
        client.admission = current

    if held:
        from scripts.e2e.tui_relay.mailbox_evidence import observed_queued_inputs

        phase = "held-input"
        target, message, key = held
        require(driver.snowflake(target) == target and driver.snowflake(message) == message
                and re.fullmatch(r"[A-Za-z0-9_-]{12,64}", key))
        if target != parent:
            info = client._request("command", "GET", f"/channels/{target}")
            require(info["id"] == target and info["type"] == 11 and info["parent_id"] == parent
                    and info["owner_id"] in (bot, bots["driver"]))
            client.prompt_targets.add(target)

        def attempts(log):
            return [fields for line in log.splitlines() if "owner front handoff" in line
                    and (fields := dict(re.findall(r"(\w+)=(\w+)", line))).get("channel_id") == target
                    and fields.get("message_id") == message]

        def waiting():
            url = f"http://127.0.0.1:{manifest['api']['port']}/api/channels/{target}/queued-inputs?provider={provider}"
            data = driver.request_json(url, deadline, max_body_bytes=2*1024*1024)
            return observed_queued_inputs(data, target, provider)

        with driver.load_assertions(bots) as checks:
            def replies():
                rows = client.messages(target, target)
                own = [r for r in rows if r.get("author", {}).get("id") == bot]
                require(len(rows) < 100 and not any(
                    phrase in (r.get("content") or "") for r in own
                    for phrase in ("필요하면 다시 보내 주세요", "글을 전달하지 못해 원문을 보관했어요")))
                require(sum((checks.author_relay_body(r, bot) or "").count(key) for r in own) <= 1)
                return driver.response_ids(checks, rows, bot, target, target, key)

            require(not replies())
            prior = attempts(events(tail=True))
            require(prior and prior[-1]["held"] == "true" and all(a["delivered"] == "false" for a in prior))
            queued, = waiting()
            require(queued["message_id"] == message and queued["source"] == "queued" and key in queued["text"])
            phase = "restart-held"
            offset = driver.log_end(manifest)
            restart_instance()
            phase = "held-reply"
            wait_for(replies, 1.3)
            first = replies()
            time.sleep(10.2)
            require(len(first) == 1 and replies() == first and not waiting())
            require(sum(a["delivered"] == "true" for a in attempts(events(offset))) == 1)
        return

    def hc(method, **params):
        owner = resources.read_json(root / host.OWNER_FILE)
        endpoint = host.hc_endpoint(manifest)
        require(owner["instance_id"] == instance and owner["endpoint"] == endpoint)
        return host.hc_request(endpoint["socket"], owner["daemon"], method, params, deadline)

    def terminal(target):
        labels = dict(adk_provider=provider, adk_channel=target)
        if target != parent:
            labels["adk_parent"] = parent
        terminals = resources.live_terminals(manifest, labels, deadline)
        require(len(terminals) == 1)
        address = terminals[0]["address"]
        record = hc("terminal.get", terminal=address)
        require(record["state"] == "live" and record["address"] == address
                and labels.items() <= record["labels"].items()
                and record["labels"].get("adk_parent") == labels.get("adk_parent"))
        return record

    def activity(target):
        status = terminal(target).get("status") or {}
        return status.get("state") if status.get("id") in (None, "") else None

    thread = None
    try:
        if name.endswith("thread"):
            phase = "thread"
            thread = client.create_thread(parent)
        targets = [parent] + ([thread] if thread else [])
        keys = {target: [f"R{uuid.uuid4().hex[:15]}" for _ in range(4)] for target in targets}
        direct = name.endswith("claude")
        start = {}
        followup = {}
        before = {}
        handoff_offset = driver.log_end(manifest)

        def post(target, at):
            prompt = driver.reply_prompt(keys[target][at], instance)
            if at == 0:
                prompt = f"DISPATCH:{instance}\nThink for several seconds. Do not use tools. Reply only with {keys[target][0]}."
            return client.send_prompt(target, prompt)

        def observe(count, restarted=False):
            log = events(presence_offset) if restarted else events(tail=True)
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
                    if i == 0 and matches:
                        require(int(followup[target]) < int(matches[0]))
                    complete &= len(matches) == 1
                    ids.extend(matches)
                if direct and count >= 3:
                    found = sum(v.count(keys[target][2]) for v in notices.values())
                    require(found <= 1)
                    complete &= found == 1
                if restarted:
                    old, old_notices = before[target]
                    require(ids[:len(old)] == old and notices == old_notices)
                elif count == (3 if direct else 2):
                    before[target] = (ids, notices)
                changes = re.findall(rf"\[turn_presence\] activity channel={target} from=\w+ to=(\w+)", log)
                complete &= changes[-1:] == ["idle"] and activity(target) in ("idle", "done")
            return complete

        with driver.load_assertions(bots) as checks:
            for target in targets:
                phase = "first-input"
                start[target] = post(target, 0)
                phase = "first-handoff"
                wait_for(lambda: driver.handoffs(manifest, target, {start[target]}, handoff_offset), 0.1)
                phase = "working"
                wait_for(lambda: activity(target) == "working", 0.1)
                phase = "busy-followup"
                followup[target] = post(target, 1)
            phase = "two-replies"
            wait_for(lambda: observe(2), 1.3)
            if direct:
                phase = "terminal-input"
                hc("terminal.send", terminal=terminal(parent)["address"],
                   text="Reply only with " + keys[parent][2], force=True)
                wait_for(lambda: observe(3), 1.3)
            phase = "restart"
            presence_offset = driver.log_end(manifest)
            restart_instance()
            phase = "after-restart"
            count = 3 if direct else 2
            for target in targets:
                post(target, count)
            wait_for(lambda: observe(count + 1, True), 1.3)
            phase = "typing-quiet"
            quiet_at = driver.log_end(manifest)
            time.sleep(10.2)
            tail = events(quiet_at)
            for target in targets:
                require(f"typing_sent channel={target} status=2xx" not in tail)
                require(not re.search(rf"activity channel={target} from=\w+ to=busy\b", tail))
            require(observe(count + 1, True))
    finally:
        if thread:
            client.archive_thread(thread)


if __name__ == "__main__":
    scenarios = ("input-restart-claude", "input-restart-codex", "input-restart-thread",
                 "input-restart-held-claude", "input-restart-held-codex")
    name = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] in scenarios else "input-restart"
    phase = "arguments"
    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(79)
    try:
        require(name in scenarios and len(sys.argv) == (6 if "-held-" in name else 3) and bool(sys.argv[2]))
        run(name, sys.argv[2], sys.argv[3:])
    except Exception as error:
        print(f"FAIL {name} {phase} {type(error).__name__}")
        sys.exit(1)
    print(f"PASS {name} held restart once" if "-held-" in name else f"PASS {name} busy-followup restart once idle")
