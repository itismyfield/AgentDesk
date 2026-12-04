import hashlib
import importlib.util
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "check_postgres_migration_checksums.py"


def load_guard_module():
    spec = importlib.util.spec_from_file_location("migration_checksum_guard", SCRIPT_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class PostgresMigrationChecksumGuardTest(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)
        self.migrations_dir = self.root / "migrations" / "postgres"
        self.migrations_dir.mkdir(parents=True)
        self.migration = self.migrations_dir / "0001_initial_schema.sql"
        self.original = b"CREATE TABLE example (id BIGINT PRIMARY KEY);\n"
        self.changed = b"CREATE TABLE example (id BIGINT PRIMARY KEY, name TEXT);\n"
        self.migration.write_bytes(self.original)
        self.manifest = self.migrations_dir / "immutable-checksums.json"
        self.allowlist = self.migrations_dir / "checksum-repair-allowlist.json"
        self.allowlist.write_text('{"version": 1, "repairs": []}\n', encoding="utf-8")
        self.guard = load_guard_module()
        payload = self.guard.manifest_payload(self.guard.find_migrations(self.root))
        self.manifest.write_text(json.dumps(payload, indent=2), encoding="utf-8")

    def tearDown(self):
        self.temp_dir.cleanup()

    def run_guard(self, *extra_args):
        return subprocess.run(
            [
                sys.executable,
                str(SCRIPT_PATH),
                "--root",
                str(self.root),
                "--manifest",
                str(self.manifest),
                "--allowlist",
                str(self.allowlist),
                "--base-ref",
                "",
                *extra_args,
            ],
            check=False,
            capture_output=True,
            text=True,
        )

    def test_duplicate_current_versions_fail_regardless_of_sql_contents(self):
        duplicate = self.migrations_dir / "0001_alternative_schema.sql"
        original_payload = json.loads(self.manifest.read_text(encoding="utf-8"))
        for contents in (self.original, self.changed):
            with self.subTest(contents=contents):
                duplicate.write_bytes(contents)
                payload = {
                    **original_payload,
                    "protected_migrations": [
                        *original_payload["protected_migrations"],
                        {
                            "path": duplicate.relative_to(self.root).as_posix(),
                            "version": 1,
                            "sha256": sha256(contents),
                        },
                    ],
                }
                self.manifest.write_text(json.dumps(payload), encoding="utf-8")

                result = self.run_guard()

                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("duplicate migration version 0001", result.stderr)
                self.assertIn("0001_initial_schema.sql", result.stderr)
                self.assertIn("0001_alternative_schema.sql", result.stderr)
                self.assertNotIn("guard passed", result.stdout)

    def test_reversible_pair_is_one_version_but_other_path_combinations_collide(self):
        original_payload = json.loads(self.manifest.read_text(encoding="utf-8"))
        cases = (
            (("0002_feature.up.sql", "0002_feature.down.sql"), 0),
            (("0002_feature.up.sql",), 0),
            (("0002_feature.down.sql",), 0),
            (("0002_feature.up.sql", "0002_other.down.sql"), 1),
            (("0002_feature.up.sql", "0002_other.up.sql"), 1),
            (("0002_feature.down.sql", "0002_other.down.sql"), 1),
            (("0002_feature.sql", "0002_feature.down.sql"), 1),
            (("0002_feature.sql", "0002_feature.up.sql", "0002_feature.down.sql"), 1),
            (("0002_feature.up.sql", "0002_Feature.down.sql"), 1),
        )
        for names, expected in cases:
            with self.subTest(names=names):
                for path in self.migrations_dir.glob("0002_*.sql"):
                    path.unlink()
                entries = list(original_payload["protected_migrations"])
                for index, name in enumerate(names):
                    path = self.migrations_dir / name
                    contents = f"SELECT {index};\n".encode()
                    path.write_bytes(contents)
                    entries.append({"path": path.relative_to(self.root).as_posix(),
                                    "version": 2, "sha256": sha256(contents)})
                self.manifest.write_text(json.dumps({**original_payload, "protected_migrations": entries}))
                base_manifest = self.root / "base.json"
                base_manifest.write_bytes(self.manifest.read_bytes())
                for args in ((), ("--print-manifest",), ("--base-manifest", str(base_manifest))):
                    result = self.run_guard(*args)
                    self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                    if expected:
                        self.assertIn("duplicate migration version 0002", result.stderr)

    def test_reversible_pair_keeps_both_direction_checksums_immutable(self):
        original_payload = json.loads(self.manifest.read_text(encoding="utf-8"))
        paths = [self.migrations_dir / f"0002_feature.{direction}.sql" for direction in ("up", "down")]
        entries = list(original_payload["protected_migrations"])
        for index, path in enumerate(paths):
            contents = f"SELECT {index};\n".encode()
            path.write_bytes(contents)
            entries.append({"path": path.relative_to(self.root).as_posix(),
                            "version": 2, "sha256": sha256(contents)})
        self.manifest.write_text(json.dumps({**original_payload, "protected_migrations": entries}))
        for path in paths:
            with self.subTest(path=path.name):
                original = path.read_bytes()
                path.write_bytes(b"SELECT 99;\n")
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("checksum drift without repair allowlist", result.stderr)
                self.assertIn(path.name, result.stderr)
                path.write_bytes(original)

    def test_numeric_versions_do_not_depend_on_four_digit_padding(self):
        original_payload = json.loads(self.manifest.read_text(encoding="utf-8"))
        for name, version, expected in (("1_other.sql", 1, 1),
                                        ("00001_other.sql", 1, 1),
                                        ("10000_future.sql", 10000, 0)):
            with self.subTest(name=name):
                path = self.migrations_dir / name
                path.write_bytes(self.original)
                entries = [*original_payload["protected_migrations"],
                           {"path": path.relative_to(self.root).as_posix(),
                            "version": version, "sha256": sha256(self.original)}]
                self.manifest.write_text(json.dumps({**original_payload, "protected_migrations": entries}))
                result = self.run_guard()
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn("duplicate migration version 0001", result.stderr)
                else:
                    self.manifest.write_text(json.dumps(original_payload))
                    missing = self.run_guard()
                    self.assertEqual(missing.returncode, 1, missing.stdout + missing.stderr)
                    self.assertIn("missing from immutable checksum manifest", missing.stderr)
                path.unlink()

    def test_print_manifest_rejects_duplicate_versions(self):
        (self.migrations_dir / "0001_alternative_schema.sql").write_bytes(self.original)

        result = self.run_guard("--print-manifest")

        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("duplicate migration version 0001", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_base_manifest_rejects_duplicate_versions(self):
        base_manifest = self.root / "base-immutable-checksums.json"
        payload = json.loads(self.manifest.read_text(encoding="utf-8"))
        payload["protected_migrations"].append({
            "path": "migrations/postgres/0001_alternative_schema.sql",
            "version": 1,
            "sha256": sha256(self.original),
        })
        base_manifest.write_text(json.dumps(payload), encoding="utf-8")

        result = self.run_guard("--base-manifest", str(base_manifest))

        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("duplicate migration version 0001", result.stderr)
        self.assertIn("0001_initial_schema.sql", result.stderr)
        self.assertIn("0001_alternative_schema.sql", result.stderr)

    def test_fails_when_protected_migration_checksum_drifts_without_allowlist(self):
        self.migration.write_bytes(self.changed)

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checksum drift without repair allowlist", result.stderr)
        self.assertIn("0001_initial_schema.sql", result.stderr)
        self.assertIn(sha256(self.original), result.stderr)
        self.assertIn(sha256(self.changed), result.stderr)

    def test_allows_drift_only_when_repair_allowlist_matches_old_and_new_checksum(self):
        self.migration.write_bytes(self.changed)
        self.allowlist.write_text(
            json.dumps(
                {
                    "version": 1,
                    "repairs": [
                        {
                            "path": "migrations/postgres/0001_initial_schema.sql",
                            "old_sha256": sha256(self.original),
                            "new_sha256": sha256(self.changed),
                            "issue": "#2919",
                            "reason": "fresh-install schema was edited after live DBs applied version 1",
                            "covered_by_migration": "0002_add_example_name.sql",
                            "repair_doc": "docs/postgres-migration-checksum-repair.md",
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("ALLOWLISTED", result.stdout)

    def test_base_manifest_prevents_blessing_existing_file_edit_by_updating_lockfile(self):
        base_manifest = self.root / "base-immutable-checksums.json"
        base_manifest.write_text(self.manifest.read_text(encoding="utf-8"), encoding="utf-8")
        self.migration.write_bytes(self.changed)
        updated_payload = self.guard.manifest_payload(self.guard.find_migrations(self.root))
        self.manifest.write_text(json.dumps(updated_payload, indent=2), encoding="utf-8")

        result = self.run_guard("--base-manifest", str(base_manifest))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("immutable manifest entry changed relative to base", result.stderr)
        self.assertIn(sha256(self.original), result.stderr)
        self.assertIn(sha256(self.changed), result.stderr)


class PostgresMigrationChecksumGuardGitTest(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp_dir.cleanup)
        self.root = Path(self.temp_dir.name) / "repo"
        self.root.mkdir()
        self.migrations_dir = self.root / "migrations" / "postgres"
        self.migrations_dir.mkdir(parents=True)
        self.migration = self.migrations_dir / "0001_initial_schema.sql"
        self.original = b"CREATE TABLE example (id BIGINT PRIMARY KEY);\n"
        self.changed = b"CREATE TABLE example (id BIGINT PRIMARY KEY, name TEXT);\n"
        self.migration.write_bytes(self.original)
        self.manifest = self.migrations_dir / "immutable-checksums.json"
        self.allowlist = self.migrations_dir / "checksum-repair-allowlist.json"
        self.allowlist.write_text('{"version": 1, "repairs": []}\n', encoding="utf-8")
        self.write_manifest()
        self.git("init", "-b", "main")
        self.git("config", "user.name", "Migration guard test")
        self.git("config", "user.email", "migration-guard@example.invalid")
        self.commit("Initial protected migration")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.base_commit = self.git("rev-parse", "HEAD")
        self.git("switch", "-c", "feature")
        (self.root / "feature.txt").write_text("PR work\n", encoding="utf-8")
        self.commit("Branch PR before main advances")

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

    def write_manifest(self):
        entries = [
            {
                "path": path.relative_to(self.root).as_posix(),
                "version": int(path.name[:4]),
                "sha256": sha256(path.read_bytes()),
            }
            for path in sorted(self.migrations_dir.glob("[0-9][0-9][0-9][0-9]_*.sql"))
        ]
        self.manifest.write_text(
            json.dumps({"version": 1, "protected_migrations": entries}, indent=2) + "\n",
            encoding="utf-8",
        )

    def advance_main(self):
        self.git("switch", "main")
        (self.migrations_dir / "0002_add_example_name.sql").write_bytes(
            b"ALTER TABLE example ADD COLUMN name TEXT;\n"
        )
        self.write_manifest()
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

    def test_old_pr_passes_after_main_adds_new_migration(self):
        self.advance_main()

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 migrations protected", result.stdout)

    def test_old_pr_adding_unused_version_passes_after_main_advances(self):
        self.advance_main()
        (self.migrations_dir / "0003_add_example_label.sql").write_bytes(
            b"ALTER TABLE example ADD COLUMN label TEXT;\n"
        )
        self.write_manifest()
        self.commit("PR adds a version not used by main")

        result = self.run_guard(require_base=True)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 migrations protected", result.stdout)

    def test_new_version_on_both_branches_with_different_filenames_fails(self):
        self.advance_main()
        branch_migration = self.migrations_dir / "0002_add_example_label.sql"
        for contents in (
            b"ALTER TABLE example ADD COLUMN name TEXT;\n",
            b"ALTER TABLE example ADD COLUMN label TEXT;\n",
        ):
            with self.subTest(contents=contents):
                branch_migration.write_bytes(contents)
                self.write_manifest()
                self.commit("PR independently uses main's new version under another filename")

                result = self.run_guard(require_base=True)

                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("duplicate migration version 0002", result.stderr)
                self.assertIn("0002_add_example_name.sql", result.stderr)
                self.assertIn("0002_add_example_label.sql", result.stderr)
                self.assertNotIn("protected migration from base manifest was deleted", result.stderr)
                self.assertNotIn("guard passed", result.stdout)

    def test_identical_new_migration_path_on_both_branches_passes(self):
        self.advance_main()
        (self.migrations_dir / "0002_add_example_name.sql").write_bytes(
            b"ALTER TABLE example ADD COLUMN name TEXT;\n"
        )
        self.write_manifest()
        self.commit("PR independently adds the identical migration")

        result = self.run_guard(require_base=True)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 migrations protected", result.stdout)

    def test_reversible_base_tip_reserves_one_logical_version_after_branch_fork(self):
        self.git("switch", "main")
        for direction, contents in (("up", b"SELECT 1;\n"), ("down", b"SELECT 2;\n")):
            (self.migrations_dir / f"0002_feature.{direction}.sql").write_bytes(contents)
        self.write_manifest()
        self.commit("Main adds a reversible migration after the branch fork")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("switch", "feature")
        unchanged = self.run_guard(require_base=True)
        self.assertEqual(unchanged.returncode, 0, unchanged.stderr)
        for stem, expected in (("0003_other", 0), ("0002_feature", 0), ("0002_other", 1)):
            with self.subTest(stem=stem):
                for path in self.migrations_dir.glob("000[23]_*.sql"):
                    path.unlink()
                for direction, contents in (("up", b"SELECT 1;\n"), ("down", b"SELECT 2;\n")):
                    (self.migrations_dir / f"{stem}.{direction}.sql").write_bytes(contents)
                self.write_manifest()
                self.commit("Branch adds a reversible migration")
                result = self.run_guard(require_base=True)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn("duplicate migration version 0002", result.stderr)

    def test_pr_deleting_existing_migration_and_manifest_entry_fails(self):
        self.advance_main()
        self.migration.unlink()
        self.write_manifest()
        self.commit("PR deletes its existing protected migration")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("protected migration from base manifest was deleted", result.stderr)
        self.assertIn("0001_initial_schema.sql", result.stderr)

    def test_pr_editing_existing_migration_and_regenerating_manifest_fails(self):
        self.advance_main()
        self.migration.write_bytes(self.changed)
        self.write_manifest()
        self.commit("PR tries to bless its migration edit")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("immutable manifest entry changed relative to base", result.stderr)
        self.assertIn(sha256(self.original), result.stderr)
        self.assertIn(sha256(self.changed), result.stderr)

    def test_new_migration_added_on_both_branches_with_different_checksum_fails(self):
        self.advance_main()
        changed = b"ALTER TABLE example ADD COLUMN name VARCHAR(100);\n"
        (self.migrations_dir / "0002_add_example_name.sql").write_bytes(changed)
        self.write_manifest()
        self.commit("PR independently adds the same migration path with other contents")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("immutable manifest entry changed relative to base", result.stderr)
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
            "WARNING: origin/main:migrations/postgres/immutable-checksums.json "
            "unavailable; enforcing current checksum manifest only",
            result.stderr,
        )
        self.assertIn("1 migrations protected", result.stdout)

    def test_single_ref_shallow_checkout_without_base_ref_fails_when_required(self):
        checkout = self.single_ref_shallow_checkout()

        result = self.run_guard(root=checkout, require_base=True)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("origin/main does not resolve to a commit", result.stderr)
        self.assertNotIn("enforcing current checksum manifest only", result.stderr)
        self.assertNotIn("guard passed", result.stdout)

    def test_single_ref_shallow_release_fallback_still_rejects_checksum_drift(self):
        checkout = self.single_ref_shallow_checkout()
        (checkout / "migrations/postgres/0001_initial_schema.sql").write_bytes(self.changed)

        result = self.run_guard(root=checkout)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("enforcing current checksum manifest only", result.stderr)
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
        self.assertIn("existing migration changed relative to base", result.stderr)

    def test_env_base_ref_override_uses_its_merge_base(self):
        self.advance_main()
        self.git("update-ref", "refs/remotes/upstream/trunk", "origin/main")
        self.git("update-ref", "-d", "refs/remotes/origin/main")

        result = self.run_guard(base_ref="upstream/trunk")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 migrations protected", result.stdout)

    def test_git_baseline_preserves_repair_allowlist(self):
        self.advance_main()
        self.migration.write_bytes(self.changed)
        self.allowlist.write_text(
            json.dumps(
                {
                    "version": 1,
                    "repairs": [
                        {
                            "path": "migrations/postgres/0001_initial_schema.sql",
                            "old_sha256": sha256(self.original),
                            "new_sha256": sha256(self.changed),
                            "issue": "#2919",
                            "reason": "fresh-install schema needs an explicit checksum repair",
                            "covered_by_migration": "0002_add_example_name.sql",
                            "repair_doc": "docs/postgres-migration-checksum-repair.md",
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        self.commit("PR allows a documented checksum repair")

        result = self.run_guard()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("base drift repair allowlisted by #2919", result.stdout)

    def test_missing_base_ref_fails_closed(self):
        result = self.run_guard(base_ref="missing/base", require_base=True)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing/base does not resolve to a commit", result.stderr)
        self.assertNotIn("guard passed", result.stdout)

    def test_missing_base_manifest_fails_closed(self):
        self.git("switch", "main")
        self.manifest.unlink()
        self.commit("Main has no readable checksum baseline")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.git("switch", "feature")

        result = self.run_guard()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot verify the migration baseline", result.stderr)
        self.assertNotIn("guard passed", result.stdout)


class PostgresMigrationChecksumGuardInvocationTest(unittest.TestCase):
    def test_ci_guards_require_git_baseline(self):
        script = (REPO_ROOT / "scripts/ci-script-checks.sh").read_text(encoding="utf-8")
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
