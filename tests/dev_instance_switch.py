#!/usr/bin/env python3
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout
from datetime import datetime
import re
import secrets
import signal
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root))
from scripts.dev_instance import driver, keeper
from scripts.e2e.tui_relay.mailbox_evidence import observed_target_mailbox, _mailbox_busy_reasons

start = time.monotonic()
deadline = start + 236
phase = "admission"
completed = []
durations = {}
last_message = None
C, X = "claude", "codex"


class Failure(Exception):
    pass


class Unobserved(Failure):
    pass


def require(condition, why):
    if not condition:
        raise Failure(why)


def timeout(*args):
    raise TimeoutError()


def until(probe, why, seconds=50, interval=0.8):
    end = min(deadline, time.monotonic() + seconds)
    while time.monotonic() < end:
        result = probe()
        if result:
            return result
        time.sleep(interval)
    raise Failure(why)


def word():
    return secrets.token_hex(8)


class Switch:
    def __init__(self, instance):
        self.instance = instance
        self.base = driver.safe_absolute(Path.home() / ".adk/dev/instances")
        self.connect()
        self.after = None
        self.sent = {}
        self.expected = {}
        self.answers = {}
        self.commands = {}
        self.rows = {}
        self.times = {}
        self.batch_reported = False

    def connect(self, restart=None):
        admitted = driver.admit(self.base, self.instance, deadline, acp_agents=True)
        manifest = admitted.manifest
        require(all(p + "_login" in manifest for p in (C, X)), "login")
        url = manifest["api"]["self_url"]
        require(url == f"http://127.0.0.1:{manifest['api']['port']}", "api")
        client = driver.discord_rest.Client(admitted, deadline)
        channel = client.select_parent(C)
        bots = manifest["profile"]["bots"]
        if hasattr(self, "run"):
            require(restart["status"] == "RESTARTED" and
                    self.run["pid"] == restart["old_pid"] != restart["new_pid"] == admitted.run["pid"]
                    and self.run["nonce"] == admitted.run["nonce"] and self.run["head"] == admitted.run["head"]
                    and channel == self.channel and bots == self.bots and url == self.url, "restart-identity")
        self.client, self.run, self.url = client, admitted.run, url
        self.channel, self.bots = channel, bots

    def get(self, route):
        return driver.request_json(self.url + "/api/" + route, deadline, max_body_bytes=2097152)

    def mailbox(self, provider):
        return observed_target_mailbox(self.get("health/detail"), self.channel, provider)

    def idle(self, provider):
        box = self.mailbox(provider)
        return box is not None and not _mailbox_busy_reasons(box)

    def active(self, msg):
        box = self.mailbox(C)
        return box and str(box.get("active_user_message_id")) == msg and box.get("has_cancel_token")

    def bound_session(self, provider, old=None):
        binding = self.get(f"agents/{self.channel}/session-evidence")
        require(binding["channel_id"] == self.channel and binding["agent_id"] == C
                and binding["provider"] == provider, "selected-provider")
        sid = binding.get("raw_provider_session_id")
        if sid and sid != old and binding.get("session_key"):
            return sid, binding["session_key"]

    def session(self, provider, old=None):
        return until(lambda: self.bound_session(provider, old), "session-identity", 12)

    def send(self, text):
        global last_message
        msg = self.client.send_prompt(self.channel, text)
        last_message = msg
        self.after = self.after or msg
        return msg

    def question(self, name, provider, instruction, result, *, marker=None):
        marker = marker or "S" + word()
        prompt = f"Reply with the joined prefix 'S' + '{marker[1:]}' followed by {instruction}"
        msg = self.send(prompt)
        self.sent[name] = msg
        self.expected[marker] = (name, provider, result)
        return msg

    def answer_body(self, row):
        body = self.relay.relay_body(row)
        if (body and row["author"]["id"] in (self.bots[C], self.bots[X]) and
                (row.get("content") or "").startswith("-# 💭 생각\n") and
                not (row.get("message_reference") or {}).get("message_id")):
            return None
        return body

    def transcripts(self):
        return self.get(f"agents/{C}/transcripts?channel_id={self.channel}&limit=20&events=summary")["transcripts"]

    def batch_evidence(self, source, turns=None):
        self.batch_reported = True
        try:
            markers = {name: key for key, (name, _, _) in self.expected.items()}

            def counts(body):
                return " ".join(f"{tag}={body.count(markers[name])}" for tag, name in
                                (("H", "batch"), ("D", "batch-end"), ("S", "batch-a"), ("B", "batch-b"))
                                if name in markers)

            print(f"batch-a source={source} first={self.answers.get('batch-a', 0)}", flush=True)
            for mid, row in sorted(self.rows.items(), key=lambda pair: int(pair[0])):
                author = (row.get("author") or {}).get("id")
                role = next((p for p in (C, X) if author == self.bots[p]), None)
                if not role or int(mid) <= int(self.sent["batch"]):
                    continue
                ref = (row.get("message_reference") or {}).get("message_id") or 0
                body = self.answer_body(row) or ""
                raw = (row.get("content") or "").count(markers["batch-a"])
                print(f"batch-a reply={mid} bot={role} ref={ref} edited={int(bool(row.get('edited_timestamp')))} "
                      f"{counts(body)} raw_S={raw}", flush=True)
            if turns is None:
                turns = self.transcripts()
            for name in ("batch", "batch-a", "batch-b"):
                if name in self.sent:
                    mid = self.sent[name]
                    found = [t for t in turns if t["turn_id"] == f"discord:{self.channel}:{mid}"]
                    body = "\n".join(t.get("assistant_message") or "" for t in found)
                    print(f"batch-a turn={name} input={mid} rows={len(found)} {counts(body)}", flush=True)
            for turn in turns:
                body = turn.get("assistant_message") or ""
                if turn["turn_id"].startswith("claude-run:") and any(
                        markers[name] in body for name in ("batch-end", "batch-a")):
                    print(f"batch-a turn=claude-run {counts(body)}", flush=True)
        except Exception as error:
            print("batch-a evidence unavailable", type(error).__name__, flush=True)

    def scan(self):
        global last_message
        rows = self.client.messages(self.channel, self.after)
        require(len(rows) < 100, "observation-overflow")
        self.rows.update((row["id"], row) for row in rows)
        for row in rows:
            body = self.answer_body(row)
            if not body:
                continue
            author = row["author"]["id"]
            for marker, (name, provider, result) in self.expected.items():
                if marker not in body:
                    continue
                if author != self.bots[provider]:
                    last_message = self.sent[name]
                    role = next((p for p in (C, X) if author == self.bots[p]), "other")
                    print(f"answer {name} reply={row['id']} expected={provider} actual={role}", flush=True)
                    raise Failure("wrong-bot")
                require(int(row["id"]) > int(self.sent[name]), "early-reply")
                if body.count(marker) != 1 or self.answers.get(name, row["id"]) != row["id"]:
                    if name in ("batch-a", "batch-end") and "batch-a" in self.sent:
                        self.batch_evidence("scan")
                    raise Failure("duplicate-" + name)
                if result:
                    result(body.strip(), marker)
                self.answers[name] = row["id"]
                stamp = row.get("edited_timestamp") or row["timestamp"]
                self.times.setdefault(name, datetime.fromisoformat(stamp.replace("Z", "+00:00")))
        for msg, (provider, valid) in self.commands.items():
            replies = [row for p in (C, X) for row in driver.command_replies(rows, self.channel, msg, self.bots[p])]
            require(len(replies) <= 1, "duplicate-command")
            if replies:
                reply = replies[0]
                if reply["author"]["id"] != self.bots[provider] or not valid(reply["content"]):
                    role = next((p for p in (C, X) if reply["author"]["id"] == self.bots[p]), "other")
                    refused = reply["content"].strip() == "AI를 바꾸지 못했어요."
                    print(f"command {msg} reply={reply['id']} expected={provider} actual={role} "
                          f"model_refused={refused}", flush=True)
                    raise Failure("command-refused")
        return rows

    def audit(self):
        self.scan()
        require(self.answers.keys() == self.sent.keys(), "missing-reply")
        for row in self.rows.values():
            if not self.relay.relay_body(row):
                continue
            ref = (row.get("message_reference") or {}).get("message_id")
            if ref in self.sent.values():
                names = [name for name, mid in self.sent.items() if mid == ref]
                require(row["id"] in [self.answers[name] for name in names], "extra-reply")
        require(self.idle(C) and self.idle(X), "not-drained")

    def command(self, provider, text, valid, sent=None):
        msg = sent or self.send(text)
        self.commands[msg] = (provider, valid)
        replies = until(lambda: driver.command_replies(self.scan(), self.channel, msg, self.bots[provider]),
                        "command-reply", 20)
        return replies[0]["id"]

    def choose(self, source, target, sent=None):
        return self.command(source, "!model " + target,
                            lambda body: body.strip() == f"다음 답변 AI로 {target}를 선택했어요.", sent)

    def wait_answer(self, name):
        global last_message
        last_message = self.sent[name]
        def check():
            self.scan()
            return self.answers.get(name)
        return until(check, "missing-" + name)

    def proof(self, name, provider, background=False, joined=None):
        global last_message
        last_message = self.sent[name]
        turn = f"discord:{self.channel}:{self.sent[name]}"
        def recorded():
            turns = self.transcripts()
            found = [r for r in turns if r["turn_id"] == turn]
            if not found:
                return False
            require(len(found) == 1 and found[0]["provider"] == provider and found[0]["channel_id"] == self.channel,
                    "turn-owner-" + name)
            for key in (name, joined) if joined else (name,):
                marker = next(m for m, (n, _, _) in self.expected.items() if n == key)
                require(found[0]["assistant_message"].count(marker) == 1, "turn-body-" + key)
            if joined:
                other = f"discord:{self.channel}:{self.sent[joined]}"
                if any(r["turn_id"] == other for r in turns):
                    self.batch_evidence("proof", turns)
                    raise Failure("duplicate-" + joined)
            return background or self.idle(provider)
        until(recorded, "turn-unsettled-" + name, 15)

    def ask(self, name, provider, instruction, expected):
        self.question(name, provider, instruction + " No tools or other text.", exact(name, expected))
        self.wait_answer(name)
        self.proof(name, provider)

    def roundtrip(self):
        self.amber, self.jade = word(), word()
        self.ask("seed", C, f"' AMBER {self.amber}'. Remember that AMBER value.", " AMBER " + self.amber)
        first, _ = self.session(C)
        self.choose(C, X)
        self.ask("out", X, f"' AMBER <earlier AMBER value> JADE {self.jade}'. Remember JADE.",
                 f" AMBER {self.amber} JADE {self.jade}")
        self.session(X)
        self.choose(X, C)
        self.ask("back", C, "' JADE <JADE value just given by the other assistant>'.", " JADE " + self.jade)
        require(self.session(C)[0] == first, "return-session")

    def busy(self, restart):
        global last_message
        name = "reboot" if restart else "batch"
        hold, done = "H" + word(), "D" + word()
        waits = (6, 6, 7, 7) if restart else (6, 6, 7)
        commands = ", ".join(f"'sleep {seconds}'" for seconds in waits)
        active = self.send(
            "I'm testing message delivery while this channel is busy. I need a real foreground task "
            "between two short status messages so I can check whether queued messages survive a switch. "
            f"Output only the concatenation of 'H' and '{hold[1:]}' now. Then make {len(waits)} separate "
            f"foreground Bash calls with run_in_background=false in this order: {commands}. "
            "Wait for each result before making the next call. Never combine or parallelize calls. "
            "Finish the sequence even if a follow-up arrives. No intermediate text. "
            f"Only after the last call, output the concatenation of 'D' and '{done[1:]}'. "
            "If a follow-up asks for an S code, include it once beside D in that same final reply.")
        self.sent[name] = active
        self.expected[hold] = (name, C, None)
        self.expected[done] = (name + "-end", C, None)
        self.sent[name + "-end"] = active
        self.wait_answer(name)
        if not self.active(active):
            raise Unobserved("not-busy")
        def queued(item, owner, match, *, joined_id=None):
            def waiting():
                if joined_id and self.joined_before_transfer(joined_id):
                    return "joined"
                q = self.get(f"channels/{self.channel}/queued-inputs?provider={owner}")
                require(q["channel_id"] == self.channel, "wrong-queue")
                if q["provider"] is None and q.get("count") == 0 and q["inputs"] == []:
                    return False
                require(q["provider"] == owner, "wrong-queue")
                ids = [r["message_id"] for r in q["inputs"] if match(r)]
                if not ids:
                    return None
                require(len(ids) == 1 and sum(r["message_id"] == ids[0] for r in q["inputs"]) == 1,
                        "pending-duplicate")
                return ids[0]
            mid = until(waiting, "pending-missing", 1 if owner == C else 8, 0.01 if owner == C else 0.04)
            if mid == "joined":
                print(f"joined {item} {joined_id} {C} at={time.time():.3f}", flush=True)
            else:
                print(f"queued {item} {mid} {owner} at={time.time():.3f}", flush=True)
            return mid
        pending = []
        joined = None
        if restart:
            ack = self.choose(C, X)
        else:
            item = name + "-a"
            marker = "S" + word()

            def switch_when_queued():
                def original(row):
                    return row["author_id"] == self.bots["driver"] and marker[1:] in row["text"]
                try:
                    observed = queued(item, C, original)
                except Failure as error:
                    if str(error) != "pending-missing":
                        raise
                    # Native delivery can finish between two queue snapshots.
                    return None, None
                return observed, self.client.send_prompt(self.channel, "!model " + X)

            with ThreadPoolExecutor(max_workers=1) as observer:
                previous = observer.submit(switch_when_queued)
                first = self.question(item, X,
                    "nothing else for a standalone reply. During the foreground sequence, finish all "
                    "remaining calls first and include this code only once alongside D at the end.",
                    exact(item, ""), marker=marker)
                observed, command = previous.result()
            if observed is None:
                command = self.send("!model " + X)
            else:
                require(observed == first, "pending-identity")
            last_message = command
            require(int(first) < int(command), "selection-order")
            ack = self.choose(C, X, command)
            require(int(command) < int(ack), "selection-order")
            last_message = first
            result = queued(item, X, lambda r: r["message_id"] == first, joined_id=first)
            if result == "joined":
                joined = item
                self.expected[marker] = (item, C, None)
            else:
                pending.append(item)
        item = name + "-b"
        second = self.question(item, X, "nothing. No tools.", exact(item, ""))
        require(int(ack) < int(second), "selection-order")
        queued(item, X, lambda r: r["message_id"] == second)
        pending.append(item)
        self.scan()
        require(not any(item in self.answers for item in pending), "early-reply")
        if not self.active(active) or name + "-end" in self.answers:
            raise Unobserved("busy-window")
        if restart:
            result = keeper.restart(Path(self.client.admission.manifest["root"]))
            self.connect(result)
            self.session(X)
        self.wait_answer(name + "-end")
        last = self.times[name + "-end"]
        require(datetime.fromisoformat(self.rows[ack]["timestamp"].replace("Z", "+00:00")) < last, "early-finish")
        for item in pending:
            self.wait_answer(item)
            require(self.times[item] > last, "reply-order")
            last = self.times[item]
        for item in pending:
            self.proof(item, X)
        if joined:
            self.wait_answer(joined)
        self.proof(name + "-end", C, joined=joined)
        require((self.times[name + "-end"] - self.times[name]).total_seconds() >= sum(waits),
                "short-foreground-task")
        if restart:
            self.ask("still", X, "nothing. No tools.", "")
        self.old_x, _ = self.session(X)
        self.choose(X, C)

    def joined_before_transfer(self, mid):
        try:
            raw = driver.instance_log(self.client.admission.manifest, tail=True)
            log = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", raw.decode(errors="replace"))
            return (f'channel_id={self.channel} message_id={mid} source="native_consumed" '
                    'emoji=➕ action="add" success=true') in log
        except Exception:
            return False

    def clear(self):
        tag = "B" + word()
        def completed_task(body, marker):
            match = re.fullmatch(re.escape(marker) + r" (\d+) (\d+)", body)
            require(match is not None, "task-output")
            begin, end = map(int, match.groups())
            require(self.launched - 1 <= begin <= self.clearing < self.cleared < end <= time.time() + 1
                    and end - begin >= 21, "task-lifetime")
        self.launched = time.time()
        command = ('python3 -c "import time; a=int(time.time()); time.sleep(22); '
                   f"print('B'+'{tag[1:]}',a,int(time.time()))" + '"')
        self.question("armed", C,
            "nothing for the initial reply. The entire initial reply must be exactly 17 characters on one line. "
            "Do not describe the command, its status or your plans. Before that reply run Bash exactly once with run_in_background=true "
            f"and command: {command}\nDo not wait or poll. Finish the initial reply immediately. "
            "When the task completion notification arrives, send only its exact stdout line including both timestamps. "
            "Read that task's output if necessary.", exact("armed", ""))
        self.sent["complete"] = self.sent["armed"]
        self.expected[tag] = ("complete", C, completed_task)
        try:
            self.wait_answer("armed")
        except Failure as error:
            if str(error) == "content-armed":
                raise Unobserved("invalid-initial-task-reply") from error
            raise
        self.proof("armed", C, background=True)
        old_c, _ = self.session(C)
        self.clearing = time.time()
        self.cleared = float("inf")
        ack = self.command(C, "!clear", driver.is_clear_success)
        self.cleared = time.time()
        require(int(self.wait_answer("complete")) > int(ack), "task-before-clear")
        for p, old in [(C, old_c), (X, self.old_x)]:
            if p == X:
                self.choose(C, X)
            self.ask("fresh-" + p, p,
                     "' EMPTY' if no AMBER or JADE values are known in this conversation. "
                     "Otherwise append all known values instead.", " EMPTY")
            self.session(p, old)

    def selected(self):
        binding = self.get(f"agents/{self.channel}/session-evidence")
        require(binding["channel_id"] == self.channel and binding["agent_id"] == C
                and binding["provider"] in (C, X), "channel-identity")
        return binding["provider"]

    def select(self, target):
        source = self.selected()
        if source != target:
            self.choose(source, target)
            require(self.selected() == target, "selected-provider")

    def prepare(self, stage):
        self.select(C)
        if stage == "idle":
            return
        if stage == "clear" or not self.bound_session(C):
            amber = word()
            self.ask("prepare-c", C, f"' AMBER {amber}'. Remember AMBER.", " AMBER " + amber)
        self.choose(C, X)
        jade = word()
        self.ask("prepare-x", X, f"' JADE {jade}'. Remember JADE.", " JADE " + jade)
        self.old_x, _ = self.session(X)
        self.choose(X, C)
        self.session(C)

    def run_stage(self, stage):
        global phase
        with driver.load_assertions(self.bots) as self.relay:
            self.prepare(stage)
            actions = {"idle": self.roundtrip, "busy": lambda: self.busy(False),
                       "restart": lambda: self.busy(True), "clear": self.clear}
            phase = stage
            begin = time.monotonic()
            try:
                actions[stage]()
                time.sleep(3)
                self.audit()
                completed.append(stage)
            finally:
                durations[stage] = time.monotonic() - begin
                if stage == "busy" and "batch-a" in self.sent and not self.batch_reported:
                    self.batch_evidence("audit" if stage in completed else "failure")


