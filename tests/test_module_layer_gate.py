"""Contracts for the base-recomputing module-layer gate.

Each fixture is a git repository whose first commit is "main" (refs/remotes/origin/main); the
candidate is a later commit or the working tree. Only increases against that base may block.
"""
from __future__ import annotations

import ast
from hashlib import sha256
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))

from audit_maintainability.checks import module_layer_gate as gate  # noqa: E402
from audit_maintainability.checks import module_layer_baseline as provider  # noqa: E402
from audit_maintainability.checks.module_layer_baseline import BASELINE, _id  # noqa: E402
from scripts.ci.script_check_registry import registry_text

LAYERS = """schema_version = 1
rules = [{prefix="",layer="assembly",reason="fixture assembly"},
         {prefix="lower",layer="foundation",reason="fixture lower"},
         {prefix="upper",layer="assembly",reason="fixture upper"},
         {prefix="spare",layer="assembly",reason="fixture spare"}]
[layers]
foundation = 0
assembly = 1
"""
LOWER = "src/lib.rs::crate::lower"
UPPER = "src/lib.rs::crate::upper"
SPARE = "src/lib.rs::crate::spare"
LOCAL = {}


def source(lower_body, extra=""):
    return (f"mod lower {{ pub fn run() {{ {lower_body} }} }}\n"
            "mod upper { pub fn hit() {} }\nmod spare { pub fn hit() {} }\n" + extra)


class Repo:
    def __init__(self, root: Path):
        self.root = root

    def git(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "GITHUB_"))}
        result = subprocess.run(
            ["git", "-C", str(self.root), "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
             "-c", "commit.gpgsign=false", *args], capture_output=True, text=True, env=env)
        if result.returncode:
            raise AssertionError(result.stderr)
        return result.stdout.strip()

    def put(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def remove(self, relative):
        (self.root / relative).unlink()

    def commit(self, message="fixture"):
        self.git("add", "-A")
        self.git("commit", "-qm", message, "--allow-empty")
        return self.git("rev-parse", "HEAD")

    def main(self, sha=None):
        self.git("update-ref", "refs/remotes/origin/main", sha or self.git("rev-parse", "HEAD"))


class GateFixture(unittest.TestCase):
    def repo(self, lower_body="crate::upper::hit();", layers=LAYERS, extra=""):
        temporary = TemporaryDirectory(prefix="module-layer-gate-")
        self.addCleanup(temporary.cleanup)
        repo = Repo(Path(temporary.name))
        repo.git("init", "-q", "-b", "work")
        repo.put("Cargo.toml", '[package]\nname="fixture"\nversion="0.1.0"\nedition="2024"\n')
        repo.put("src/lib.rs", source(lower_body, extra))
        repo.put("scripts/audit_maintainability/layers.toml", layers)
        repo.main(repo.commit("main"))
        return repo

    def run_gate(self, repo, env=None):
        return gate.evaluate(repo.root, LOCAL if env is None else env)

    def codes(self, result):
        return sorted(e["code"] for e in result["errors"])

    def approval(self, repo, name, **tables):
        lines = ["schema_version = 1", f"issue = {int(name.split('-')[0])}", 'summary = "reviewed fixture approval"']
        for kind, rows in tables.items():
            lines.append(f"{kind} = [")
            lines.extend("  { " + ", ".join(f"{k} = {json.dumps(v)}" for k, v in row.items()) + " }," for row in rows)
            lines.append("]")
        repo.put(f"{gate.APPROVALS}/{name}.toml", "\n".join(lines) + "\n")

    def edge(self, result, source, target):
        rows = [r for r in result["draft"]["head"]["reverse_dependencies"] if r["source"] == source and r["target"] == target]
        self.assertEqual(len(rows), 1, rows)
        return rows[0]


class IncreaseAndDecrease(GateFixture):
    def test_new_reverse_debt_blocks(self):
        with mock.patch.object(subprocess, "run", wraps=subprocess.run) as run:
            repo = self.repo()
        commands = [call.args[0] for call in run.call_args_list if call.args[0][0] == "git"]
        self.assertLessEqual(len(commands), 5)
        self.assertFalse(any("config" in command for command in commands))
        self.assertEqual(repo.git("rev-parse", "origin/main"), repo.git("rev-parse", "HEAD"))
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit();"))
        repo.commit("candidate")
        result = self.run_gate(repo)
        self.assertIn("new-id", self.codes(result))
        self.assertIn("mode=local", result["summary"])

    def test_growth_of_existing_debt_blocks(self):
        repo = self.repo()
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::upper::hit();"))
        self.assertEqual(self.codes(self.run_gate(repo)), ["increase"])

    def test_decrease_and_unchanged_pass_and_report_the_reduction(self):
        repo = self.repo()
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", source(""))
        repo.commit("remove debt")
        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), [])
        self.assertIn("reverse 1 id/1 occ", result["summary"])

    def test_unchanged_comparison_projects_the_candidate_once(self):
        repo = self.repo(lower_body="crate::upper::hit(); crate::upper::absent();")
        calls, real = [], provider.project

        def counted(*args):
            calls.append(args)
            return real(*args)

        with mock.patch.object(provider, "project", counted), mock.patch.object(gate, "project", counted):
            result = self.run_gate(repo)
        self.assertEqual(self.codes(result), [], result["errors"])
        head = result["draft"]["head"]
        self.assertEqual(self.edge(result, LOWER, UPPER)["count"], 1)
        self.assertEqual(len(head["uncertainties"]), 1)
        self.assertEqual(head, result["draft"]["base"])
        self.assertEqual(len(calls), 1)

    def test_existing_gate_compares_public_glob_against_git_base(self):
        exported = "pub use hidden::nested::*; mod hidden { pub mod nested { pub struct First; } }"
        repo = self.repo(extra=exported)
        repo.put("src/lib.rs", source("crate::upper::hit();", exported.replace("First;", "First; pub struct Second;")))
        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), [], result["errors"])
        self.assertEqual([w["code"] for w in result["warnings"]], ["public-surface-growth"])
        self.assertEqual(result["extra"]["base_structure"]["public"]["src/lib.rs::crate"]["count"], 1)
        self.assertEqual(result["extra"]["measurement"]["structure"]["public"]["src/lib.rs::crate"]["count"], 2)

    def test_base_is_main_not_an_earlier_branch_commit(self):
        repo = self.repo()
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit();"))
        repo.commit("debt on the branch")
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit();", "// later\n"))
        repo.commit("unrelated follow-up")
        self.assertIn("new-id", self.codes(self.run_gate(repo)))


