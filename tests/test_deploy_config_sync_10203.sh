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
    channel:
      id: "101"
      workspace: {home}/work/alpha
      prompt_file: "~/a.md"
      providers:
        claude: {{model: new-model}}
        antigravity: {{}}
  - id: beta
    name: 베타
session_hosts:
  herdr_core:
    default_endpoint: book-local
    endpoints:
      book-local: {{execution_node: book, socket_path: {home}/book.sock}}
      mini-local: {{execution_node: mini, socket_path: /wrong/mini.sock}}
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
    channel:
      id: "101"
      providers:
        claude: {{model: old-model}}
  - id: retired
    name: Retired
session_hosts:
  herdr_core:
    default_endpoint: mini-local
    endpoints:
      mini-local: {{execution_node: mini, socket_path: /mini/hc.sock}}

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
        (scripts / "lib").symlink_to(REPO / "scripts/lib")
        (scripts / "resolve-config-path.sh").write_text('printf "%s\\n" "$1/config/agentdesk.yaml"\n')
        (scripts / "deploy-release.sh").write_text(self.peer_deploy())
        (self.peer_home / ".bash_profile").write_text(f'git() {{ :; }}\nexport AGENTDESK_ROOT_DIR="{self.peer_root}"\n')
        self.write_binary(self.peer_root / "bin/agentdesk", "exit 2")
        self.write_binary(self.root / "built", "exit 0")

    def peer_deploy(self):
        source = (REPO / "scripts/deploy-release.sh").read_text()
        start = 'STAGED_BINARY="$(_staged_deploy_binary_path)"\n'
        staging = start + source.split(start, 1)[1].split("\n_prepare_release_source_provenance\n", 1)[0]
        return f"""
set -euo pipefail
SCRIPT_DIR="$PWD/scripts" REPO="$PWD" ADK_REL="$AGENTDESK_ROOT_DIR"
. "$SCRIPT_DIR/lib/deploy_sign_config.sh"; . "$SCRIPT_DIR/lib/deploy_peers.sh"
_staged_deploy_binary_path() {{ echo "$ADK_REL/bin/staged"; }}
for name in xattr _check_release_signing_identifier sign_binary_with_fallback \\
    _clean_release_build_cache_after_staging _prepare_release_runtime_guide; do
    eval "$name() {{ :; }}"
done
SOURCE_BINARY="{self.root}/built" SOURCE_RECORD="" STAGING_PHASE_STARTED="$SECONDS"
[ -z "${{AGENTDESK_DEPLOY_SHARED_CONFIG:-}}" ] || cp "$AGENTDESK_DEPLOY_SHARED_CONFIG" "{self.root}/payload"
{staging}
echo restart >>"{self.root}/restarted"
"""

    def write_binary(self, path, body):
        path.write_text(f'#!/bin/sh\nprintf "%s %s\\n" "${{0##*/}}" "$*" >>{self.root}/validated\n{body}\n')
        path.chmod(0o755)

    def sync(self, host="book", prelude=""):
        script = textwrap.dedent(f"""
            set -euo pipefail
            . "{REPO}/scripts/lib/deploy_sign_config.sh"; . "{REPO}/scripts/lib/deploy_peers.sh"
            SCRIPT_DIR="{REPO}/scripts" REPO="{REPO}" ADK_REL="{self.leader_root}" DEPLOY_SSH_CONNECT_TIMEOUT=1
            export AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=1 AGENTDESK_PEER_REPO_DIR="{self.root}/checkout"
            hostname() {{ echo {host}; }}
            git() {{ echo 0123456789; }}
            _release_config_path() {{ echo "$ADK_REL/config/agentdesk.yaml"; }}
            _prepare_peer_binary() {{ PEER_BINARY_ENV="" PEER_BINARY_FAILURE=fixture; return 1; }}
            _wait_for_peer_deploy_verdict() {{ :; }}
            ssh() {{ env -i HOME="{self.peer_home}" PATH="$PATH" LC_ALL=C bash -c "${{*: -1}}"; }}
            {prelude}
            _deploy_to_one_peer mini
        """)
        (self.root / "restarted").unlink(missing_ok=True)
        result = subprocess.run(["bash", "-c", script], text=True, capture_output=True, stdin=subprocess.DEVNULL,
                                env={**os.environ, "HOME": str(self.leader_home), "LC_ALL": "C"})
        result.log = result.stdout + result.stderr
        for value in HIDDEN:
            self.assertNotIn(value, result.log)
        payload = self.root / "payload"
        if payload.exists():
            for value in HIDDEN:
                self.assertNotIn(value, payload.read_text())
        self.assertEqual((self.root / "restarted").exists(), result.returncode == 0, result.log)
        return result

    def leader_config(self, change):
        config = yaml.safe_load(self.leader.read_text())
        change(config)
        self.leader.write_text(yaml.safe_dump(config, allow_unicode=True, sort_keys=False))

    def synced(self):
        result = self.sync()
        self.assertEqual(result.returncode, 0, result.log)
        return yaml.safe_load(self.peer.read_text()), result.log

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
        expected["agents"][0]["channel"]["workspace"] = f"{self.peer_home}/work/alpha"
        herdr_core = expected["session_hosts"]["herdr_core"]
        herdr_core["default_endpoint"] = "mini-local"
        herdr_core["endpoints"]["mini-local"].update(socket_path="/mini/hc.sock")
        actual = yaml.safe_load(text)
        self.assertEqual({key: actual[key] for key in SHARED}, expected)

        self.assertIn("shared differences remaining: 0", result.log)
        self.assertIn("agents[alpha].channel.providers.claude.model", result.log)
        self.assertNotIn("new-model", result.log)
        (backup,) = self.backups()
        self.assertEqual(backup.read_text(), self.original)
        self.assertEqual([stat.S_IMODE(path.stat().st_mode) for path in (backup, self.peer)], [0o600] * 2)
        self.assertRegex((self.root / "validated").read_text(), r"\Astaged config validate /")
        self.assertEqual(list((self.peer_root / "runtime").iterdir()), [])

        self.assertIn("already in sync", self.synced()[1])
        self.assertEqual(self.peer.read_text(), text)
        self.assertEqual(self.backups(), [backup])

        self.leader.write_text(self.leader.read_text().replace("new-model", "newer-model"))
        self.synced()
        self.assertEqual(self.peer.read_text(), text.replace("new-model", "newer-model"))

    def test_peer_paths_are_read_while_the_shell_writes_line_by_line(self):
        result = self.sync(prelude=r"""printf() {
            case "$#:$1:${2:-}" in
                2:%s:*$'\n'*) builtin printf '%s\n' "${2%%$'\n'*}"; sleep 0.2; builtin printf '%s' "${2#*$'\n'}" ;;
                *) builtin printf "$@" ;;
            esac
        }""")
        self.assertEqual(result.returncode, 0, result.log)

    def test_rejected_candidate_leaves_the_peer_file(self):
        self.write_binary(self.root / "built", 'cat "$3"; cat "$3" >&2; exit 1')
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
        config, log = self.synced()
        self.assertNotIn("extra", config["discord"]["bots"])
        self.assertIn("shared differences remaining: 1", log)
        self.assertIn("discord.bots.extra", log)

    def test_only_the_builder_host_is_canonical(self):
        (self.leader_root / "config/deploy-builder.txt").write_text("# builder\nbook\n")
        result = self.sync(host="mini")
        self.assertEqual(result.returncode, 0, result.log)
        self.assertIn("skipped", result.log)
        self.assert_untouched()
        self.assertEqual(self.sync().returncode, 0)
        self.assertNotEqual(self.peer.read_text(), self.original)

    def test_peer_keeps_its_own_herdr_core_when_the_leader_has_none(self):
        own = yaml.safe_load(self.original)["session_hosts"]["herdr_core"]
        for core in ("herdr_core", "next_core"):
            local = self.original.replace("  herdr_core:", f"  {core}:")
            for value in ({}, None, {core: {}}, {core: {"endpoints": {}}}, "absent"):
                with self.subTest(core=core, value=value):
                    self.peer.write_text(local)
                    self.leader_config(lambda config: config.pop("session_hosts", None) if value == "absent"
                                       else config.update(session_hosts=value))
                    config, log = self.synced()
                    self.assertEqual(config["session_hosts"], {core: own})
                    self.assertIn("shared differences remaining: 0", log)
                    self.assertIn(f"session_hosts.{core}.endpoints.mini-local", log)
                    self.assertIn("already in sync", self.synced()[1])
            canonical = {core: {"default_endpoint": "mini-local", "endpoints": {
                "mini-local": {"execution_node": "other", "socket_path": "/canonical/core.sock"}}}}
            for nonlocal_peer in (local.replace("execution_node: mini", "execution_node: other"),
                                  local.replace("instance_id: mini", 'instance_id: ""')):
                with self.subTest(core=core, nonlocal_owner=True):
                    self.peer.write_text(nonlocal_peer)
                    self.leader_config(lambda config: config.update(session_hosts=canonical))
                    self.assertEqual(self.synced()[0]["session_hosts"], canonical)

    def test_peer_without_bots_takes_the_rest_of_discord(self):
        bots = self.original[self.original.index("  bots:\n"):self.original.index("agents:\n")]
        discord = self.original[self.original.index("discord:\n"):self.original.index("agents:\n")]
        self.leader_config(lambda config: config["discord"]["bots"].update(plain={"provider": "codex"}))
        for old, new in ((bots, "  bots:\n"), (bots, ""), (discord, "discord:\n"), (discord, "")):
            with self.subTest(new=new):
                self.peer.write_text(self.original.replace(old, new))
                config, log = self.synced()
                self.assertEqual(config["discord"], {"guild_id": "900", "secretary_channels": ["101", "102"],
                                                     "bots": {"plain": {"provider": "codex"}}})
                self.assertIn("shared differences remaining: 1", log)
                self.assertIn("discord.bots.provider", log)

    def test_peer_only_bot_with_a_secret_stays_whole(self):
        own = yaml.safe_load(self.original)["discord"]["bots"]
        self.leader_config(lambda config: config.pop("discord"))
        self.assertEqual(self.synced()[0]["discord"], {"bots": own})


unittest.main()
PY
