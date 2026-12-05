#[test]
fn n4d2_dormant_census_counts_actual_production_callers() {
    let script = r#"
import re, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from scripts import check_durable_frontier_writer_call_sites as c
from scripts import check_legacy_supervision_census as b
from scripts.rust_lex import RustSource
root = Path(sys.argv[1]).resolve()
all_files = c._SKIP_PIN._lexical_rust_files(root, Path('src'))
parsed = {p: RustSource.read(p) for p in all_files}
basename = {p for p in all_files if c.is_test_file(p.name)}
resolved = c._SKIP_PIN._INVENTORY.test_only_module_files(
    production_files=[p for p in all_files if p not in basename],
    all_files=all_files,
    parsed_sources=parsed,
)
skips = {p.relative_to(root).as_posix() for p in basename | resolved}
pinned = b.ENTRIES.keys() | b.PROTECTED.keys()
sources = {}
for path in all_files:
    name = path.relative_to(root).as_posix()
    sources[name] = c._production_text(path, parsed=parsed[path]) if name not in skips or name in pinned else ''
errors = b.audit(sources, skips=skips)
assert not errors, errors
removed = re.compile(r'\b(?:restore_retired_o_watchers|RetiredOWatcherRestore|install_mapped_retired_o_watcher|o_only_restore|o_only_retry|record_retired_o_install_outcome|retired_o_install_due|o_install_reason|install_retired_o_watcher|claim_retired_o_watcher_for_host|o_only_install|OOnlyInstall(?:Request|Outcome|Reason))\b')
for path in all_files:
    code = '\n'.join(parsed[path].code_lines)
    assert not removed.search(code), f'{path}: removed retired symbol reintroduced'
for suffix in ['o_only_install.rs', 'o_only_install_tests.rs']:
    assert not (root / 'src/services/discord/watchers/lifecycle' / suffix).exists(), suffix
print('canonical_retired_production_writers=0')
print('removed_retired_install_restore_retry_symbols=0')
print('canonical_retired_condition_unchanged=true')
print('activation_ready=false')
"#;
    let output = std::process::Command::new("python3")
        .args(["-c", script, crate::runtime_layout::REPO_ROOT])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    print!("{report}");
    assert!(report.contains("canonical_retired_production_writers=0"));
    assert!(report.contains("removed_retired_install_restore_retry_symbols=0"));
    assert!(report.contains("canonical_retired_condition_unchanged=true"));
    assert!(report.contains("activation_ready=false"));
}
