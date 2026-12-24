"""Mutation proof for scripts/check_reachability_change_surface.py (#5071 T4-B1).

Every requirement on the `relay_reachability` entry is exercised against a
synthetic repo root that reproduces one defect at a time: the section's
existence, its canonical globs, ghost paths, and a tree file no declared glob
covers. The live-repo cases pin that the gate is wired and that the checked-in
entry passes it.
"""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from scripts.ci.script_check_registry import registry_text

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "check_reachability_change_surface.py"

_SPEC = importlib.util.spec_from_file_location(
    "check_reachability_change_surface", SCRIPT_PATH
)
GATE = importlib.util.module_from_spec(_SPEC)
assert _SPEC.loader is not None
sys.modules[_SPEC.name] = GATE
_SPEC.loader.exec_module(GATE)

CLEAN_ROOT_FILE = """\
//! Reachability library root. Prose may discuss the inflight row freely.
#![allow(dead_code)]

pub(in crate::services::discord) mod discovery;
"""

CLEAN_CHILD = """\
//! Resolution ladder.

use std::path::Path;

pub(in crate::services::discord) fn resolve(path: &Path) -> bool {
    path.is_file()
}
"""

GOOD_SURFACE = """\
# Change Surfaces

### `relay_reachability`

- canonical_modules: `src/services/discord/health/reachability.rs` and
  everything under `src/services/discord/health/reachability/**`.
- companion edits: changing the obligation rule requires updating its corpus.

### `something_else`

- canonical_modules: `src/other.rs`.
"""


def _build_root(
    tmp: str,
    *,
    root_file: str = CLEAN_ROOT_FILE,
    child: str | None = CLEAN_CHILD,
    surface: str | None = GOOD_SURFACE,
    extra_files: dict[str, str] | None = None,
) -> Path:
    root = Path(tmp)
    tree = root / GATE.TREE_DIR
    tree.mkdir(parents=True, exist_ok=True)
    (root / GATE.TREE_ROOT_FILE).write_text(root_file, encoding="utf-8")
    if child is not None:
        (tree / "discovery.rs").write_text(child, encoding="utf-8")
    for rel, body in (extra_files or {}).items():
        target = root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(body, encoding="utf-8")
    doc = root / GATE.CHANGE_SURFACES_DOC
    doc.parent.mkdir(parents=True, exist_ok=True)
    if surface is not None:
        doc.write_text(surface, encoding="utf-8")
    return root


def _kinds(violations) -> list[str]:
    return [violation.kind for violation in violations]


class CleanFixtureTest(unittest.TestCase):
    def test_clean_tree_and_surface_produce_no_violation(self) -> None:
        with TemporaryDirectory() as tmp:
            self.assertEqual(GATE.run(_build_root(tmp)), [])


class ChangeSurfaceOwnershipTest(unittest.TestCase):
    def test_missing_surface_section_fails(self) -> None:
        with TemporaryDirectory() as tmp:
            violations = GATE.run(_build_root(tmp, surface="# Change Surfaces\n"))
        self.assertEqual(_kinds(violations), ["missing-surface"])

    def test_missing_doc_fails(self) -> None:
        with TemporaryDirectory() as tmp:
            violations = GATE.run(_build_root(tmp, surface=None))
        self.assertEqual(_kinds(violations), ["missing-doc"])

    def test_missing_canonical_glob_fails_and_leaves_files_unowned(self) -> None:
        surface = GOOD_SURFACE.replace(
            "everything under `src/services/discord/health/reachability/**`.",
            "nothing else.",
        )
        with TemporaryDirectory() as tmp:
            violations = GATE.run(_build_root(tmp, surface=surface))
        self.assertEqual(sorted(set(_kinds(violations))), ["uncovered-file", "unowned-tree"])

    def test_ghost_path_without_a_future_slice_marker_fails(self) -> None:
        surface = GOOD_SURFACE.replace(
            "- companion edits:",
            "- also: `src/services/discord/outbound/planned_missing.rs`.\n- companion edits:",
        )
        with TemporaryDirectory() as tmp:
            violations = GATE.run(_build_root(tmp, surface=surface))
        self.assertEqual(_kinds(violations), ["ghost-path"])

    def test_ghost_path_marked_as_a_future_slice_passes(self) -> None:
        surface = GOOD_SURFACE.replace(
            "- companion edits:",
            "- also: `src/services/discord/outbound/planned_missing.rs`, which is\n"
            "  not yet on disk (T4-B3).\n- companion edits:",
        )
        with TemporaryDirectory() as tmp:
            self.assertEqual(GATE.run(_build_root(tmp, surface=surface)), [])

    def test_future_slice_marker_does_not_exempt_an_unmarked_peer_path(self) -> None:
        surface = GOOD_SURFACE.replace(
            "- companion edits:",
            "- also: `src/services/discord/outbound/planned_missing.rs`, which is\n"
            "  not yet on disk (T4-B3), and\n"
            "  `src/services/discord/outbound/unrelated_missing.rs`.\n"
            "- companion edits:",
        )
        with TemporaryDirectory() as tmp:
            violations = GATE.run(_build_root(tmp, surface=surface))
        self.assertEqual(_kinds(violations), ["ghost-path"])
        self.assertIn("unrelated_missing.rs", violations[0].detail)

    def test_future_slice_marker_still_exempts_the_path_it_follows(self) -> None:
        surface = GOOD_SURFACE.replace(
            "- companion edits:",
            "- also: `src/services/discord/outbound/future_index.rs` belongs to\n"
            "  a later slice and is not yet on disk (T4-B4).\n"
            "- companion edits:",
        )
        with TemporaryDirectory() as tmp:
            self.assertEqual(GATE.run(_build_root(tmp, surface=surface)), [])

    def test_a_tree_file_no_glob_covers_is_reported(self) -> None:
        surface = GOOD_SURFACE.replace(
            "everything under `src/services/discord/health/reachability/**`.",
            "everything under `src/services/discord/health/reachability/sub/**`.",
        )
        with TemporaryDirectory() as tmp:
            violations = GATE.run(_build_root(tmp, surface=surface))
        self.assertEqual(sorted(set(_kinds(violations))), ["uncovered-file", "unowned-tree"])

    def test_a_deleted_tree_reports_itself_instead_of_passing_vacuously(self) -> None:
        """An empty scan set must never look like a clean scan."""

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            doc = root / GATE.CHANGE_SURFACES_DOC
            doc.parent.mkdir(parents=True, exist_ok=True)
            doc.write_text(GOOD_SURFACE, encoding="utf-8")
            violations = GATE.run(root)
        self.assertIn("missing-tree", _kinds(violations))


class LiveRepoTest(unittest.TestCase):
    def test_checked_in_tree_passes_the_gate(self) -> None:
        self.assertEqual([v.render() for v in GATE.run(REPO_ROOT)], [])

    def test_gate_is_wired_into_the_aggregate_script_checks_runner(self) -> None:
        """A gate nobody runs is a comment (#4255)."""

        text = registry_text(REPO_ROOT)
        self.assertIn(
            '"$PYTHON" scripts/check_reachability_change_surface.py', text
        )

    def test_module_root_and_directory_are_both_in_the_scan_set(self) -> None:
        scanned = {
            path.relative_to(REPO_ROOT).as_posix() for path in GATE.tree_files(REPO_ROOT)
        }
        self.assertIn(GATE.TREE_ROOT_FILE, scanned)
        self.assertTrue(
            any(name.startswith(f"{GATE.TREE_DIR}/") for name in scanned),
            f"the directory half of the tree is missing from {sorted(scanned)}",
        )


if __name__ == "__main__":
    unittest.main()