class StructureSeverity(GateFixture):
    def audit(self, repo):
        from audit_maintainability.checks import module_layers
        env = {"GITHUB_ACTIONS": "false", gate.BASE_ENV: "", "GITHUB_STEP_SUMMARY": ""}
        with mock.patch.object(module_layers.common, "REPO_ROOT", repo.root), mock.patch.dict(os.environ, env):
            return list(module_layers.CHECK.runner(set()))

    def test_hub_and_public_growth_only_warn(self):
        layers = LAYERS.replace("rules = [", 'rules = [{prefix="config",layer="foundation",reason="fixture config"},')
        config = "mod config { pub fn get() {} }\n"
        repo = self.repo("", layers, config)
        repo.put("src/lib.rs", source("crate::config::get();", config + "pub struct Added;"))
        summary, hub, public = self.audit(repo)
        self.assertIn("errors=0 warnings=2;", summary.message)
        self.assertEqual((hub.severity, hub.extra["code"]), ("warn", "hub-neighborhood-growth"))
        self.assertIn("fan-in grew from 0 to 1; two-hop-in grew from 0 to 1", hub.message)
        self.assertEqual((public.severity, public.extra["code"]), ("warn", "public-surface-growth"))
        self.assertIn("public symbols grew from 0 to 1", public.message)

    def test_new_production_giant_only_warns(self):
        repo = self.repo("")
        repo.put("src/lib.rs", "".join(f"fn item{i}() {{}}\n" for i in range(1000)))
        summary, giant = self.audit(repo)
        self.assertIn("errors=0 warnings=1;", summary.message)
        self.assertEqual((giant.severity, giant.extra["code"], giant.file), ("warn", "new-giant-file", "src/lib.rs"))
        self.assertIn("new production giant: 1000 lines (threshold 1000)", giant.message)

    def test_new_cycle_still_blocks(self):
        repo = self.repo("")
        repo.put("src/lib.rs", "mod upper { pub fn hit() { crate::spare::hit(); } }"
                               "mod spare { pub fn hit() { crate::upper::hit(); } }")
        summary, *cycle = self.audit(repo)
        self.assertIn("errors=2 warnings=0;", summary.message)
        self.assertEqual([(row.severity, row.extra["code"]) for row in cycle],
                         [("error", "new-cyclic-dependency"), ("error", "largest-cycle-files-growth")])

    def test_unresolved_public_glob_still_blocks_alongside_growth(self):
        repo = self.repo("")
        repo.put("src/lib.rs", source("", "pub use external::*; pub struct Added;"))
        summary, *findings = self.audit(repo)
        self.assertIn("errors=1 ", summary.message)
        self.assertEqual({item.extra["code"]: item.severity for item in findings if item.extra["section"] == "structure"},
                         {"public-surface-growth": "warn", "unknown-public-glob": "error"})


