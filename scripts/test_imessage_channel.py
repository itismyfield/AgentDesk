import json
import sqlite3
import tempfile
import unittest
from pathlib import Path


class ChannelTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        for folder in ("outbox", "sending", "done"):
            (self.root / folder).mkdir()
        (self.root / "channel.json").write_text('{"last":0,"guid":null}')
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
        CREATE TABLE handle(id);
        INSERT INTO handle VALUES ('one'),('other'),('two');
        CREATE TABLE chat(style, account_login);
        INSERT INTO chat VALUES (45,'dedicated'),(45,'dedicated'),(43,'dedicated'),(45,'private'),(45,'dedicated');
        CREATE TABLE chat_handle_join(chat_id,handle_id);
        INSERT INTO chat_handle_join VALUES (1,1),(2,2),(3,1),(3,2),(4,1),(5,3);
        CREATE TABLE chat_message_join(chat_id,message_id);
        CREATE TABLE message(guid,handle_id,service DEFAULT 'iMessage',is_from_me DEFAULT 0,
          associated_message_type DEFAULT 0,item_type DEFAULT 0,date_retracted DEFAULT 0,is_empty DEFAULT 0,
          balloon_bundle_id,account DEFAULT 'dedicated',destination_caller_id,thread_originator_guid,
          text, attributedBody,is_sent DEFAULT 1);
        """)
        self.config = dict(login="dedicated", destination="destination",
                           people=[dict(id=7, handle="one", chat=1), dict(id=8, handle="two", chat=5)])

    def open(self):
        from imessage_channel import Channel
        return Channel(self.db, self.root, self.config)

    def put(self, key, chat=1, sender=1, **cols):
        vals = dict(guid=key, handle_id=sender, text=key, **cols)
        row = self.db.execute(f"INSERT INTO message({','.join(vals)}) VALUES ({','.join('?' for _ in vals)})",
                              list(vals.values())).lastrowid
        self.db.execute("INSERT INTO chat_message_join VALUES (?,?)", (chat, row))
        self.db.commit()

    def test_private_body_never_fetched(self):
        self.put("stranger", 2, 2)
        self.put("sms", service="SMS")
        self.put("private", 4)
        self.put("account", account="private", destination_caller_id="private")
        self.put("group", 3)
        self.put("reaction", associated_message_type=1)
        self.put("real")
        self.put("second", 5, 3, account=None, destination_caller_id="destination")
        log = []
        self.db.set_trace_callback(log.append)
        channel = self.open()
        self.assertEqual(channel.read()["text"], "real")
        channel.ack("real")
        self.assertEqual(channel.read()["text"], "second")
        bodies = [s for s in log if "attributedbody" in s.lower()]
        self.assertEqual(len(bodies), 2)
        self.assertTrue(all("rowid" in s.lower() for s in bodies))

    def test_missing_quote_uses_default_and_does_not_stop_peer(self):
        self.put("old", is_from_me=1)
        self.put("quoted", thread_originator_guid="unknown")
        self.put("next", 5, 3)
        (self.root / "threads.jsonl").write_text(json.dumps(dict(guid="old", person=7, target="other"))+"\n")
        channel = self.open()
        self.assertIsNone(channel.read()["target"])
        channel.ack("quoted")
        self.assertEqual(channel.read()["person"], 8)

    def test_quoted_reply_uses_last_registration_for_same_person(self):
        self.put("sent", is_from_me=1)
        self.put("reply", thread_originator_guid="sent")
        with (self.root / "threads.jsonl").open("w") as f:
            for person, channel in [(7, "1"), (7, "2"), (8, "3")]:
                target = dict(agent="a", provider="claude", channel_id=channel)
                print(json.dumps(dict(guid="sent", person=person, target=target)), file=f)
        self.assertEqual(self.open().read()["target"]["channel_id"], "2")

    def test_empty_session_record_falls_back_after_restart(self):
        self.put("reply", is_from_me=1)
        self.put("ask", thread_originator_guid="reply")
        (self.root / "threads.jsonl").write_text(json.dumps(dict(guid="reply", person=7, target={}))+"\n")
        self.assertIsNone(self.open().read()["target"])
        self.assertIsNone(self.open().read()["target"])

    def test_message_shared_with_a_group_is_not_read(self):
        self.put("shared")
        self.db.execute("INSERT INTO chat_message_join VALUES (3,1)")
        self.db.commit()
        self.assertIsNone(self.open().read())

    def test_confirming_quote_only_waits_for_matching_send(self):
        from unittest.mock import patch
        job = dict(person=7, id="00000000-0000-4000-8000-000000000008",
                   target={"agent":"fixture","channel_id":"19","provider":"claude"}, body="reply")
        self.open().send(job)
        self.put("reply", is_from_me=1)
        self.put("q", thread_originator_guid="reply")
        with patch("imessage_channel.time.time", return_value=0):
            self.assertIsNone(self.open().read())
        (self.root / "done" / (job["id"]+".result")).write_text("ok")
        self.assertTrue(self.open().send(job))
        self.assertEqual(self.open().read()["target"], job["target"])

    def test_confirming_quote_expires_without_blocking_next_person(self):
        from unittest.mock import patch
        job = dict(person=7, id="00000000-0000-4000-8000-000000000010", target=None, body="reply")
        with patch("imessage_channel.time.time", return_value=10):
            self.open().send(job)
        self.put("reply", is_from_me=1)
        self.put("ask", thread_originator_guid="reply")
        self.put("peer", 5, 3)
        with patch("imessage_channel.time.time", return_value=13):
            self.assertIsNone(self.open().read()["target"])
        self.open().ack("ask")
        self.assertEqual(self.open().read()["guid"], "peer")

    def test_failed_sender_does_not_claim_a_matching_external_reply(self):
        job = dict(person=7, id="00000000-0000-4000-8000-000000000011", target=None, body="ok")
        self.open().send(job)
        (self.root / "done" / (job["id"]+".result")).write_text("failed")
        self.put("ok", is_from_me=1)
        self.assertFalse(self.open().send(job))
        self.assertFalse((self.root / "threads.jsonl").exists())

    def test_busy_confirmation_after_disconnect_is_idempotent(self):
        from unittest.mock import patch
        job = dict(person=7, id="00000000-0000-4000-8000-000000000009", target=None, body="busy")
        self.open().send(job)
        self.put("busy", is_from_me=1)
        (self.root / "done" / (job["id"]+".result")).write_text("ok")
        with patch("imessage_channel.store", side_effect=ConnectionResetError):
            with self.assertRaises(ConnectionResetError):
                self.open().send(job)
        self.assertTrue(self.open().send(job))
        self.assertEqual(len((self.root / "threads.jsonl").read_text().splitlines()), 1)
        self.assertIsNone(json.loads((self.root / "threads.jsonl").read_text())["target"])

    def test_existing_sender_file_is_never_overwritten(self):
        job = dict(person=7, id="00000000-0000-4000-8000-000000000001", target=None, body="a")
        path = self.root / "outbox" / (job["id"]+".msg")
        path.write_text("in flight")
        self.assertFalse(self.open().send(job))
        self.assertEqual(path.read_text(), "in flight")

    def test_unacknowledged_quote_does_not_block_peer_after_restart(self):
        self.put("old", is_from_me=1)
        self.put("ask", thread_originator_guid="old")
        self.put("peer", 5, 3)
        self.put("next", 5, 3)
        target = dict(agent="gone", provider="claude", channel_id="404")
        (self.root / "threads.jsonl").write_text(json.dumps(dict(guid="old", person=7, target=target))+"\n")
        event = self.open().read()
        self.assertEqual(event["target"], target)
        self.assertEqual(self.open().read()["guid"], "peer")
        self.open().ack("peer")
        self.assertEqual(self.open().read(), event)
        self.assertEqual(self.open().read()["guid"], "next")
        self.open().ack("next")
        self.assertEqual(self.open().read(), event)

    def test_retracted_pending_waits_for_server_ack_without_reading_body(self):
        self.put("withdrawn")
        self.assertEqual(self.open().read()["guid"], "withdrawn")
        self.db.execute("UPDATE message SET date_retracted=1")
        self.put("next")
        queries = []
        self.db.set_trace_callback(queries.append)
        event = self.open().read()
        self.assertEqual(event, {"guid":"withdrawn", "person":7, "retracted":True})
        self.assertEqual(self.open().read(), event)
        self.assertFalse(any("attributedbody" in q.lower() for q in queries))
        self.open().ack("withdrawn")
        self.assertEqual(self.open().read()["guid"], "next")

    def test_new_person_requires_explicit_start_position(self):
        self.config["people"].pop()
        self.put("first")
        self.open().read()
        self.open().ack("first")
        self.put("old", 5, 3)
        self.config["people"].append(dict(id=8, handle="two", chat=5))
        channel = self.open()
        self.assertIsNone(channel.read())
        self.assertEqual(channel.error, "unregistered_cursor")
        cursor = self.root / "channel.json"
        data = json.loads(cursor.read_text())
        data["people"]["8"] = dict(last=2, guid="old")
        cursor.write_text(json.dumps(data))
        self.put("new", 5, 3)
        self.assertEqual(self.open().read()["guid"], "new")

    def test_replaced_cursor_only_stops_affected_person(self):
        self.put("first")
        self.open().read()
        self.open().ack("first")
        self.db.execute("UPDATE message SET guid='replaced'")
        self.put("blocked")
        self.put("peer", 5, 3)
        self.assertEqual(self.open().read()["guid"], "peer")
        self.open().ack("peer")
        self.assertIsNone(self.open().read())

    def test_invalid_attributed_body_does_not_stop_reader(self):
        self.put("bad", attributedBody=b"broken")
        self.db.execute("UPDATE message SET text=NULL")
        self.put("next")
        self.assertEqual(self.open().read()["text"], "")
        self.open().ack("bad")
        self.assertEqual(self.open().read()["guid"], "next")

    def test_identical_replies_have_distinct_receipts(self):
        jobs = [dict(person=7, id=f"00000000-0000-4000-8000-00000000000{i}", target=None, body="ok")
                for i in (1, 2)]
        for job in jobs:
            self.open().send(job)
            (self.root / "done" / (job["id"]+".result")).write_text("ok")
        self.put("first", is_from_me=1)
        self.put("second", is_from_me=1)
        self.db.execute("UPDATE message SET text='ok'")
        self.db.commit()
        for job in jobs:
            self.assertTrue(self.open().send(job))
        rows = [json.loads(line) for line in (self.root / "threads.jsonl").read_text().splitlines()]
        self.assertEqual([(r["guid"], r["action"]) for r in rows], list(zip(("first", "second"), [j["id"] for j in jobs])))

    def test_disconnect_and_restart(self):
        self.put("a")
        self.put("b")
        event = self.open().read()
        self.assertEqual(self.open().read(), event)
        self.open().ack(event["guid"])
        self.assertEqual(self.open().read()["guid"], "b")
        self.open().ack("b")
        self.assertIsNone(self.open().read())

    def test_busy_notice_once_across_handoff(self):
        job = dict(person=7, id="00000000-0000-4000-8000-000000000007",
                   target=None, body="하던 일이 끝나면 답할게요")
        self.open().send(job)
        path = self.root / "outbox" / (job["id"]+".msg")
        self.assertEqual(path.read_text(), "one\n"+job["body"])
        path.rename(self.root / "sending" / path.name)
        self.open().send(job)
        self.assertFalse(path.exists())
        (self.root / "done" / (job["id"]+".result")).write_text("ok")
        (self.root / "sending" / path.name).unlink()
        self.open().send(job)
        self.assertFalse(path.exists())


if __name__ == "__main__":
    unittest.main()
