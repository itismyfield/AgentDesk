"""Occurrences for one runner request, read from the bundle manifest.

A scenario whose capability is missing is recorded BLOCKED_CAPABILITY and never executed.
"""

from pathlib import Path

from .store import read_json, write_json

MANIFEST = Path(__file__).resolve().parents[3] / "docs/e2e-continuous/bundles.schema1.json"
AGY_CELLS = ("antigravity-acp",)
AGY_SCENARIO = "E-66"


def load(path=MANIFEST):
    manifest = read_json(path, None)
    if not isinstance(manifest, dict) or manifest.get("schema_version") != 1:
        raise ValueError("bundle manifest is missing or not schema 1")
    return manifest


def cell_of(row):
    return row.get("cell") or f"{row['provider']}-{row['host']}"


def agy_cell(config):
    """The configured Antigravity cell, or None for the deploy smoke config."""
    cell = config.get("cell")
    if cell is not None and cell not in AGY_CELLS:
        raise ValueError(f"cell must be one of {', '.join(AGY_CELLS)}")
    return cell


def agy_occurrences(cell):
    return [{"scenario": AGY_SCENARIO, "cell": cell}]


def deploy_occurrences(manifest):
    return [{**row, "cell": cell_of(row)} for row in manifest["bundles"]["P"]["occurrences"]]


def gate(manifest, row, capabilities):
    """Return (status, reason) when the occurrence cannot run here, else None."""
    gaps, scenario, cell = manifest["capability_gaps"], row["scenario"], row["cell"]
    provider, host = cell.split("-")
    for key in (scenario, f"{scenario}/{host}", f"{provider}/{host}"):
        # A capability named for this scenario on this host lifts the provider-wide gap for it alone.
        scoped = key == f"{provider}/{host}" and f"{scenario}/{host}" in capabilities
        if key in gaps and key not in capabilities and not scoped:
            return gaps[key]["status"], f"{key}: {gaps[key]['reason']}"
    return None


def cursor(state_dir):
    return read_json(state_dir / "cursor.json", {"index": 0, "last_scheduled_at": None})


def save_cursor(state_dir, value):
    write_json(state_dir / "cursor.json", value)
