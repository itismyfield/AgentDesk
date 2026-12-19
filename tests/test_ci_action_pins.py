from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import yaml

from scripts.ci.check_action_pins import action_pin, audit_pins, failures


COMMIT = "1234567890abcdef" * 2 + "12345678"


class CiActionPinsTests(unittest.TestCase):
    def check(self, files):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            for relative, text in files.items():
                path = root / ".github" / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text, encoding="utf-8")
            return failures(root)

    def test_pins_local_actions_and_containers_remain_valid(self):
        self.assertEqual(self.check({
            "workflows/pins.yml": f"""jobs:
  reuse:
    uses: org/repo/.github/workflows/build.yml@{COMMIT} # v4
  build:
    steps:
      - {{'uses': "org/repo/subpath@{COMMIT}"}}
      - uses: ./.github/actions/local
      - uses: docker://alpine:3
      - run: |
          echo 'uses: org/unrelated@main'
""",
            "actions/local/child/action.yaml": f"""runs:
  using: composite
  steps:
    - uses: hello/world@{COMMIT}
      with:
        uses: an-input-not-an-action
""",
        }), [])

    def test_rejects_tags_branches_short_and_noncommit_refs(self):
        for ref in ("v4", "main", COMMIT[:-1], "z" * 40, "v4" + "a" * 40, ""):
            with self.subTest(ref=ref):
                self.assertEqual(self.check({
                    "workflows/bad.yaml": f"jobs:\n  build:\n    steps:\n      - 'uses': 'org/repo@{ref}'\n",
                }), [
                    ".github/workflows/bad.yaml:4: external uses must name a full 40-character commit SHA"
                ])

    def test_rejects_mutable_reusable_and_nested_composite_refs(self):
        errors = self.check({
            "workflows/reuse.yml": "jobs:\n  check:\n    uses: org/repo/.github/workflows/check.yml@main\n",
            "actions/nested/build/action.yml": "runs:\n  using: composite\n  steps:\n    - uses: org/repo@v3\n",
        })
        self.assertEqual(len(errors), 2)
        self.assertIn(".github/actions/nested/build/action.yml:4:", errors[0])
        self.assertIn(".github/workflows/reuse.yml:3:", errors[1])

    def test_aliases_and_all_explicit_duplicate_keys_are_checked(self):
        errors = self.check({
            "workflows/aliases.yml": f"""jobs:
  check:
    steps:
      - &borrowed {{uses: org/repo@main}}
      - *borrowed
      - uses: org/repo@{COMMIT}
        uses: org/repo@another
""",
        })
        self.assertEqual(len(errors), 3)
        self.assertIn(".github/workflows/aliases.yml:7:", errors[-1])

    def test_invalid_document_fails_closed(self):
        errors = self.check({"workflows/broken.yml": "jobs: ["})
        self.assertEqual(len(errors), 1)
        self.assertIn("cannot read action references", errors[0])

    def test_shared_dependency_updates_change_every_use_to_one_commit(self):
        def workflow(action, revision):
            return f"jobs: {{check: {{steps: [{{uses: {action}@{revision}}}]}}}}\n"

        def composite(action, revision):
            return f"runs: {{using: composite, steps: [{{uses: {action}@{revision}}}]}}\n"

        pins, errors = audit_pins(Path(__file__).resolve().parents[1])
        self.assertEqual(errors, [])
        self.assertTrue(pins)
        for action, current in sorted(pins.items()):
            rotated = "b" * 40 if current != "b" * 40 else "c" * 40
            files = {
                "actions/local/action.yml": composite(action, current),
                "workflows/check.yml": workflow(action, rotated),
            }
            with self.subTest(action=action):
                self.assertEqual(self.check(files), [
                    f".github/workflows/check.yml:1: {action} commit SHA differs from .github/actions/local/action.yml",
                ])
                files["actions/local/action.yml"] = composite(action, rotated)
                self.assertEqual(self.check(files), [])

    def test_pins_are_per_action_name_so_subpaths_update_independently(self):
        action = "Future-Org/future-action"  # dependabot bumps actions/cache and actions/cache/restore in separate PRs
        files = {
            "actions/local/action.yml": f"runs: {{using: composite, steps: [{{uses: {action}/restore@{COMMIT}}}]}}\n",
            "workflows/check.yml": f"jobs: {{check: {{steps: [{{uses: {action}@{'b' * 40}}}]}}}}\n",
        }
        self.assertEqual(self.check(files), [])
        files["workflows/check.yml"] = f"jobs: {{check: {{steps: [{{uses: {action.lower()}/restore@{'b' * 40}}}]}}}}\n"
        self.assertEqual(len(self.check(files)), 1)

    def test_action_lookup_rejects_missing_mutable_or_conflicting_refs(self):
        action = "actions/cache"
        pinned = {"uses": f"{action}@{COMMIT}"}
        self.assertEqual(action_pin([pinned, pinned], action), pinned["uses"])
        for steps in ([], [{"uses": f"{action}@v4"}], [pinned, {"uses": f"{action}@{'b' * 40}"}]):
            with self.subTest(steps=steps), self.assertRaises(ValueError):
                action_pin(steps, action)

    def test_jobs_in_a_merged_mapping_are_checked(self):
        errors = self.check({
            "workflows/merged.yml": """shared: &shared
  check:
    uses: org/repo/.github/workflows/check.yml@main
jobs:
  <<: *shared
""",
        })
        self.assertEqual(len(errors), 1)
        self.assertIn(".github/workflows/merged.yml:3:", errors[0])

    def test_action_symlinks_are_not_read(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            path = root / ".github/actions/nested/action.yml"
            path.parent.mkdir(parents=True)
            path.symlink_to(root / "absent")
            self.assertEqual(failures(root), [
                ".github/actions/nested/action.yml: action descriptors cannot be symlinks"
            ])

    def test_regen_branch_probe_uses_the_same_scoped_credential_helper_as_push(self):
        root = Path(__file__).resolve().parents[1]
        workflow = yaml.safe_load((root / ".github/workflows/regen-docs.yml").read_text(encoding="utf-8"))
        step = next(step for step in workflow["jobs"]["regen"]["steps"]
                    if step.get("name") == "Open maintenance PR with regenerated docs")
        helper = "git -c credential.helper= -c 'credential.helper=!gh auth git-credential'"
        self.assertIn(f'if {helper} ls-remote --exit-code --heads origin "$branch"', step["run"])
        self.assertIn(f'{helper} push -u origin "$branch"', step["run"])

    def test_repository_starts_read_only_and_limits_write_permissions(self):
        workflow_dir = Path(__file__).resolve().parents[1] / ".github/workflows"
        writing_jobs = {}
        for path in sorted((*workflow_dir.glob("*.yml"), *workflow_dir.glob("*.yaml"))):
            workflow = yaml.safe_load(path.read_text(encoding="utf-8"))
            self.assertEqual(workflow["permissions"], {"contents": "read"}, path.name)
            for name, job in workflow["jobs"].items():
                writes = {key for key, value in job.get("permissions", {}).items() if value == "write"}
                if writes:
                    writing_jobs[path.name, name] = writes
                for step in job.get("steps", []):
                    if step.get("uses", "").startswith("actions/checkout@"):
                        self.assertIs(step.get("with", {}).get("persist-credentials"), False, (path.name, name))
        self.assertEqual(writing_jobs, {
            ("ci-pr-infra-retry.yml", "retry"): {"actions"},
            ("main-ci-triage.yml", "triage"): {"issues"},
            ("main-ci-triage.yml", "nightly"): {"issues"},
            ("regen-docs.yml", "regen"): {"contents", "pull-requests"},
            ("release.yml", "publish"): {"contents"},
            ("statecharts-tlc.yml", "report"): {"issues"},
        })
