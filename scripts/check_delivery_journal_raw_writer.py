#!/usr/bin/env python3
"""Keep strict episode metadata behind its registered journal writer."""
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path
CALL = re.compile(r"\bappend_delivery_journal_batch\s*\(")
BASELINE = 1
ALLOWLIST = Counter({"src/services/discord/session_relay_sink/journal.rs": 1})
EXACT_METADATA_FACADES = {"src/services/discord/session_relay_sink/journal.rs": 1}
def facade_count(rel: str, text: str) -> int:
    if rel.endswith("journal/pg_store.rs"):
        text = text.split("#[cfg(test)]", 1)[0]
    return len(re.findall(r"discord::append_exact_metadata\s*\(", text))


def scan(root: Path) -> tuple[Counter[str], dict[str, int], int]:
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--", "src/"], cwd=root,
        check=True, capture_output=True, text=True,
    ).stdout.split("\0")
    listed = [rel for rel in listed if rel.endswith(".rs")]
    raw: Counter[str] = Counter()
    facades: dict[str, int] = {}
    for rel in listed:
        if not (root / rel).is_file():
            continue
        text = (root / rel).read_text(encoding="utf-8")
        for line in text.splitlines():
            code = line.split("//", 1)[0]
            if "fn append_delivery_journal_batch" not in code and CALL.search(code):
                raw[rel] += 1
        if not rel.endswith("_tests.rs") and (count := facade_count(rel, text)):
            facades[rel] = count
    tracked = set(listed)
    for path in root.glob("src/**/*.rs"):
        rel = path.relative_to(root).as_posix()
        if rel in tracked or path.name.endswith("_tests.rs"):
            continue
        if count := facade_count(rel, path.read_text(encoding="utf-8")):
            facades[rel] = count
    return raw, facades, len(listed)


def check(root: Path) -> tuple[bool, str]:
    found, facades, scanned_files = scan(root)
    total = sum(found.values())
    if total > BASELINE:
        return False, f"raw writer call count {total} exceeds monotonic baseline {BASELINE}: {dict(found)} (scanned Rust files: {scanned_files})"
    if EXACT_METADATA_FACADES != {"src/services/discord/session_relay_sink/journal.rs": 1}:
        return False, "strict metadata facade registry drift"
    if facades != EXACT_METADATA_FACADES:
        return False, f"strict metadata facade count drift: {facades}"
    if found != ALLOWLIST:
        return False, f"raw writer allowlist mismatch: expected={dict(ALLOWLIST)} actual={dict(found)} (scanned Rust files: {scanned_files})"
    return True, f"OK: DeliveryJournal raw writer call sites exact ({total}/{BASELINE}); scanned Rust files: {scanned_files}"
if __name__ == "__main__":
    ok, message = check(Path(__file__).resolve().parent.parent)
    print(message, file=sys.stdout if ok else sys.stderr)
    raise SystemExit(0 if ok else 1)
