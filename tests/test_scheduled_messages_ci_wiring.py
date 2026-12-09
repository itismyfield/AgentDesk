"""Contract test for image outbox PostgreSQL CI path coverage."""

from __future__ import annotations

import unittest

if __package__:
    from .test_high_risk_recovery_path_filter import load_filters, select
else:
    from test_high_risk_recovery_path_filter import load_filters, select


class ImageOutboxCiWiringTest(unittest.TestCase):
    def setUp(self) -> None:
        self.filters = load_filters()

    def test_image_outbox_children_trigger_high_risk_lane(self) -> None:
        for path in ("src/services/message_outbox/attachments.rs", "src/server/outbox_worker.rs", "src/server/outbox_worker/claim.rs"):
            with self.subTest(path=path):
                self.assertIn("high_risk_recovery", select(self.filters, [path]))


if __name__ == "__main__":
    unittest.main()
