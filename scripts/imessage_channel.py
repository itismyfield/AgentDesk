import contextlib
import hashlib
import json
import os
import signal
import sqlite3
import sys
import tempfile
import time
import uuid
from pathlib import Path


SCOPE = """
 FROM message m JOIN chat_message_join j ON j.message_id=m.ROWID
 JOIN chat c ON c.ROWID=j.chat_id
 JOIN chat_handle_join p ON p.chat_id=c.ROWID
 JOIN handle h ON h.ROWID=p.handle_id
 WHERE c.ROWID=:chat AND h.id=:handle AND c.style=45 AND c.account_login=:login
 AND (SELECT count(*) FROM chat_handle_join WHERE chat_id=c.ROWID)=1
 AND NOT EXISTS (SELECT 1 FROM chat_message_join x WHERE x.message_id=m.ROWID AND x.chat_id<>c.ROWID)
 AND (m.account=:login OR m.destination_caller_id=:destination)
 AND m.service='iMessage' AND m.associated_message_type=0 AND m.item_type=0
 AND m.date_retracted=0 AND m.is_empty=0 AND m.balloon_bundle_id IS NULL
"""


def store(path, value):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w") as f:
        json.dump(value, f)
        f.flush()
        os.fsync(f.fileno())
    tmp.replace(path)


def decode(blob):
    raw = blob.split(b"NSString", 1)[1].split(b"\x01+", 1)[1]
    size, start = raw[0], 1
    if size in (129, 130):
        start = 3 if size == 129 else 5
        size = int.from_bytes(raw[1:start], "little")
    if start + size > len(raw):
        raise ValueError("short attributed string")
    return raw[start:start + size].decode()