class Approvals(GateFixture):
    def new_spare_debt(self, calls=1):
        repo = self.repo()
        repo.put("src/lib.rs", source("crate::upper::hit();" + " crate::spare::hit();" * calls))
        row = self.edge(self.run_gate(repo), LOWER, SPARE)
        return repo, row

    def increase(self, row, max_count, reason="accepted-debt"):
        return {"section": "reverse_dependencies", "id": row["id"], "source": row["source"],
                "target": row["target"], "kind": row["kind"], "max_count": max_count, "reason": reason}

    def test_approved_increase_passes_and_ceiling_is_exact(self):
        repo, row = self.new_spare_debt()
        self.approval(repo, "8131-spare", increase=[self.increase(row, 1)])
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit(); crate::spare::hit();"))
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-exceeded", "new-id"])

    def test_approval_for_another_debt_does_not_admit(self):
        repo, row = self.new_spare_debt()
        other = {**row, "target": UPPER, "id": _id("edge", LOWER, UPPER, row["kind"])}
        self.approval(repo, "8131-other", increase=[self.increase(other, 5)])
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-unused", "new-id"])

    def test_unused_and_placeholder_approvals_fail(self):
        repo = self.repo()
        row = {"source": LOWER, "target": UPPER, "kind": "path", "id": _id("edge", LOWER, UPPER, "path")}
        self.approval(repo, "8131-unused", increase=[self.increase(row, 3)])
        self.assertIn("approval-unused", self.codes(self.run_gate(repo)))
        repo.put(f"{gate.APPROVALS}/8131-todo.toml", 'schema_version = 1\nissue = 8131\nsummary = "TODO: why"\n')
        self.assertIn("approval-invalid", self.codes(self.run_gate(repo)))

    def test_landed_approval_is_inert_and_immutable(self):
        repo, row = self.new_spare_debt()
        self.approval(repo, "8131-landed", increase=[self.increase(row, 2)])
        self.approval(repo, "8132-other")
        landed = repo.commit("land debt with approval")
        repo.main(landed)
        with mock.patch.object(subprocess, "Popen", wraps=subprocess.Popen) as children:
            _, files, errors = gate._load_approvals(repo.root, landed)
        self.assertEqual((files, errors), ([], []))
        commands = [call.args[0] for call in children.call_args_list if call.args[0][0] == "git"]
        shows = sum("show" in cmd for cmd in commands)
        batches = sum("cat-file" in cmd and "--batch" in cmd for cmd in commands)
        self.assertEqual((shows, batches), (0, 1))
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit(); crate::spare::hit();"))
        self.assertEqual(self.codes(self.run_gate(repo)), ["increase"])
        repo.put("src/lib.rs", source("crate::upper::hit();"))
        cleared = repo.commit("remove the approved debt")
        repo.main(cleared)
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit();"))
        self.assertEqual(self.codes(self.run_gate(repo)), ["new-id"])
        repo.remove(f"{gate.APPROVALS}/8131-landed.toml")
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-immutable", "new-id"])

    def test_readding_a_deleted_landed_approval_is_refused(self):
        repo, row = self.new_spare_debt()
        self.approval(repo, "8131-landed", increase=[self.increase(row, 1)])
        repo.main(repo.commit("land"))
        text = (repo.root / gate.APPROVALS / "8131-landed.toml").read_text()
        repo.put(f"{gate.APPROVALS}/8131-landed.toml", text + "# edited\n")
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-immutable"])

    def test_move_needs_approval_and_increase_applies_after_normalization(self):
        repo = self.repo()
        moved = "mod lower {{ pub mod inner {{ pub fn run() {{ {} }} }} }}\nmod upper {{ pub fn hit() {{}} }}\nmod spare {{ pub fn hit() {{}} }}\n"
        repo.put("src/lib.rs", moved.format("crate::upper::hit();"))
        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), ["new-id"])
        old = _id("edge", LOWER, UPPER, "path")
        new = self.edge(result, LOWER + "::inner", UPPER)
        move = {"section": "reverse_dependencies", "old_id": old, "new_id": new["id"], "reason": "split lower"}
        self.approval(repo, "8131-move", move=[move])
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", moved.format("crate::upper::hit(); crate::upper::hit();"))
        self.assertEqual(self.codes(self.run_gate(repo)), ["increase"])
        self.approval(repo, "8131-move", move=[move], increase=[self.increase(new, 2)])
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", moved.format("crate::upper::hit(); crate::upper::hit(); crate::upper::hit();"))
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-exceeded", "increase"])

    def test_spare_ceiling_is_not_a_reduction_beside_a_kept_glob(self):
        repo = self.repo(lower_body="use crate::upper::*;")
        repo.put("src/lib.rs", source("use crate::upper::*; crate::upper::hit();"))
        row = self.edge(self.run_gate(repo), LOWER, UPPER)
        self.approval(repo, "8131-glob", increase=[self.increase(row, 2)])
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", source("use crate::upper::*;" + " crate::upper::hit();" * 3))
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-exceeded", "new-id"])

    def test_draft_names_the_moved_destination_of_a_blocked_increase(self):
        repo = self.repo()
        moved = "mod lower {{ pub mod inner {{ pub fn run() {{ {} }} }} }}\nmod upper {{ pub fn hit() {{}} }}\nmod spare {{ pub fn hit() {{}} }}\n"
        repo.put("src/lib.rs", moved.format("crate::upper::hit(); crate::upper::hit();"))
        new = self.edge(self.run_gate(repo), LOWER + "::inner", UPPER)
        self.approval(repo, "8131-move", move=[{"section": "reverse_dependencies", "old_id": _id("edge", LOWER, UPPER, "path"),
                                                 "new_id": new["id"], "reason": "split lower"}])
        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), ["increase"])
        text = gate.draft_approval(result, "8131-draft")
        self.assertIn(f'id = "{new["id"]}", source = "{LOWER}::inner"', text)
        self.assertIn("max_count = 2", text)
        repo.put(f"{gate.APPROVALS}/8131-draft.toml", text.replace("TODO: 승인 사유를 리뷰받을 문장으로 쓴다", "reviewed"))
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        repo.put("src/lib.rs", moved.format("crate::upper::hit();" * 3))
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-exceeded", "increase"])

    def test_cross_section_move_is_refused(self):
        repo = self.repo(layers=LAYERS.replace(']\n[layers]', ']\nunclassified = [{prefix="mixed",reason="fixture"}]\n[layers]'),
                         extra="mod mixed { pub fn hit() {} }\n")
        repo.put("src/lib.rs", source("", "mod mixed { pub fn hit() { crate::upper::hit(); } }\n"))
        head = self.run_gate(repo)["draft"]["head"]
        indeterminate = head["indeterminate_dependencies"][0]["id"]
        self.approval(repo, "8131-cross", move=[{"section": "reverse_dependencies", "old_id": _id("edge", LOWER, UPPER, "path"),
                                                  "new_id": indeterminate, "reason": "moved into mixed"}])
        self.assertIn("approval-move", self.codes(self.run_gate(repo)))

    def test_hidden_reverse_is_not_approvable(self):
        repo = self.repo()
        repo.put("src/lib.rs", source("crate::upper::absent();"))
        result = self.run_gate(repo)
        self.assertIn("hidden-reverse", self.codes(result))
        uncertainty = result["draft"]["head"]["uncertainties"]
        self.approval(repo, "8131-hidden", increase=[{"section": "uncertainties", "id": row["id"], "max_count": row["count"],
                                                      "reason": "accepted-debt"} for row in uncertainty])
        self.assertIn("hidden-reverse", self.codes(self.run_gate(repo)))

    def test_moving_a_shrunk_reverse_edge_with_its_glob_stays_hidden_reverse(self):
        rest = "mod spare { pub fn hit() {} }\n"
        for name, before, after in (
                ("source", "mod lower { pub fn run() { use crate::upper::*; crate::upper::hit(); crate::upper::hit(); } }\n"
                           "mod upper { pub fn hit() {} }\n",
                 "mod lower { pub mod inner { pub fn run() { use crate::upper::*; crate::upper::hit(); } } }\n"
                 "mod upper { pub fn hit() {} }\n"),
                ("target", "mod lower { pub fn run() { use crate::upper::*; crate::upper::hit(); crate::upper::hit(); } }\n"
                           "mod upper { pub fn hit() {} }\n",
                 "mod lower { pub fn run() { use crate::upper::inner::*; crate::upper::inner::hit(); } }\n"
                 "mod upper { pub mod inner { pub fn hit() {} } }\n")):
            with self.subTest(name):
                repo = self.repo()
                repo.put("src/lib.rs", before + rest)
                repo.commit("main with a glob beside the reverse edge")
                repo.main()
                base = self.run_gate(repo)["draft"]["head"]
                repo.put("src/lib.rs", after + rest)
                head = self.run_gate(repo)["draft"]["head"]
                move = [{"section": section, "old_id": base[section][0]["id"], "new_id": head[section][0]["id"], "reason": "moved"}
                        for section in ("reverse_dependencies", "uncertainties")]
                self.approval(repo, "8131-move", move=move)
                self.assertIn("hidden-reverse", self.codes(self.run_gate(repo)))
        repo = self.repo(lower_body="crate::upper::hit(); crate::upper::hit();")
        repo.put("src/lib.rs", "mod lower { pub mod inner { pub fn run() { crate::upper::inner::hit(); crate::nowhere::run(); } } }\n"
                               "mod upper { pub mod inner { pub fn hit() {} } }\n" + rest)
        new = self.edge(self.run_gate(repo), LOWER + "::inner", UPPER + "::inner")
        self.approval(repo, "8131-move", move=[{"section": "reverse_dependencies", "old_id": _id("edge", LOWER, UPPER, "path"),
                                                 "new_id": new["id"], "reason": "moved"}])
        self.assertEqual(self.codes(self.run_gate(repo)), ["new-id"])

    def test_moved_shrunk_source_blocks_indeterminate_growth_like_an_unmoved_one(self):
        layers = LAYERS.replace("]\n[layers]", ']\nunclassified = [{prefix="mixed",reason="fixture"}]\n[layers]')
        tail = "mod mixed { pub fn hit() {} }\nmod spare { pub fn hit() {} }\n"
        before = lambda body: "mod lower { pub fn run() { " + body + " } }\nmod upper { pub fn hit() {} }\n" + tail
        after = lambda body: ("mod lower { pub mod inner { pub fn run() { " + body + " } } }\n"
                              "mod upper { pub mod inner { pub fn hit() {} } }\n" + tail)
        up, inner, mixed = "crate::upper::hit(); ", "crate::upper::inner::hit(); ", "crate::mixed::hit(); "
        for name, base_body, head_body, sections, expected in (
                ("new", up * 2, inner + mixed, ("reverse_dependencies",), ["new-id"]),
                ("moved-growth", up * 2 + mixed, inner + mixed * 2, ("reverse_dependencies", "indeterminate_dependencies"), ["increase"]),
                ("not-shrunk", up * 2, inner * 2 + mixed, ("reverse_dependencies",), [])):
            with self.subTest(name):
                repo = self.repo(layers=layers, extra="mod mixed { pub fn hit() {} }\n")
                repo.put("src/lib.rs", before(base_body))
                repo.commit("main")
                repo.main()
                base = self.run_gate(repo)["draft"]["head"]
                repo.put("src/lib.rs", after(head_body))
                head = self.run_gate(repo)["draft"]["head"]
                self.approval(repo, "8131-move", move=[{"section": s, "old_id": base[s][0]["id"], "new_id": head[s][0]["id"],
                                                        "reason": "moved"} for s in sections])
                result = self.run_gate(repo)
                self.assertEqual([(e["code"], e["section"]) for e in result["errors"]],
                                 [(code, "indeterminate_dependencies") for code in expected])
                if not expected:
                    self.assertIn(("new-id", "indeterminate_dependencies"), {(w["code"], w["section"]) for w in result["warnings"]})

    def test_draft_approval_lists_blocking_increases_and_needs_review(self):
        repo, row = self.new_spare_debt()
        result = self.run_gate(repo)
        text = gate.draft_approval(result, "8131-draft")
        repo.put(f"{gate.APPROVALS}/8131-draft.toml", text)
        self.assertIn(row["id"], text)
        self.assertIn("approval-invalid", self.codes(self.run_gate(repo)))
        repo.put(f"{gate.APPROVALS}/8131-draft.toml", text.replace("TODO: 승인 사유를 리뷰받을 문장으로 쓴다", "reviewed"))
        self.assertEqual(self.codes(self.run_gate(repo)), [])


