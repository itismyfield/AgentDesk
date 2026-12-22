#!/usr/bin/env bash
# Shared agentdesk.yaml settings reach a peer; node-owned settings and secrets stay put.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec python3 - <<'PY'
import os
import stat
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

import yaml

REPO = Path.cwd()
SHARED = ("agents", "session_hosts", "agy_acp", "discord")
LEADER_TOKEN, PEER_TOKEN = "leader-" + "bot-value", "peer-" + "bot-value"
PEER_PASSWORD, LEADER_PASSWORD = "peer-" + "db-value", "leader-" + "db-value"
HIDDEN = (LEADER_TOKEN, PEER_TOKEN, PEER_PASSWORD, LEADER_PASSWORD)

LEADER = """
cluster:
  instance_id: book
database:
  password: {db}
mcp_servers:
  only-book:
    url: "http://127.0.0.1:1/mcp"
discord:
  guild_id: "900"
  secretary_channels: ["101", "102"]
  bots:
    provider:
      token: {token}
      provider: claude
      auth:
        allowed_channel_ids: [101, 102]
agents:
  - id: alpha
    name: Alpha
    name_ko: "yes"
    provider: claude
    channels:
      claude: {{id: "101", model: new-model, workspace: {home}/work/alpha, prompt_file: "~/a.md"}}
      antigravity: {{id: "102"}}
  - id: beta
    name: 베타
session_hosts:
  herdr:
    default_endpoint: book-local
    endpoints:
      book-local: {{execution_node: book, socket_path: {home}/book.sock, herdr_home: {home}/herdr, herdr_session: s}}
      mini-local: {{execution_node: mini, socket_path: /wrong/mini.sock, herdr_home: /wrong, herdr_session: s}}
    channels:
      "101": book-local
agy_acp:
  enabled: true
  thinking_translate_endpoint: "http://127.0.0.1:9/translate"
"""

PEER_NODE_HEAD = """\
# peer notes stay
cluster:
  instance_id: mini   # local name
database:
  password: {db}
  port: 6000

"""
PEER_NODE_TAIL = """\
# peer catalog
mcp_servers:
  only-mini: {url: "http://127.0.0.1:2/mcp"}
server:
  port: 9411
"""
PEER_SHARED = """\
discord:
  guild_id: "900"
  bots:
    provider:
      token: {token}
      provider: claude
agents:
  - id: alpha
    name: Alpha
    channels:
      claude: {{id: "101", model: old-model}}
  - id: retired
    name: Retired
session_hosts:
  herdr:
    default_endpoint: mini-local
    endpoints:
      mini-local: {{execution_node: mini, socket_path: /mini/herdr.sock, herdr_home: /mini, herdr_session: s}}

"""


