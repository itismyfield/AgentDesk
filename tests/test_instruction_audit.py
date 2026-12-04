from __future__ import annotations

import gzip
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from scripts import instruction_audit as audit


def view(*blobs: audit.Blob, paths=()) -> audit.Snapshot:
    return audit.Snapshot("abc123", "git", list(blobs), {b.path for b in blobs} | set(paths))


class InstructionInventoryTests(unittest.TestCase):
    def test_inventory_separates_prose_rules_skills_and_executable_inputs(self):
        cases = {
            "AGENTS.md": ("primary", "instructions"),
            ".cursor/rules/review.mdc": ("primary", "instructions"),
            ".codex/rules/default.rules": ("primary", "executable_spec"),
            ".cursorrules": ("primary", "instructions"),
            "docs/guide.rst": ("primary", "prose"),
            "docs/guide.txt": ("additional_text", "prose"),
            "docs/statecharts/state/Model.tla": ("supporting", "executable_spec"),
            "docs/statecharts/index.d/example.md": ("primary", "structured_data"),
            "docs/discord-slash-autocomplete.md": ("primary", "consumed_prose"),
            "skills/example/SKILL.md": ("primary", "skill_prose"),
            "skills/example/run.sh": ("primary", "skill_code"),
            "skills/manifest.json": ("primary", "skill_metadata"),
            "tests/fixtures/readme.md": ("primary", "runtime_asset"),
        }
        for path, expected in cases.items():
            with self.subTest(path=path):
                blob = audit.Blob(path, "한글\n".encode())
                self.assertEqual((audit.scope(path), audit.role(blob)), expected)
        for path in ("src/text.txt", "target/docs.txt", "audit/instructions/inventory.csv"):
            self.assertIsNone(audit.scope(path))
        result = audit.artifacts(view(audit.Blob("docs/a.md", "한글\n".encode())))
        summary = json.loads(result["inventory.json"])
        self.assertEqual(summary["by_scope"]["primary"], {"files": 1, "bytes": 7})
        self.assertEqual(summary["manually_reviewed_claims"], 0)

    def test_claim_spans_cover_nonblank_lines_without_promoting_examples(self):
        text = ("# Contract\n\nA judgment across\ntwo lines.\n\n"
                "- CI must reject `bad` input.\n  Keep this continuation.\n"
                "- Another item.\n\n| Name | Meaning |\n| --- | --- |\n| x | Never remove data. |\n\n"
                "```rust\n// must never become a prose claim\n```\n\n"
                "<!-- BEGIN GENERATED: MAP -->\nsource.rs\n<!-- END GENERATED: MAP -->\n")
        units = audit.units(audit.Blob("docs/a.md", text.encode()))
        covered = [n for u in units for n in range(u["start_line"], u["end_line"] + 1)]
        nonblank = {n for n, line in enumerate(text.splitlines(), 1) if line.strip()}
        self.assertEqual(set(covered), nonblank)
        self.assertEqual(len(covered), len(set(covered)))
        self.assertEqual([(u["start_line"], u["end_line"]) for u in units if u["kind"] == "paragraph"], [(3, 4)])
        self.assertEqual([(u["start_line"], u["end_line"]) for u in units if u["kind"] == "list_item"], [(6, 7), (8, 8)])
        for unit in units:
            if unit["kind"] in {"code_fence", "table_header", "table_separator", "heading"}:
                self.assertFalse(unit["is_claim"])
            if unit["is_claim"]:
                self.assertEqual(unit["review_status"], "unreviewed")
                self.assertEqual(unit["classification_method"], "heuristic_candidate")
        generated = next(u for u in units if u["kind"] == "generated_block")
        self.assertEqual(generated["category"], "code_restatement")

    def test_unclosed_fences_and_generated_regions_are_reported_not_silently_dropped(self):
        for text in ("```text\nMust be reviewed.\n", "<!-- BEGIN GENERATED: MAP -->\nopaque\n"):
            with self.subTest(text=text):
                result = audit.units(audit.Blob("docs/a.md", text.encode()))
                self.assertEqual(len(result), 1)
                self.assertIn("parse_warning", result[0])
                self.assertEqual(result[0]["end_line"], 2)

    def test_source_reference_is_not_semantic_verification(self):
        unit = audit.units(audit.Blob("docs/a.md", b"The enum defined in src/a.rs returns a value.\n"))[0]
        self.assertEqual(unit["category"], "code_restatement")
        self.assertEqual(unit["review_status"], "unreviewed")
        self.assertEqual(unit["evidence"], [{"kind": "unverified_source_reference", "path": "src/a.rs"}])
        self.assertNotIn("text", unit)

    def test_git_snapshot_pins_bytes_and_never_follows_external_symlinks(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "docs").mkdir()
            (root / "docs/a.md").write_text("original\n")
            (root / "docs/link.md").symlink_to("/does/not/exist/private")
            subprocess.run(["git", "-C", str(root), "add", "."], check=True)
            subprocess.run(["git", "-C", str(root), "-c", "user.name=Fixture", "-c",
                            "user.email=fixture@example.invalid", "commit", "-qm", "fixture"], check=True)
            (root / "docs/a.md").write_text("changed\n")
            base = audit.snapshot(root, "HEAD")
            current = audit.snapshot(root, None)
            self.assertEqual(next(b.data for b in base.blobs if b.path == "docs/a.md"), b"original\n")
            self.assertEqual(next(b.data for b in current.blobs if b.path == "docs/a.md"), b"changed\n")
            link = next(b for b in base.blobs if b.path == "docs/link.md")
            self.assertEqual(link.data, b"/does/not/exist/private")
            self.assertEqual(audit.role(link), "runtime_asset")

    def test_check_mode_is_read_only_and_compressed_claims_are_deterministic(self):
        outputs = audit.artifacts(view(audit.Blob("docs/a.md", b"A decision.\n")))
        self.assertEqual(outputs, audit.artifacts(view(audit.Blob("docs/a.md", b"A decision.\n"))))
        self.assertEqual(json.loads(gzip.decompress(outputs["claims.jsonl.gz"]))["path"], "docs/a.md")
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp) / "missing"
            self.assertTrue(audit.write_or_check(outputs, target, check=True))
            self.assertFalse(target.exists())
            self.assertFalse(audit.write_or_check(outputs, target, check=False))
            (target / "inventory.csv").write_bytes(b"stale")
            before = {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in target.iterdir()}
            self.assertEqual(len(audit.write_or_check(outputs, target, check=True)), 1)
            self.assertEqual(before, {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in target.iterdir()})