class Admission(GateFixture):
    UNCLASSIFIED = LAYERS.replace(',\n         {prefix="spare",layer="assembly",reason="fixture spare"}]', "]").replace(
        "]\n[layers]", ']\nunclassified = [{prefix="spare",reason="fixture"}]\n[layers]')

    def admitted(self, layers=LAYERS, calls=1):
        repo = self.repo("crate::spare::hit();", layers=self.UNCLASSIFIED)
        repo.put("scripts/audit_maintainability/layers.toml", layers)
        repo.put("src/lib.rs", source("crate::spare::hit();" * calls))
        before = self.run_gate(repo)
        row = self.edge(before, LOWER, SPARE)
        self.approval(repo, "8131-admit", increase=[{**{k: row[k] for k in ("id", "source", "target", "kind")},
                                                     "section": "reverse_dependencies", "max_count": calls,
                                                     "reason": "admit-classification"}])
        return repo, before

    def test_exact_indeterminate_transition_is_admitted(self):
        repo, before = self.admitted()
        self.assertIn("new-id", self.codes(before))
        self.assertEqual(self.codes(self.run_gate(repo)), [])

    def test_admission_refuses_known_layer_or_rank_change_and_growth(self):
        for name, layers, calls in (
                ("known-layer", LAYERS.replace('prefix="upper",layer="assembly"', 'prefix="upper",layer="foundation"'), 1),
                ("rank", LAYERS.replace("assembly = 1", "assembly = 2"), 1), ("growth", LAYERS, 2)):
            with self.subTest(name):
                repo, _ = self.admitted(layers, calls)
                self.assertIn("approval-admit", self.codes(self.run_gate(repo)))


