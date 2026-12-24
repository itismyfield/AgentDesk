import re
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from scripts.rust_production import production_lines


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "src/services/discord/outbound/o_writer_io/agy.rs"
OWNER_PATHS = (
    "src/services/discord/queue_io/input_owner",
    "src/services/discord/router/message_handler/provider_dispatch",
    "src/services/turn_orchestrator/queued_head/v2",
)
LEDGER = ROOT / "src/services/tui_input/human_frame/history"
SHARED_LEDGER = re.compile(
    r"\bRegistry\b|\bkeyless\b|\bwith_attempt\s*\(\s*&?\s*history"
    r"|\b(?:history|append)::(?:register|mark|withdraw|receipt|settle|bind_\w*record\w*)\s*\("
)


def production(path):
    return "\n".join(line if live else "" for _, line, live in production_lines(path))


def product_files(base):
    files = [base] if base.is_file() else sorted(base.rglob("*.rs"))
    return [
        path
        for path in files
        if "tests" not in path.parts
        and not path.stem.endswith(("_tests", "_test_support", "_support"))
        and path.stem != "tests"
    ]


def keyed_writer_files(ledger):
    forbidden = re.compile(r"\bfn\s+(?:prepare|project|receipt|with_attempt|transaction(?:_checked)?)\b")
    files = product_files(ledger / "v2.rs") + product_files(ledger / "v2")
    return [path for path in files if forbidden.search(production(path))]


class RecordedSettlementIsolation(unittest.TestCase):
    def test_recorded_release_does_not_notify_the_process_wide_finalizer(self):
        code = "\n".join(line if live else "" for _, line, live in production_lines(SOURCE))
        call = re.search(r"\.\s*note_mailbox_released\s*\(", code)
        if call:
            self.fail(f"{SOURCE.name}:{code.count(chr(10), 0, call.start()) + 1}: recorded release calls the old finalizer")

    def test_owned_input_never_names_the_shared_frame_ledger(self):
        for base in OWNER_PATHS:
            files = product_files(ROOT / base)
            self.assertTrue(files, base)
            for path in files:
                found = SHARED_LEDGER.search(production(path))
                self.assertIsNone(found, f"{path.relative_to(ROOT)} uses the shared frame ledger")

    def test_the_shared_ledger_has_no_keyed_writer(self):
        self.assertEqual(keyed_writer_files(LEDGER), [], "shared ledger writes keyed attempts")

    def test_restored_transaction_checked_is_a_keyed_writer(self):
        with TemporaryDirectory() as directory:
            ledger = Path(directory)
            restored = ledger / "v2.rs"
            restored.write_text(
                """impl Registry {
    #[track_caller]
    fn transaction_checked<T>(
        &self,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(&mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        self.locked(false, check, apply)
    }
}
""",
                encoding="utf-8",
            )
            self.assertEqual(keyed_writer_files(ledger), [restored])

    def test_only_the_direct_injection_ledger_reaches_the_keyless_writer(self):
        callers = {
            path.relative_to(ROOT).as_posix()
            for path in product_files(ROOT / "src")
            if re.search(r"\bkeyless::", path.read_text()) and re.search(r"\bkeyless::", production(path))
        }
        self.assertEqual(callers, {"src/services/tui_input/human_frame/history.rs"})
