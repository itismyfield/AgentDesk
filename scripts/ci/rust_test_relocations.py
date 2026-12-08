"""Read historical and per-test Rust relocation records."""

import hashlib


RELOCATIONS = "scripts/ci/rust_test_relocations.txt"
RELOCATION_DIR = RELOCATIONS.removesuffix(".txt")


def _parse_rows(text, source):
    rows = []
    for number, line in enumerate(text.splitlines(), 1):
        words = line.split("#", 1)[0].split()
        if words and len(words) != 6:
            raise ValueError(f"{source}:{number}: expected 6 fields, found {len(words)}")
        if words:
            rows.append((tuple(words[:3]), tuple(words[3:])))
    return rows


def _check_duplicates(rows, source):
    origins = {before[0::2] for before, _ in rows}
    destinations = {after[0::2] for _, after in rows}
    if len(origins) != len(rows) or len(destinations) != len(rows):
        raise ValueError(f"{source}: a test ID appears in more than one row")


def parse_relocations(text):
    """Parse the historical list in its original row order for the merge driver."""
    rows = _parse_rows(text, RELOCATIONS)
    _check_duplicates(rows, RELOCATIONS)
    return rows


def read_relocations(root):
    """Read both formats from a checkout."""
    legacy = root / RELOCATIONS
    directory = root / RELOCATION_DIR
    return parse_relocation_records(legacy.read_text("utf-8") if legacy.is_file() else "",
                                    read_relocation_files(root))


def read_relocation_files(root):
    directory = root / RELOCATION_DIR
    return {path.name: path.read_text("utf-8") for path in directory.iterdir()} if directory.exists() else {}


def parse_relocation_records(legacy, records):
    """Validate the records and enforce uniqueness across both formats."""
    rows = _parse_rows(legacy, RELOCATIONS)
    for name, text in sorted(records.items()):
        source = f"{RELOCATION_DIR}/{name}"
        item = _parse_rows(text, source)
        if len(item) != 1:
            raise ValueError(f"{source}: expected exactly one relocation row")
        binary, _, test_id = item[0][0]
        digest = hashlib.sha256(f"{binary} {test_id}".encode("utf-8")).hexdigest()
        if name != f"{digest}.txt":
            raise ValueError(f"{source}: expected filename {digest}.txt for {binary} {test_id}")
        rows.extend(item)
    _check_duplicates(rows, f"{RELOCATIONS} and {RELOCATION_DIR}/")
    return sorted(rows, key=lambda row: row[0][0::2])