class LayerRules(GateFixture):
    def test_declassification_needs_reclassify_and_unused_reclassify_fails(self):
        repo = self.repo()
        repo.put("scripts/audit_maintainability/layers.toml",
                 LAYERS.replace(']\n[layers]', ']\nunclassified = [{prefix="spare",reason="fixture"}]\n[layers]'))
        self.assertEqual(self.codes(self.run_gate(repo)), ["declassified"])
        self.approval(repo, "8131-spare", reclassify=[{"prefix": "spare", "reason": "spare has no owner yet"}])
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        self.approval(repo, "8131-spare", reclassify=[{"prefix": "spare", "reason": "r"}, {"prefix": "upper", "reason": "r"}])
        self.assertEqual(self.codes(self.run_gate(repo)), ["approval-unused"])

    def test_mapping_only_reduction_needs_reclassify(self):
        repo = self.repo()
        repo.put("scripts/audit_maintainability/layers.toml", LAYERS.replace('prefix="lower",layer="foundation"', 'prefix="lower",layer="assembly"'))
        self.assertEqual(self.codes(self.run_gate(repo)), ["mapping-reduction"])
        self.approval(repo, "8131-lower", reclassify=[{"prefix": "lower", "reason": "lower orchestrates"}])
        self.assertEqual(self.codes(self.run_gate(repo)), [])

    def test_reverse_shaped_unresolved_reference_blocks_until_approved(self):
        repo = self.repo(lower_body="")
        repo.put("src/lib.rs", source("crate::upper::absent();"))
        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), ["unresolved-reverse"])
        row = next(e for e in result["errors"] if e["code"] == "unresolved-reverse")
        self.approval(repo, "8131-unresolved", increase=[{"section": "uncertainties", "id": row["id"], "max_count": row["count"],
                                                          "reason": "accepted-debt"}])
        self.assertEqual(self.codes(self.run_gate(repo)), [])

    def test_tombstone_blocks_resurrection_but_coexists_before_removal(self):
        repo = self.repo()
        repo.put(BASELINE, "{}\n")
        self.assertEqual(self.codes(self.run_gate(repo)), ["tombstone"])
        repo.main(repo.commit("baseline still on main (before B2)"))
        self.assertEqual(self.codes(self.run_gate(repo)), [])


