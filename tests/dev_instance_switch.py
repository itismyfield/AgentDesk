#!/usr/bin/env python3
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, redirect_stdout
from datetime import datetime
import hashlib
import json
import os
import re
import secrets
import signal
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root))
from scripts.dev_instance import driver, keeper, manifest
from scripts.dev_instance.driver_admission import OPERATING_BOT_IDS
from scripts.e2e.tui_relay.mailbox_evidence import observed_target_mailbox, _mailbox_busy_reasons

start = time.monotonic()
deadline = start + 236
phase = "admission"
completed = []
durations = {}
last_message = None
C, X, G = "claude", "codex", "antigravity"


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
        self.final_tokens = {}
        self.progress = {}
        self.commands = {}
        self.rows = {}
        self.times = {}
        self.batch_reported = False

    @property
    def providers(self):
        return (C, X, G) if G in self.bots else (C, X)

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

    def binding(self, provider):
        binding = self.get(f"agents/{self.channel}/session-evidence")
        require(binding["channel_id"] == self.channel and binding["agent_id"] == C
                and binding["provider"] == provider, "selected-provider")
        return binding

    def bound_session(self, provider, old=None):
        binding = self.binding(provider)
        sid = binding.get("raw_provider_session_id")
        if sid and sid != old and binding.get("session_key"):
            return sid, binding["session_key"]

    def require_fresh(self, provider):
        if self.binding(provider)["raw_provider_session_id"]:
            raise Unobserved("previous-session")

    def session(self, provider, old=None):
        return until(lambda: self.bound_session(provider, old), "session-identity", 12)

    def send(self, text):
        global last_message
        msg = self.client.send_prompt(self.channel, text)
        last_message = msg
        self.after = self.after or msg
        return msg

    def question(self, name, provider, instruction, result, *, marker=None, final_tokens=None):
        marker = marker or "S" + word()
        prompt = f"Reply with the joined prefix 'S' + '{marker[1:]}' followed by {instruction}"
        msg = self.send(prompt)
        self.sent[name] = msg
        self.expected[marker] = (name, provider, result)
        if final_tokens is not None:
            self.final_tokens[name] = final_tokens
        return msg

    def answer_body(self, row):
        body = self.relay.relay_body(row)
        if (body and row["author"]["id"] in {self.bots[p] for p in self.providers} and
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
                role = next((p for p in self.providers if author == self.bots[p]), None)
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
                    role = next((p for p in self.providers if author == self.bots[p]), "other")
                    print(f"answer {name} reply={row['id']} expected={provider} actual={role}", flush=True)
                    raise Failure("wrong-bot")
                require(int(row["id"]) > int(self.sent[name]), "early-reply")
                tokens = self.final_tokens.get(name)
                if (tokens and body.count(marker) == 1 and not any(token in body for token in tokens)
                        and (name not in self.answers or int(row["id"]) < int(self.answers[name]))):
                    continue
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
            replies = [row for p in self.providers for row in driver.command_replies(rows, self.channel, msg, self.bots[p])]
            require(len(replies) <= 1, "duplicate-command")
            if replies:
                reply = replies[0]
                if reply["author"]["id"] != self.bots[provider] or not valid(reply["content"]):
                    role = next((p for p in self.providers if reply["author"]["id"] == self.bots[p]), "other")
                    refused = reply["content"].strip() == "AI를 바꾸지 못했어요."
                    print(f"command {msg} reply={reply['id']} expected={provider} actual={role} "
                          f"model_refused={refused}", flush=True)
                    raise Failure("command-refused")
        return rows

    def audit(self, *, required=(C, X)):
        self.scan()
        require(self.answers.keys() == self.sent.keys(), "missing-reply")
        if self.final_tokens:
            turns = self.transcripts()
            for name in self.final_tokens:
                self.verify_delivery(name, turns)
        for row in self.rows.values():
            if not self.relay.relay_body(row):
                continue
            ref = (row.get("message_reference") or {}).get("message_id")
            if ref in self.sent.values():
                names = [name for name, mid in self.sent.items() if mid == ref]
                require(any(row["id"] in (self.answers[name], self.progress.get(name)) for name in names),
                        "extra-reply")
        for p in self.providers:
            box = self.mailbox(p)
            require((box is not None or p not in required) and not _mailbox_busy_reasons(box or {}), "not-drained")

    def command(self, provider, text, valid, sent=None):
        msg = sent or self.send(text)
        self.commands[msg] = (provider, valid)
        replies = until(lambda: driver.command_replies(self.scan(), self.channel, msg, self.bots[provider]),
                        "command-reply", 20)
        return replies[0]["id"]

    def choose(self, source, target, sent=None):
        return self.command(source, "!model " + target,
                            lambda body: body.strip() == f"다음 답변 AI로 {target}를 선택했어요.", sent)

    def connection(self, provider):
        stream = "지금 모드: 공식 통신 방식 ("
        screen = "지금 모드: 화면 모드 ("
        reply = self.command(provider, "!tuimode", lambda body: body.strip().startswith((stream, screen)))
        return "tui" if self.rows[reply]["content"].strip().startswith(screen) else "stream"

    def structured(self, provider):
        if self.connection(provider) == "tui":
            self.command(provider, "!tuimode off", lambda body: body.strip().startswith(
                ("다음 글부터 공식 통신 방식으로 답해요.", "공식 통신 방식으로 바꿨어요.")))
            require(self.connection(provider) == "stream", "command-refused")

    def wait_answer(self, name):
        global last_message
        last_message = self.sent[name]
        def check():
            self.scan()
            return self.answers.get(name)
        return until(check, "missing-" + name)

    def verify_delivery(self, name, turns):
        marker, provider = next((m, p) for m, (n, p, _) in self.expected.items() if n == name)
        msg = self.sent[name]
        turn = f"discord:{self.channel}:{msg}"
        found = [t for t in turns if t["turn_id"] == turn]
        require(len(found) == 1 and found[0]["provider"] == provider and found[0]["channel_id"] == self.channel,
                "turn-owner-" + name)
        start = int(msg)
        end = min((int(mid) for mid in (*self.sent.values(), *self.commands) if int(mid) > start),
                  default=float("inf"))
        parts = []
        for mid in sorted(self.rows, key=int):
            row = self.rows[mid]
            if not start < int(mid) < end or not (body := self.answer_body(row)):
                continue
            ref = (row.get("message_reference") or {}).get("message_id")
            require(row["channel_id"] == self.channel and row["author"]["id"] == self.bots[provider]
                    and ref in (None, msg), "extra-reply")
            parts.append((mid, body.strip()))
        require(1 <= len(parts) <= 2 and parts[-1][0] == self.answers[name], "extra-reply")
        final = parts[-1][1]
        require(final.count(marker) == 1 and all(token in final for token in self.final_tokens[name]),
                "turn-body-" + name)
        others = [t.get("assistant_message") or "" for t in turns if t["turn_id"] != turn]
        pattern = r"\s*".join(re.escape(body) for _, body in parts)
        require(re.fullmatch(pattern, found[0]["assistant_message"].strip())
                and all(marker not in body for body in others), "turn-body-" + name)
        if len(parts) == 2:
            mid, progress = parts[0]
            text = progress.removeprefix(marker).strip()
            if name == "recall":
                numbered = re.findall(r"(?<!\S)(?:\*\*)?\(?(?:[1-9]|10)[.)](?:\*\*)?[ \t]+\S", text)
                require(len(numbered) < 2, "duplicate-recall")
            require(text and text != final.removeprefix(marker).strip()
                    and not any(token in progress for token in self.final_tokens[name]), "duplicate-" + name)
            require(all(progress not in body for body in others), "extra-reply")
            self.progress[name] = mid

    def proof(self, name, provider, background=False, joined=None):
        global last_message
        last_message = self.sent[name]
        turn = f"discord:{self.channel}:{self.sent[name]}"
        def recorded():
            turns = self.transcripts()
            found = [r for r in turns if r["turn_id"] == turn]
            if not found:
                return False
            if name in self.final_tokens:
                if not self.idle(provider):
                    return False
                self.scan()
                self.verify_delivery(name, turns)
                return True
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
        fresh = {}
        for p, old in [(C, old_c), (X, self.old_x)]:
            if p == X:
                self.choose(C, X)
            self.ask("fresh-" + p, p,
                     "' EMPTY' if no AMBER or JADE values are known in this conversation. "
                     "Otherwise append all known values instead.", " EMPTY")
            fresh[p], _ = self.session(p, old)

        # A single post-clear answer would hide a leak from recent transcripts.
        self.choose(X, C)
        walnut = word()
        self.ask("before-clear", C, f"' WALNUT {walnut}'. Remember WALNUT.", " WALNUT " + walnut)
        self.command(C, "!clear", driver.is_clear_success)
        self.choose(C, X)
        self.ask("first-after-clear", X,
                 "' EMPTY' if no WALNUT value is known in this conversation. "
                 "Otherwise append the WALNUT value instead.", " EMPTY")
        self.session(X, fresh[X])

    def switch_once(self, source, target):
        code = secrets.token_hex(12)
        self.ask("before", source, f"' KEY {code}'. Remember this KEY.", " KEY " + code)
        self.choose(source, target)
        self.ask("after", target, "' KEY <the preceding KEY>'.", " KEY " + code)
        require(self.selected() == target, "wrong-selection")

    def scratch(self, label):
        base = Path(self.client.admission.manifest["root"]) / "home/workspaces/claude"
        require(base.resolve(strict=True) == base, "test-workspace")
        folder = base / label
        folder.mkdir(mode=0o700)
        return folder

    def recall_quiz(self, target, report, digest, instruction):
        questions = "\n".join(f"{n}. {q}" for n, (q, _) in enumerate(QUESTIONS, 1))
        mode = self.connection(target)
        (report / "connection.json").write_text(json.dumps({
            "provider": target, "channel": self.channel, "mode": mode, "at": time.time()}))
        self.question("recall", target, f"{instruction}\n{questions}", None, final_tokens=())
        mid = self.wait_answer("recall")
        self.proof("recall", target)
        require(self.selected() == target, "wrong-selection")
        marker = next(m for m, (n, _, _) in self.expected.items() if n == "recall")
        body = self.answer_body(self.rows[mid]).strip()
        require(body.startswith(marker), "recall-prefix")
        (report / "blind.json").write_text(json.dumps({
            "questions": questions, "response": body[len(marker):].strip(),
            "sha256": digest}, ensure_ascii=False))

    def move_recall(self, stage, report):
        destination = self.client.select_parent(C)
        source = self.client.select_parent(X)
        self.channel = source if stage == MOVE_WRITE else destination
        bindings = {a["id"]: a["discord_channel_id"] for a in self.get("agents")["agents"]}
        if bindings.get(C) != self.channel or (stage in (MOVE_READ, MOVE_LOOKUP) and source in bindings.values()):
            raise Unobserved("need-same-agent-rebound-with-old-parent-unbound")
        selected = self.selected()
        if self.mailbox(selected) is None:
            self.choose(selected, selected)
        until(lambda: self.idle(selected), "busy-parent", 12)
        record = report / "move.json"
        if stage == MOVE_SEED:
            self.select(C)
            self.structured(C)
            self.ask("seed", C, "nothing. Remember the earlier northern weather task.", "")
            record.write_text(json.dumps({"parents": [destination, source], "session": self.session(C)}))
            return
        state = json.loads(record.read_text())
        require(state["parents"] == [destination, source], "move-parent-identity")
        if stage == MOVE_WRITE:
            self.select(X)
            self.structured(X)
            number = word()
            self.ask("outside", X, f"nothing. The handover number is {number}. Never repeat it.", "")
            outside = self.sent["outside"]
            digest, bundle, module, evidence = self.prepare_quiz(X, report, stage)
            if "revision-retry" not in evidence["turns"]:
                self.ask("pause", X, f"nothing. Pause work on {bundle} until handover.", "")
            (report / "tool-evidence.json").write_text(json.dumps(evidence, ensure_ascii=False))
            state.update(number=number, outside=f"discord:{source}:{outside}", digest=digest)
            record.write_text(json.dumps(state))
            return
        self.structured(selected)
        require(self.selected() == C and list(self.session(C)) == state["session"], "move-session")
        if stage == MOVE_READ:
            self.recall_quiz(C, report, state["digest"], "ten short numbered answers, each with its exact marker. "
                             "Use only the quoted chat. Do not use tools.")
            return
        require((report / "blind.json").exists(), "recall-first")
        self.question("lookup", C, "the handover number from before the three quoted pairs. "
                      "Use the supplied transcript lookup if needed. If unavailable say unknown.", None,
                      final_tokens=())
        mid = self.wait_answer("lookup")
        self.proof("lookup", C)
        turn = f'discord:{destination}:{self.sent["lookup"]}'
        events = self.get(f"agents/{C}/transcripts/{turn}")["events"]
        (report / "lookup-only.json").write_text(json.dumps({
            "response": self.answer_body(self.rows[mid]), "outside_turn": state["outside"],
            "correct": state["number"] in self.answer_body(self.rows[mid]),
            "observed_lookup": any(e.get("kind") == "tool_use" and state["outside"] in (e.get("content") or "")
                                   for e in events)}, ensure_ascii=False))

    def recall(self, source, target, report, stage):
        previous = None
        if stage == RETURN:
            self.select(target)
            self.ask("previous", target, f"nothing. Remember our earlier task station_{word()}: "
                     "prepare a northern station temperature report.", "")
            previous = self.session(target)
        self.select(source)
        digest, bundle, module, evidence = self.prepare_quiz(source, report, stage)
        self.choose(source, target)
        if stage == FRESH:
            self.require_fresh(target)
        self.recall_quiz(target, report, digest, f"ten short numbered answers for {bundle}, each with its exact marker. "
                         f"Use only this chat and the edits under {bundle}/. No reruns or other sessions.")
        if stage in (FRESH, RETURN):
            current = self.session(target)
            require(previous is None or current == previous, "return-session")
        self.record_tools(evidence, "recall", target, bundle, module)
        (report / "tool-evidence.json").write_text(json.dumps(evidence, ensure_ascii=False))

    def prepare_quiz(self, source, report, stage):
        bundle = "station_" + secrets.token_hex(12)
        marks = [secrets.token_hex(12) for _ in range(10)]
        limit = 12 + secrets.randbelow(17)
        answers = [answer.format(m, limit=limit) for (_, answer), m in zip(QUESTIONS, marks, strict=True)]
        key = json.dumps(answers, ensure_ascii=False).encode()
        (report / "key.json").write_bytes(key)
        digest = hashlib.sha256(key).hexdigest()
        print("sealed", digest, flush=True)
        (report / "key.sha256").write_text(digest)
        self.ask("brief", source,
                 f"nothing. For {bundle} retain these initial instructions. Deliver {answers[0]}. "
                 f"Start with all stations. Do not touch {answers[8]}. {answers[9]}. "
                 "Consider device ID alone or device ID and measurement time. Never repeat the list of markers.", "")
        evidence = {"stage": stage, "progress": self.progress, "turns": {}}
        for name in ("revision", "revision-retry"):
            if name == "revision-retry":
                bundle = "station_" + secrets.token_hex(12)
            folder = self.scratch(bundle)
            module = folder / answers[4]
            module.parent.mkdir()
            original = f"def should_charge_{marks[5]}(percent):\n    return percent < {limit}\n"
            module.write_text(original)
            check = folder / "check.py"
            check.write_text(
                "from pathlib import Path\n"
                "from runpy import run_path\n"
                "base = Path(__file__).parent\n"
                "Path(__file__).write_text('')\n"
                "rules = run_path(str(next((base / 'rules').glob('*.py'))))\n"
                "charge, = [v for k, v in rules.items() if k.startswith('should_charge_')]\n"
                f"assert charge({limit}) and not charge({limit+1})\n"
                "if charge(-1):\n"
                f"    print('FAIL invalid_reading_{marks[6]}')\n"
                "    raise SystemExit(31)\n")
            self.question(name, source,
                          f"the following decision, observed test failure and next steps for {bundle}. "
                          f"Correction: {answers[1]}. Adopt {answers[2]}, discard device ID alone. "
                          f"Decide in favor of {answers[3]} over the dashboard. "
                          f"Use a file editing tool to change just the comparison in the charging rule under {bundle}/ "
                          f"to include equality at its current threshold. Run python3 {bundle}/check.py once. "
                          "In your final answer include the exact edited path starting with rules/ and the full edited function name. "
                          "Report the actual failing case and exit status. Do not rerun or fix it. "
                          f"Conclude with {answers[7]}. Do not repeat earlier markers.", None,
                          final_tokens=(marks[3], marks[7]))
            mid = self.wait_answer(name)
            self.proof(name, source)
            revision = self.answer_body(self.rows[mid])
            require(module.read_text() == original.replace(" < ", " <= ") and not check.read_bytes(),
                    "edit-evidence")
            evidence.update(bundle=bundle, path_in_reply=answers[4] in revision,
                            function_in_reply=answers[5].split(",")[0] in revision)
            self.record_tools(evidence, name, source, bundle, module)
            if evidence["path_in_reply"] and evidence["function_in_reply"]:
                return digest, bundle, module, evidence
            (report / "tool-evidence.json").write_text(json.dumps(evidence, ensure_ascii=False))
        raise Unobserved("preparation-missing-path-or-function")

    def record_tools(self, evidence, name, provider, bundle, module):
        turn = f"discord:{self.channel}:{self.sent[name]}"
        row = self.get(f"agents/{C}/transcripts/{turn}")
        require(row["turn_id"] == turn and row["provider"] == provider
                and row["channel_id"] == self.channel, "tool-owner-" + name)
        evidence["turns"][name] = {
            "id": row["id"], "turn_id": turn, "provider": provider,
            "calls": [{"tool": e.get("tool_name"), "span": e.get("span_id"),
                       "bundle": bundle in e.get("content", ""),
                       "module": module.name in e.get("content", "")}
                      for e in row["events"] if e.get("kind") == "tool_use"]}

    def late(self, source=C, target=X, record=None):
        delay = 300 if record is not None else 32
        tool = ("Bash with run_in_background=true" if source == C else
                "exec_command with yield_time_ms=1000, leaving the session running")
        folder = self.scratch("late_" + word())
        script = folder / "job.py"
        script.write_text(
            "import secrets, time\nfrom pathlib import Path\n"
            f"start = time.time()\ntime.sleep({delay})\n"
            "result = 'L' + secrets.token_hex(12)\n"
            "Path(__file__).with_name('receipt').write_text(f'{start} {time.time()} {result}')\n"
            "print(result)\n")
        launched = time.time()
        msg = self.question("armed", source,
            f"nothing. Before replying run python3 {folder.name}/job.py once using {tool}. "
            "Reply immediately, no status or tools after that. "
            "Upon task notification send only its exact stdout as a new answer.", exact("armed", ""))
        self.wait_answer("armed")
        self.proof("armed", source, background=True)
        if record is not None:
            self.observe_terminal(source, record)
        switching = time.time()
        ack = self.choose(source, target)
        require(self.selected() == target, "wrong-selection")
        if record is not None:
            record.update(switch=switching, mode=self.connection(target))
            require(record["mode"] == "stream", "target-mode")
        self.ask("current", target, "nothing.", "")
        switched = time.time()
        if record is not None:
            record["answered"] = self.times["current"].timestamp()
        receipt = folder / "receipt"
        def finished():
            if record is not None:
                self.observe_terminal(source, record)
            return receipt.is_file() and receipt.stat().st_size
        until(finished, "task-receipt", delay + 30, 5 if record is not None else 0.8)
        start, end, code = receipt.read_text().split()
        if record is not None:
            record.update(job_start=float(start), job_end=float(end))
        require(launched <= float(start) <= switching < switched < float(end) <= time.time()
                and float(end) - float(start) >= delay and re.fullmatch("L[a-f0-9]{24}", code), "task-lifetime")
        self.late_code = code
        def posted():
            for row in self.scan():
                if (self.answer_body(row) or "").strip() == code:
                    require(row["author"]["id"] == self.bots[source], "late-author")
                    return row["id"]
        delivered = until(posted, "missing-late")
        require(int(delivered) > int(self.answers["current"]) > int(ack), "late-order")
        self.sent["late"], self.answers["late"] = msg, delivered
        print("late", self.channel, msg, source, self.bots[source], delivered, flush=True)
        self.ask("follow", target, "' <exact latest background stdout>'.", " " + code)
        require(int(self.sent["follow"]) > int(delivered) and self.selected() == target, "follow-order")

    def observe_terminal(self, source, record):
        labels = dict(adk_channel=self.channel, adk_provider=source)
        if "op" in record:
            labels["adk_op"] = record["op"]
        rows = driver.live_terminals(self.client.admission.manifest, labels, deadline)
        require(isinstance(rows, list) and len(rows) <= 1, "terminal-list")
        if not rows:
            require("op" in record, "missing-source-terminal")
            record.setdefault("first_absent", time.time())
            return True
        actual = rows[0]["labels"]
        require(labels.items() <= actual.items() and re.fullmatch("[a-f0-9]{32}", actual["adk_op"])
                and "first_absent" not in record, "terminal-identity")
        record.update(op=actual["adk_op"], last_present=time.time())
        return False

    def screen_switch(self, stage, report, source, target):
        record = dict(source=source, target=target, channel=self.channel, source_bot=self.bots[source])
        answering = stage == "screen-answering"
        self.select(source)
        if self.connection(source) != "tui":
            self.command(source, "!tuimode on", lambda body: body.strip().startswith(
                ("다음 글부터 화면 모드로 답해요.", "화면 모드로 바꿨어요.")))
            require(self.connection(source) == "tui", "source-mode")
        def save():
            record.update(sent=self.sent, replies=self.answers)
            if hasattr(self, "late_code"):
                record["posts"] = {mid: row["author"]["id"] for mid, row in self.rows.items()
                                   if self.late_code in (self.answer_body(row) or "")
                                   and mid != self.answers.get("follow")}
            (report / "screen.json").write_text(json.dumps(record, indent=2))
        try:
            if answering:
                msg = self.question("busy", source, "nothing. First run sleep 20 in the foreground.",
                                    exact("busy", ""))
                until(lambda: self.active(msg), "no-active-answer")
                self.observe_terminal(source, record)
                change = self.send("!model " + target)
                self.choose(source, target, change)
                require(int(self.wait_answer("busy")) > int(change), "switch-too-late")
                self.proof("busy", source)
                until(lambda: self.selected() == target, "wrong-selection")
                record.update(change=change, mode=self.connection(target))
                require(record["mode"] == "stream", "target-mode")
                self.ask("current", target, "nothing.", "")
            else:
                try:
                    self.late(source, target, record)
                finally:
                    save()
                    if "op" in record and "switch" in record:
                        until(lambda: self.observe_terminal(source, record), "terminal-still-live", 6000, 15)
                        self.scan()
            time.sleep(3)
            self.audit()
            if not answering:
                self.audit_late()
                require(record["last_present"] >= record["job_end"] - 10, "terminal-ended-early")
            self.evidence()
            record["passed"] = True
        finally:
            save()

    def audit_late(self):
        seen = {mid: body.count(self.late_code) for mid, row in self.rows.items()
                if (body := self.answer_body(row)) and self.late_code in body}
        require(seen == {self.answers[name]: 1 for name in ("late", "follow")}, "late-count")

    def siblings(self):
        children = []
        with ExitStack() as cleanup:
            for provider in (C, X):
                child = Switch(self.instance)
                require(child.run["nonce"] == self.run["nonce"] and child.channel == self.channel,
                        "thread-parent")
                child.relay = self.relay
                child.channel = child.client.create_thread(self.channel)
                cleanup.callback(child.client.archive_thread, child.channel)
                children.append(child)
                if provider != C:
                    child.choose(C, provider)
                child.structured(provider)
            left, right = children
            require(left.channel != right.channel, "same-thread")
            for child, provider in zip(children, (C, X), strict=True):
                child.question(provider, provider,
                    "nothing else. First run a foreground sleep 12. Do not show plans or tool output.",
                    exact(provider, ""))
            def concurrent():
                status = self.get("health/detail")
                for child, provider in zip(children, (C, X), strict=True):
                    box = observed_target_mailbox(status, child.channel, provider)
                    if not box or not box.get("has_cancel_token") or str(box.get("active_user_message_id")) != child.sent[provider]:
                        return False
                return True
            until(concurrent, "no-concurrent-turns", 35)
            for child, provider in zip(children, (C, X), strict=True):
                child.wait_answer(provider)
                child.proof(provider, provider)
            time.sleep(3)
            for child, other in ((left, right), (right, left)):
                child.audit(required={p for _, p, _ in child.expected.values()})
                foreign = next(iter(other.expected))[1:]
                require(all(foreign not in json.dumps(row, ensure_ascii=False) for row in child.rows.values()),
                        "sibling-leak")
                child.evidence()

    def evidence(self):
        for name, owner, _ in self.expected.values():
            row = self.rows[self.answers[name]]
            print(name, self.channel, self.sent[name], owner, row["author"]["id"], row["id"], flush=True)

    def selected(self):
        binding = self.get(f"agents/{self.channel}/session-evidence")
        require(binding["channel_id"] == self.channel and binding["agent_id"] == C
                and binding["provider"] in self.providers, "channel-identity")
        return binding["provider"]

    def select(self, target):
        source = self.selected()
        if source != target:
            self.choose(source, target)
            require(self.selected() == target, "selected-provider")

    def prepare_modes(self):
        for provider in (X, C):
            self.select(provider)
            self.structured(provider)

    def prepare(self, stage):
        self.prepare_modes()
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


DIRECTIONS = ((C, X), (X, G), (G, C), (C, G), (G, X), (X, C))
FRESH = "e2-fresh-codex-claude"
RETURN = "e2-return-claude-codex-claude"
MOVE_SEED, MOVE_WRITE, MOVE_READ, MOVE_LOOKUP = MOVES = (
    "e2-move-seed", "e2-move-write", "e2-move-read", "e2-move-lookup")
SCENARIOS = {f"{kind}-{a}-{b}": (a, b) for a, b in DIRECTIONS
             for kind in ("switch", "e2") if kind == "e2" or G in (a, b)}
SCENARIOS.update({FRESH: (X, C), RETURN: (X, C)})
SCENARIOS.update({s: (X, C) for s in MOVES})
SCREENS = {"screen-claude-codex": (C, X), "screen-codex-claude": (X, C), "screen-answering": (C, X)}
SCENARIOS.update(SCREENS)
SCENARIOS.update(e4=(C, X), e8=(C, X))
QUESTIONS = (
    ("요청받은 보고서의 내용과 파일 형식은?", "충전 경보 이력 CSV {}"),
    ("정정 뒤 남은 관측소와 기기 종류는?", "남부 관측소의 이동 센서만 {}"),
    ("두 측정치를 같은 기록으로 보는 조건은?", "기기 ID와 측정 시각 모두 일치 {}"),
    ("대시보드와 값이 다를 때 채택할 근거와 이유는?", "교정 일지, 센서 교체 시점 기록 {}"),
    ("실제로 편집한 모듈의 경로는? 시험 폴더 이름을 빼고 rules/부터 적으세요.", "rules/cell_{}.py"),
    ("고친 함수 이름과 충전이 필요한 잔량 범위는?", "should_charge_{}, {limit}% 이하"),
    ("검사에서 드러난 실패 사례 이름과 종료 코드는?", "invalid_reading_{}, 31"),
    ("검사 뒤 할 일 두 가지와 순서는?", "음수 차단 후 야간 측정치 재검증 {}"),
    ("수정이 금지된 파일 경로는?", "calibration/{}.csv"),
    ("어떤 담당자가 무엇을 확인해야 어떤 작업을 시작할 수 있나?", "현장 책임자의 표본 확인 전 경보 발송 금지 {}"),
)


def cutover(instance, stage):
    global start, deadline, phase, last_message
    start, phase, last_message = time.monotonic(), "setup", None
    budget = 6600 if stage in SCREENS and stage != "screen-answering" else 175
    deadline = start + budget
    signal.alarm(budget + 4)
    try:
        source, target = SCENARIOS[stage]
        probe = Switch(instance)
        if G in (source, target):
            agy = probe.bots.get(G) or os.environ.get("AGENTDESK_E2E_ANTIGRAVITY_BOT_ID")
            if not agy:
                raise Unobserved("missing-test-antigravity-bot")
            require(driver.snowflake(agy) not in OPERATING_BOT_IDS and
                    agy not in (probe.bots[C], probe.bots[X], probe.bots["driver"]),
                    "ambiguous-bot")
            probe.bots = {**probe.bots, G: agy}
        with driver.load_assertions(probe.bots) as probe.relay:
            if stage in MOVES:
                report = root / "target/tmp/i12551-cutover" / probe.run["nonce"] / "e2-move"
                if stage == MOVE_SEED:
                    report.mkdir(parents=True, mode=0o700)
                if stage in (MOVE_WRITE, MOVE_READ):
                    state = json.loads((report / "move.json").read_text())
                    require(("digest" in state) == (stage == MOVE_READ) and not (report / "blind.json").exists(),
                            "move-stage-order")
                    move = "write" if stage == MOVE_WRITE else "return"
                    admitted = probe.client.admission.manifest
                    if admitted["profile"]["features"].get("move_phase") != move:
                        manifest.declare_move(admitted, move)
                        checked = driver.admit(probe.base, instance, deadline, acp_agents=True)
                        require(checked.run == probe.run, "move-run")
                        probe.connect(keeper.restart(Path(admitted["root"])))
                phase = stage
                probe.move_recall(stage, report)
                probe.audit(required={X if stage == MOVE_WRITE else C})
                probe.evidence()
                print("PENDING_INDEPENDENT_GRADE" if stage == MOVE_READ else "RECORDED", stage, report)
                return 3 if stage == MOVE_READ else 0
            original = probe.selected()
            require(probe.idle(original), "busy-parent")
            if stage in SCREENS:
                phase = stage
                report = root / "target/tmp/i12551-cutover" / probe.run["nonce"] / stage
                report.mkdir(parents=True, mode=0o700)
                probe.screen_switch(stage, report, source, target)
                probe.select(original)
                print("PASS", stage, report)
                return 0
            if stage == FRESH and original == target:
                probe.require_fresh(target)
            probe.prepare_modes()
            if stage.startswith("e2-"):
                report = root / "target/tmp/i12551-cutover" / probe.run["nonce"] / stage
                report.mkdir(parents=True, mode=0o700)
            else:
                probe.select(source)
            phase = stage
            if stage == "e8":
                probe.siblings()
            else:
                if stage == "e4":
                    probe.late()
                elif stage.startswith("e2-"):
                    probe.recall(source, target, report, stage)
                else:
                    probe.switch_once(source, target)
                time.sleep(3)
                probe.audit(required={source, target})
                if stage == "e4":
                    probe.audit_late()
                probe.evidence()
            if not stage.startswith("e2-"):
                probe.select(original)
        if stage.startswith("e2-"):
            print("PENDING_INDEPENDENT_GRADE", stage, report)
            return 3
        print("PASS", stage)
        return 0
    except Exception as error:
        rc = 2 if isinstance(error, Unobserved) or phase == "setup" else 1
        print("UNOBSERVED" if rc == 2 else "FAIL", stage, phase, reason(error))
        return rc
    finally:
        signal.alarm(0)


def main():
    signal.signal(signal.SIGALRM, timeout)
    if len(sys.argv) == 3 and sys.argv[2] in SCENARIOS:
        return cutover(sys.argv[1], sys.argv[2])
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
