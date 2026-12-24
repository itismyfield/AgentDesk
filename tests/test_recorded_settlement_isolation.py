import re
import unittest
from pathlib import Path

from scripts.rust_production import production_lines


SOURCE = Path(__file__).resolve().parents[1] / "src/services/discord/outbound/o_writer_io/agy.rs"


class RecordedSettlementIsolation(unittest.TestCase):
    def test_recorded_release_does_not_notify_the_process_wide_finalizer(self):
        code = "\n".join(line if live else "" for _, line, live in production_lines(SOURCE))
        call = re.search(r"\.\s*note_mailbox_released\s*\(", code)
        if call:
            self.fail(f"{SOURCE.name}:{code.count(chr(10), 0, call.start()) + 1}: recorded release calls the old finalizer")
