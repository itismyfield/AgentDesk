"""Admission behavior for non-live isolated instance declarations."""

import copy
import json
from pathlib import Path
import socket
import shutil
import subprocess
import sys
import tempfile
import unittest
import uuid
from unittest import mock

from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import (
    child_environment, prepare, read_json, validate,
)
from scripts.dev_instance.profile import Unevaluable, require_preconditions, validate_profile


REPOSITORY = Path(__file__).resolve().parents[1]
SENTINEL = "FAKE_SENTINEL_NEVER_FORWARD_DISCORD_TOKEN"
FEATURES = Path("scripts/dev_instance/features.json")


def install_features(worktree):
    (worktree / FEATURES).parent.mkdir(parents=True)
    shutil.copyfile(REPOSITORY / FEATURES, worktree / FEATURES)


def profile():
    return {
        "schema_version": 1, "name": "tui-live",
        "bots": {"claude": "900001", "codex": "900002", "driver": "900003"},
        "channels": ["900004", "900005"], "category_id": "900010",
        "features": {
            "env": {
                "ADK_BUSY_INJECT_DISCORD_CHANNELS": ["900004", "900005"],
                "ADK_TURN_PRESENCE_TAIL": "1",
                "ADK_INTAKE_ROUTING_MODE": "enforce",
            },
            "tui_writer": True, "tui_turn": True,
            "preferred_node": "local",
        },
    }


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
        (self.worktree / "prompts").mkdir()
        (self.worktree / "prompts/fixture.md").write_text("Synthetic prompt.\n")
        install_features(self.worktree)
        self.git("add", "fixture", "prompts", FEATURES)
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

    def test_all_committed_runtime_templates_are_installed_and_validated(self):
        shutil.copytree(REPOSITORY / "prompts", self.worktree / "prompts", dirs_exist_ok=True)
        nested = self.worktree / "prompts/nested"
        nested.mkdir()
        (nested / "fixture.md").write_text("Additional committed template.\n")
        self.git("add", "prompts")
        self.git("commit", "-qm", "runtime templates")
        prepared = self.prepare()
        root = Path(prepared["root"])
        expected = {name: (self.worktree / name).read_bytes()
                    for name in self.git("ls-files", "prompts").splitlines()}
        self.assertEqual({str(path.relative_to(root)): path.read_bytes()
                          for path in (root / "prompts").rglob("*") if path.is_file()}, expected)
        self.assertEqual(validate(self.base, self.instance_id, {}), prepared)
        override = root / "config/secretary-delegation.md"
        override.write_text("Uncommitted override.\n")
        with self.assertRaises(InstanceError):
            validate(self.base, self.instance_id, {})
        override.unlink()
        template = root / "prompts/secretary-delegation.md"
        template.unlink()
        with self.assertRaises(InstanceError):
            validate(self.base, self.instance_id, {})

    def test_untrusted_template_links_are_refused(self):
        (self.worktree / "prompts/linked.md").symlink_to(self.worktree / "fixture")
        self.git("add", "prompts")
        self.git("commit", "-qm", "template link")
        with self.assertRaises(InstanceError):
            self.prepare()
        self.assertFalse((self.base / self.instance_id).exists())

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
        selected["features"] = {"routines": True}
        selected = self.prepare(selected)["profile"]
        self.assertEqual(settings(), {**default, "enabled": True})
        self.assertEqual(settings()["dir"], str(root / "routines"))

    def test_declared_secretary_and_general_control_keep_test_bindings(self):
        from scripts.dev_instance.config import build_config, build_org

        source = "tests/fixtures/dev_instance_roles/secretary.md"
        fixture = self.worktree / source
        fixture.parent.mkdir(parents=True)
        fixture.write_text("Synthetic role for this run.\n")
        self.git("add", source)
        self.git("commit", "-qm", "role fixture")
        selected = profile()
        selected["features"].update(claude_agent={"kind": "secretary", "model": "sonnet", "role_file": source},
                                    codex_agent={"ask_permission": True}, peer_agents=True)
        declaration = self.home / "profile.json"
        declaration.write_text(json.dumps(selected))
        result = self.cli("prepare", self.worktree, "--profile", declaration, "--instance", self.instance_id)
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        root = self.base / self.instance_id
        manifest = read_json(root / "manifest.json")
        self.assertEqual(manifest["profile"]["features"]["codex_agent"], {"ask_permission": True})
        config = read_json(root / "config/agentdesk.yaml")
        default = build_config(root, profile(), manifest["api"]["port"], manifest["postgres"]["port"], self.instance_id)
        expected = copy.deepcopy(default)
        expected["agents"][0]["kind"] = "secretary"
        expected["agents"][0]["channels"]["claude"]["model"] = "sonnet"
        for agent in expected["agents"]:
            agent["peer_directory"] = agent["channels"][agent["id"]]["peer_agents"] = True
        self.assertEqual(config, expected)
        org = read_json(root / "config/org.yaml")
        expected_org = build_org(root, profile())
        for binding in (*expected_org["agents"].values(), *expected_org["channels"]["by_id"].values()):
            binding["peer_agents"] = True
        self.assertEqual(org, expected_org)
        prompt = Path(org["agents"]["claude"]["prompt_file"])
        self.assertEqual(prompt, root / "config/agents/claude.md")
        self.assertEqual(prompt.read_text(), fixture.read_text())
        self.assertEqual((root / "config/agents/codex.md").read_text(), "Isolated test agent.\n")
        self.assertEqual(self.cli("validate", "--instance", self.instance_id).returncode, 0)
        prompt.write_text("Edited role.\n")
        with self.assertRaises(InstanceError):
            validate(self.base, self.instance_id, {})
        prompt.write_text(fixture.read_text())
        config["agents"][0]["channels"]["claude"]["model"] = "haiku"
        (root / "config/agentdesk.yaml").write_text(json.dumps(config))
        with self.assertRaisesRegex(InstanceError, "explicit config differs"):
            validate(self.base, self.instance_id, {})

    def test_agent_options_keep_defaults_and_reject_undeclared_sources(self):
        from scripts.dev_instance.config import build_config, build_org

        root = self.base / self.instance_id
        selected = profile()
        selected["features"].update(claude_agent={"kind": "general", "model": "haiku"}, peer_agents=False)
        validate_profile(selected)
        for build in (lambda p: build_config(root, p, 18791, 25432, self.instance_id), lambda p: build_org(root, p)):
            self.assertEqual(json.dumps(build(selected)), json.dumps(build(profile())))
        for extra in ({"model": "opus"}, {"kind": "manager"}, {"kind": None}, {"channel": "other"},
                      {"role_file": "roles/ordinary.md"}, {"role_file": "../outside.md"},
                      {"role_file": "/outside/role.md"}, {"role_file": "tests/fixtures/dev_instance_roles/../other.md"}):
            with self.subTest(extra=extra), self.assertRaises(InstanceError):
                validate_profile({**selected, "features": {**selected["features"], "claude_agent": extra}})
        with self.assertRaises(InstanceError):
            validate_profile({**selected, "features": {**selected["features"], "peer_agents": 1}})
        for extra in ({"ask_permission": "true"}, {"channel": "other"}):
            with self.subTest(extra=extra), self.assertRaises(InstanceError):
                validate_profile({**selected, "features": {**selected["features"], "codex_agent": extra}})
        link = "tests/fixtures/dev_instance_roles/linked.md"
        (self.worktree / link).parent.mkdir(parents=True)
        (self.worktree / link).symlink_to(self.worktree / "fixture")
        self.git("add", link)
        self.git("commit", "-qm", "link fixture")
        for path in (link, link.replace("linked", "missing")):
            selected["features"]["claude_agent"] = {"role_file": path}
            with self.subTest(path=path), self.assertRaises(InstanceError):
                self.prepare(selected)
            self.assertFalse(root.exists())

    def test_decisions_are_quiet_with_or_without_human_user(self):
        from scripts.dev_instance.config import build_config

        for selected in (dict(profile(), human_user="900006"), profile(), dict(profile(), name="tui-live-2")):
            validate_profile(selected)
            config = build_config(self.base / self.instance_id, selected, 18080, 25432, self.instance_id)
            self.assertEqual(config["discord"]["channel_ai_switch"], [a["id"] for a in config["agents"]])
            self.assertEqual(config["discord"].get("decisions", {}).get("quiet_categories"), [selected["category_id"]])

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

    def install_page_counter(self):
        source = Path("tests/fixtures/dev_instance_tools/pages.py")
        (self.worktree / source).parent.mkdir(parents=True)
        shutil.copyfile(REPOSITORY / source, self.worktree / source)
        self.git("add", source)
        self.git("commit", "-qm", "page counter")

    def test_prepare_selects_goal_review_only_for_requested_scenarios(self):
        self.install_page_counter()
        selected = self.home / "tui-live.json"
        external = profile()
        del external["features"]
        selected.write_text(json.dumps(external))
        for name in ("goal-restart-once", "goal-second-opinion", "goal-short-more", "goal-short-more-other"):
            with self.subTest(name=name):
                plan = f"other:ordinary\0/goal-short-more/ordinary\0review:{name}\0/review/preland/{name}\0"
                (self.home / "preland.files").write_text(plan)
                result = self.cli("prepare", self.worktree, "--profile", selected)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                instance = json.loads(result.stdout)["instance_id"]
                current = validate(self.base, instance, {})["profile"]
                self.assertIs(current["features"].get("project_goals", False), name != "goal-short-more-other")

    def test_project_goal_review_uses_both_bound_channels_and_measures_finished_pages(self):
        from scripts.dev_instance.config import build_config, build_org

        self.install_page_counter()
        selected = profile()
        selected["features"]["project_goals"] = True
        prepared = self.prepare(selected)
        root = Path(prepared["root"])
        current = validate(self.base, self.instance_id, {})["profile"]
        config = build_config(root, current, prepared["api"]["port"], prepared["postgres"]["port"], self.instance_id)
        self.assertIn("goalcheck", config["workspaces"])
        workspace = config["workspaces"]["goalcheck"]
        owner = next(a for a in config["agents"] if a["id"] == workspace["decision_agent"])
        routes = build_org(root, current)["channels"]["by_id"]
        for provider, channel in zip(("claude", "codex"), selected["channels"]):
            self.assertEqual(owner["channels"][provider]["id"], channel)
            self.assertEqual(routes[channel]["agent"], owner["id"])
            self.assertEqual(routes[channel]["provider"], provider)

        def invoke(tool, **fields):
            program, *args = workspace["tools"][tool]["argv"]
            data = json.dumps({"runs": [{"run_id": "sample", **fields}]})
            result = subprocess.check_output([Path(workspace["tools_dir"]) / program, *args], input=data, text=True)
            return json.loads(result)["results"]["sample"]

        self.assertIn("pages", workspace["tools"]["count"]["measures"])
        for item, expected in (("first", 1), ("extra", 2)):
            pages = invoke("draft", item={"id": item})["outputs"]["pages"]
            measured = invoke("count", inputs={"make": {"pages": {"value": pages}}})
            self.assertEqual(measured["measures"]["pages"], expected)

    def test_project_workspace_is_local_and_cannot_be_redirected(self):
        self.prepare()
        root = self.base / self.instance_id
        path = root / "config/agentdesk.yaml"
        config = read_json(path)
        workspace = config["workspaces"]["lab"]
        self.assertTrue(workspace.get("ops_alerts"))
        repo, = config["github"]["repos"]
        self.assertEqual(config["github"]["repo_dirs"][repo], workspace["tools_dir"])
        self.assertEqual(Path(workspace["tools_dir"]), root / "home/workspaces/claude")
        workspace["tools_dir"] = str(self.home)
        path.write_text(json.dumps(config))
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

    def cli(self, *args, **environment):
        return subprocess.run(
            [sys.executable, "-E", "-s", "-m", "scripts.dev_instance", *map(str, args)],
            cwd=REPOSITORY, env={"PATH": "/usr/bin:/bin", "HOME": str(self.home), **environment},
            text=True, capture_output=True, check=False)

    def test_prepare_acp_agents_initialize_without_node_on_path_and_roll_back_failures(self):
        source = self.worktree / "sidecars/acp-agents"
        source.mkdir(parents=True)
        for name in ("package.json", "package-lock.json", ".npmrc"):
            (source / name).write_text("{}\n")
        (source / "verify.mjs").write_text("from pathlib import Path\nimport sys\n"
                                           "assert (Path(sys.argv[1]) / 'node_modules').is_dir()\n")
        self.git("add", "sidecars")
        self.git("commit", "-qm", "test agents")
        selected = self.home / "profile.json"
        selected.write_text(json.dumps(profile()))
        tools = self.home / "test node's bin"
        tools.mkdir()
        root = self.base / self.instance_id
        args = ("prepare", self.worktree, "--profile", selected, "--instance", self.instance_id, "--acp-agents")
        env = dict(PATH=str(tools), NPM_CONFIG_PREFIX=SENTINEL, HTTPS_PROXY=SENTINEL, NPM_TOKEN=SENTINEL)

        def tool(name, script):
            path = tools / name
            path.write_text(f"#!{sys.executable}\nimport os, sys\nfrom pathlib import Path\n" + script)
            path.chmod(0o700)

        def rejected(reason):
            result = self.cli(*args, **env)
            self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
            self.assertIn(reason, json.loads(result.stdout)["reason"])
            self.assertNotIn(SENTINEL, result.stdout + result.stderr)
            self.assertFalse(root.exists())

        rejected("Node.js 22")
        tool("node", "print('v21.0.0')")
        rejected("Node.js 22")
        tool("node", "if sys.argv[1] == '--version': print('v22.0.0')\n"
                     "else: os.execv(sys.executable, [sys.executable, *sys.argv[1:]])")
        tool("npm", f"sys.exit('npm error code ENOTFOUND\\nnpm error fetch https://{SENTINEL}@example.invalid')")
        rejected("npm ci failed: ENOTFOUND")
        agent = ("import json\nfrom pathlib import Path\nrequest = json.loads(input())\n"
                 "assert request['method'] == 'initialize'\n"
                 "print(json.dumps({'id': request['id'], 'result': Path(__file__).parents[1].name}))")
        tool("npm", f"""
assert {SENTINEL!r} not in os.environ.values()
for name in ('claude-agent-acp', 'codex-acp'):
    dist = Path('node_modules/@agentclientprotocol') / name / 'dist'
    dist.mkdir(parents=True)
    (dist / 'index.js').write_text({agent!r})
""")
        result = self.cli(*args, **env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        validate(self.base, self.instance_id, {})
        self.assertFalse(any(path.is_symlink() for path in root.rglob("*")))
        for name in ("claude-agent-acp", "codex-acp"):
            reply = subprocess.check_output([root / "acp-agents/node_modules/.bin" / name],
                                            input='{"id":1,"method":"initialize"}\n', text=True, env={"PATH": ""})
            self.assertEqual(json.loads(reply), {"id": 1, "result": name})
        self.assertEqual(self.cli("down", "--instance", self.instance_id).returncode, 0)
        self.assertFalse(root.exists())
        (source / "verify.mjs").write_text(f"raise SystemExit('codex-acp answered as another agent: {SENTINEL}')\n")
        self.git("commit", "-qam", "adapter failed to initialize")
        rejected("verify.mjs failed: codex-acp answered as another agent")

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
        for provider in ("claude", "codex"):
            self.assertNotIn("runtime", config["providers"][provider])
            agent = next(a for a in config["agents"] if provider in a["channels"])
            self.assertNotIn("runtime", agent["channels"][provider])
        for key in ("herdr_turn_enabled", "herdr_codex_turn_enabled"):
            with self.subTest(key=key):
                self.assertNotIn(key, config.get("runtime", {}))
        self.assertTrue(config["cluster"]["intake_routing"]["enabled"])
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

    def test_macos_hc_holder_fits_the_unix_socket_limit(self):
        from scripts.dev_instance.config import build_config
        root = Path("/" + "a" * 17) / ".adk/dev/instances" / self.instance_id
        config = build_config(root, profile(), 18791, 25432, self.instance_id)
        endpoint, = config["session_hosts"]["herdr_core"]["endpoints"].values()
        path = Path(endpoint["socket_path"])
        self.assertTrue(path.is_relative_to(root))
        self.assertLessEqual(len((str(path) + ".holder.00000000.sock").encode()), 103)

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
        self.assertEqual(hosts["hc"], {
            "socket": str(root / "runtime/hc/socket"),
            "home": str(root / "hc-home"),
            "session": "adk-test-" + self.instance_id,
            "endpoint_key": "test-" + self.instance_id,
        })
        configured = read_json(root / "config/agentdesk.yaml")["session_hosts"]["herdr_core"]
        key = hosts["hc"]["endpoint_key"]
        self.assertEqual(configured["channels"], dict.fromkeys(manifest["profile"]["channels"], key))
        self.assertEqual(configured["endpoints"], {key: {
            "execution_node": self.instance_id, "socket_path": str(root / "hc"),
        }})
        environment = child_environment(manifest, {"TMUX": "foreign", "TMUX_PANE": "%99"})
        self.assertEqual(environment["AGENTDESK_TEST_MANIFEST"], str(root / "manifest.json"))
        self.assertEqual(environment["TMUX_TMPDIR"], hosts["tmux"]["tmpdir"])
        self.assertNotIn("TMUX", environment)
        self.assertNotIn("TMUX_PANE", environment)
        for relative in ("runtime/tmux", "runtime/hc", "hc-home"):
            self.assertTrue((root / relative).is_dir())

    def test_manual_hc_owner_records_only_spawned_daemon_and_rejects_adoption(self):
        import socket
        from scripts.dev_instance.host import start_hc, OWNER_FILE
        short = short_temporary_directory(prefix="h-")
        self.addCleanup(short.cleanup)
        self.base = Path(short.name).resolve() / ".adk/dev/instances"
        self.base.mkdir(parents=True, mode=0o700)
        self.base.chmod(0o700)
        manifest = self.prepare()
        root = Path(manifest["root"])
        binary = self.home / "fake-hc"
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o700)
        environment = {}

        class Child:
            pid = 812400
            ended = False

            def poll(self):
                return 0 if self.ended else None

            def wait(self, timeout):
                return self.poll()

        child = Child()
        start = {"platform": "darwin", "seconds": 100, "micros": 1}
        observed_start = [start]

        def spawn(argv, **options):
            self.assertEqual(argv, [str(binary), "serve"])
            environment.update(options["env"])
            listener = socket.socket(socket.AF_UNIX)
            self.addCleanup(listener.close)
            listener.bind(options["env"]["HC_SOCKET"])
            return child, child.pid

        owner = start_hc(self.base, self.instance_id, binary,
                         {"MEMENTO_ACCESS_KEY": SENTINEL, "DISCORD_TOKEN": SENTINEL},
                         spawn=spawn, identity=lambda pid: observed_start[0])
        self.assertEqual(environment["HC_SOCKET"], str(root / "hc"))
        self.assertEqual(environment["XDG_CONFIG_HOME"], str(root / "xdg"))
        self.assertNotIn(SENTINEL, json.dumps(environment))
        receipt_path = root / OWNER_FILE
        receipt = read_json(receipt_path)
        self.assertEqual(receipt["instance_id"], self.instance_id)
        self.assertEqual(receipt["daemon"], {"pid": child.pid, "start_identity": start})
        with self.assertRaises(InstanceError):
            start_hc(self.base, self.instance_id, binary, {}, spawn=spawn, identity=lambda pid: start)
        self.assertEqual(read_json(receipt_path), receipt)
        def respond(path, daemon, method, params, deadline):
            child.ended = method == "server.stop" and daemon == receipt["daemon"] and str(path) == environment["HC_SOCKET"]
            return {"stopped": child.ended}

        rpc = mock.patch("scripts.dev_instance.host.hc_request", side_effect=respond)
        rpc.start()
        self.addCleanup(rpc.stop)
        observed_start[0] = {**start, "micros": 2}
        with self.assertRaises(InstanceError):
            owner.close()
        self.assertIsNone(child.poll())
        observed_start[0] = start
        foreign = {**receipt, "instance_id": str(uuid.uuid4())}
        receipt_path.write_text(json.dumps(foreign))
        with self.assertRaises(InstanceError):
            owner.close()
        self.assertIsNone(child.poll())
        receipt_path.write_text(json.dumps(receipt))
        from scripts.dev_instance.host import _owner_lock
        with _owner_lock(root):
            with self.assertRaises(InstanceError):
                owner.close()
        self.assertIsNone(child.poll())
        owner.close()
        self.assertIsNotNone(child.poll())

    def test_failed_hc_start_reaps_owned_child_or_returns_its_handle(self):
        from scripts.dev_instance.host import start_hc, OWNER_FILE
        from scripts.dev_instance.lifecycle import CleanupPending
        binary = self.home / "fake-hc"
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o700)
        for held in (False, True):
            self.instance_id = str(uuid.uuid4())
            manifest = self.prepare()

            class Child:
                pid = 812401
                ended = False

                def poll(self):
                    return 0 if self.ended else None

                def terminate(self):
                    pass

                def kill(self):
                    self.ended = not held

                def wait(self, timeout):
                    if self.ended:
                        return 0
                    raise subprocess.TimeoutExpired("fake-hc", timeout)

            child = Child()

            def unavailable(pid):
                raise InstanceError("identity unavailable")

            expected = CleanupPending if held else InstanceError
            with self.assertRaises(expected) as failure:
                start_hc(self.base, self.instance_id, binary, {},
                         spawn=lambda *args, **kwargs: (child, child.pid), identity=unavailable)
            self.assertFalse((Path(manifest["root"]) / OWNER_FILE).exists())
            if held:
                self.assertIs(failure.exception.child, child)
            else:
                self.assertIsNotNone(child.poll())

    def commit_features(self, features):
        (self.worktree / FEATURES).write_text(json.dumps(features))
        self.git("commit", "-qm", "feature declaration", "--", FEATURES)

    def test_prepare_uses_worktree_features_with_missing_or_stale_profile_features(self):
        features = read_json(self.worktree / FEATURES)
        features["env"]["ADK_TURN_PRESENCE_TAIL"] = "0"
        self.commit_features(features)
        selected = profile()
        del selected["features"]
        selected["channels"].reverse()
        channel_flag = "ADK_BUSY_INJECT_DISCORD_CHANNELS"
        features["env"][channel_flag] = selected["channels"]
        stale = {"herdr_claude": True, "tui_writer": False, "env": {"ADK_BUSY_INJECT": "all", "DISCORD_TOKEN": SENTINEL}}
        for external in (selected, dict(selected, features=stale)):
            with self.subTest(stale="features" in external):
                profile_file = self.home / "profile.json"
                profile_file.write_text(json.dumps(external))
                result = self.cli("prepare", self.worktree, "--profile", profile_file)
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                receipt = read_json(Path(json.loads(result.stdout)["root"]) / "receipt.json")
                self.assertEqual(receipt["features"], features)
                self.assertEqual(receipt["applied_env"], {**features["env"], channel_flag: ",".join(selected["channels"])})

    def test_missing_feature_flags_are_unevaluable_before_creating_root(self):
        features = read_json(self.worktree / FEATURES)
        del features["env"]["ADK_TURN_PRESENCE_TAIL"]
        self.commit_features(features)
        profile_file = self.home / "profile.json"
        profile_file.write_text(json.dumps(profile()))
        result = self.cli("prepare", self.worktree, "--profile", profile_file, "--instance", self.instance_id)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "UNEVALUABLE(precondition)")
        self.assertFalse((self.base / self.instance_id).exists())

    def test_profiles_reject_inline_secrets_external_overrides_and_channel_wildcards(self):
        mutations = [
            lambda p: p.update(token=SENTINEL),
            lambda p: p.update(schema_version=True),
            lambda p: p.pop("category_id"),
            lambda p: p.update(category_id=p["channels"][0]),
            lambda p: p.update(root=str(self.home / "outside")),
            lambda p: p.update(database={"url": "postgresql://prod@127.0.0.1:15432/agentdesk"}),
            lambda p: p.update(env_file=str(self.home / "launchd.env")),
            lambda p: p["features"].update(routines={"token": SENTINEL}),
        ]
        for index, mutate in enumerate(mutations):
            with self.subTest(index=index):
                selected = profile()
                mutate(selected)
                with self.assertRaises(InstanceError) as caught:
                    self.prepare(selected)
                self.assertNotIn(SENTINEL, str(caught.exception))
                self.assertFalse((self.base / self.instance_id).exists())

        for mutate in (
            lambda f: f.update(capacity_aware=True),
            lambda f: f["env"].update({"ADK_*": "1"}),
            lambda f: f["env"].update(DISCORD_TOKEN=SENTINEL),
            lambda f: f["env"].update(ADK_TURN_PRESENCE_TAIL=SENTINEL),
            lambda f: f["env"].update(ADK_BUSY_INJECT_DISCORD_CHANNELS=["*"]),
        ):
            features = read_json(REPOSITORY / FEATURES)
            mutate(features)
            self.commit_features(features)
            with self.assertRaises(InstanceError) as caught:
                self.prepare()
            self.assertNotIn(SENTINEL, str(caught.exception))
            self.assertFalse((self.base / self.instance_id).exists())

    def test_profiles_reject_the_removed_busy_paste_switches(self):
        for key, value in (("ADK_BUSY_INJECT", "all"), ("ADK_QUEUED_HEAD_INJECT", "1")):
            with self.subTest(key=key):
                features = read_json(REPOSITORY / FEATURES)
                features["env"][key] = value
                self.commit_features(features)
                with self.assertRaises(InstanceError):
                    self.prepare()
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
        self.assertEqual(observed["ADK_TURN_PRESENCE_TAIL"], "1")
        self.assertEqual(argv, ["-c"])
        for key in ("DATABASE_URL", "PGHOST"):
            with self.assertRaisesRegex(InstanceError, "inherited database"):
                child_environment(manifest, {key: ""})

    def test_live_config_reload_accepts_only_display_default_changes(self):
        display = {"tool_cards": {"default_level": "off", "default_thinking": False}}
        for enabled in (False, True):
            with self.subTest(enabled=enabled):
                self.instance_id = str(uuid.uuid4())
                selected = profile()
                if enabled:
                    selected["features"]["config_hot_reload"] = True
                manifest = self.prepare(selected)
                path = self.base / self.instance_id / "config/agentdesk.yaml"
                original = read_json(path)
                self.assertIs(original["config_hot_reload"], enabled)

                def check(tui_o, accepted, **other):
                    path.write_text(json.dumps({**original, **other, "tui_o": {**original["tui_o"], **tui_o}}))
                    if accepted:
                        self.assertEqual(validate(self.base, self.instance_id, {}), manifest)
                    else:
                        with self.assertRaisesRegex(InstanceError, "explicit config differs"):
                            validate(self.base, self.instance_id, {})

                check(display, enabled)
                check({"tool_cards": {"default_level": "off"}}, enabled)
                check({}, True)
                check({"tool_cards": {"enabled": False}}, False)
                check({"tool_cards": {**display["tool_cards"], "enabled": False}}, False)
                check(display, False, config_hot_reload=not enabled)
                check(display, False, server={**original["server"], "port": 1})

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
            ("manifest.json", lambda d: d["hosts"]["hc"].update(home=str(self.home / "foreign-hc"))),
            ("config/agentdesk.yaml", lambda d: d["database"].update(port=5432)),
            ("config/agentdesk.yaml", lambda d: d["agents"][0]["channels"]["claude"].update(id="999999999999999999")),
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
        self.assertNotEqual(observed["HOME"], manifest["hosts"]["hc"]["home"])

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
            self.assertNotIn("auth_profile", org["agents"][provider])
            self.assertNotIn("auth_profile", org["channels"]["by_id"][channel])
            agent = next(item for item in config["agents"] if item["provider"] == provider)
            self.assertNotIn("auth_profile", agent)
            self.assertNotIn("auth_profile", agent["channels"][provider])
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
        for key in ("tui_writer", "tui_turn"):
            disabled = copy.deepcopy(manifest)
            disabled["profile"]["features"][key] = False
            with self.subTest(disabled=key), self.assertRaises(Unevaluable):
                require_preconditions(disabled, self.witness(disabled))
        for key, value in (("ADK_INTAKE_ROUTING_MODE", "observe"), ("ADK_TURN_PRESENCE_TAIL", "0"),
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
