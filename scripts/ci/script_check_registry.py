from __future__ import annotations

from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
RUNNER = Path("scripts/ci-script-checks.sh")
CHECKS_DIR = Path("scripts/ci/checks.d")


def check_files(root: Path = ROOT) -> list[Path]:
    return sorted((root / CHECKS_DIR).glob("*.sh"))


def registry_text(root: Path = ROOT) -> str:
    return "".join(path.read_text(encoding="utf-8") for path in [root / RUNNER, *check_files(root)])


def runner_prelude(root: Path = ROOT) -> str:
    return (root / RUNNER).read_text(encoding="utf-8").removesuffix("run_registered_checks\n")
