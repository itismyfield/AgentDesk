import argparse
import json
import os
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).resolve().parents[1]
BASELINE = "dashboard/src/api/unparsedRequestBaseline.json"
LEGACY = "dashboard/src/api/client.test.ts"


def validate(value):
    if not isinstance(value, dict) or value.keys() != {"files", "total"}:
        raise ValueError("expected files and total")
    files, total = value["files"], value["total"]
    if not isinstance(files, dict) or any(
        not path or type(count) is not int or count <= 0 for path, count in files.items()
    ):
        raise ValueError("expected positive counts per API file")
    if type(total) is not int or total != sum(files.values()):
        raise ValueError("total must equal the sum of per-file counts")
    return files


def increases(previous, current):
    old, new = validate(previous), validate(current)
    return [
        f"{file}: {old.get(file, 0)} -> {count}"
        for file, count in sorted(new.items())
        if count > old.get(file, 0)
    ]


def read_git(base, path):
    return subprocess.run(
        ["git", "show", f"{base}:{path}"], cwd=ROOT, capture_output=True, text=True,
    )


def read_previous(base):
    baseline = read_git(base, BASELINE)
    if baseline.returncode == 0:
        return json.loads(baseline.stdout)
    legacy = read_git(base, LEGACY)
    legacy.check_returncode()
    literal = re.search(
        r'const unparsedRequestBaseline = \{\s*files: (\{[^}]*\}),\s*total: (\d+),\s*\};',
        legacy.stdout,
    )
    if literal is None:
        raise ValueError("base ref has neither parser baseline representation")
    return {
        "files": json.loads(re.sub(r",\s*}", "}", literal[1])),
        "total": int(literal[2]),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--base-ref",
        default=os.environ.get("TEST_LANE_BASELINE_REF") or os.environ.get("GFP_BASE_SHA") or "origin/main",
    )
    args = parser.parse_args()
    try:
        changes = increases(read_previous(args.base_ref), json.loads((ROOT / BASELINE).read_text()))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"dashboard response parser ratchet: {error}\n")
    if changes:
        parser.exit(1, "dashboard response parser ratchet increased:\n" + "\n".join(changes) + "\n")
    print("dashboard response parser ratchet: no baseline increases")


if __name__ == "__main__":
    main()
