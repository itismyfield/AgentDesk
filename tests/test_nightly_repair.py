from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
NIGHTLY = ROOT / ".github/workflows/ci-nightly.yml"
PG_STEP = "cargo test (e2e smoke against PostgreSQL)"
PG_CARGO = "cargo test --test e2e -- --test-threads=1 --skip smoke_test::fake_discord::"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def workflow_triggers(document: dict) -> dict:
    """YAML 1.1 resolves a bare `on` key to True; accept that deliberately."""
    found = [value for key, value in document.items() if key is True or key == "on"]
    if len(found) != 1:
        raise AssertionError(f"expected one trigger mapping, found {len(found)}")
    return found[0]


def step_of(jobs: dict, job: str, name: str) -> dict | None:
    for step in jobs.get(job, {}).get("steps", []):
        if step.get("name") == name:
            return step
    return None