class Channel:
    def __init__(self, db, root, config):
        self.db, self.root = db, root
        self.people = {p["id"]: dict(p, login=config["login"], destination=config["destination"])
                       for p in config["people"]}
        self.path = root / "channel.json"
        self.state = json.loads(self.path.read_text())
        if "people" not in self.state:
            old = self.state
            pending = old.pop("pending", None)
            self.state = {"people": {str(p): old.copy() for p in self.people}}
            if pending:
                self.state["turn"] = str(pending["person"])
                self.state["people"][self.state["turn"]]["pending"] = pending
        self.cursors = self.state["people"]

    def relation(self, person, guid, selecting=False):
        reserved = {}
        latest = None
        with contextlib.suppress(FileNotFoundError):
            with (self.root / "threads.jsonl").open() as f:
                for line in f:
                    with contextlib.suppress(json.JSONDecodeError):
                        entry = json.loads(line)
                        if not isinstance(entry, dict) or entry.get("person") != person:
                            continue
                        if entry.get("guid") == guid:
                            if not selecting:
                                return entry
                            latest = entry
                        elif selecting and latest is None and "probe_digest" in entry:
                            digest = entry["probe_digest"]
                            if entry.get("guid") or entry.get("cancelled"):
                                reserved.pop(digest, None)
                            else:
                                reserved[digest] = entry
        if latest is not None:
            return latest
        if reserved:
            params = self.people[person]
            sent = self.db.execute("SELECT m.ROWID,m.text" + SCOPE +
                "AND m.is_from_me=1 AND m.guid=:guid", dict(params, guid=guid)).fetchone()
            if sent and sent[1]:
                entry = reserved.get(self.digest(params, sent[1]))
                if entry and sent[0] > entry["before"]:
                    first = self.db.execute("SELECT m.guid" + SCOPE +
                        "AND m.is_from_me=1 AND m.ROWID>:before AND m.text=:body ORDER BY m.ROWID LIMIT 1",
                        dict(params, before=entry["before"], body=sent[1])).fetchone()
                    if first == (guid,):
                        return entry

    def target(self, person, row, quote):
        if not quote:
            found = self.db.execute("SELECT m.guid" + SCOPE +
                "AND m.is_from_me=1 AND m.ROWID<:row ORDER BY m.ROWID DESC LIMIT 1",
                dict(self.people[person], row=row)).fetchone()
            quote = found and found[0]
        if quote:
            entry = self.relation(person, quote, selecting=True)
            if entry:
                target = entry.get("target")
                if isinstance(target, dict) and "probe_parent" in target:
                    return target
                if isinstance(target, dict) and all(target.get(k) for k in ("agent", "provider", "channel_id")):
                    return target
                return None
            with contextlib.suppress(FileNotFoundError):
                key = (self.root / ("confirm-" + str(person))).read_text()
                info = json.loads((self.root / ("publish-" + key) / "info").read_text())
                params = self.people[person]
                if time.time() < info["start"] + 3:
                    sent = self.db.execute("SELECT m.text" + SCOPE +
                        "AND m.is_from_me=1 AND m.guid=:guid AND m.ROWID>:before",
                        dict(params, guid=quote, before=info["before"])).fetchone()
                    if sent and sent[0] and self.digest(params, sent[0]) == info["digest"]:
                        return ...
        return None

    def read(self):
        self.db.execute("BEGIN")
        try:
            self.error = None
            rows = []
            for person, params in self.people.items():
                pos = self.cursors.get(str(person))
                if not pos or (pos["last"] and self.db.execute("SELECT guid FROM message WHERE ROWID=?",
                        (pos["last"],)).fetchone() != (pos["guid"],)):
                    self.error = "cursor" if pos else "unregistered_cursor"
                    continue
                pending = pos.get("pending")
                if pending and self.db.execute(
                        "SELECT 1 FROM message WHERE ROWID=:last AND guid=:guid AND date_retracted>0",
                        pending).fetchone():
                    rows.append((pending["last"], pending["guid"], None, person, True))
                    continue
                row = self.db.execute("SELECT m.ROWID,m.guid,m.thread_originator_guid" + SCOPE +
                    "AND m.is_from_me=0 AND m.handle_id=p.handle_id AND m.ROWID>:last ORDER BY m.ROWID LIMIT 1",
                    dict(params, last=pos["last"])).fetchone()
                if row:
                    rows.append((*row, person, False))
            turn = self.state.get("turn")
            rows.sort(key=lambda r: (str(r[3]) <= turn, str(r[3])) if turn else r[0])
            for row, guid, quote, person, retracted in rows:
                key = str(person)
                pending = self.cursors[key].get("pending")
                if not pending:
                    target = self.target(person, row, quote)
                    if target is ...:
                        continue
                    pending = dict(guid=guid, last=row, person=person, target=target)
                if (row, guid, person) != (pending["last"], pending["guid"], pending["person"]):
                    self.error = "cursor"
                    continue
                if turn != key or not self.cursors[key].get("pending"):
                    self.state["turn"] = key
                    self.cursors[key]["pending"] = pending
                    store(self.path, self.state)
                if retracted:
                    return dict(person=person, guid=guid, retracted=True)
                text, blob = self.db.execute("SELECT text,attributedBody FROM message WHERE ROWID=?", (row,)).fetchone()
                if not text and isinstance(blob, bytes):
                    with contextlib.suppress(IndexError, ValueError):
                        text = decode(blob)
                return dict(pending, text=(text or "").replace("\ufffc", "").strip())
        finally:
            self.db.rollback()

    def ack(self, guid):
        key = self.state["turn"]
        pending = self.cursors[key]["pending"]
        if guid != pending["guid"]:
            raise ValueError("ack mismatch")
        self.cursors[key] = dict(last=pending["last"], guid=guid)
        store(self.path, self.state)

    def digest(self, params, body):
        return hashlib.sha256((params["handle"] + "\n" + body).encode()).hexdigest()

    def send(self, job):
        person, key = job["person"], str(uuid.UUID(job["id"]))
        params = self.people[person]
        data = (params["handle"] + "\n" + job["body"]).encode()
        digest = self.digest(params, job["body"])
        done = self.root / "done" / (key + ".result")
        path = self.root / "outbox" / (key + ".msg")
        entry = self.root / ("publish-" + key)
        marker = self.root / ("confirm-" + str(person))
        if not entry.exists():
            if path.exists() or (self.root / "sending" / path.name).exists() or done.exists():
                return False
            before = self.db.execute("SELECT coalesce(max(ROWID),0) FROM message").fetchone()[0]
            with tempfile.TemporaryDirectory(dir=self.root) as tmp:
                stage = Path(tmp)
                (stage / "ready").write_bytes(data)
                store(stage / "info", dict(before=before, digest=digest, start=time.time()))
                stage.rename(entry)
        info = json.loads((entry / "info").read_text())
        if info["digest"] != digest:
            raise ValueError("publication collision")
        if "guid" in info:
            return True
        ready = entry / "ready"
        if ready.exists():
            if path.exists() or (self.root / "sending" / path.name).exists() or done.exists():
                return False
            marker.write_text(key)
            ready.rename(path)
        if not done.exists() or done.read_text().strip().lower() not in ('ok', 'sent'):
            return False
        hits = self.db.execute("SELECT m.guid,m.ROWID" + SCOPE +
            "AND m.is_from_me=1 AND m.is_sent=1 AND m.ROWID>:before AND m.text=:body ORDER BY m.ROWID",
            dict(params, before=info["before"], body=job["body"]))
        for guid, row in hits:
            relation = self.relation(person, guid)
            if not relation or relation.get("action") == key:
                break
        else:
            return False
        if not relation:
            with (self.root / "threads.jsonl").open("a") as f:
                print(json.dumps(dict(person=person, guid=guid, row=row, target=job["target"], action=key)), file=f)
                f.flush()
                os.fsync(f.fileno())
        store(entry / "info", dict(info, guid=guid))
        if marker.exists() and marker.read_text() == key:
            marker.unlink()
        return True


def run():
    import fcntl
    os.umask(0o077)
    config = json.loads(sys.stdin.readline())
    root = Path(config["root"]).expanduser()
    people = config["people"]
    if not people or not (root / "channel.enabled").exists():
        return "disabled"
    if not config["login"] or not config["destination"]:
        return "invalid"
    for field in ("id", "handle", "chat"):
        values = {person[field] for person in people if person[field]}
        if len(values) != len(people):
            return "invalid"
    lock = (root / "channel.lock").open("a")
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    db = sqlite3.connect((Path.home() / "Library/Messages/chat.db").as_uri() + "?mode=ro", uri=True)
    channel = Channel(db, root, config)
    signal.alarm(30)
    for line in sys.stdin:
        signal.alarm(30)
        if not (root / "channel.enabled").exists():
            return "disabled"
        command = json.loads(line)
        if command.get("ack"):
            channel.ack(command["ack"])
        job = command.get("send")
        sent = bool(job and job['person'] in channel.people and channel.send(job))
        print(json.dumps(dict(sent=sent, event=channel.read(), error=channel.error)), flush=True)


if __name__ == "__main__":
    try:
        reason = run()
    except (BlockingIOError, ValueError) as error:
        reason = "locked" if isinstance(error, BlockingIOError) else "invalid"
    except OSError:
        reason = "storage"
    except sqlite3.Error:
        reason = "database"
    if reason:
        print(json.dumps({"error": reason}), flush=True)
