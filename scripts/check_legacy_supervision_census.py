#!/usr/bin/env python3
import argparse
import sys
from pathlib import Path

try:
    from scripts import check_durable_frontier_writer_call_sites as classifier
    from scripts import skip_pin_registry as registry
except ModuleNotFoundError:
    import check_durable_frontier_writer_call_sites as classifier
    import skip_pin_registry as registry


def sync_skips(root, promoted_paths=(), deleted_paths=(), *, fragment=None):
    """Validate basename mounts, then sync resolver fragments without rewriting legacy pins."""
    pin = classifier._SKIP_PIN
    files = pin._lexical_rust_files(root, Path("src"))
    basename = {p for p in files if classifier.is_test_file(p.name)}
    resolved = pin._INVENTORY.test_only_module_files(production_files=[p for p in files if p not in basename], all_files=files)
    pin.validate_basename_mounts(files, basename, resolved)
    measured = {p.relative_to(root).as_posix(): "resolver" for p in resolved}
    prior = registry.load(root)
    for path in basename:
        rel = path.relative_to(root).as_posix()
        if rel in prior.rows and prior.rows[rel].payload == "basename":
            measured[rel] = "basename"
    existing = {p.relative_to(root).as_posix() for p in files}
    return registry.sync(root, measured, existing, promoted_paths, fragment, deleted=deleted_paths)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--sync-skips"]:
        parser = argparse.ArgumentParser(description="Synchronize lexical test-only pins")
        parser.add_argument('--promote', action='append', default=[], metavar='PATH',
                            help='explicitly remove this existing production module from the skip pin')
        parser.add_argument('--remove-deleted', '--delete-pin', action='append', default=[], metavar='PATH',
                            help='explicitly remove this deleted file from the skip pin')
        parser.add_argument('--fragment', metavar='NODE-ISSUE-SLICE',
                            help='skip-pin fragment for new pins (default: one auto fragment per new path)')
        args = parser.parse_args(sys.argv[2:])
        manual, written = sync_skips(Path.cwd(), args.promote, args.remove_deleted, fragment=args.fragment)
        for line in (*(f"skip pin fragment written: {path}" for path in written), *manual):
            print(line, file=sys.stderr if manual else sys.stdout)
        sys.exit(1 if manual else 0)