class BaseResolution(GateFixture):
    member_manifest = "crates/store/Cargo.toml"

    def add_workspace_member(self, repo):
        manifest = (repo.root / "Cargo.toml").read_text("utf-8")
        repo.put("Cargo.toml", manifest + '\n[workspace]\nmembers = ["crates/store"]\n'
                 '[dependencies]\nstore = { path = "crates/store" }\n')
        repo.put(self.member_manifest, '[package]\nname = "store"\nversion = "0.1.0"\nedition = "2024"\n'
                 '[lib]\npath = "../../src/store_lib.rs"\n')
        repo.put("src/store_lib.rs", "pub mod upper { pub fn hit() {} }\n")

    def workspace_base(self):
        repo = self.repo("store::upper::hit();")
        self.add_workspace_member(repo)
        base = repo.commit("workspace base with existing reverse debt")
        repo.main(base)
        return repo, base

    def push_env(self, repo, base):
        return self.ci(repo, "push", {"ref": "refs/heads/main", "before": base})

    def diagnostic_snapshot(self, repo, base, output):
        script = ROOT / "scripts/audit_maintainability/checks/module_layer_baseline.py"
        return subprocess.run([sys.executable, str(script), "--repo", str(repo.root),
                               "--input-sha", base, "--output", str(output)],
                              capture_output=True, text=True, check=False)

    def test_workspace_snapshot_keeps_existing_debt_after_empty_commit(self):
        repo, base = self.workspace_base()
        repo.commit("empty follow-up")
        result = self.run_gate(repo, self.push_env(repo, base))
        self.assertEqual(self.codes(result), [], result["errors"])
        debt = result["draft"]["base"]["reverse_dependencies"]
        self.assertEqual([(row["source"], row["target"]) for row in debt],
                         [(LOWER, "src/store_lib.rs::crate::upper")])
        self.assertEqual(debt, result["draft"]["head"]["reverse_dependencies"])

    def test_workspace_snapshot_reports_only_the_new_reverse_dependency(self):
        repo, base = self.workspace_base()
        repo.put("src/lib.rs", source("store::upper::hit(); crate::spare::hit();"))
        repo.commit("add real reverse debt")
        result = self.run_gate(repo, self.push_env(repo, base))
        self.assertEqual(self.codes(result), ["new-id"], result["errors"])
        self.assertEqual(result["errors"][0]["id"], self.edge(result, LOWER, SPARE)["id"])

    def test_base_archive_is_restored_from_a_file_into_the_dependency_verdict(self):
        repo, base = self.workspace_base()
        repo.put("src/lib.rs", source("store::upper::hit(); crate::spare::hit();"))
        repo.commit("add real reverse debt")
        archives, run = [], subprocess.run

        def recording_run(command, *args, **kwargs):
            if "archive" in command:
                archives.append(kwargs)
            return run(command, *args, **kwargs)

        gate.subprocess.run = recording_run
        self.addCleanup(setattr, gate.subprocess, "run", run)
        result = self.run_gate(repo, self.push_env(repo, base))
        self.assertTrue(archives)
        self.assertTrue(all(hasattr(kwargs.get("stdout"), "fileno") for kwargs in archives), archives)
        self.assertEqual(self.codes(result), ["new-id"], result["errors"])
        self.assertEqual([(row["source"], row["target"]) for row in result["draft"]["base"]["reverse_dependencies"]],
                         [(LOWER, "src/store_lib.rs::crate::upper")])

    def test_ci_refuses_a_candidate_with_only_a_dirty_member_manifest(self):
        repo, base = self.workspace_base()
        repo.commit("empty follow-up")
        manifest = (repo.root / self.member_manifest).read_text("utf-8")
        repo.put(self.member_manifest, manifest.replace('"0.1.0"', '"0.1.1"'))
        result = self.run_gate(repo, self.push_env(repo, base))
        self.assertEqual(self.codes(result), ["gate-unavailable"], result["errors"])
        self.assertIn("differs from HEAD in measured paths", result["summary"])

    def test_workspace_snapshot_remeasures_despite_an_unversioned_base_cache(self):
        repo, base = self.workspace_base()
        result = self.run_gate(repo)
        original = result["draft"]["base"]
        self.assertEqual(len(original["reverse_dependencies"]), 1)
        old_key = sha256(gate._json([base, gate.code_hash(repo.root), sys.version]).encode()).hexdigest()
        old_cache = gate._cache_path(repo.root, old_key)
        old_cache.parent.mkdir(parents=True)
        stale = {"payload": dict(original, reverse_dependencies=[]), "layers_of": {}, "ranks": {}}
        stale_json = json.dumps(stale)
        old_cache.write_text(stale_json, encoding="utf-8")
        repo.commit("empty follow-up")

        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), [], result["errors"])
        self.assertEqual(result["draft"]["base"]["reverse_dependencies"], original["reverse_dependencies"])
        self.assertEqual(old_cache.read_text("utf-8"), stale_json)
        [new_cache] = set(old_cache.parent.glob("*.json")) - {old_cache}
        self.assertEqual(json.loads(new_cache.read_text("utf-8"))["payload"], original)

    def test_workspace_candidate_can_compare_against_base_without_crates(self):
        repo = self.repo()
        base = repo.git("rev-parse", "HEAD")
        self.add_workspace_member(repo)
        repo.commit("add workspace member")
        result = self.run_gate(repo, self.push_env(repo, base))
        self.assertEqual(self.codes(result), [], result["errors"])
        self.assertEqual([w["code"] for w in result["warnings"] if w["section"] == "structure"],
                         ["public-surface-growth"] * 2)
        self.assertEqual(len(result["draft"]["base"]["reverse_dependencies"]), 1)

    def test_diagnostic_snapshot_refuses_tracked_member_manifest_drift(self):
        repo, base = self.workspace_base()
        output = repo.root / "snapshot.json"
        clean = self.diagnostic_snapshot(repo, base, output)
        self.assertEqual(clean.returncode, 0, clean.stderr)
        saved = output.read_bytes()
        manifest = (repo.root / self.member_manifest).read_text("utf-8")
        repo.put(self.member_manifest, manifest.replace('"0.1.0"', '"0.1.1"'))
        refused = self.diagnostic_snapshot(repo, base, output)
        self.assertEqual(refused.returncode, 2, refused.stderr)
        self.assertIn("input SHA does not match", refused.stderr)
        self.assertEqual(output.read_bytes(), saved)

    def test_diagnostic_snapshot_refuses_untracked_crate_manifest(self):
        repo, base = self.workspace_base()
        repo.put("crates/unrecorded/Cargo.toml", '[package]\nname = "unrecorded"\nversion = "0.1.0"\n')
        output = repo.root / "snapshot.json"
        refused = self.diagnostic_snapshot(repo, base, output)
        self.assertEqual(refused.returncode, 2, refused.stderr)
        self.assertIn("untracked source files", refused.stderr)
        self.assertFalse(output.exists())

    def pull_request(self):
        repo = self.repo()
        base = repo.git("rev-parse", "HEAD")
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit();"))
        head = repo.commit("pr")
        repo.git("checkout", "-q", "--detach", base)
        repo.git("merge", "--no-ff", "-qm", "merge", head)
        return repo, base, head

    def ci(self, repo, event, payload, **extra):
        directory = TemporaryDirectory(prefix="module-layer-gate-event-")
        self.addCleanup(directory.cleanup)
        path = Path(directory.name) / "event.json"
        path.write_text(json.dumps(payload))
        return {"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": event, "GITHUB_EVENT_PATH": str(path), **extra}

    def test_pull_request_base_is_first_parent_and_validated(self):
        repo, base, head = self.pull_request()
        env = self.ci(repo, "pull_request", {"pull_request": {"head": {"sha": head}, "base": {"sha": base}}})
        self.assertEqual(gate.resolve_base(repo.root, env)["base"], base)
        result = self.run_gate(repo, env)
        self.assertIn("new-id", self.codes(result))
        self.assertIn("mode=pull_request", result["summary"])
        wrong = self.ci(repo, "pull_request", {"pull_request": {"head": {"sha": base}, "base": {"sha": base}}})
        self.assertEqual(self.codes(self.run_gate(repo, wrong)), ["gate-unavailable"])
        repo.git("checkout", "-q", head)
        self.assertEqual(self.codes(self.run_gate(repo, env)), ["gate-unavailable"])

    def test_push_compares_with_before(self):
        repo, base, _ = self.pull_request()
        merged = repo.git("rev-parse", "HEAD")
        env = self.ci(repo, "push", {"ref": "refs/heads/main", "before": base})
        self.assertEqual(gate.resolve_base(repo.root, env)["base"], base)
        self.assertIn("new-id", self.codes(self.run_gate(repo, env)))
        for payload in ({"ref": "refs/heads/main", "before": merged}, {"ref": "refs/heads/other", "before": base},
                        {"ref": "refs/heads/main", "before": "0" * 40}):
            with self.subTest(payload=payload):
                self.assertEqual(self.codes(self.run_gate(repo, self.ci(repo, "push", payload))), ["gate-unavailable"])

    def test_ci_refuses_base_override(self):
        repo, base, head = self.pull_request()
        env = self.ci(repo, "pull_request", {"pull_request": {"head": {"sha": head}, "base": {"sha": base}}},
                      MODULE_LAYER_BASE_REF="HEAD")
        result = self.run_gate(repo, env)
        self.assertEqual(self.codes(result), ["gate-unavailable"])
        self.assertIn("refused in CI", result["summary"])

    def test_ci_refuses_a_dirty_candidate(self):
        repo, base, head = self.pull_request()
        repo.put("src/lib.rs", source(""))
        env = self.ci(repo, "pull_request", {"pull_request": {"head": {"sha": head}, "base": {"sha": base}}})
        self.assertEqual(self.codes(self.run_gate(repo, env)), ["gate-unavailable"])

    def test_dispatch_is_self_comparison(self):
        repo, _, _ = self.pull_request()
        env = self.ci(repo, "workflow_dispatch", {})
        chosen = gate.resolve_base(repo.root, env)
        self.assertEqual((chosen["mode"], chosen["base"]), ("self", chosen["head"]))

    def test_local_override_must_be_on_main_and_main_is_required(self):
        repo = self.repo()
        main = repo.git("rev-parse", "HEAD")
        repo.put("src/lib.rs", source("crate::upper::hit(); crate::spare::hit();"))
        branch = repo.commit("branch")
        self.assertEqual(gate.resolve_base(repo.root, {})["base"], main)
        self.assertEqual(self.codes(self.run_gate(repo, {"MODULE_LAYER_BASE_REF": branch})), ["gate-unavailable"])
        self.assertEqual(gate.resolve_base(repo.root, {"MODULE_LAYER_BASE_REF": main})["base"], main)
        repo.git("update-ref", "-d", "refs/remotes/origin/main")
        self.assertEqual(self.codes(self.run_gate(repo)), ["gate-unavailable"])