def exact(name, suffix):
    def check(body, marker):
        require(body == marker + suffix, "content-" + name)
    return check


def elapsed():
    return " ".join(f"{stage}={seconds:.2f}s" for stage, seconds in durations.items())


def server_tail(probe):
    try:
        log = driver.instance_log(probe.client.admission.manifest, tail=True)
        lines = log.decode(errors="replace").splitlines()
        for line in lines[-20:]:
            line = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", line)
            line = re.sub(r"[\x00-\x1f\x7f]", " ", line)
            line = re.sub(r"(?i)(?:token|password|authorization|api[_-]?key|secret|cookie|private[_-]?key)\b[\"']?\s*[:=].*", "<redacted>", line)
            line = re.sub(r"https?://\S+|\S+@\S+|[\w.-]{40,}", "<redacted>", line)
            print("server |", line)
        if last_message:
            hit = f"intake_stage msg_id={last_message} "
            if any("공식 통신 프로그램이 설치되어 있지 않아요." in line
                   and "handoff refused before start" in line and str(probe.channel) in line for line in lines):
                print("server hint | missing ACP adapter on this channel, use prepare --acp-agents")
            for line in lines:
                if hit in line:
                    fields = re.findall(r"\b(?:stage|since_created_ms|wait_ms|held_ms|provider|result|reason)=[a-zA-Z0-9_]{1,64}\b",
                                        line.partition(hit)[2])
                    print("intake |", last_message, *fields)
            for row in probe.rows.values():
                if int(row["id"]) <= int(last_message):
                    continue
                author = (row.get("author") or {}).get("id")
                role = next((name for name, uid in probe.bots.items() if uid == author), "other")
                text = row.get("content") or ""
                marker = any(key in text for key, (name, _, _) in probe.expected.items()
                             if probe.sent.get(name) == last_message)
                print("reply |", row["id"], role, "marker", marker, "chars", len(text),
                      "embeds", len(row.get("embeds") or []))
    except Exception as error:
        print("server | unavailable", type(error).__name__)


