"""Warn about raw giant growth against the measured Git comparison base."""

from __future__ import annotations

import tempfile
from pathlib import Path
from typing import Iterable

import giant_file_progress as progress
from ci.rust_test_sources import cached_analysis, production_cache
from ratchet_admission import comparison_base

from .. import common
from ..common import Finding
from . import CheckSpec
from .giant_files import _INVENTORY, giant_production_loc


def _run(allowlist: set[str]) -> Iterable[Finding]:
    current = giant_production_loc()
    if not current:
        return []
    base_sha, error = comparison_base(common.REPO_ROOT, local_ref="refs/remotes/origin/main")
    if base_sha is None:
        return [Finding("giant_file_ratchet", "error", "src", None,
                        error or "missing giant comparison base")]

    def base_modules():
        repo = common.REPO_ROOT
        return cached_analysis(
            production_cache(repo), b"giant-base-modules", repo, repo, None,
            _INVENTORY.collect_modules, data=base_sha.encode("ascii"),
            encode=lambda modules: [vars(entry) for entry in modules],
            decode=lambda rows: [_INVENTORY.ModuleEntry(**row) for row in rows],
        )

    with tempfile.TemporaryDirectory(prefix="giant-audit-base-") as tmp:
        base_root = Path(tmp)
        progress.archive(base_sha, base_root, repo_root=common.REPO_ROOT)
        snapshot = _INVENTORY.giant_file_snapshot(base_root, module_loader=base_modules)

    findings = []
    for rel, loc in current.items():
        if common.is_allowlisted(allowlist, rel):
            continue
        raw = _INVENTORY.line_count(common.read_text(common.REPO_ROOT / rel))
        old_loc = snapshot["modules"].get(rel, 0)
        old_raw = snapshot["raw_modules"].get(rel, 0)
        if kind := progress.giant_growth_kind(old_loc, loc, old_raw, raw):
            findings.append(Finding(
                rule="giant_file_ratchet",
                severity="warn",
                file=rel,
                line=None,
                message=(f"{kind}: {raw - old_raw:+d} raw lines ({old_raw} -> {raw}); "
                         f"production LoC {loc}; review responsibility boundaries"),
                extra={"loc": str(loc), "baseline": str(old_loc),
                       "delta": str(raw - old_raw), "base_sha": base_sha},
            ))
    findings.sort(key=lambda f: -int(f.extra["loc"]))
    return findings


CHECK = CheckSpec(
    key="giant_file_ratchet",
    title="Giant file growth warnings",
    description="Files with >= 1000 production lines warn on raw growth or threshold crossing against the Git comparison base.",
    hard_gate=False,
    runner=_run,
)