class AnalyzerChange(GateFixture):
    def test_code_hash_matches_individual_git_queries_in_two_processes(self):
        repo = self.repo()

        def individual_hash(rev):
            parts = []
            for path in gate.MEASURING_CODE:
                if rev is None:
                    blob = repo.git("hash-object", path) if (repo.root / path).is_file() else "missing"
                else:
                    args = ["git", "-C", str(repo.root), "rev-parse", "-q", "--verify", f"{rev}:{path}"]
                    result = subprocess.run(args, capture_output=True, text=True)
                    blob = result.stdout.strip() or "missing"
                parts.append((path, blob))
            return sha256(provider._json(parts).encode()).hexdigest()

        empty = individual_hash(None)
        with mock.patch.object(subprocess, "Popen", wraps=subprocess.Popen) as children:
            self.assertEqual(gate.code_hash(repo.root), empty)
        children.assert_not_called()

        modified, deleted, added = gate.MEASURING_CODE[1:4]
        for path in gate.MEASURING_CODE:
            if path != added:
                repo.put(path, path)
        base = repo.commit()
        repo.put(modified, "working tree")
        repo.remove(deleted)
        repo.put(added, "new file")
        expected = {rev: individual_hash(rev) for rev in (None, base)}
        with mock.patch.object(subprocess, "Popen", wraps=subprocess.Popen) as children:
            actual = {rev: gate.code_hash(repo.root, rev) for rev in expected}
        self.assertEqual(actual, expected)
        self.assertLessEqual(sum(call.args[0][0] == "git" for call in children.call_args_list), 2)

        for rev, digest in expected.items():
            count = len(gate.MEASURING_CODE) - 1 if rev is None else len(gate.MEASURING_CODE)
            row = "0" * len(base) + "\n"
            for rc, output in ((1, row * count), (0, row * (count - 1)), (0, "bad missing\n" * count)):
                with self.subTest(rev=rev, rc=rc, output=output[:12]), mock.patch.object(
                        subprocess, "run", wraps=subprocess.run) as run:
                    failure = subprocess.CompletedProcess(["git"], rc, output, "")
                    run.side_effect = [failure] + [mock.DEFAULT] * count
                    self.assertEqual(gate.code_hash(repo.root, rev), digest)

    def test_measuring_code_change_that_moves_reverse_debt_needs_approval(self):
        repo = self.repo()
        scripts = repo.root / "scripts"
        for path in (ROOT / "scripts").glob("*.py"):
            shutil.copy2(path, scripts / path.name)
        shutil.copytree(ROOT / "scripts/audit_maintainability/checks", scripts / "audit_maintainability/checks",
                        ignore=shutil.ignore_patterns("__pycache__"))
        for name in ("__init__.py", "common.py", "rust_accessor_scan.py"):
            shutil.copy2(ROOT / "scripts/audit_maintainability" / name, scripts / "audit_maintainability" / name)
        (scripts / "ci").mkdir()
        shutil.copy2(ROOT / "scripts/ci/rust_test_sources.py", scripts / "ci/rust_test_sources.py")
        provider = scripts / "audit_maintainability/checks/module_layer_baseline.py"
        real = provider.read_text()
        provider.write_text(real + "\n_real_baseline = baseline\n\ndef baseline(*args):\n"
                            "    out = _real_baseline(*args)\n    out['reverse_dependencies'] = []\n    return out\n")
        repo.main(repo.commit("main measures no reverse debt"))
        provider.write_text(real)
        result = self.run_gate(repo)
        self.assertEqual(self.codes(result), ["analyzer-change"])
        error = result["errors"][0]
        self.assertEqual((error["reverse_removed"], error["reverse_added"]), (0, 1))
        self.approval(repo, "8131-analyzer", analyzer=[{"digest": error["digest"], "reverse_removed": 0, "reverse_added": 1,
                                                        "reason": "restore the real measurement"}])
        self.assertEqual(self.codes(self.run_gate(repo)), [])
        self.assertIn("analyzer: changed(reverse -0/+1)", self.run_gate(repo)["summary"])

    def test_measuring_code_list_covers_its_local_imports(self):
        listed = set(gate.MEASURING_CODE)
        comparison = {"scripts/audit_maintainability/checks/module_layer_gate.py",
                      "scripts/audit_maintainability/checks/module_layer_ratchet.py"}
        for path in gate.MEASURING_CODE:
            package = Path(path).parent
            for node in ast.walk(ast.parse((ROOT / path).read_text("utf-8"))):
                names = []
                if isinstance(node, ast.ImportFrom):
                    if node.level:
                        base = package
                        for _ in range(node.level - 1):
                            base = base.parent
                        names = [str(base / (node.module or "").replace(".", "/")) if node.module else
                                 str(base / alias.name) for alias in node.names]
                    elif node.module:
                        names = ["scripts/" + node.module.removeprefix("scripts.").replace(".", "/")]
                elif isinstance(node, ast.Import):
                    names = ["scripts/" + alias.name.replace(".", "/") for alias in node.names]
                for name in names:
                    candidate = name + ".py"
                    if (ROOT / candidate).is_file() and candidate not in comparison:
                        self.assertIn(candidate, listed, f"{path} imports {candidate}")
            for parent in Path(path).parents:
                if (ROOT / parent / "__init__.py").is_file():
                    self.assertIn(f"{parent}/__init__.py", listed, f"importing {path} runs {parent}/__init__.py")


