import hashlib
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts.ci.script_check_registry import registry_text


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "check_postgres_migration_checksums.py"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class PostgresMigrationChecksumGuardGitTest(unittest.TestCase):
    original = b"CREATE TABLE example (id BIGINT PRIMARY KEY);\n"
    changed = b"CREATE TABLE example (id BIGINT PRIMARY KEY, name TEXT);\n"

    @classmethod
    def setUpClass(cls):
        temp_dir = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp_dir.cleanup)
        cls.seed_root = Path(temp_dir.name)
        seed = cls()
        seed.set_paths(cls.seed_root)
        seed.migrations_dir.mkdir(parents=True)
        seed.migration.write_bytes(seed.original)
        seed.allowlist.write_text('{"version": 1, "repairs": []}\n', encoding="utf-8")
        seed.git("init", "-b", "main")
        seed.git("config", "user.name", "Migration guard test")
        seed.git("config", "user.email", "migration-guard@example.invalid")
        seed.commit("Initial protected migration")
        seed.git("update-ref", "refs/remotes/origin/main", "HEAD")
        cls.base_commit = seed.git("rev-parse", "HEAD")
        seed.git("switch", "-c", "feature")
        (seed.root / "feature.txt").write_text("PR work\n", encoding="utf-8")
        seed.commit("Branch PR before main advances")

    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp_dir.cleanup)
        self.set_paths(Path(self.temp_dir.name) / "repo")
        shutil.copytree(self.seed_root, self.root)

    def set_paths(self, root):
        self.root = root
        self.migrations_dir = self.root / "migrations" / "postgres"
        self.migration = self.migrations_dir / "0001_initial_schema.sql"
        self.allowlist = self.migrations_dir / "checksum-repair-allowlist.json"

    def git(self, *args, root=None):
        result = subprocess.run(
            [
                "git",
                "-c",
                "commit.gpgsign=false",
                "-c",
                f"core.hooksPath={os.devnull}",
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.safecrlf=false",
                "-C",
                str(root or self.root),
                *args,
            ],
            check=True,
            capture_output=True,
            text=True,
        )
        return result.stdout.strip()

    def commit(self, message):
        self.git("add", "--all")
        self.git("commit", "-m", message)

    def advance_main(self):
        self.git("switch", "main")
        (self.migrations_dir / "0002_add_example_name.sql").write_bytes(
            b"ALTER TABLE example ADD COLUMN name TEXT;\n"
        )
        self.commit("Main adds a migration after the PR branches")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("switch", "feature")

    def run_guard(self, *, root=None, base_ref=None, require_base=False):
        env = os.environ.copy()
        env.pop("AGENTDESK_MIGRATION_GUARD_BASE_REF", None)
        if base_ref is not None:
            env["AGENTDESK_MIGRATION_GUARD_BASE_REF"] = base_ref
        command = [sys.executable, str(SCRIPT_PATH), "--root", str(root or self.root)]
        if require_base:
            command.append("--require-base")
        return subprocess.run(
            command,
            env=env,
            check=False,
            capture_output=True,
            text=True,
        )

    def test_git_fixture_reuses_history_with_isolated_repositories(self):
        other = type(self)()
        self.addCleanup(other.doCleanups)
        with patch.object(subprocess, "run", wraps=subprocess.run) as run:
            other.setUp()
        for call in run.call_args_list:
            command = call.args[0]
            if command[0] == "git":
                self.assertNotIn("init", command)
                self.assertNotIn("commit", command)

        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.migration.write_bytes(self.changed)
        self.git("add", "--all")

        self.assertEqual(other.git("rev-parse", "origin/main"), self.base_commit)
        self.assertEqual(other.migration.read_bytes(), self.original)
        self.assertEqual(other.git("diff", "--cached", "--name-only"), "")

    def test_old_pr_passes_after_main_adds_new_migration(self):
        self.advance_main()

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 migrations protected", result.stdout)

    def test_base_tip_reserves_reversible_version_across_branches(self):
        self.git("switch", "main")
        for direction in ("up", "down"):
            (self.migrations_dir / f"0002_feature.{direction}.sql").write_bytes(b"SELECT 1;\n")
        self.commit("Main adds a reversible migration")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("switch", "feature")

        for stem, expected in (("0002_feature", 0), ("0002_other", 1)):
            with self.subTest(stem=stem):
                for path in self.migrations_dir.glob("0002_*.sql"):
                    path.unlink()
                for direction in ("up", "down"):
                    (self.migrations_dir / f"{stem}.{direction}.sql").write_bytes(b"SELECT 1;\n")
                self.commit("Branch adds a reversible migration")
                result = self.run_guard(require_base=True)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn("duplicate migration version 0002", result.stderr)

    def test_pr_deleting_existing_migration_fails(self):
        self.advance_main()
        self.migration.unlink()
        self.commit("PR deletes its existing protected migration")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("protected migration from the base commit was deleted", result.stderr)
        self.assertIn("0001_initial_schema.sql", result.stderr)

    def test_pr_editing_existing_migration_after_main_advances_fails(self):
        self.advance_main()
        self.migration.write_bytes(self.changed)
        self.commit("PR edits a protected migration")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checksum drift without repair allowlist", result.stderr)
        self.assertIn(sha256(self.original), result.stderr)
        self.assertIn(sha256(self.changed), result.stderr)

    def test_new_migration_added_on_both_branches_with_different_checksum_fails(self):
        self.advance_main()
        changed = b"ALTER TABLE example ADD COLUMN name VARCHAR(100);\n"
        (self.migrations_dir / "0002_add_example_name.sql").write_bytes(changed)
        self.commit("PR independently adds the same migration path with other contents")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checksum drift without repair allowlist", result.stderr)
        self.assertIn("0002_add_example_name.sql", result.stderr)
        self.assertIn(sha256(changed), result.stderr)

    def test_shallow_history_without_merge_base_fails_closed(self):
        self.advance_main()
        clone = Path(self.temp_dir.name) / "shallow-clone"
        self.git(
            "clone", "--depth=1", "--branch", "feature", self.root.as_uri(), str(clone)
        )
        self.git(
            "fetch", "--depth=1", "origin", "main:refs/remotes/origin/main", root=clone
        )
        self.assertEqual(self.git("rev-parse", "--is-shallow-repository", root=clone), "true")
        merge_base = subprocess.run(
            ["git", "-C", str(clone), "merge-base", "HEAD", "origin/main"],
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(merge_base.returncode, 0)

        result = self.run_guard(root=clone)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("merge-base", result.stderr)

    def single_ref_shallow_checkout(self):
        checkout = Path(self.temp_dir.name) / "single-ref-checkout"
        checkout.mkdir()
        self.git("init", root=checkout)
        self.git(
            "fetch",
            "--no-tags",
            "--depth=1",
            self.root.as_uri(),
            "+feature:refs/remotes/pull/1/merge",
            root=checkout,
        )
        self.git("checkout", "--detach", "refs/remotes/pull/1/merge", root=checkout)
        self.assertEqual(
            self.git("rev-parse", "--is-shallow-repository", root=checkout), "true"
        )
        self.assertEqual(
            self.git("for-each-ref", "--format=%(refname)", root=checkout),
            "refs/remotes/pull/1/merge",
        )
        return checkout

    def test_single_ref_shallow_checkout_without_base_ref_warns_like_release(self):
        checkout = self.single_ref_shallow_checkout()

        result = self.run_guard(root=checkout)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "WARNING: origin/main does not resolve to a commit; "
            "comparing migrations with HEAD only",
            result.stderr,
        )
        self.assertIn("1 migrations protected", result.stdout)

    def test_single_ref_shallow_checkout_without_base_ref_fails_when_required(self):
        checkout = self.single_ref_shallow_checkout()

        result = self.run_guard(root=checkout, require_base=True)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("origin/main does not resolve to a commit", result.stderr)
        self.assertNotIn("comparing migrations with HEAD only", result.stderr)
        self.assertNotIn("guard passed", result.stdout)

    def test_single_ref_shallow_release_fallback_still_rejects_checksum_drift(self):
        checkout = self.single_ref_shallow_checkout()
        (checkout / "migrations/postgres/0001_initial_schema.sql").write_bytes(self.changed)

        result = self.run_guard(root=checkout)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("comparing migrations with HEAD only", result.stderr)
        self.assertIn("checksum drift without repair allowlist", result.stderr)
        self.assertNotIn("guard passed", result.stdout)

    def test_base_tip_equal_to_merge_base_passes(self):
        self.assertEqual(self.git("merge-base", "HEAD", "origin/main"), self.base_commit)
        self.assertEqual(self.git("rev-parse", "origin/main"), self.base_commit)

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 migrations protected", result.stdout)

    def test_base_tip_equal_to_merge_base_still_rejects_checksum_drift(self):
        self.migration.write_bytes(self.changed)
        self.commit("PR changes a protected migration")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checksum drift without repair allowlist", result.stderr)

    def test_env_base_ref_override_uses_its_merge_base(self):
        self.advance_main()
        self.git("update-ref", "refs/remotes/upstream/trunk", "origin/main")
        self.git("update-ref", "-d", "refs/remotes/origin/main")

        result = self.run_guard(base_ref="upstream/trunk")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 migrations protected", result.stdout)

    def write_repair(self, new):
        repair = {
            "path": "migrations/postgres/0001_initial_schema.sql",
            "old_sha256": sha256(self.original),
            "new_sha256": sha256(new),
            "issue": "#2919",
            "reason": "fresh-install schema was edited after live DBs applied version 1",
            "covered_by_migration": "0002_add_example_name.sql",
            "repair_doc": "docs/postgres-migration-checksum-repair.md",
        }
        self.allowlist.write_text(
            json.dumps({"version": 1, "repairs": [repair]}), encoding="utf-8"
        )

    def test_git_baseline_preserves_repair_allowlist(self):
        self.advance_main()
        self.migration.write_bytes(self.changed)
        self.write_repair(self.changed)
        self.commit("PR allows a documented checksum repair")

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("repair allowlisted by #2919", result.stdout)

    def test_allowlist_must_match_the_current_checksum(self):
        self.write_repair(self.changed)
        for content in (self.original, self.changed + b"-- more\n"):
            with self.subTest(content=content):
                self.migration.write_bytes(content)
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("stale repair allowlist entry", result.stderr)

    def test_merged_repair_passes_on_main_and_on_older_branches(self):
        self.git("switch", "main")
        self.migration.write_bytes(self.changed)
        self.write_repair(self.changed)
        self.commit("Main merges a documented checksum repair")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")

        for branch in ("main", "feature"):
            with self.subTest(branch=branch):
                self.git("switch", branch)
                result = self.run_guard(require_base=True)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_timestamp_migration_needs_no_shared_file(self):
        self.advance_main()
        name = "20261222233000_add_example_note.sql"
        (self.migrations_dir / name).write_bytes(b"ALTER TABLE example ADD COLUMN note TEXT;\n")
        self.commit("PR adds a timestamp migration")
        changed = self.git("diff", "--name-only", "HEAD^", "HEAD").splitlines()

        result = self.run_guard(require_base=True)

        self.assertEqual(changed, [f"migrations/postgres/{name}"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        self.assertIn("2 migrations protected", result.stdout)

    def test_merged_timestamp_migration_is_protected(self):
        migration = self.migrations_dir / "20261222233000_add_example_note.sql"
        migration.write_bytes(b"ALTER TABLE example ADD COLUMN note TEXT;\n")
        self.commit("Add a timestamp migration")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        migration.write_bytes(b"ALTER TABLE example ADD COLUMN note BIGINT;\n")

        result = self.run_guard()

        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("checksum drift without repair allowlist", result.stderr)

    def test_new_sequential_migration_warns(self):
        (self.migrations_dir / "0002_next.sql").write_bytes(b"SELECT 1;\n")

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("0002_next.sql: sequential versions collide", result.stderr)

    def test_version_collision_allows_only_matching_up_down_paths(self):
        cases = (
            ("0002", ("0002_feature.up.sql", "0002_feature.down.sql"), 0),
            ("0002", ("0002_feature.up.sql", "0002_other.down.sql"), 1),
            ("0002", ("0002_feature.sql", "00002_other.sql"), 1),
            ("0001", ("0001_alternative_schema.sql",), 1),
            ("20261222233000", ("20261222233000_a.sql", "20261222233000_b.sql"), 1),
            ("20261222233000", ("20261222233000_a.up.sql", "20261222233000_a.down.sql"), 0),
        )
        for version, names, expected in cases:
            with self.subTest(names=names):
                paths = [self.migrations_dir / name for name in names]
                for path in paths:
                    path.write_bytes(self.original)
                result = self.run_guard()
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn(f"duplicate migration version {version}", result.stderr)
                for path in paths:
                    path.unlink()

    def test_base_tip_reserves_timestamp_version_across_branches(self):
        self.git("switch", "main")
        (self.migrations_dir / "20261222233000_main.sql").write_bytes(b"SELECT 1;\n")
        self.commit("Main adds a timestamp migration")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("switch", "feature")
        (self.migrations_dir / "20261222233000_feature.sql").write_bytes(b"SELECT 2;\n")
        self.commit("Branch takes the same second")

        result = self.run_guard(require_base=True)

        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("duplicate migration version 20261222233000", result.stderr)

    def test_malformed_version_fails(self):
        for version in ("256", "202612222330", "20261322233000", "202612222330001"):
            with self.subTest(version=version):
                path = self.migrations_dir / f"{version}_bad.sql"
                path.write_bytes(b"SELECT 1;\n")
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("must be a UTC YYYYMMDDHHMMSS timestamp", result.stderr)
                path.unlink()

    def test_missing_base_ref_fails_closed(self):
        result = self.run_guard(base_ref="missing/base", require_base=True)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing/base does not resolve to a commit", result.stderr)
        self.assertNotIn("guard passed", result.stdout)

    def test_base_without_migrations_fails_closed(self):
        self.git("switch", "main")
        self.migration.unlink()
        self.commit("Main has no migrations")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("switch", "feature")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot verify the migration baseline", result.stderr)
        self.assertNotIn("guard passed", result.stdout)


class PostgresMigrationChecksumGuardInvocationTest(unittest.TestCase):
    def test_ci_guards_require_git_baseline(self):
        script = registry_text(REPO_ROOT)
        marker = 'if run_check guards "Postgres migration checksum guard"; then\n'
        self.assertIn(marker, script)
        block = script.split(marker, 1)[1].split("\nfi", 1)[0]
        invocations = [
            shlex.split(line)
            for line in block.splitlines()
            if "scripts/check_postgres_migration_checksums.py" in line
        ]
        self.assertEqual(
            invocations,
            [["$PYTHON", "scripts/check_postgres_migration_checksums.py", "--require-base"]],
        )


if __name__ == "__main__":
    unittest.main()
