import re
import shlex
import unittest

from scripts.ci.script_check_registry import registry_text
from tests.test_ci_script_check_shards import REPO_ROOT, load_jobs


class ScriptCheckShardOwnership(unittest.TestCase):
    def test_relay_ratchets_run_once_per_pr_in_guards(self) -> None:
        hotfile, inflight = "Hotfile LOC ratchet guard (#3565)", "Inflight blind-save ratchet guard (#4259)"
        blocks = {"check_hotfile_ratchet.py": hotfile, "test_ratchet_admission": hotfile,
                  "check_inflight_blind_save_ratchet.py": inflight, "test_inflight_blind_save_ratchet": inflight}
        pattern = re.compile(r"\b(" + "|".join(map(re.escape, blocks)) + r")\b")

        def runs(args: list[str], name: str) -> bool:
            if args[:1] not in (["$PYTHON"], ["python3"], ["python"]) or {"|", "||", "&", "&&"} & set(args):
                return False
            if name.endswith(".py"):
                return args[1:2] != [] and (args[1] == name or args[1].endswith("/" + name))
            modules = [arg for prev, arg in zip(args[2:], args[3:]) if prev != "-k"]
            return args[1:3] == ["-m", "unittest"] and any(mod == name or mod.endswith("." + name) for mod in modules)

        owner, calls = None, []
        for line in registry_text(REPO_ROOT).splitlines():
            owner = (m := re.match(r'\s*if run_check (\S+) "(.*)"; then', line)) and m.groups() or owner
            names = pattern.findall(re.sub(r"(^|\s)#.*", "", line))
            args, target = [], False
            for tok in shlex.split(line, comments=True) if names else []:
                op = re.fullmatch(r"(?:\d*|&)[<>]{1,2}(&\d+|&-)?(\S*)", tok)
                if not (op or target):
                    args.append(tok)
                target = bool(op) and not any(op.groups())
            calls += [(name, owner, runs(args, name)) for name in names]
        for job_id, job in load_jobs().items():
            calls += [(name, ("workflow", job_id), False) for step in job.get("steps", [])
                      for name in pattern.findall(str(step.get("run", "")))]
        self.assertEqual(sorted(calls), sorted((name, ("guards", title), True) for name, title in blocks.items()))