class RequiredPath(unittest.TestCase):
    def test_audit_runs_for_every_pull_request_but_not_in_self_test_only_runs(self):
        from ci import script_check_inputs as inputs
        env = {"GITHUB_EVENT_NAME": "pull_request", "SCRIPT_CHECK_CHANGES_RESULT": "success",
               "SCRIPT_CHECK_CHANGED_FILES": json.dumps(["docs/README.md"])}
        self.assertNotIn("Maintainability audit", inputs.skipped_checks(env))
        self.assertNotIn("Maintainability audit", inputs.SELF_TEST_INPUTS)
        text = registry_text(ROOT)
        self.assertIn('run_check contracts "Maintainability audit"', text)
        self.assertIn('"$PYTHON" scripts/audit_maintainability.py --check', text)
        self.assertIn("tests.test_module_layer_gate", text)
        self.assertIn("tests.test_structure_ratchet tests.test_structure_public", text)

    def test_module_layers_check_stays_a_hard_gate_that_uses_this_gate(self):
        from audit_maintainability.checks import module_layers
        self.assertTrue(module_layers.CHECK.hard_gate)
        self.assertIn("module_layer_gate import evaluate", (ROOT / "scripts/audit_maintainability/checks/module_layers.py").read_text())


if __name__ == "__main__":
    unittest.main()