class ReviewedPolicyTests(unittest.TestCase):
    def policy(self, **extra):
        return {"schema_version": 1, "reviewed": True, "base_revision": "abc123", **extra}

    def test_budget_cannot_invent_an_allowance_above_the_baseline(self):
        base = view(audit.Blob("docs/a.md", b"small\n"))
        larger = view(audit.Blob("docs/a.md", b"larger text\n"), audit.Blob("AGENTS.md", b"new rule\n"))
        policy = self.policy(budgets=[{"name": "docs", "paths": ["*.md"], "max_bytes": 99999}])
        self.assertIn("non-growth limit 6", audit.policy_errors(policy, base, larger)[0])
        self.assertEqual(audit.policy_errors(policy, base, base), [])
        for path in ("docs/a.MD", "DOCS/A.md", "docs/a.md"):
            with self.subTest(path=path):
                renamed = view(audit.Blob(path, b"larger text\n"))
                self.assertIn("non-growth limit 6", audit.policy_errors(policy, base, renamed)[0])

    def test_removed_executable_or_consumed_input_requires_existing_reviewed_replacement(self):
        for path in ("skills/run.sh", "docs/statecharts/x/Model.tla", "docs/discord-slash-autocomplete.md"):
            with self.subTest(path=path):
                base = view(audit.Blob(path, b"input\n"))
                current = view(paths=["src/new.rs"])
                self.assertTrue(audit.policy_errors(self.policy(), base, current))
                policy = self.policy(protected_migrations=[{"path": path, "reviewed": True,
                                                            "replacement_paths": ["src/new.rs"]}])
                self.assertEqual(audit.policy_errors(policy, base, current), [])

    def test_claim_review_requires_matching_identity_and_real_evidence_path(self):
        base = view(audit.Blob("docs/a.md", b"CI must reject bad schemas.\n"))
        unit = audit.units(base.blobs[0])[0]
        review = {"claim_id": unit["id"], "sha256": unit["sha256"], "reviewed": True,
                  "category": "mechanically_enforceable", "evidence": [{"kind": "test", "path": "tests/probe.py"}]}
        self.assertTrue(audit.policy_errors(self.policy(reviews=[review]), base, base))
        current = view(*base.blobs, paths=["tests/probe.py"])
        self.assertEqual(audit.policy_errors(self.policy(reviews=[review]), base, current), [])
        for changed in ({"sha256": "wrong"}, {"claim_id": "unknown"}, {"category": "guess"}, {"evidence": []}):
            with self.subTest(changed=changed):
                self.assertTrue(audit.policy_errors(self.policy(reviews=[dict(review, **changed)]), base, current))


if __name__ == "__main__":
    unittest.main()
