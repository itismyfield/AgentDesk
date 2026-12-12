from __future__ import annotations

import sys
import unittest
from pathlib import PurePosixPath

sys.path.insert(0, str(PurePosixPath(__file__).parent.parent / "scripts"))
import rust_cfg
from generate_inventory_docs import ModuleFileDeclaration


class CountingPath(PurePosixPath):
    parent_walks = 0

    @property
    def parents(self):
        CountingPath.parent_walks += 1
        return super().parents


def reference_subtree(roots, declarations_by_parent):
    files = set(declarations_by_parent)
    seen = set()
    pending = [root for root in roots if root in files]
    while pending:
        path = pending.pop()
        if path in seen:
            continue
        seen.add(path)
        module_dir = path.parent if path.name == "mod.rs" else path.parent / path.stem
        pending.extend(f for f in files if f not in seen and module_dir in f.parents)
        for declaration in declarations_by_parent[path]:
            pending.extend(child for child in declaration.child_paths if child in files)
    return seen


def fixture_tree(mounts=8, files_per_module=4):
    src = CountingPath("/repo/src")
    lib = src / "lib.rs"
    tree = {lib: []}
    for index in range(mounts):
        if index % 2:
            entry = src / f"m{index}.rs"
            nested = src / f"m{index}"
        else:
            entry = src / f"m{index}" / "mod.rs"
            nested = entry.parent
        tree[lib].append(ModuleFileDeclaration(
            parent=lib, name=f"m{index}", child_paths=(entry,), requires_test=True,
            conditions=(f'feature = "{rust_cfg.TEST_SUPPORT_FEATURE}"',), feature_dependent=True,
        ))
        tree[entry] = []
        for child in range(files_per_module):
            leaf = nested / f"c{child}.rs"
            tree[entry].append(ModuleFileDeclaration(
                parent=entry, name=f"c{child}", child_paths=(leaf, nested / "absent.rs"), requires_test=False,
            ))
            tree[leaf] = []
        tree[nested / "deep" / "orphan.rs"] = []
    return tree


class ModuleSubtreeTests(unittest.TestCase):
    def test_demote_walks_each_file_ancestry_once(self):
        tree = fixture_tree()
        mounts = sum(d.feature_dependent for ds in tree.values() for d in ds)
        CountingPath.parent_walks = 0
        rust_cfg.demote_uncomposed_feature_mounts(tree, lambda _path: "", read_code=lambda _path: "")
        self.assertLessEqual(CountingPath.parent_walks, len(tree) + mounts)

    def test_subtree_matches_reference_scan(self):
        tree = fixture_tree()
        files_under = rust_cfg._files_under(tree)
        roots = [d.child_paths for ds in tree.values() for d in ds] + [(CountingPath("/repo/src/missing.rs"),)]
        for child_paths in roots:
            with self.subTest(roots=child_paths):
                self.assertEqual(
                    rust_cfg._module_subtree(child_paths, tree, files_under),
                    reference_subtree(child_paths, tree),
                )


if __name__ == "__main__":
    unittest.main()
