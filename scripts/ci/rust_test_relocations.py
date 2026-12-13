"""Read historical and per-test Rust relocation records."""

import hashlib
from collections import Counter, defaultdict
from functools import cache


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


def _declaration_keys(repo_root, libraries, platforms, default_features, cfg_holds, canonical_cfg):
    owners = defaultdict(set)
    across_binaries, within_binary = defaultdict(list), defaultdict(list)
    for binary, (manifest_dir, inventory) in libraries.items():
        features = default_features(manifest_dir)
        for file in inventory.modules:
            owners[file].add(binary)
        for name, sites in inventory.tests.items():
            possible = [(site, cfg) for site, cfg in sites
                        if any(all(cfg_holds(predicate, target, features) is not False for predicate in cfg)
                               for target in platforms)]
            if len(possible) != 1:
                continue
            site, cfg = possible[0]
            cfg = tuple(sorted({canonical_cfg(p) for p in cfg}))
            filename = site.rsplit(":", 1)[0]
            key = (filename, name.rsplit("::", 1)[-1], cfg, tuple(inventory.ignores.get(site, ())))
            test = (binary, name)
            across_binaries[key].append(test)
            within_binary[(*key, inventory.attrs.get(site, ()))].append(test)

    @cache
    def sole_owner(filename):
        binaries = owners[(repo_root / filename).resolve()]
        return next(iter(binaries)) if len(binaries) == 1 else None

    return tuple({key: ids[0] for key, ids in declarations.items()
                  if len(ids) == 1 and ids[0][0] == sole_owner(key[0])}
                 for declarations in (across_binaries, within_binary))


def _explicit_moves(head_root, base_libs, head_libs, canonical_cfg):
    moves = {}
    for before, after in read_relocations(head_root):
        declared = []
        for libs, (binary, filename, name) in ((base_libs, before), (head_libs, after)):
            if binary not in libs:
                break
            inventory = libs[binary][1]
            sites = inventory.tests.get(name, ())
            if len(sites) == 1 and sites[0][0].rsplit(":", 1)[0] == filename:
                site, cfg = sites[0]
                declared.append((name.rsplit("::", 1)[-1], tuple(sorted({canonical_cfg(p) for p in cfg})),
                                 tuple(inventory.ignores.get(site, ())), inventory.attrs.get(site, ())))
        if len(declared) == 2 and declared[0] == declared[1]:
            moves[before[0::2]] = (after[0::2], (before[1], declared[0][0], after[1]))
    return moves


def relocation_moves(base_root, head_root, base_libs, head_libs, platforms, default_features, cfg_holds, canonical_cfg):
    base_across, base_within = _declaration_keys(base_root, base_libs, platforms, default_features, cfg_holds, canonical_cfg)
    head_across, head_within = _declaration_keys(head_root, head_libs, platforms, default_features, cfg_holds, canonical_cfg)
    moves = {origin: (head_across[key], key) for key, origin in base_across.items()
             if key in head_across and origin[0] != head_across[key][0]}
    moves.update((origin, (head_within[key], key)) for key, origin in base_within.items()
                 if key in head_within and origin[0] == head_within[key][0])
    moves.update(_explicit_moves(head_root, base_libs, head_libs, canonical_cfg))
    targets = Counter(target for target, _ in moves.values())
    return {origin: move for origin, move in moves.items() if targets[move[0]] == 1}
