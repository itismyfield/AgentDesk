import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts import check_message_outbox_inserts
from scripts.check_message_outbox_inserts import audit


class MessageOutboxInsertAuditTests(unittest.TestCase):
    @staticmethod
    def write_insert(root, relative):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            'sqlx::query("INSERT INTO message_outbox (target) VALUES ($1)");',
            encoding="utf-8",
        )

    def test_replay_hold_notice_exact_helper_is_allowed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_insert(root, "src/db/replay_disposition/hold_notice/outbox.rs")
            self.assertEqual(audit(root), [])

    def test_replay_hold_notice_adjacent_producers_are_rejected(self):
        relatives = {
            "src/db/replay_disposition/hold_notice/outbox_retry.rs",
            "src/db/replay_disposition/hold_notice/outboxes.rs",
            "src/db/replay_disposition/hold_notice/outbox/producer.rs",
            "src/db/replay_disposition/hold_notice/outbox_tests.rs",
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for relative in relatives:
                self.write_insert(root, relative)
            findings = audit(root)
            self.assertEqual(len(findings), len(relatives))
            self.assertEqual({finding.split(":", 1)[0] for finding in findings}, relatives)

    def test_new_replay_producer_outside_exact_helper_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            relative = "src/db/replay_disposition/hold_notice_extra/outbox.rs"
            self.write_insert(root, relative)
            findings = audit(root)
            self.assertEqual(len(findings), 1)
            self.assertTrue(findings[0].startswith(f"{relative}:"))

    def test_db_plain_notice_insert_is_allowed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_insert(root, "src/db/message_outbox/notice.rs")
            self.assertEqual(audit(root), [])

    def test_db_plain_notice_adjacent_producers_are_rejected(self):
        relatives = {
            "src/db/message_outbox.rs",
            "src/db/message_outbox/census.rs",
            "src/db/message_outbox/notice_retry.rs",
            "src/db/message_outbox/notices.rs",
            "src/db/message_outbox/notice/producer.rs",
            "src/db/message_outbox/notice_tests.rs",
            "src/db/message_outbox_notice.rs",
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for relative in relatives:
                self.write_insert(root, relative)
            findings = audit(root)
            self.assertEqual(len(findings), len(relatives))
            self.assertEqual({finding.split(":", 1)[0] for finding in findings}, relatives)

    def test_new_production_insert_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "src/services/drift.rs"
            path.parent.mkdir(parents=True)
            path.write_text(
                'sqlx::query("INSERT INTO message_outbox (target) VALUES ($1)");',
                encoding="utf-8",
            )
            self.assertEqual(len(audit(root)), 1)

    def test_canonical_modules_are_allowed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for relative in (
                "src/services/message_outbox.rs",
                "src/services/message_outbox_circuit_authority.rs",
            ):
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(
                    'sqlx::query("INSERT INTO message_outbox (target) VALUES ($1)");',
                    encoding="utf-8",
                )
            self.assertEqual(audit(root), [])

    def test_circuit_authority_fixture_is_allowed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "src/services/message_outbox_circuit_authority_tests.rs"
            path.parent.mkdir(parents=True)
            path.write_text(
                'sqlx::query("INSERT INTO message_outbox (target) VALUES ($1)");',
                encoding="utf-8",
            )
            self.assertEqual(audit(root), [])

    def test_only_outbox_candidates_reach_insert_regex(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "src/services").mkdir(parents=True)
            (root / "src/services/plain.rs").write_text("fn plain() {}\n", encoding="utf-8")
            (root / "src/services/drift.rs").write_text(
                'fn drift() {}\nsqlx::query(\n    "Insert\n    into Message_Outbox (target) VALUES ($1)");\n',
                encoding="utf-8",
            )
            pattern = check_message_outbox_inserts.INSERT
            with mock.patch.object(check_message_outbox_inserts, "INSERT", wraps=pattern) as insert:
                findings = audit(root)
            self.assertEqual(insert.finditer.call_count, 1)
            self.assertEqual(len(findings), 1)
            self.assertTrue(findings[0].startswith("src/services/drift.rs:3: "))

    def test_outbox_prefilter_skips_whole_source_lowercase_copies(self):
        class Source(str):
            lower_calls = 0

            def lower(self):
                Source.lower_calls += 1
                return super().lower()

        read_text = Path.read_text

        def read_source(path, **kwargs):
            return Source(read_text(path, **kwargs))

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            src = root / "src"
            src.mkdir()
            (src / "description.rs").write_text('let label = "outbox 안내";', encoding="utf-8")
            (src / "large.rs").write_text('let s = "한글";\n' * 10000, encoding="utf-8")
            (src / "drift.rs").write_text(
                'sqlx::query(\n    "InSeRt\n    InTo Message_Outbox (target) VALUES ($1)");\n',
                encoding="utf-8",
            )
            pattern = check_message_outbox_inserts.INSERT
            with mock.patch.object(Path, "read_text", read_source), mock.patch.object(
                check_message_outbox_inserts, "INSERT", wraps=pattern
            ) as insert:
                findings = audit(root)
            self.assertEqual(
                findings,
                [
                    "src/drift.rs:2: raw INSERT INTO message_outbox must use "
                    "services::message_outbox validated helpers"
                ],
            )
            self.assertEqual(Source.lower_calls, 0)
            self.assertEqual(insert.finditer.call_count, 1)


if __name__ == "__main__":
    unittest.main()
