"""Admission behavior for non-live isolated instance declarations."""

import copy
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import unittest
import uuid
from unittest import mock

from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import (
    API_PORTS, PG_PORTS, allocate_port, child_environment, prepare, read_json, validate,
)
from scripts.dev_instance.profile import TEST_ANTIGRAVITY_APP_ID, Unevaluable, require_preconditions, validate_profile


REPOSITORY = Path(__file__).resolve().parents[1]
SENTINEL = "FAKE_SENTINEL_NEVER_FORWARD_DISCORD_TOKEN"


def profile():
    return {
        "schema_version": 1, "name": "tui-live",
        "bots": {"claude": "900001", "codex": "900002", "driver": "900003"},
        "channels": ["900004", "900005"],
        "features": {
            "env": {
                "ADK_BUSY_INJECT": "all",
                "ADK_BUSY_INJECT_DISCORD_CHANNELS": ["900004", "900005"],
                "ADK_QUEUED_HEAD_INJECT": "1", "ADK_TURN_PRESENCE_TAIL": "1",
                "ADK_INTAKE_ROUTING_MODE": "enforce", "ADK_IMSG_OBLIGATIONS": "0",
            },
            "tui_writer": True, "tui_turn": True,
            "capacity_aware": True, "preferred_node": "local",
        },
    }


def agy_profile():
    value = profile()
    value.update(name="agy-headless", bots={"antigravity": TEST_ANTIGRAVITY_APP_ID, "driver": "900003"}, channels=["900004"])
    value["features"]["env"]["ADK_BUSY_INJECT_DISCORD_CHANNELS"] = ["900004"]
    return value


def agy_login(home):
    cli, login = home / "agy-bin/agy", home / ".adk/dev/agy-login"
    cli.parent.mkdir(exist_ok=True)
    cli.write_text("#!/bin/sh\n")
    cli.chmod(0o700)
    login.mkdir(mode=0o700, exist_ok=True)
    return {"mode": "dedicated_home", "login_home": str(login), "cli": str(cli)}


def short_temporary_directory(prefix="d-"):
    return tempfile.TemporaryDirectory(prefix=prefix, dir="/private/tmp" if sys.platform == "darwin" else "/tmp")


def org_yaml_documents(org):
    import yaml
    text = yaml.safe_dump(org, sort_keys=False)
    parts = text.split('peer_agents: false', 2)
    assert len(parts) == 3
    return {
        'writer_mapping': text,
        'root_duplicate': 'version: 999\n'+text,
        'nested_duplicate': text.replace('    peer_agents: false', '    peer_agents: true\n    peer_agents: false', 1),
        'legacy_boolean': text.replace('peer_agents: false', 'peer_agents: off', 1),
        'explicit_legacy_boolean': text.replace('peer_agents: false', 'peer_agents: !!bool off', 1),
        'anchor': text.replace('version: 1', 'version: &version 1', 1),
        'alias': parts[0]+'peer_agents: &peers false'+parts[1]+'peer_agents: *peers'+parts[2],
        'merge': '<<: {}\n'+text,
    }


class InstanceDeclarationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = short_temporary_directory()
        self.addCleanup(self.temporary.cleanup)
        self.home = Path(self.temporary.name).resolve()
        self.base = self.home / ".adk/dev/instances"
        self.base.mkdir(parents=True, mode=0o700)
        self.base.chmod(0o700)
        self.worktree = self.home / "worktree"
        self.worktree.mkdir()
        self.git("init", "-q")
        (self.worktree / "fixture").write_text("committed fixture\n")
        self.git("add", "fixture")
        self.git("commit", "-qm", "fixture")
        self.instance_id = str(uuid.uuid4())

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-C", str(self.worktree), "-c", "user.name=Test Fixture",
             "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", *args],
            env={"PATH": "/usr/bin:/bin", "HOME": str(self.home), "LC_ALL": "C"},
            stderr=subprocess.DEVNULL, text=True).strip()

    def prepare(self, selected=None, ambient=None, **ports):
        return prepare(self.base, self.instance_id, self.worktree,
                       selected if selected is not None else profile(),
                       ambient if ambient is not None else {}, **ports)

    def test_only_recorded_acp_declares_an_isolated_standby(self):
        selected = agy_profile()
        selected["name"] = "agy-acp"
        selected["features"]["preferred_node"] = "test-home"
        declaration = self.prepare(selected, agy_login=agy_login(self.home))
        root = Path(declaration["root"])
        home = read_json(Path(declaration["config_path"]))
        standby = read_json(root / "config/standby.yaml")
        self.assertEqual(standby["cluster"]["instance_id"], self.instance_id + "-standby")
        self.assertEqual(standby["cluster"]["gateway_preferred_instance_id"], self.instance_id)
        self.assertEqual(standby["agents"][0]["o_home"], self.instance_id)
        self.assertEqual(standby["database"], home["database"])
        self.assertEqual(standby["session_hosts"], home["session_hosts"])
        self.assertEqual(standby["cluster"]["nodes"], {})
        self.assertEqual(validate(self.base, self.instance_id, {}), declaration)
        standby["cluster"]["instance_id"] = "foreign"
        (root / "config/standby.yaml").write_text(json.dumps(standby))
        with self.assertRaises(InstanceError):
            validate(self.base, self.instance_id, {})
        for name, capacity, preferred in (("tui-live", True, "test-home"), ("agy-headless", True, "test-home"),
                                          ("agy-acp", False, "test-home"), ("agy-acp", True, "arbitrary")):
            value = profile() if name == "tui-live" else agy_profile()
            value["name"] = name
            value["features"].update(capacity_aware=capacity, preferred_node=preferred)
            with self.subTest(name=name, capacity=capacity, preferred=preferred), self.assertRaises(InstanceError):
                validate_profile(value)

    def test_routines_are_optional_and_confined_to_the_instance(self):
        from scripts.dev_instance.config import build_config

        selected = profile()
        root = self.base / self.instance_id
        settings = lambda: build_config(root, selected, 18080, 25432, self.instance_id)["routines"]
        default = settings()
        self.assertFalse(default["enabled"])
        self.assertNotIn("headless_fresh_agents", default)
        selected["features"]["routines"] = "true"
        with self.assertRaises(InstanceError):
            validate_profile(selected)
        selected["features"]["routines"] = True
        validate_profile(selected)
        self.assertEqual(settings(), {**default, "enabled": True})
        self.assertEqual(settings()["dir"], str(root / "routines"))

    def test_herdr_claude_binds_both_tui_channels(self):
        from scripts.dev_instance.config import build_config

        selected = profile()
        root = self.base / self.instance_id
        config = lambda: build_config(root, selected, 18080, 25432, self.instance_id)
        self.assertEqual(config()["session_hosts"]["herdr"]["channels"], {})
        self.assertNotIn("runtime", config())
        selected["features"]["herdr_claude"] = True
        validate_profile(selected)
        declared = config()
        self.assertEqual(declared["session_hosts"]["herdr"]["channels"],
                         dict.fromkeys(selected["channels"], "test-" + self.instance_id))
        self.assertEqual(declared["runtime"], {
            "herdr_turn_enabled": True,
            "herdr_codex_turn_enabled": True,
            "herdr_cancel_enabled": True,
            "herdr_terminate_enabled": True,
        })
        for wrong in ("true", [selected["channels"][0]]):
            with self.subTest(wrong=wrong), self.assertRaises(InstanceError):
                validate_profile({**selected, "features": {**selected["features"], "herdr_claude": wrong}})
        with self.assertRaises(InstanceError):
            validate_profile({**selected, "features": {**selected["features"], "tui_writer": False}})
        other = agy_profile()
        other["features"]["herdr_claude"] = True
        with self.assertRaises(InstanceError):
            validate_profile(other)

    def test_herdr_codex_binds_only_enabled_tui_channels(self):
        from scripts.dev_instance.config import build_config

        selected = profile()
        for claude in (False, True):
            with self.subTest(claude=claude):
                selected["features"].update(herdr_codex=True, herdr_claude=claude)
                validate_profile(selected)
                config = build_config(self.base / self.instance_id, selected, 18080, 25432, self.instance_id)
                expected = selected["channels"] if claude else [selected["channels"][1]]
                self.assertEqual(config["session_hosts"]["herdr"]["channels"],
                                 dict.fromkeys(expected, "test-" + self.instance_id))
                runtime = {
                    "herdr_codex_turn_enabled": True,
                    "herdr_cancel_enabled": True,
                    "herdr_terminate_enabled": True,
                }
                if claude:
                    runtime["herdr_turn_enabled"] = True
                self.assertEqual(config["runtime"], runtime)

    def test_herdr_codex_requires_boolean_and_live_tui_writer_and_turn(self):
        for overrides in ({"herdr_codex": 1}, {"tui_writer": False}, {"tui_turn": False}):
            with self.subTest(overrides=overrides), self.assertRaises(InstanceError):
                selected = profile()
                selected["features"]["herdr_codex"] = True
                selected["features"].update(overrides)
                validate_profile(selected)
        other = agy_profile()
        other["features"]["herdr_codex"] = True
        with self.assertRaises(InstanceError):
            validate_profile(other)

    def test_prepare_places_worktree_pipeline_policy_and_requires_it(self):
        fixture = InstanceDeclarationTests()
        self.addCleanup(fixture.doCleanups)
        with mock.patch.object(subprocess, "check_output", wraps=subprocess.check_output) as output:
            fixture.setUp()
        commands = [call.args[0] for call in output.call_args_list if call.args[0][0] == "git"]
        self.assertEqual(len(commands), 3)
        self.assertFalse(any("config" in command for command in commands))
        self.assertEqual(fixture.git("log", "-1", "--format=%an <%ae>"), "Test Fixture <test@example.invalid>")
        self.prepare()

    def test_agy_profile_declares_one_default_runtime_agent_run_from_its_login_home(self):
        login = agy_login(self.home)
        manifest = self.prepare(agy_profile(), agy_login=login)
        root = self.base / self.instance_id
        config, org = read_json(root / "config/agentdesk.yaml"), read_json(root / "config/org.yaml")
        channel = config["agents"][0]["channels"]["antigravity"]
        self.assertEqual((list(config["discord"]["bots"]), channel.get("runtime"), channel["model"]),
                         (["antigravity"], None, "gemini-4-hydrogen-low"))
        self.assertNotIn("runtime", config["providers"]["antigravity"])
        self.assertEqual(org["provider_auth_profiles"],
                         {"test-antigravity": {"provider": "antigravity", "home": login["login_home"], "env": {}}})
        environment = child_environment(manifest, {})
        self.assertEqual((environment["AGENTDESK_AGY_PATH"], environment["HOME"]), (login["cli"], str(root / "home")))
        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)

    def test_validate_accepts_yaml_config_after_clear(self):
        import yaml
        manifest = self.prepare()
        path = self.base / self.instance_id / "config/agentdesk.yaml"
        config = read_json(path)
        config["discord"]["bots"]["claude"]["auth"] = yaml.safe_load("""
allowed_channel_ids: [900004, 900005]
require_mention_channel_ids: []
allowed_user_ids: []
allowed_tools: [Bash, Read, Edit, Write, Glob, Grep, Task, TaskOutput, TaskStop, WebFetch, WebSearch,
  NotebookEdit, Skill, TaskCreate, TaskGet, TaskUpdate, TaskList, Monitor, BashOutput, KillBash,
  SlashCommand, AskUserQuestion, EnterPlanMode, ExitPlanMode]
allow_all_users: false
allowed_bot_ids: [900003]
""")
        path.write_text(yaml.safe_dump(config))
        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)
        config["database"]["port"] = 5432
        path.write_text(yaml.safe_dump(config))
        with self.assertRaisesRegex(InstanceError, "explicit config differs"):
            validate(self.base, self.instance_id, {})

    def test_live_channels_pin_cheap_models_and_older_roots_still_tear_down(self):
        manifest = self.prepare()
        root = self.base / self.instance_id
        path = root / "config/agentdesk.yaml"
        declared = read_json(path)
        self.assertEqual({agent["provider"]: {key: channel.get(key) for key in ("model", "reasoning_effort")}
                          for agent in declared["agents"] for channel in agent["channels"].values()},
                         {"claude": {"model": "haiku", "reasoning_effort": "low"},
                          "codex": {"model": "gpt-6-luna", "reasoning_effort": "low"}})
        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)
        legacy = copy.deepcopy(declared)
        for agent in legacy["agents"]:
            for channel in agent["channels"].values():
                channel.pop("model", None)
                channel.pop("reasoning_effort", None)
        path.write_text(json.dumps(legacy))
        with self.assertRaisesRegex(InstanceError, "explicit config differs"):
            validate(self.base, self.instance_id, {})
        result = self.cli("down", "--instance", self.instance_id)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(root.exists())

    def test_agy_acp_dry_run_declares_a_separate_relay_instance(self):
        login = agy_login(self.home)
        headless = agy_profile()
        headless["features"].update(tui_writer=False, tui_turn=False)
        legacy = self.prepare(headless, agy_login=login)
        selected = copy.deepcopy(headless)
        channel = "900006"
        selected.update(name="agy-acp", channels=[channel], human_user="900042")
        selected["features"]["tui_writer"] = True
        selected["features"]["env"]["ADK_BUSY_INJECT_DISCORD_CHANNELS"] = [channel]
        api_port = allocate_port(None, [port for port in API_PORTS if port != legacy["api"]["port"]])
        pg_port = allocate_port(None, [port for port in PG_PORTS if port != legacy["postgres"]["port"]])
        acp = prepare(self.base, str(uuid.uuid4()), self.worktree, selected, {}, api_port, pg_port, agy_login=login)

        for key in ("instance_id", "root", "config_path"):
            self.assertNotEqual(legacy[key], acp[key], key)
        for key in ("port", "database", "role", "data_dir", "socket_dir"):
            self.assertNotEqual(legacy["postgres"][key], acp["postgres"][key], key)
        self.assertNotEqual(legacy["api"]["port"], acp["api"]["port"])
        spool_paths = []
        for manifest, declared, enabled in ((legacy, headless["channels"][0], False), (acp, channel, True)):
            instance = manifest["instance_id"]
            validated = self.cli("validate", "--instance", instance)
            self.assertEqual((validated.returncode, json.loads(validated.stdout)),
                             (0, {"status": "DECLARATION_VALID", "live_ready": False, "instance_id": instance}))
            root = Path(manifest["root"])
            config = read_json(root / "config/agentdesk.yaml")
            org = read_json(root / "config/org.yaml")
            self.assertEqual(manifest["profile"]["channels"], [declared])
            runtime_root = Path(child_environment(manifest, {})["AGENTDESK_ROOT_DIR"])
            self.assertEqual(runtime_root, root)
            spool_paths.append(runtime_root / "o_store" / declared / "agy/v1")
            agent, = config["agents"]
            self.assertEqual(list(config["discord"]["bots"]), ["antigravity"])
            self.assertEqual(agent["channels"]["antigravity"]["id"], declared)
            self.assertEqual(list(org["channels"]["by_id"]), [declared])
            self.assertEqual(config["discord"]["bots"]["antigravity"]["auth"]["allowed_channel_ids"], [int(declared)])
            # Only the ACP cell's declared human may deliver HTTP inputs (otherwise 403 author_not_allowed).
            self.assertEqual(config["discord"]["bots"]["antigravity"]["auth"]["allowed_user_ids"], [900042] if enabled else [])
            self.assertEqual(config["discord"].get("owner_id"), 900042 if enabled else None)
            self.assertEqual(config.get("agy_acp", {}).get("enabled", False), enabled)
            expected_host = {declared: manifest["hosts"]["herdr"]["endpoint_key"]} if enabled else {}
            self.assertEqual(config["session_hosts"]["herdr"]["channels"], expected_host)
            self.assertEqual(config["tui_o"]["writer"]["channels"], [int(declared)] if enabled else [])
            self.assertFalse(config["tui_o"]["writer"]["all_tui"])
            self.assertEqual((config["server"]["host"], config["server"]["port"]),
                             ("127.0.0.1", manifest["api"]["port"]))
            self.assertEqual((config["database"]["host"], config["database"]["port"]),
                             ("127.0.0.1", manifest["postgres"]["port"]))
            self.assertFalse(manifest["postgres"]["cluster_started"])
        self.assertNotEqual(*spool_paths)
        for refused in ({**headless, "human_user": "900042"}, {**selected, "human_user": channel}):
            with self.assertRaises(InstanceError):
                validate_profile(refused)

    def test_down_removes_an_agy_acp_root_written_before_its_owner_declaration(self):
        selected = agy_profile()
        selected.update(name="agy-acp", human_user="900042")
        selected["features"].update(tui_writer=True, tui_turn=False)
        self.prepare(selected, agy_login=agy_login(self.home))
        root = self.base / self.instance_id
        path = root / "config/agentdesk.yaml"
        declared = read_json(path)
        legacy = copy.deepcopy(declared)
        del legacy["discord"]["owner_id"]
        legacy["session_hosts"]["herdr"]["channels"] = {}
        tampered = copy.deepcopy(legacy)
        tampered["discord"]["bots"]["antigravity"]["auth"]["allowed_user_ids"] = [900042, 900099]
        path.write_text(json.dumps(tampered))
        with self.assertRaisesRegex(InstanceError, "explicit config differs"):
            validate(self.base, self.instance_id, {})
        path.write_text(json.dumps(legacy))
        with self.assertRaisesRegex(InstanceError, "explicit config differs"):
            validate(self.base, self.instance_id, {})  # startup stays strict
        result = self.cli("down", "--instance", self.instance_id)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(root.exists())

    def test_down_removes_legacy_agy_model_roots_and_rejects_tampered_model(self):
        acp = agy_profile()
        acp.update(name="agy-acp", human_user="900042")
        acp["features"].update(tui_writer=True, tui_turn=False)
        for idx, (selected, drop_owner) in enumerate([(agy_profile(), False), (acp, False), (acp, True)]):
            with self.subTest(profile=selected["name"], drop_owner=drop_owner):
                self.instance_id = f"00000000-0000-4000-8000-00000000000{idx + 1}"
                self.prepare(selected, agy_login=agy_login(self.home))
                root = self.base / self.instance_id
                path = root / "config/agentdesk.yaml"
                legacy = read_json(path)
                for channel in legacy["agents"][0]["channels"].values():
                    channel["model"] = "gemini-3.8-flash-low"
                if drop_owner:
                    del legacy["discord"]["owner_id"]
                tampered = copy.deepcopy(legacy)
                for channel in tampered["agents"][0]["channels"].values():
                    channel["model"] = "gemini-9-unknown"
                path.write_text(json.dumps(tampered))
                with self.assertRaisesRegex(InstanceError, "explicit config differs"):
                    validate(self.base, self.instance_id, {})
                path.write_text(json.dumps(legacy))
                with self.assertRaisesRegex(InstanceError, "explicit config differs"):
                    validate(self.base, self.instance_id, {})
                result = self.cli("down", "--instance", self.instance_id)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertFalse(root.exists())

    def test_agy_declaration_refuses_foreign_app_or_login_and_an_mcp_login_home(self):
        from scripts.dev_instance.config import BlockedAgyLogin
        login = agy_login(self.home)
        foreign = agy_profile()
        foreign["bots"]["antigravity"] = "900009"
        for selected, binding in [(foreign, login), (agy_profile(), None), (profile(), login),
                                  (agy_profile(), {**login, "login_home": str(self.home)})]:
            with self.subTest(name=selected["name"], binding=binding):
                with self.assertRaises(InstanceError):
                    self.prepare(selected, agy_login=binding)
                self.assertFalse((self.base / self.instance_id).exists())
        manifest = self.prepare(agy_profile(), agy_login=login)
        (Path(login["login_home"]) / ".gemini/config").mkdir(parents=True)
        (Path(login["login_home"]) / ".gemini/config/mcp_config.json").write_text("")  # agy's own first-run file
        child_environment(manifest, {})
        (Path(login["login_home"]) / ".gemini/config/mcp_config.json").write_text('{"mcpServers":{"memento":{}}}')
        with self.assertRaises(BlockedAgyLogin):
            child_environment(manifest, {})
        result = self.cli("validate", "--instance", self.instance_id)
        self.assertEqual((result.returncode, json.loads(result.stdout)["status"]), (4, "BLOCKED"))

    def cli(self, *args):
        return subprocess.run(
            [sys.executable, "-E", "-s", "-m", "scripts.dev_instance", *map(str, args)],
            cwd=REPOSITORY, env={"PATH": "/usr/bin:/bin", "HOME": str(self.home)},
            text=True, capture_output=True, check=False)

    def codex_prepare_args(self):
        slot = self.home / ".adk/dev/codex-login/slot-1"
        slot.mkdir(mode=0o700, parents=True)
        auth = slot / "auth.json"
        auth.write_bytes(b"synthetic test login")
        auth.chmod(0o600)
        selected = self.home / "profile.json"
        selected.write_text(json.dumps(profile()))
        default = self.home / ".local/bin/codex"
        default.parent.mkdir(parents=True)
        default.write_bytes(bytes.fromhex("7f454c46"))
        default.chmod(0o700)
        return ("prepare", self.worktree, "--profile", selected, "--instance", self.instance_id,
                "--codex-login", "--codex-slot", "1", "--codex-cli")

    def test_prepare_selects_explicit_codex_cli(self):
        cli = self.home / ".adk/dev/codex-0.179.0/bin/codex"
        cli.parent.mkdir(parents=True)
        cli.write_bytes(bytes.fromhex("7f454c46"))
        cli.chmod(0o700)
        result = self.cli(*self.codex_prepare_args(), cli)
        self.assertEqual(result.returncode, 0, result.stdout)
        manifest = validate(self.base, self.instance_id, {})
        self.assertEqual(manifest["codex_login"]["cli"], str(cli))
        self.assertEqual(child_environment(manifest, {})["AGENTDESK_CODEX_PATH"], str(cli))

    def test_prepare_rejects_invalid_codex_cli(self):
        args = self.codex_prepare_args()
        cli = self.home / "codex"
        cli.write_bytes(bytes.fromhex("7f454c46"))
        cli.chmod(0o600)
        for path in (self.home / "codex-missing", cli, "codex"):
            with self.subTest(path=path):
                result = self.cli(*args, path)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(json.loads(result.stdout)["reason"], "Codex native executable is unavailable")
                self.assertFalse((self.base / self.instance_id).exists())

    def witness(self, manifest):
        return {
            "instance_id": manifest["instance_id"], "head": manifest["head"],
            "applied_env": copy.deepcopy(manifest["applied_env"]),
            "features": copy.deepcopy(manifest["profile"]["features"]),
            "host": "local", "execution_node": manifest["execution_node_id"],
        }

    def test_short_fixture_uses_platform_socket_directory(self):
        from unittest.mock import patch
        marker = object()
        for platform, expected in [('darwin', '/private/tmp'), ('linux', '/tmp')]:
            with patch.object(sys, 'platform', platform), patch.object(tempfile, 'TemporaryDirectory', return_value=marker) as make:
                self.assertIs(short_temporary_directory(), marker)
                make.assert_called_once_with(prefix='d-', dir=expected)

    def test_yaml_org_with_same_mapping_validates_and_down_removes_root(self):
        import yaml
        manifest=self.prepare()
        root=self.base/self.instance_id
        path=root/'config/org.yaml'
        org=json.loads(path.read_text())
        path.write_text(yaml.safe_dump(org,sort_keys=False))
        try:actual=validate(self.base,self.instance_id,{})
        except InstanceError as error:self.fail('equivalent YAML org rejected: '+str(error))
        self.assertEqual(actual,manifest)
        self.assertEqual(self.cli('validate','--instance',self.instance_id).returncode,0)
        result=self.cli('down','--instance',self.instance_id)
        self.assertEqual(result.returncode,0,result.stdout+result.stderr)
        self.assertFalse(root.exists())

    def test_org_yaml_rejects_duplicate_keys_legacy_booleans_and_references(self):
        self.prepare()
        root = self.base/self.instance_id
        path = root/'config/org.yaml'
        documents = org_yaml_documents(json.loads(path.read_text()))
        for name, text in documents.items():
            if name == 'writer_mapping':continue
            with self.subTest(name=name):
                path.write_text(text)
                self.assertEqual(self.cli('validate','--instance',self.instance_id).returncode, 2)
        result = self.cli('down', '--instance', self.instance_id)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(root.exists())

    def test_org_yaml_accepts_native_boolean_spellings(self):
        self.prepare()
        root = self.base/self.instance_id
        path = root/'config/org.yaml'
        text = org_yaml_documents(json.loads(path.read_text()))['writer_mapping']
        for spelling in ['false', 'False', 'FALSE']:
            path.write_text(text.replace('peer_agents: false', 'peer_agents: '+spelling))
            self.assertEqual(self.cli('validate','--instance',self.instance_id).returncode, 0)

    def test_yaml_org_changed_keys_values_and_types_are_rejected(self):
        import yaml
        self.prepare()
        root=self.base/self.instance_id
        path=root/'config/org.yaml'
        original=json.loads(path.read_text())
        for mutate in [lambda org:org.update(extra='different'),
                       lambda org:org['agents']['codex'].update(auth_profile='default'),
                       lambda org:org.update(version='1')]:
            org=copy.deepcopy(original);mutate(org)
            path.write_text(yaml.safe_dump(org))
            with self.assertRaises(InstanceError):validate(self.base,self.instance_id,{})
        result = self.cli('down', '--instance', self.instance_id)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(root.exists())

    def test_other_declaration_files_still_require_json(self):
        import yaml
        self.prepare()
        root=self.base/self.instance_id
        for name in ['manifest.json','receipt.json']:
            path=root/name;before=path.read_text();value=json.loads(before)
            try:
                path.write_text(yaml.safe_dump(value))
                with self.subTest(name=name),self.assertRaises(InstanceError):validate(self.base,self.instance_id,{})
            finally:path.write_text(before)

    def test_declaration_records_private_local_targets_and_explicit_features(self):
        manifest = self.prepare()
        root = self.base / self.instance_id
        config = read_json(root / "config/agentdesk.yaml")
        receipt = read_json(root / "receipt.json")
        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)
        self.assertFalse(manifest["live_ready"])
        self.assertEqual(manifest["status"], "DECLARED")
        self.assertEqual(manifest["root"], str(root))
        self.assertEqual(manifest["head"], self.git("rev-parse", "HEAD"))
        self.assertEqual(config["server"], {
            "host": "127.0.0.1", "port": manifest["api"]["port"],
            "allow_insecure_nonloopback_bind": False,
        })
        self.assertEqual(manifest["api"]["self_url"], f'http://127.0.0.1:{config["server"]["port"]}')
        pg = manifest["postgres"]
        self.assertEqual(pg["host"], "127.0.0.1")
        self.assertIn(pg["port"], range(25432, 25448))
        self.assertEqual(pg["data_dir"], str(root / "postgres/data"))
        self.assertEqual(pg["socket_dir"], str(root / "postgres/socket"))
        self.assertEqual(pg["role"], "adktest_" + self.instance_id.replace("-", ""))
        self.assertEqual(pg["database"], pg["role"])
        self.assertFalse(pg["cluster_started"])
        self.assertTrue(config["database"]["enabled"])
        self.assertEqual(config["database"]["user"], pg["role"])
        self.assertEqual(config["database"]["port"], pg["port"])
        self.assertEqual(config["tui_o"]["writer"]["channels"], [900004, 900005])
        self.assertEqual(config["tui_o"]["turn"]["channels"], [900004, 900005])
        self.assertFalse(config["tui_o"]["writer"]["all_tui"])
        self.assertFalse(config["tui_o"]["turn"]["all_owned"])
        self.assertTrue(config["cluster"]["intake_routing"]["capacity_aware"])
        self.assertTrue(manifest["preferred_node_seed_required"])
        self.assertEqual({name: bot.get("agent") for name, bot in config["discord"]["bots"].items()},
                         {"claude": None, "codex": None})
        self.assertEqual(receipt["applied_env"]["ADK_BUSY_INJECT_DISCORD_CHANNELS"], "900004,900005")
        self.assertEqual(receipt["features"], profile()["features"])
        self.assertNotIn(SENTINEL, json.dumps(receipt))
        for agent in config["agents"]:
            binding = agent["channels"][agent["provider"]]
            for key in ("workspace", "prompt_file"):
                self.assertTrue(Path(binding[key]).is_relative_to(root))
                self.assertTrue(Path(binding[key]).exists())

    def test_execution_node_identity_matches_config_and_preferred_node(self):
        manifest = self.prepare()
        root = self.base / self.instance_id
        receipt = read_json(root / "receipt.json")
        config = read_json(root / "config/agentdesk.yaml")
        self.assertEqual(receipt["execution_node_id"], self.instance_id)
        self.assertEqual(config["cluster"]["instance_id"], self.instance_id)
        self.assertEqual(config["cluster"]["gateway_preferred_instance_id"], self.instance_id)
        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)
        witness = self.witness(manifest)
        witness["execution_node"] = self.instance_id
        require_preconditions(manifest, witness)

    def test_host_declarations_and_child_marker_share_receipt_namespace(self):
        manifest = self.prepare()
        root = self.base / self.instance_id
        receipt = read_json(root / "receipt.json")
        hosts = manifest["hosts"]
        self.assertEqual(receipt["hosts"], hosts)
        self.assertEqual(hosts["tmux"], {
            "socket": str(root / "runtime/tmux/socket"),
            "tmpdir": str(root / "runtime/tmux"),
            "prefix": "AdkTest-" + self.instance_id,
        })
        self.assertEqual(hosts["herdr"], {
            "socket": str(root / "runtime/herdr/socket"),
            "home": str(root / "herdr-home"),
            "session": "adk-test-" + self.instance_id,
            "endpoint_key": "test-" + self.instance_id,
        })
        configured = read_json(root / "config/agentdesk.yaml")["session_hosts"]["herdr"]
        self.assertEqual(configured["channels"], {})
        self.assertEqual(configured["endpoints"], {hosts["herdr"]["endpoint_key"]: {
            "mode": "user_default", "execution_node": self.instance_id,
            "socket_path": hosts["herdr"]["socket"], "herdr_home": hosts["herdr"]["home"],
            "herdr_session": hosts["herdr"]["session"],
        }})
        environment = child_environment(manifest, {"TMUX": "foreign", "TMUX_PANE": "%99"})
        self.assertEqual(environment["AGENTDESK_TEST_MANIFEST"], str(root / "manifest.json"))
        self.assertEqual(environment["TMUX_TMPDIR"], hosts["tmux"]["tmpdir"])
        self.assertNotIn("TMUX", environment)
        self.assertNotIn("TMUX_PANE", environment)
        for relative in ("runtime/tmux", "runtime/herdr", "herdr-home"):
            self.assertTrue((root / relative).is_dir())

    def test_manual_herdr_owner_records_only_spawned_daemon_and_rejects_adoption(self):
        import socket
        from scripts.dev_instance.host import start_herdr, OWNER_FILE
        short = short_temporary_directory(prefix="h-")
        self.addCleanup(short.cleanup)
        self.base = Path(short.name).resolve() / ".adk/dev/instances"
        self.base.mkdir(parents=True, mode=0o700)
        self.base.chmod(0o700)
        manifest = self.prepare()
        root = Path(manifest["root"])
        os.utime(root / "herdr-home/.config/herdr/config.toml", (1, 1))
        binary = self.home / "fake-herdr"
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o700)
        calls = []

        class Child:
            pid = 812400
            ended = False
            signals = 0

            def poll(self):
                return 0 if self.ended else None

            def terminate(self):
                self.signals += 1
                self.ended = True

            def wait(self, timeout):
                return 0

        child = Child()
        start = {"platform": "darwin", "seconds": 100, "micros": 1}
        observed_start = [start]

        def spawn(argv, **options):
            calls.append((argv, options))
            listener = socket.socket(socket.AF_UNIX)
            self.addCleanup(listener.close)
            listener.bind(options["env"]["HERDR_SOCKET_PATH"])
            return child

        owner = start_herdr(self.base, self.instance_id, binary,
                            {"MEMENTO_ACCESS_KEY": SENTINEL, "DISCORD_TOKEN": SENTINEL},
                            spawn=spawn, identity=lambda pid: observed_start[0])
        self.assertEqual(calls[0][0], [str(binary), "server"])
        environment = calls[0][1]["env"]
        self.assertEqual(environment["HERDR_SOCKET_PATH"], manifest["hosts"]["herdr"]["socket"])
        self.assertEqual(environment["HERDR_CONFIG_PATH"], str(root / "herdr-home/.config/herdr/config.toml"))
        self.assertEqual(environment["XDG_CONFIG_HOME"], str(root / "herdr-home/.config"))
        self.assertNotIn(SENTINEL, json.dumps(environment))
        self.assertTrue(calls[0][1]["close_fds"])
        receipt_path = root / OWNER_FILE
        receipt = read_json(receipt_path)
        self.assertEqual(receipt["instance_id"], self.instance_id)
        self.assertEqual(receipt["daemon"], {"pid": child.pid, "start_identity": start})
        self.assertEqual(receipt["workspaces"], [])
        with self.assertRaises(InstanceError):
            start_herdr(self.base, self.instance_id, binary, {}, spawn=spawn,
                        identity=lambda pid: start)
        self.assertEqual(len(calls), 1)
        observed_start[0] = {**start, "micros": 2}
        with self.assertRaises(InstanceError):
            owner.close()
        self.assertEqual(child.signals, 0)
        observed_start[0] = start
        foreign = {**receipt, "instance_id": str(uuid.uuid4())}
        receipt_path.write_text(json.dumps(foreign))
        with self.assertRaises(InstanceError):
            owner.close()
        self.assertEqual(child.signals, 0)
        receipt_path.write_text(json.dumps(receipt))
        from scripts.dev_instance.host import _owner_lock, _same_owner
        with _owner_lock(root):
            with self.assertRaises(InstanceError):
                owner.close()
        self.assertEqual(child.signals, 0)
        updated = {**receipt, "workspaces": [{"workspace_id": "owned-workspace", "pane_id": "owned-pane"}]}
        self.assertTrue(_same_owner(updated, receipt))
        for invalid in (["owned-pane"], ["tab", "tab"], "tab", [""]):
            updated["workspaces"][0]["child_panes"] = invalid
            receipt_path.write_text(json.dumps(updated))
            with self.assertRaises(InstanceError):
                owner.close()
        self.assertEqual(child.signals, 0)
        updated["workspaces"][0]["child_panes"] = ["owned-tab"]
        receipt_path.write_text(json.dumps(updated))
        owner.close()
        self.assertEqual(child.signals, 1)
        self.assertIsNotNone(child.poll())

    def test_herdr_unprepared_config_is_unevaluable_without_spawning(self):
        from scripts.dev_instance.host import start_herdr
        import time
        manifest = self.prepare()
        config = Path(manifest["root"]) / "herdr-home/.config/herdr/config.toml"
        future = time.time_ns() + 60_000_000_000
        os.utime(config, ns=(future, future))
        binary = self.home / "fake-herdr"
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o700)
        spawned = []
        with self.assertRaises(Unevaluable):
            start_herdr(self.base, self.instance_id, binary, {},
                        spawn=lambda *args, **kwargs: spawned.append(args))
        self.assertEqual(spawned, [])

    def test_failed_herdr_start_reaps_owned_child_or_returns_its_handle(self):
        from scripts.dev_instance.host import start_herdr, HerdrCleanupPending, OWNER_FILE
        binary = self.home / "fake-herdr"
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o700)
        for held in (False, True):
            self.instance_id = str(uuid.uuid4())
            manifest = self.prepare()
            os.utime(Path(manifest["root"]) / "herdr-home/.config/herdr/config.toml", (1, 1))

            class Child:
                pid = 812401
                signals = []
                ended = False

                def poll(self):
                    return 0 if self.ended else None

                def terminate(self):
                    self.signals.append("term")

                def kill(self):
                    self.signals.append("kill")
                    self.ended = not held

                def wait(self, timeout):
                    if self.ended:
                        return 0
                    raise subprocess.TimeoutExpired("fake-herdr", timeout)

            child = Child()

            def unavailable(pid):
                raise InstanceError("identity unavailable")

            expected = HerdrCleanupPending if held else InstanceError
            with self.assertRaises(expected) as failure:
                start_herdr(self.base, self.instance_id, binary, {},
                            spawn=lambda *args, **kwargs: child, identity=unavailable)
            self.assertEqual(child.signals, ["term", "kill"])
            self.assertFalse((Path(manifest["root"]) / OWNER_FILE).exists())
            if held:
                self.assertIs(failure.exception.child, child)
            else:
                self.assertIsNotNone(child.poll())

    def test_missing_feature_flags_are_unevaluable_before_creating_root(self):
        selected = profile()
        del selected["features"]
        with self.assertRaises(Unevaluable):
            self.prepare(selected)
        for key in list(profile()["features"]["env"]):
            with self.subTest(key=key):
                selected = profile()
                del selected["features"]["env"][key]
                with self.assertRaises(Unevaluable):
                    self.prepare(selected)
                self.assertFalse((self.base / self.instance_id).exists())
        profile_file = self.home / "profile.json"
        profile_file.write_text(json.dumps(selected))
        result = self.cli("prepare", self.worktree, "--profile", profile_file)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "UNEVALUABLE(precondition)")

    def test_profiles_reject_inline_secrets_external_overrides_and_channel_wildcards(self):
        mutations = [
            lambda p: p.update(token=SENTINEL),
            lambda p: p.update(schema_version=True),
            lambda p: p.update(root=str(self.home / "outside")),
            lambda p: p.update(database={"url": "postgresql://prod@127.0.0.1:15432/agentdesk"}),
            lambda p: p.update(env_file=str(self.home / "launchd.env")),
            lambda p: p["features"]["env"].update({"ADK_*": "1"}),
            lambda p: p["features"]["env"].update({"DISCORD_TOKEN": SENTINEL}),
            lambda p: p["features"]["env"].update(ADK_BUSY_INJECT=SENTINEL),
            lambda p: p["features"]["env"].update(ADK_BUSY_INJECT_DISCORD_CHANNELS=["*"]),
        ]
        for index, mutate in enumerate(mutations):
            with self.subTest(index=index):
                selected = profile()
                mutate(selected)
                with self.assertRaises(InstanceError) as caught:
                    self.prepare(selected)
                self.assertNotIn(SENTINEL, str(caught.exception))
                self.assertFalse((self.base / self.instance_id).exists())

    def test_profiles_reject_the_removed_busy_paste_switches(self):
        for key, value in (("ADK_BUSY_INJECT", "all"), ("ADK_QUEUED_HEAD_INJECT", "1")):
            with self.subTest(key=key):
                selected = profile()
                selected["features"]["env"][key] = value
                with self.assertRaises(InstanceError):
                    self.prepare(selected)
                self.assertFalse((self.base / self.instance_id).exists())

    def test_database_environment_is_rejected_even_when_empty_before_writes(self):
        for key in ("DATABASE_URL", "PGHOST", "PGPORT", "PGSERVICE", "PGPASSFILE", "PGUNKNOWN"):
            for value in ("", "postgresql://prod@127.0.0.1:5432/agentdesk"):
                with self.subTest(key=key, empty=not value):
                    with self.assertRaisesRegex(InstanceError, "inherited database"):
                        self.prepare(ambient={key: value})
                    self.assertFalse((self.base / self.instance_id).exists())

    def test_external_and_release_ports_are_rejected(self):
        for ports in ({"api_port": 8791}, {"api_port": 18790}, {"api_port": 0}, {"api_port": 18807},
                      {"pg_port": 5432}, {"pg_port": 15432}, {"pg_port": 25431}, {"pg_port": 25448}):
            with self.subTest(ports=ports):
                with self.assertRaisesRegex(InstanceError, "test pool"):
                    self.prepare(**ports)
                self.assertFalse((self.base / self.instance_id).exists())

    def test_occupied_loopback_ports_are_rejected(self):
        for field, pool in (("api_port", "API_PORTS"), ("pg_port", "PG_PORTS")):
            with self.subTest(field=field), socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                listener.listen()
                port = listener.getsockname()[1]
                with mock.patch(f"scripts.dev_instance.manifest.{pool}", (port,)):
                    with self.assertRaisesRegex(InstanceError, "occupied"):
                        self.prepare(**{field: port})
                self.assertFalse((self.base / self.instance_id).exists())

    def test_child_process_receives_no_ambient_credentials_or_wildcard_environment(self):
        manifest = self.prepare()
        ambient = {key: SENTINEL for key in (
            "DISCORD_TOKEN", "CLAUDE_BOT_TOKEN", "CODEX_BOT_TOKEN", "DRIVER_BOT_TOKEN",
            "AGENTDESK_TOKEN", "OP_SERVICE_ACCOUNT_TOKEN", "MEMENTO_ACCESS_KEY",
            "ADK_UNKNOWN", "ADK_OBSERVABILITY_EVENTS_PATH", "PATH", "TMUX", "TMUX_PANE",
        )}
        environment = child_environment(manifest, ambient)
        child = subprocess.run(
            [sys.executable, "-c", "import json,os,sys; print(json.dumps([dict(os.environ),sys.argv]))"],
            env=environment, capture_output=True, text=True, check=True)
        self.assertNotIn(SENTINEL, child.stdout + child.stderr)
        observed, argv = json.loads(child.stdout)
        for key in ambient.keys() - {"PATH"}:
            self.assertNotIn(key, observed)
        self.assertEqual(observed["AGENTDESK_API_URL"], manifest["api"]["self_url"])
        self.assertEqual(observed["ADK_API_URL"], observed["AGENTDESK_API_URL"])
        self.assertEqual(observed["ADK_BUSY_INJECT"], "all")
        self.assertEqual(argv, ["-c"])
        for key in ("DATABASE_URL", "PGHOST"):
            with self.assertRaisesRegex(InstanceError, "inherited database"):
                child_environment(manifest, {key: ""})

    def test_manifest_config_and_receipt_tampering_cannot_change_targets(self):
        self.prepare()
        root = self.base / self.instance_id
        variants = (
            ("manifest.json", lambda d: d.update(token=SENTINEL)),
            ("manifest.json", lambda d: d.update(root=str(self.home / "outside"))),
            ("manifest.json", lambda d: d["postgres"].update(data_dir=str(self.home / "outside"))),
            ("manifest.json", lambda d: d["postgres"].update(dsn="postgresql://prod@127.0.0.1:15432/agentdesk")),
            ("manifest.json", lambda d: d["api"].update(host="192.0.2.1")),
            ("manifest.json", lambda d: d["hosts"]["tmux"].update(socket=str(self.home / "foreign.sock"))),
            ("manifest.json", lambda d: d["hosts"]["herdr"].update(home=str(self.home / "foreign-herdr"))),
            ("config/agentdesk.yaml", lambda d: d["database"].update(port=5432)),
            ("config/agentdesk.yaml", lambda d: d["server"].update(allow_insecure_nonloopback_bind=0)),
            ("config/agentdesk.yaml", lambda d: d["data"].update(dir=str(self.home / "outside"))),
            ("config/agentdesk.yaml", lambda d: d["discord"]["bots"]["claude"].update(token=SENTINEL)),
            ("receipt.json", lambda d: d.update(head="0" * 40)),
            ("receipt.json", lambda d: d["hosts"]["tmux"].update(prefix="AgentDesk")),
        )
        for relative, mutate in variants:
            with self.subTest(file=relative, mutate=variants.index((relative, mutate))):
                path = root / relative
                original = path.read_text()
                declaration = json.loads(original)
                mutate(declaration)
                path.write_text(json.dumps(declaration))
                try:
                    with self.assertRaises(InstanceError) as caught:
                        validate(self.base, self.instance_id, {})
                    self.assertNotIn(SENTINEL, str(caught.exception))
                finally:
                    path.write_text(original)

    def test_child_environment_pins_provider_homes_and_service_identity(self):
        manifest = self.prepare()
        root = Path(manifest["root"])
        ambient = {key: SENTINEL for key in (
            "HOME", "TMPDIR", "XDG_CONFIG_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME",
            "AGENTDESK_DCSERVER_LABEL", "AGENTDESK_RELEASE_TMUX_SESSION",
            "MEMENTO_ACCESS_KEY", "OP_SERVICE_ACCOUNT_TOKEN", "DISCORD_TOKEN",
        )}
        child = subprocess.run(
            ["/bin/sh", "-c", 'exec "$1" -c "import os,json; print(json.dumps(dict(os.environ)))"',
             "fake-provider", sys.executable],
            env=child_environment(manifest, ambient), capture_output=True, text=True, check=True)
        observed = json.loads(child.stdout)
        expected = {
            "HOME": str(root / "home"), "TMPDIR": str(root / "tmp"),
            "XDG_CONFIG_HOME": str(root / "xdg"),
            "CLAUDE_CONFIG_DIR": str(root / "home/.adk/profiles/claude/test-claude"),
            "CODEX_HOME": str(root / "home/.adk/profiles/codex/test-codex"),
            "AGENTDESK_DCSERVER_LABEL": "com.agentdesk.test." + self.instance_id,
            "AGENTDESK_RELEASE_TMUX_SESSION": "AdkTest-" + self.instance_id + "-dcserver",
            "PATH": str(self.worktree / "target/debug") + ":/usr/bin:/bin",
            "AGENTDESK_API_URL": manifest["api"]["self_url"],
            "ADK_API_URL": manifest["api"]["self_url"],
            "AGENTDESK_TEST_MANIFEST": str(root / "manifest.json"),
        }
        for key, value in expected.items():
            self.assertEqual(observed.get(key), value, key)
        self.assertNotIn(SENTINEL, child.stdout + child.stderr)
        for key in ("HOME", "TMPDIR", "XDG_CONFIG_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"):
            self.assertTrue(Path(observed[key]).is_dir(), key)
        self.assertNotEqual(observed["HOME"], manifest["hosts"]["herdr"]["home"])

    def test_prepared_org_catalog_binds_only_named_instance_profiles(self):
        manifest = self.prepare()
        root = Path(manifest["root"])
        org = read_json(root / "config/org.yaml")
        config = read_json(root / "config/agentdesk.yaml")
        self.assertEqual(set(org["provider_auth_profiles"]), {"test-claude", "test-codex"})
        self.assertEqual(set(org["channels"]["by_id"]), set(manifest["profile"]["channels"]))
        for provider, channel in zip(("claude", "codex"), manifest["profile"]["channels"]):
            named = "test-" + provider
            home = str(root / "home/.adk/profiles" / provider / named)
            self.assertEqual(org["provider_auth_profiles"][named], {
                "provider": provider, "home": home, "env": {},
            })
            self.assertEqual(org["provider_auth_primary_profiles"][provider], named)
            self.assertEqual(org["agents"][provider]["auth_profile"], named)
            self.assertEqual(org["channels"]["by_id"][channel]["auth_profile"], named)
            agent = next(item for item in config["agents"] if item["provider"] == provider)
            self.assertEqual(agent["auth_profile"], named)
            self.assertEqual(agent["channels"][provider]["auth_profile"], named)
            self.assertEqual(list(Path(home).iterdir()), [], "independent auth remains unprepared")
        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)

    def test_child_environment_refuses_changed_declaration_before_launch(self):
        manifest = self.prepare()
        for mutate in (
            lambda value: value["api"].update(self_url="http://127.0.0.1:8791"),
            lambda value: value.update(config_path=str(self.home / "foreign.json")),
            lambda value: value["hosts"]["tmux"].update(tmpdir=str(self.home / "foreign-tmux")),
        ):
            changed = copy.deepcopy(manifest)
            mutate(changed)
            with self.assertRaises(InstanceError):
                child_environment(changed, {})

    def test_org_drift_and_legacy_preparation_cannot_pass_validation(self):
        manifest = self.prepare()
        root = Path(manifest["root"])
        path = root / "config/org.yaml"
        original = path.read_text()
        for mutate in (
            lambda org: org["provider_auth_profiles"]["test-claude"].update(home=str(self.home)),
            lambda org: org["provider_auth_primary_profiles"].update(claude="default"),
            lambda org: org["agents"]["codex"].update(auth_profile="default"),
            lambda org: org["channels"]["by_id"]["900004"].update(auth_profile="unknown"),
        ):
            changed = json.loads(original)
            mutate(changed)
            path.write_text(json.dumps(changed))
            try:
                with self.assertRaises(InstanceError):
                    validate(self.base, self.instance_id, {})
            finally:
                path.write_text(original)
        path.unlink()
        with self.assertRaises(InstanceError):
            validate(self.base, self.instance_id, {})
        path.write_text(original)
        (root / "home/.adk/profiles/codex/test-codex").rmdir()
        with self.assertRaisesRegex(InstanceError, "directory is missing"):
            validate(self.base, self.instance_id, {})

    def test_missing_explicit_config_has_no_sibling_fallback(self):
        self.prepare()
        root = self.base / self.instance_id
        config = root / "config/agentdesk.yaml"
        config.rename(root / "config/agentdesk.yml")
        with self.assertRaises(InstanceError):
            validate(self.base, self.instance_id, {})

    def test_preconditions_require_observed_matching_host_node_flags_and_enabled_gates(self):
        manifest = self.prepare()
        self.assertIsNone(require_preconditions(manifest, self.witness(manifest)))
        variants = [None, {}, self.witness(manifest)]
        variants[-1]["host"] = "foreign"
        for witness in variants:
            with self.subTest(witness=witness):
                with self.assertRaises(Unevaluable):
                    require_preconditions(manifest, witness)
        for key in ("instance_id", "head", "applied_env", "features", "execution_node"):
            witness = self.witness(manifest)
            del witness[key]
            with self.subTest(missing=key), self.assertRaises(Unevaluable):
                require_preconditions(manifest, witness)
        for key in ("tui_writer", "tui_turn", "capacity_aware"):
            disabled = copy.deepcopy(manifest)
            disabled["profile"]["features"][key] = False
            with self.subTest(disabled=key), self.assertRaises(Unevaluable):
                require_preconditions(disabled, self.witness(disabled))
        for key, value in (("ADK_BUSY_INJECT", "off"), ("ADK_INTAKE_ROUTING_MODE", "observe"),
                           ("ADK_QUEUED_HEAD_INJECT", "0"), ("ADK_TURN_PRESENCE_TAIL", "0"),
                           ("ADK_BUSY_INJECT_DISCORD_CHANNELS", "")):
            disabled = copy.deepcopy(manifest)
            disabled["applied_env"][key] = value
            with self.subTest(disabled=key), self.assertRaises(Unevaluable):
                require_preconditions(disabled, self.witness(disabled))
        witness_file = self.home / "witness.json"
        witness_file.write_text("{}")
        rejected = self.cli("validate", "--instance", self.instance_id, "--witness", witness_file)
        self.assertEqual(rejected.returncode, 3, rejected.stderr)
        self.assertEqual(json.loads(rejected.stdout)["status"], "UNEVALUABLE(precondition)")
        witness_file.write_text(json.dumps(self.witness(manifest)))
        accepted = self.cli("validate", "--instance", self.instance_id, "--witness", witness_file)
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.assertFalse(json.loads(accepted.stdout)["live_ready"])

    def test_cli_rejects_inline_token_without_echoing_argv_or_input(self):
        for args in (("validate", "--instance", self.instance_id, "--token", SENTINEL),
                     ("prepare", self.worktree, "--profile", SENTINEL, "--root", "/outside")):
            with self.subTest(args=args):
                result = self.cli(*args)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(json.loads(result.stdout)["status"], "REJECTED")
                self.assertNotIn(SENTINEL, result.stdout + result.stderr)

    def test_dirty_worktree_or_changed_head_is_rejected(self):
        (self.worktree / "fixture").write_text("dirty\n")
        with self.assertRaisesRegex(InstanceError, "clean committed"):
            self.prepare()
        self.assertFalse((self.base / self.instance_id).exists())
        self.git("add", "fixture")
        self.git("commit", "-qm", "next fixture")
        self.prepare()
        (self.worktree / "fixture").write_text("next head\n")
        self.git("add", "fixture")
        self.git("commit", "-qm", "changed head")
        with self.assertRaisesRegex(InstanceError, "head changed"):
            validate(self.base, self.instance_id, {})

    def test_missing_root_credentials_never_becomes_ready(self):
        self.prepare()
        result = self.cli("validate", "--instance", self.instance_id, "--require-credentials")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(json.loads(result.stdout)["status"], "REJECTED")


if __name__ == "__main__":
    unittest.main()