class ConfigSync(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="agentdesk-config-sync.")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.leader_home, self.peer_home = self.root / "book-home", self.root / "mini-home"
        self.leader_root, self.peer_root = self.root / "leader", self.root / "peer"
        for path in (self.leader_home, self.peer_home, self.leader_root / "config",
                     self.peer_root / "config", self.peer_root / "bin", self.root / "checkout/scripts"):
            path.mkdir(parents=True)
        self.leader = self.leader_root / "config/agentdesk.yaml"
        self.peer = self.peer_root / "config/agentdesk.yaml"
        self.leader.write_text(LEADER.format(home=self.leader_home, token=LEADER_TOKEN, db=LEADER_PASSWORD))
        self.head = PEER_NODE_HEAD.format(db=PEER_PASSWORD)
        self.original = self.head + PEER_SHARED.format(token=PEER_TOKEN) + PEER_NODE_TAIL
        self.peer.write_text(self.original)
        self.peer.chmod(0o600)
        scripts = self.root / "checkout/scripts"
        (scripts / "sync_shared_config.rb").symlink_to(REPO / "scripts/sync_shared_config.rb")
        (scripts / "resolve-config-path.sh").write_text('printf "%s\\n" "$1/config/agentdesk.yaml"\n')
        self.set_validator("exit 0")

    def set_validator(self, body):
        binary = self.peer_root / "bin/agentdesk"
        binary.write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >>{self.root}/validated\n{body}\n')
        binary.chmod(0o755)

    def sync(self, host="book"):
        script = textwrap.dedent(f"""
            set -euo pipefail
            . "{REPO}/scripts/lib/deploy_peers.sh"
            SCRIPT_DIR="{REPO}/scripts" ADK_REL="{self.leader_root}" DEPLOY_SSH_CONNECT_TIMEOUT=1
            hostname() {{ echo {host}; }}
            _release_config_path() {{ echo "$ADK_REL/config/agentdesk.yaml"; }}
            ssh() {{ tee "{self.root}/payload" | env -i HOME="{self.peer_home}" PATH="$PATH" bash -c "${{*: -1}}"; }}
            _sync_shared_config_to_peer mini 'cd "{self.root}/checkout"' "{self.peer_root}" ""
        """)
        result = subprocess.run(["bash", "-c", script], text=True, capture_output=True,
                                env={**os.environ, "HOME": str(self.leader_home), "LC_ALL": "C"})
        result.log = result.stdout + result.stderr
        for value in HIDDEN:
            self.assertNotIn(value, result.log)
        payload = self.root / "payload"
        if payload.exists():
            for value in HIDDEN:
                self.assertNotIn(value, payload.read_text())
        return result

    def backups(self):
        return list(self.peer.parent.glob("agentdesk.yaml.pre-sync-*"))

    def assert_untouched(self):
        self.assertEqual(self.peer.read_text(), self.original)
        self.assertEqual([path.name for path in self.peer.parent.iterdir()], ["agentdesk.yaml"])

    def test_shared_settings_follow_the_leader_and_node_settings_stay(self):
        result = self.sync()
        self.assertEqual(result.returncode, 0, result.log)
        text = self.peer.read_text()
        self.assertTrue(text.startswith(self.head), text)
        self.assertIn("\n\n" + PEER_NODE_TAIL + "agy_acp:\n", text)
        self.assertIn('name_ko: "yes"', text)

        expected = {key: yaml.safe_load(self.leader.read_text())[key] for key in SHARED}
        expected["discord"]["bots"]["provider"]["token"] = PEER_TOKEN
        expected["agents"][0]["channels"]["claude"]["workspace"] = f"{self.peer_home}/work/alpha"
        herdr = expected["session_hosts"]["herdr"]
        herdr["default_endpoint"] = "mini-local"
        herdr["endpoints"]["mini-local"].update(socket_path="/mini/herdr.sock", herdr_home="/mini")
        actual = yaml.safe_load(text)
        self.assertEqual({key: actual[key] for key in SHARED}, expected)

        self.assertIn("shared differences remaining: 0", result.log)
        self.assertIn("agents[alpha].channels.claude.model", result.log)
        self.assertNotIn("new-model", result.log)
        (backup,) = self.backups()
        self.assertEqual(backup.read_text(), self.original)
        self.assertEqual([stat.S_IMODE(path.stat().st_mode) for path in (backup, self.peer)], [0o600] * 2)
        self.assertRegex((self.root / "validated").read_text(), r"^config validate /")

        again = self.sync()
        self.assertEqual(again.returncode, 0, again.log)
        self.assertIn("already in sync", again.log)
        self.assertEqual(self.peer.read_text(), text)
        self.assertEqual(self.backups(), [backup])

        self.leader.write_text(self.leader.read_text().replace("new-model", "newer-model"))
        changed = self.sync()
        self.assertEqual(changed.returncode, 0, changed.log)
        self.assertEqual(self.peer.read_text(), text.replace("new-model", "newer-model"))

    def test_rejected_candidate_leaves_the_peer_file(self):
        self.set_validator('cat "$3"; cat "$3" >&2; exit 1')
        result = self.sync()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("validation", result.log)
        self.assert_untouched()

    def test_unreadable_yaml_fails_without_echoing_it(self):
        self.original = self.original + f"broken: [{PEER_PASSWORD}\n"
        self.peer.write_text(self.original)
        self.assertNotEqual(self.sync().returncode, 0)
        self.assert_untouched()

    def test_leader_without_agents_is_refused(self):
        self.leader.write_text("agents: []\n")
        self.assertNotEqual(self.sync().returncode, 0)
        self.assert_untouched()

    def test_node_setting_that_shares_an_anchor_is_refused(self):
        self.original = self.original.replace("guild_id: \"900\"", 'guild_id: &guild "900"') + "extra: *guild\n"
        self.peer.write_text(self.original)
        self.assertNotEqual(self.sync().returncode, 0)
        self.assert_untouched()

    def test_bot_without_a_peer_secret_is_not_half_added(self):
        extra = f"  bots:\n    extra: {{token: {LEADER_TOKEN}, provider: codex}}\n"
        self.leader.write_text(self.leader.read_text().replace("  bots:\n", extra, 1))
        result = self.sync()
        self.assertEqual(result.returncode, 0, result.log)
        self.assertNotIn("extra", yaml.safe_load(self.peer.read_text())["discord"]["bots"])
        self.assertIn("shared differences remaining: 1", result.log)
        self.assertIn("discord.bots.extra", result.log)

    def test_only_the_builder_host_is_canonical(self):
        (self.leader_root / "config/deploy-builder.txt").write_text("# builder\nbook\n")
        result = self.sync(host="mini")
        self.assertEqual(result.returncode, 0, result.log)
        self.assertIn("skipped", result.log)
        self.assert_untouched()
        self.assertEqual(self.sync().returncode, 0)
        self.assertNotEqual(self.peer.read_text(), self.original)

    def test_peer_leg_syncs_before_the_peer_restarts(self):
        body = (REPO / "scripts/lib/deploy_peers.sh").read_text().split("_deploy_to_one_peer() {", 1)[1]
        self.assertLess(body.index("_sync_shared_config_to_peer "), body.index("PEER_LEG_LAUNCHED=1"))


unittest.main()
PY
