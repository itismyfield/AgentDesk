from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_intake_outbox_done_writer_call_sites.py"
SPEC = importlib.util.spec_from_file_location("intake_outbox_done_writer_guard", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)


def write(root: Path, rel: str, body: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")


class DiscriminationTests(unittest.TestCase):
    def fixture(self) -> Path:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(
            root,
            "src/services/cluster/intake_worker.rs",
            "use crate::db::intake_outbox::{mark_done, mark_spawned};\n"
            "pub(crate) async fn run_intake_worker_tick(\n"
            "    pool: &PgPool,\n"
            "    http: &Arc<serenity::http::Http>,\n"
            "    shared: &Arc<SharedData>,\n"
            "    token: &str,\n"
            "    target_instance_id: &str,\n"
            "    provider: &str,\n"
            "    claim_owner: &str,\n"
            "    cancel: &AtomicBool,\n"
            ") -> Result<TickOutcome, sqlx::Error> {\n"
            "    let advanced = mark_done(pool, row.id, claim_owner).await?;\n"
            "    Ok(TickOutcome::Processed)\n"
            "}\n",
        )
        return root

    def run_guard(self, root: Path, expected=None) -> tuple[bool, str]:
        return guard.check(root, expected, pinned_test_only_files=frozenset())

    def test_unlisted_writer_is_fail_closed(self):
        root = self.fixture()
        write(
            root,
            "src/services/cluster/receipt_sink.rs",
            "use crate::db::intake_outbox;\n"
            "fn receipt() { intake_outbox::mark_done(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "mark_done: UNLISTED call site in src/services/cluster/receipt_sink.rs (1x)",
            message,
        )