STAGES = ("idle", "busy", "restart", "clear")


def reason(error):
    return str(error) if isinstance(error, Failure) else type(error).__name__


def one(instance, stage):
    global start, deadline, phase, last_message
    completed.clear()
    durations.clear()
    start = time.monotonic()
    deadline = start + 236
    phase, last_message = "setup", None
    failure = ""
    probe = original = None
    signal.alarm(237)
    rc = 0
    try:
        probe = Switch(instance)
        original = probe.selected()
        probe.run_stage(stage)
    except Exception as error:
        rc = 2 if isinstance(error, Unobserved) or phase == "setup" else 1
        label = "UNOBSERVED" if rc == 2 else "FAIL"
        failure = f"stage={stage} reason={reason(error)} part={phase}"
        print(f"{label} switch {failure} message={last_message or 'none'} {elapsed()}", flush=True)
        if str(error) not in ("duplicate-batch-a", "duplicate-batch-end"):
            server_tail(probe)
    finally:
        signal.alarm(0)
        if original is not None:
            deadline = min(deadline, time.monotonic() + 36)
            signal.setitimer(signal.ITIMER_REAL, max(0.01, deadline + 1 - time.monotonic()))
            try:
                restore = Switch(instance)
                with driver.load_assertions(restore.bots) as restore.relay:
                    require(restore.channel == probe.channel and restore.bots == probe.bots,
                            "restore-identity")
                    def quiet():
                        return restore.idle(C) and restore.idle(X)
                    remaining = 15
                    if rc and phase in ("busy", "restart"):
                        remaining = 32
                        began = time.monotonic()
                        until(quiet, "restore-busy", remaining)
                        remaining -= time.monotonic() - began
                        current = restore.selected()
                        if rc == 2 and current != original:
                            restore.ask("restore-ready", current, "nothing. No tools.", "")
                    restore.select(original)
                    if not quiet():
                        until(quiet, "restore-busy", remaining)
                    print(f"restored stage={stage} provider={original} channel=same", flush=True)
            except Exception as error:
                restore_reason = f"stage={stage} reason={reason(error)} part=restore"
                failure = f"{failure} | {restore_reason}" if failure else restore_reason
                print(f"FAIL switch {failure} message={last_message or 'none'} {elapsed()}", flush=True)
                server_tail(probe)
                rc = 1
            finally:
                signal.alarm(0)
    if rc:
        return rc, failure
    evidence = " ".join(f"{name}={provider}/1/{probe.times[name]:%H%M%S}"
                        for name, provider, _ in probe.expected.values())
    return 0, f"{' '.join(completed)} elapsed={int(time.monotonic() - start)}s {elapsed()} UTC {evidence}"


def main():
    signal.signal(signal.SIGALRM, timeout)
    options = sys.argv[2:] or ["chain"]
    if len(sys.argv) < 2 or any(s not in STAGES + ("chain",) for s in options):
        print("FAIL switch stage=admission reason=instance-or-stage")
        return 1
    stages = [stage for option in options for stage in (STAGES if option == "chain" else (option,))]
    results = []
    with redirect_stdout(sys.stderr):
        for stage in stages:
            rc, detail = one(sys.argv[1], stage)
            if rc == 2:
                print(f"RETRY switch stage={stage}", flush=True)
                rc, detail = one(sys.argv[1], stage)
            results.append((rc, detail))
            if not rc:
                print("PASS switch", detail, flush=True)
    failures = [detail for rc, detail in results if rc]
    if failures:
        failed = any(rc == 1 for rc, _ in results)
        label = "FAIL" if failed else "UNOBSERVED"
        passed = len(results) - len(failures)
        print(f"{label} switch {' | '.join(failures)} passed={passed}/{len(results)}", flush=True)
        return 1 if failed else 2
    print("PASS switch", " ".join(summary for _, summary in results), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
