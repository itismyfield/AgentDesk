#!/usr/bin/env python3
"""B1 dormant lexical gate; shared cfg/prose classification is not Rust name resolution.
Unknown primitive helpers, aliases/reexports, macros and external symbol references fail closed.
"""
import hashlib
import argparse
import re
import sys
from pathlib import Path
try:
    from scripts import check_durable_frontier_writer_call_sites as classifier
    from scripts import skip_pin_registry as registry
    from scripts.rust_lex import RustSource
except ModuleNotFoundError:
    import check_durable_frontier_writer_call_sites as classifier
    import skip_pin_registry as registry
    from rust_lex import RustSource

D = "src/services/discord/"
R = D + "runtime_bootstrap/boot_retirement"
INSTALLER = D + "watchers/lifecycle/o_only_install"
RETIRED_INSTALLER_FILES = (INSTALLER + ".rs", INSTALLER + "_tests.rs")
INSTALLER_FIXTURE = D + "watchers/lifecycle/watcher_install_fixture_tests.rs"
RETIRED_INSTALLER_SYMBOL = re.compile(
    r'\b(?:restore_retired_o_watchers|RetiredOWatcherRestore|install_mapped_retired_o_watcher'
    r'|o_only_restore|o_only_retry|record_retired_o_install_outcome|retired_o_install_due'
    r'|o_install_reason|install_retired_o_watcher|claim_retired_o_watcher_for_host'
    r'|o_only_install|OOnlyInstall(?:Request|Outcome|Reason))\b'
)
INSTALLER_REFERENCE = re.compile(r'\binclude\s*!\s*\([^;]*?\)|#\[.*?\]', re.S)
# Boot activation sites are pinned per function so unrelated edits elsewhere in a file pass;
# "*" pins a whole file.
PROTECTED = {
    'src/cli/dcserver.rs': {'handle_dcserver': '5d20c6f7d46cce8b33276280e75541732c21e35f626aac5468ebca54f0b851b8'},
    'src/services/discord/runtime_bootstrap.rs': {'run_bot': '5b63f16fc4b6ef6b73bf8621d59520d984b6ced31f19e9b467bf14f733f6ebb8',
        'start_standby_runtime': 'fe2e996b7e5fa48866d44cf039ba3d975dd5fbd15fceac68309f5db2b1cd3b6d'},
    'src/services/discord/inflight/removal/boot_reaper.rs': {
        'run_once': '6364c6e13da83bbf08092a6460de03dda10281c0af81b5f1293ab51b3ace9858',
        'prepare_before_reap': 'b078ba7304120c19b2674048a5ab645dc3059f0eb80bda94ef953cde50c45e19',
        'reap_inflight_rows_at_boot_blocking': '8a00433e9d5a2469bf2bc2314aa5155d5854fdc443897c3b59ddfd9b7f92a4c8',
        'reap_inflight_rows_at_boot_with_guard': 'b9514db5ef63f34a8b1d99d383b9989ca0bd3ef7429030a041833e735bc9fbaf',
        'reap_inflight_rows_after_preparation': 'bdc7ef941ae4f3b7da82e5bc40089fcab821d5f521e72729425c6bee078af36f'},
    'src/services/discord/tui_direct_pending_start/turn_retirement.rs': {'confirm_at_boot': '53c1e84d73a6cfd3aa95d1c1c62b525d4e86528fb759bb5cf577b190df8bb1b3'},
    'src/services/discord/runtime_bootstrap/o_writer_host.rs': {'adopted': '0fe2f48e1465b84da5a3b7155df25e012efc1510762c78a4c61ae55ea48f2a23'},
    'src/services/discord/health/snapshot.rs': {'build_health_snapshot_inner': '060791a2c474b02998add507d9350a7162f133443333304d5d4ff6d91617f47c'}}
SYMBOL = re.compile(r"\b(?:Boot(?:Cohort|Slot|Publication|WorkOnce|Roster|Bot|Selection|Result|RetirementHealth)|boot_retirement|boot_status|install_process|wait_released|publish_with)\b")
# The deleted RETIRED gate (#6325 23C): any production return of its owner or readers fails.
RETIRED_GATE = re.compile(r"\b(?:legacy_supervision|legacy_retired|retired_in|RetiredForTest)\b")
FN = re.compile(r"\bfn\s+(\w+)")

def digest(code):
    return hashlib.sha256(re.sub(r"\s+", "", code).encode()).hexdigest()

