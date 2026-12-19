"""Evidence-boundary tests for the historical deploy-log replay."""
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location('smoke_replay', Path(__file__).parents[1]/'smoke_replay.py')
replay = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(replay)
CUTOFF = '20261105T150000Z'


class SmokeReplayTests(unittest.TestCase):
    def parse(self, lines, stamp='20261105T150000Z-10'):
        return replay.parse(f'evidence: post-deploy-smoke-{stamp}.log\n'+lines, 'worker-a', Path('/snapshot.log'), 'snapshot-sha', CUTOFF)

    def test_kst_midnight_boundary_is_inclusive(self):
        summary = 'turn scenarios: E-50=skipped E-51=skipped'
        self.assertEqual(self.parse(summary, '20261105T145959Z-10'), [])
        rows = self.parse(summary)
        self.assertEqual(rows[0]['smoke_started_kst'], '2026-11-06T00:00:00+09:00')

    def test_summary_does_not_duplicate_result(self):
        rows = self.parse('relay E-51 cell=codex-tui result=pass\nturn scenarios: E-50=skipped E-51=pass')
        self.assertEqual(len(rows), 2)
        self.assertEqual(sum(r['result'] == 'PASS' for r in rows), 1)

    def test_duplicate_results_fail_closed(self):
        with self.assertRaisesRegex(ValueError, 'duplicate result'):
            self.parse('relay E-51 cell=codex-tui result=pass\nrelay E-51 cell=codex-tui result=pass')

    def test_ambiguous_and_missing_run_stamps_do_not_count(self):
        self.assertEqual(replay.parse('turn scenarios: E-50=pass E-51=pass', 'worker-a', Path('/a'), 'sha', CUTOFF), [])
        with self.assertRaisesRegex(ValueError, 'ambiguous smoke run'):
            self.parse('evidence: post-deploy-smoke-20261106T010000Z-11.log')

    def test_skip_and_reset_are_zero_scenario_execution(self):
        rows = self.parse('FAIL: relay E-51 cell=codex-tui result=FAIL cell-reset unavailable HTTP 409\nturn scenarios: E-50=skipped E-51=FAIL')
        self.assertFalse(rows[0]['executed'])
        self.assertFalse(rows[1]['executed'])
        self.assertTrue(rows[1]['attempted'])
        self.assertEqual(rows[1]['classification'], '불명')

    def test_skip_reason_redacts_discord_ids(self):
        host = 'E-50'
        private_user = 'Synthetic User'
        bot_dir = 'af' * 8
        path = f'file:///Users/{private_user}/discord_pending_queue/claude/discord_{bot_dir}'
        queue = f'busy: pending_queue:{path}/{{}}.json: nonempty'
        mailbox = 'busy: mailbox codex:{} relay_health.pending_discord_callback_msg_id={}; mailbox claude:{} queue_depth=2'
        queue_channel, mailbox_channel, callback = '111111111111111111', '222222222222222222', '333333333333333333'
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = []
            for index, reason in enumerate((queue.format(queue_channel), mailbox.format(mailbox_channel, callback, queue_channel))):
                source = root/f'deploy-{host}-{index}.log'
                source.write_text(f'evidence: post-deploy-smoke-20261105T15000{index}Z-10.log\n'
                                  f'relay E-50/E-51=skipped: {reason}\n'
                                  'turn scenarios: E-50=skipped E-51=skipped\n')
                files.append(dict(copy=source.name, bytes=source.stat().st_size, sha256=replay.digest(source)))
            passing = root / 'deploy-PASS.log'
            passing.write_text('evidence: post-deploy-smoke-20261105T150002Z-10.log\n'
                               f'relay E-50 cell=demo result=PASS path=/mnt/c/Users/fixture-admission/discord_{bot_dir}\n'
                               'turn scenarios: E-50=PASS E-51=PASS\n')
            passed = dict(copy=passing.name, bytes=passing.stat().st_size, sha256=replay.digest(passing))
            for alias, items in ((host, files[::-1]), ('PASS', [passed])):
                (root/f'inventory.{alias}.json').write_text(json.dumps(dict(snapshot_at='2026-11-06T00:00:00+09:00', files=items)))
            manifest = root / "manifest.json"
            manifest.write_text(json.dumps({
                "cutoff_utc": CUTOFF,
                "hosts": [
                    {"id": host, "inventory": f"inventory.{host}.json"}
                    for host in (host, "PASS")
                ],
            }))
            data = replay.build(root, manifest)
            rows = data['records']

        serialized = json.dumps(data)
        markdown = replay.render(data)
        for raw in (private_user, bot_dir, f'deploy-{host}-'):
            self.assertTrue(raw not in serialized and raw not in markdown, 'unmasked operator data')
        self.assertEqual(data['counts'], {
            'replay-node-1/E-50/SKIPPED': 2, 'replay-node-1/E-51/SKIPPED': 2,
            'replay-node-2/E-50/PASS': 1, 'replay-node-2/E-51/PASS': 1,
        })
        self.assertEqual([row['scenario'] for row in rows], ['E-50', 'E-51'] * 3)
        self.assertEqual([row['result'] for row in rows], ['SKIPPED'] * 4 + ['PASS'] * 2)
        self.assertIn('deploy-replay-node-1-0.log:3', markdown)
        self.assertIn('| replay-node-1 | E-50 | SKIPPED |', markdown)
        self.assertEqual(rows[4]['reported_path'], '$HOME/discord-bot-1')
        windows_home = 'file:///C:' + r'\\Users\\Synthetic Windows User\\runtime'
        self.assertTrue('Synthetic Windows User' not in replay.replay_redactor({host})(windows_home),
                        'unmasked Windows home')

        expected_queue = 'busy: pending_queue:file://$HOME/discord_pending_queue/claude/discord-bot-1/channel-1.json: nonempty'
        expected = [expected_queue, mailbox.format('channel-2', 'message-1', 'channel-1')]
        self.assertEqual([row['skip_reason'] for row in rows[:4]], [expected[0], expected[0], expected[1], expected[1]])
        for row in rows[:4]:
            self.assertEqual(row['result'], 'SKIPPED')
            self.assertIs(row['attempted'], False)
            self.assertIs(row['executed'], False)

    def test_missing_cost_and_actual_host_stay_unknown(self):
        row = self.parse('relay E-51 cell=codex-tui result=pass path=herdr')[1]
        for key in ('native_turns', 'usage', 'elapsed_s', 'actual_runtime_host', 'executed'):
            self.assertIsNone(row[key])
        self.assertEqual(row['reported_path'], 'herdr')

    def test_only_direct_http503_is_external(self):
        rows = self.parse('relay E-50 cell=claude-tui result=FAIL reason=timeout\nrelay E-51 cell=codex-tui result=FAIL fetch_messages HTTP 503')
        self.assertEqual([r['classification'] for r in rows], ['불명', '외부 503'])

    def test_report_identity_and_negative_elapsed_are_rejected(self):
        row = self.parse('relay E-51 cell=codex-tui result=pass')[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            folder = root/'reports/worker-a'
            folder.mkdir(parents=True)
            report = folder/f"post-deploy-smoke-turns-{row['run_id']}--report.codex-tui.json"
            data = dict(schema_version=2, run_id=f"{row['run_id']}-E-51-codex-tui-extra", cell='codex-tui', scenarios=[dict(id='E-51')])
            report.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, 'run/cell identity'):
                replay.augment(row, {report}, root)
            data['schema_version'] = 1
            report.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, 'unsupported report schema'):
                replay.augment(row, {report}, root)
            data['schema_version'] = 2
            data['run_id'] = f"{row['run_id']}-E-51-codex-tui"
            data['scenarios'][0].update(started_at='2026-11-06T12:01:00', completed_at='2026-11-06T12:00:59')
            report.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, 'negative report elapsed'):
                replay.augment(row, {report}, root)

    def test_manifest_hosts_and_reports_are_scoped_to_snapshot(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "snapshot"
            root.mkdir()
            outside = root.parent / "outside.json"
            outside.write_text('{}')
            manifest = root / "manifest.json"
            manifest.write_text(json.dumps({
                "cutoff_utc": CUTOFF,
                "hosts": [{"id": "new-host", "inventory": "../outside.json"}],
            }))
            with self.assertRaisesRegex(ValueError, "outside its root"):
                replay.build(root, manifest)


if __name__ == '__main__':
    unittest.main()