def function_text(code, name):
    """One `fn name` item, from its line start to the matching brace; `code` is production text,
    whose strings and comments are already blanked, so braces inside them never count."""
    found = list(re.finditer(r"\bfn\s+" + re.escape(name) + r"\b", code))
    if len(found) != 1:
        raise ValueError(f"{len(found)} definitions")
    start = code.rfind("\n", 0, found[0].start()) + 1
    depth = nest = 0
    for at in range(found[0].end(), len(code)):
        nest += {"(": 1, "[": 1, ")": -1, "]": -1}.get(code[at], 0) if depth == 0 else 0
        if code[at] == ";" and depth == nest == 0:
            raise ValueError("no body")
        depth += {"{": 1, "}": -1}.get(code[at], 0)
        if code[at] == "}" and depth == 0:
            return code[start:at + 1]
    raise ValueError("unbalanced body")

def protected_errors(path, code, pins):
    errors = []
    for name, expected in pins.items():
        try:
            actual = digest(code if name == "*" else function_text(code, name))
        except ValueError as error:
            errors.append(f"{path}::{name}: protected function extraction failed ({error})")
            continue
        if actual != expected:
            errors.append(f"{path}::{name}: protected boot/RETIRED body changed; "
                          f"after review re-pin {name!r}: {actual!r}")
    return errors

def retired_installer_errors(name, parsed):
    code, no_comments = parsed.active_views
    errors = [
        f"{name}: removed retired symbol {match.group()}"
        for match in RETIRED_INSTALLER_SYMBOL.finditer("\n".join(parsed.code_lines))
    ]
    if "o_only_install" in no_comments:
        for match in INSTALLER_REFERENCE.finditer(no_comments):
            if "o_only_install" in match.group() and INSTALLER_REFERENCE.match(code, match.start()):
                errors.append(f"{name}: removed installer reinclude")
    return errors

def retired_boot_path(path):
    return path == R + ".rs" or path.startswith(R + "/")

def audit(sources, protected=PROTECTED, skips=frozenset()):
    errors = []
    for path, pins in protected.items():
        if path not in sources or not pins:
            errors.append(f"{path}: protected file missing or unpinned")
        errors.extend(protected_errors(path, sources.get(path, ""), pins))
    for path, code in sources.items():
        if retired_boot_path(path):
            errors.append(f"{path}: deleted boot retirement module restored")
        if path in skips:
            continue
        if "/legacy_supervision" in path:
            errors.append(f"{path}: deleted RETIRED owner restored")
        pattern = re.compile(SYMBOL.pattern + "|" + RETIRED_GATE.pattern)
        matches = pattern.finditer(code)
        match = next(matches, None)
        if match is None:
            continue
        functions = FN.finditer(code)
        function = next(functions, None)
        owner = "<item>"
        line = 1
        previous = 0
        while match is not None:
            offset = match.start()
            while function is not None and function.end() <= offset:
                owner = function.group(1)
                function = next(functions, None)
            line += code.count("\n", previous, offset)
            previous = offset
            errors.append(f"{path}:{line}:{owner}: external {match.group()}")
            match = next(matches, None)
    return errors

def check(root):
    try:
        files, skips = classifier._scan_inputs(root, classifier.PINNED_TEST_ONLY_MODULE_FILES)
        retired_paths = {root / relative for relative in RETIRED_INSTALLER_FILES}
        errors = [
            f"{path.relative_to(root)}: deleted installer restored"
            for path in sorted(retired_paths)
            if path.exists() or path.is_symlink() or path in files or path in skips
        ]
        if root / INSTALLER_FIXTURE not in skips:
            errors.append(f"{INSTALLER_FIXTURE}: test fixture is not in the validated skip set")
        sources = {}
        for path in files:
            name = path.relative_to(root).as_posix()
            parsed = RustSource.read(path)
            errors.extend(retired_installer_errors(name, parsed))
            if path not in skips or name in PROTECTED or retired_boot_path(name):
                sources[name] = classifier._production_text(path, parsed=parsed)
        errors.extend(audit(sources, skips={p.relative_to(root).as_posix() for p in skips}))
    except (OSError, RuntimeError) as error:
        errors = [str(error)]
    if errors:
        return False, "B1_DORMANT=FAIL\n" + "\n".join(errors)
    names = "canonical_retired_production_writers boot_cohort_application_install_calls boot_barrier_application_wait_calls boot_publication_application_calls typed_completion_live_reaper_connections boot_health_endpoint_connections"
    return True, "\n".join((
        "B1_DORMANT=PASS",
        *(name + "=0" for name in names.split()),
        "removed_retired_install_restore_retry_symbols=0",
        "canonical_retired_condition_unchanged=true",
        "activation_ready=false",
    ))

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
    ok, report = check(Path.cwd())
    print(report)
    sys.exit(0 if ok else 1)
