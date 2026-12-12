import tempfile
import unittest
import re
import subprocess
import sys
from unittest.mock import patch
from pathlib import Path
from scripts import check_legacy_supervision_census as guard
from scripts.rust_lex import RustSource, StripState, strip_line
from scripts.ci.script_check_registry import registry_text


class SkipPromotionTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / 'src').mkdir()
        (self.root / 'scripts').mkdir()
        (self.root / 'src/lib.rs').write_text(
            'mod promoted;\n#[cfg(test)] mod still_test;\n#[cfg(test)] mod deleted;\n')
        for name in ('promoted.rs', 'still_test.rs', 'deleted.rs', 'fixture_tests.rs'):
            (self.root / 'src' / name).write_text('fn fixture() {}\n')
        self.path = self.root / 'scripts/test_only_module_skip_pin.py'
        self.original = (
            'PINNED_RESOLVER_TEST_ONLY_FILES = frozenset(\n    {\n'
            '        "src/promoted.rs",\n        "src/still_test.rs",\n        "src/deleted.rs",\n    }\n)\n')
        self.path.write_text(self.original)
        pinned = frozenset(('src/deleted.rs', 'src/promoted.rs', 'src/still_test.rs'))
        patched = patch.object(guard.classifier._SKIP_PIN, 'PINNED_RESOLVER_TEST_ONLY_FILES', pinned)
        patched.start()
        self.addCleanup(patched.stop)

    def outcome(self, promoted=()):
        try:
            guard.sync_skips(self.root, promoted)
        except RuntimeError as error:
            return str(error)
        return None

    def manual_step(self, relative, source=None):
        source = source or self.path
        label = source.relative_to(self.root).as_posix()
        line = source.read_text().splitlines().index('        "' + relative + '",') + 1
        return (f'{label}:{line}: delete the legacy pin `{relative}` by hand; '
                f'--sync-skips never rewrites {label}')

    def test_explicit_legacy_promotion_returns_a_manual_step_without_writing(self):
        self.assertEqual(guard.sync_skips(self.root, ('src/promoted.rs',)),
                         ([self.manual_step('src/promoted.rs')], []))
        self.assertEqual(self.path.read_text(), self.original)
        self.assertFalse((self.root / guard.registry.FRAGMENTS_REL).exists())

    def test_split_pin_preserves_delegate_and_child_until_manual_promotion(self):
        child = self.root / 'scripts/test_only_module_skip_pin_paths.py'
        child.write_text(self.original)
        delegate = 'from test_only_module_skip_pin_paths import *\n'
        self.path.write_text(delegate)
        (self.root / 'src/new_tests.rs').write_text('fn fixture() {}\n')
        (self.root / 'src/new_helper.rs').write_text('fn fixture() {}\n')
        owner = self.root / 'src/lib.rs'
        owner.write_text(owner.read_text() + '#[cfg(test)] mod new_helper;\n')
        self.assertEqual(guard.sync_skips(self.root, ('src/promoted.rs',)),
                         ([self.manual_step('src/promoted.rs', child)], []))
        self.assertEqual(self.path.read_text(), delegate)
        self.assertEqual(child.read_text(), self.original)
        self.assertFalse((self.root / guard.registry.FRAGMENTS_REL).exists())
        manual = self.original.replace('        "src/promoted.rs",\n', '')
        child.write_text(manual)
        fragment = guard.registry.FRAGMENTS_REL / guard.registry.auto_fragment('src/new_helper.rs')
        self.assertEqual(guard.sync_skips(self.root), ([], [fragment.as_posix()]))
        self.assertEqual(self.path.read_text(), delegate)
        self.assertEqual(child.read_text(), manual)
        self.assertEqual((self.root / fragment).read_text(), 'resolver | src/new_helper.rs\n')
        rows = guard.registry.load(self.root).rows
        self.assertNotIn('src/new_tests.rs', rows)
        self.assertIn('src/still_test.rs', rows)

    def test_explicit_legacy_deletion_returns_manual_step_without_writing(self):
        manual = self.original.replace('        "src/promoted.rs",\n', '')
        self.path.write_text(manual)
        (self.root / 'src/deleted.rs').unlink()
        with patch.object(guard.classifier._SKIP_PIN, 'PINNED_RESOLVER_TEST_ONLY_FILES',
                          frozenset(('src/deleted.rs', 'src/still_test.rs'))):
            self.assertEqual(guard.sync_skips(self.root, deleted_paths=('src/deleted.rs',)),
                             ([self.manual_step('src/deleted.rs')], []))
        self.assertEqual(self.path.read_text(), manual)
        self.assertFalse((self.root / guard.registry.FRAGMENTS_REL).exists())

    def test_existing_deletion_path_refuses_without_writing(self):
        with self.assertRaisesRegex(RuntimeError, 'deletion path still exists: src/still_test.rs'):
            guard.sync_skips(self.root, deleted_paths=('src/still_test.rs',))
        self.assertEqual(self.path.read_text(), self.original)

    def test_unpinned_deletion_refuses_without_writing(self):
        with self.assertRaisesRegex(RuntimeError, 'deletion is not pinned: src/missing.rs'):
            guard.sync_skips(self.root, deleted_paths=('src/missing.rs',))
        self.assertEqual(self.path.read_text(), self.original)

    def test_omitted_promotion_refuses_removal_without_writing(self):
        self.assertEqual(self.outcome(), 'refusing pin removal')
        self.assertEqual(self.path.read_text(), self.original)

    def test_missing_promotion_path_refuses_without_writing(self):
        original = self.original.replace('"src/promoted.rs",',
                                         '"src/promoted.rs",\n        "src/missing.rs",')
        self.path.write_text(original)
        pin = guard.classifier._SKIP_PIN
        with patch.object(pin, 'PINNED_RESOLVER_TEST_ONLY_FILES',
                          pin.PINNED_RESOLVER_TEST_ONLY_FILES | {'src/missing.rs'}):
            self.assertEqual(self.outcome(('src/promoted.rs', 'src/missing.rs')),
                             'promotion path missing: src/missing.rs')
        self.assertEqual(self.path.read_text(), original)

    def test_still_test_only_promotion_refuses_without_writing(self):
        self.assertEqual(self.outcome(('src/still_test.rs',)),
                         'promotion remains test-only: src/still_test.rs')
        self.assertEqual(self.path.read_text(), self.original)

    def test_basename_addition_needs_no_pin_without_removing_existing_resolver_pins(self):
        (self.root / 'src/new_tests.rs').write_text('fn fixture() {}\n')
        self.assertEqual(guard.sync_skips(self.root, ('src/promoted.rs',)),
                         ([self.manual_step('src/promoted.rs')], []))
        self.assertEqual(self.path.read_text(), self.original)
        manual = self.original.replace('        "src/promoted.rs",\n', '')
        self.path.write_text(manual)
        self.assertEqual(guard.sync_skips(self.root), ([], []))
        self.assertEqual(self.path.read_text(), manual)
        self.assertNotIn('new_tests.rs', manual)
        self.assertNotIn('fixture_tests.rs', manual)
        self.assertIn('"src/still_test.rs"', manual)
        self.assertFalse((self.root / guard.registry.FRAGMENTS_REL).exists())

    def test_basename_addition_and_deletion_leave_pin_bytes_unchanged(self):
        self.path.write_text(self.original.replace('        "src/promoted.rs",\n', ''))
        before = self.path.read_bytes()
        added = self.root / 'src/new_tests.rs'
        added.write_text('fn fixture() {}\n')
        pin = guard.classifier._SKIP_PIN
        with patch.object(pin, 'PINNED_RESOLVER_TEST_ONLY_FILES',
                          pin.PINNED_RESOLVER_TEST_ONLY_FILES - {'src/promoted.rs'}):
            self.assertEqual(guard.sync_skips(self.root), ([], []))
            self.assertEqual(self.path.read_bytes(), before)
            added.unlink()
            self.assertEqual(guard.sync_skips(self.root), ([], []))
        self.assertEqual(self.path.read_bytes(), before)
        self.assertFalse((self.root / guard.registry.FRAGMENTS_REL).exists())

    def test_sync_refuses_production_basename_mount_without_writing(self):
        (self.root / 'src/lib.rs').write_text('mod fixture_tests;\n')
        with self.assertRaisesRegex(RuntimeError, 'production module mounts basename test file'):
            guard.sync_skips(self.root)
        self.assertEqual(self.path.read_text(), self.original)

    def deletion_fragment(self):
        legacy = self.original
        for relative in ('src/promoted.rs', 'src/still_test.rs', 'src/deleted.rs'):
            legacy = legacy.replace('        "' + relative + '",\n', '')
        self.path.write_text(legacy)
        fragment = self.root / guard.registry.FRAGMENTS_REL / 'mac-mini-1-delete.txt'
        fragment.parent.mkdir()
        fragment.write_text('resolver | src/deleted.rs\nresolver | src/still_test.rs\n')
        (self.root / 'src/deleted.rs').unlink()
        return fragment, legacy

    def test_explicit_deleted_fragment_removes_only_missing_path(self):
        fragment, legacy = self.deletion_fragment()
        self.assertEqual(guard.sync_skips(self.root, (), ('src/deleted.rs',)),
                         ([], [fragment.relative_to(self.root).as_posix()]))
        self.assertEqual(fragment.read_text(), 'resolver | src/still_test.rs\n')
        self.assertEqual(self.path.read_text(), legacy)
        self.assertEqual(set(guard.registry.load(self.root).rows), {'src/still_test.rs'})

    def test_delete_pin_cli_alias_removes_only_missing_fragment_path(self):
        fragment, legacy = self.deletion_fragment()
        result = subprocess.run(
            [sys.executable, str(Path(guard.__file__).resolve()), '--sync-skips',
             '--delete-pin', 'src/deleted.rs'], cwd=self.root,
            capture_output=True, text=True, check=False, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, 'skip pin fragment written: '
                         + fragment.relative_to(self.root).as_posix() + '\n')
        self.assertEqual(result.stderr, '')
        self.assertEqual(fragment.read_text(), 'resolver | src/still_test.rs\n')
        self.assertEqual(self.path.read_text(), legacy)

    def test_deleted_pin_refuses_existing_unpinned_or_implicit_removal(self):
        for path, expected in (
            ('src/deleted.rs', 'deletion path still exists: src/deleted.rs'),
            ('src/missing.rs', 'deletion is not pinned: src/missing.rs'),
        ):
            with self.subTest(path=path):
                with self.assertRaisesRegex(RuntimeError, expected):
                    guard.sync_skips(self.root, ('src/promoted.rs',), (path,))
                self.assertEqual(self.path.read_text(), self.original)
        (self.root / 'src/deleted.rs').unlink()
        self.assertEqual(self.outcome(('src/promoted.rs',)), 'refusing pin removal')
        self.assertEqual(self.path.read_text(), self.original)


class RemovedRetiredPathTests(unittest.TestCase):
    INSTALLER = 'src/services/discord/watchers/lifecycle/o_only_install.rs'
    SYMBOL = re.compile(
        r'\b(?:restore_retired_o_watchers|RetiredOWatcherRestore|install_mapped_retired_o_watcher'
        r'|o_only_restore|o_only_retry|record_retired_o_install_outcome|retired_o_install_due'
        r'|o_install_reason|install_retired_o_watcher|claim_retired_o_watcher_for_host'
        r'|o_only_install|OOnlyInstall(?:Request|Outcome|Reason))\b'
    )

    def errors(self, raw, code, name):
        errors = [f'{name}: removed retired symbol {m.group()}' for m in self.SYMBOL.finditer(code)]
        lines = code.splitlines()
        for match in re.finditer(r'\binclude\s*!\s*\([^;]*?\)|#\[[^\]]*\]', raw, re.S):
            if 'o_only_install' not in match.group():
                continue
            line = raw[:match.start()].count('\n')
            column = match.start() - raw.rfind('\n', 0, match.start()) - 1
            active = lines[line][column:] if line < len(lines) else ''
            if active.startswith('#[') or re.match(r'include\s*!', active):
                errors.append(f'{name}: removed installer reinclude')
        return errors

    def inspect(self, source):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'source.rs'
            path.write_text(source)
            state = StripState()
            code = '\n'.join(strip_line(line, state) for line in source.splitlines())
            return self.errors(source, code, 'source.rs')

    def retired_symbol_error(self, path, parsed):
        match = self.SYMBOL.search('\n'.join(parsed.code_lines))
        if match:
            return f'{path}: removed retired symbol reintroduced: {match.group()}'
        return None

    def dormant_report(self, root):
        classifier = guard.classifier
        files, skips = classifier._scan_inputs(root, classifier.PINNED_TEST_ONLY_MODULE_FILES)
        for relative in (self.INSTALLER, self.INSTALLER.replace('.rs', '_tests.rs')):
            path = root / relative
            self.assertFalse(path.exists(), relative)
            self.assertNotIn(path, files)
            self.assertNotIn(path, skips)
        self.assertIn(root / 'src/services/discord/watchers/lifecycle/watcher_install_fixture_tests.rs', skips)
        pinned = guard.ENTRIES.keys() | guard.PROTECTED.keys()
        sources = {}
        for path in files:
            name = path.relative_to(root).as_posix()
            parsed = RustSource.read(path)
            self.assertIsNone(self.retired_symbol_error(name, parsed))
            sources[name] = (
                classifier._production_text(path, parsed=parsed)
                if path not in skips or name in pinned else ''
            )
        errors = guard.audit(sources, skips={p.relative_to(root).as_posix() for p in skips})
        self.assertEqual(errors, [])
        return '\n'.join((
            'canonical_retired_production_writers=0',
            'removed_retired_install_restore_retry_symbols=0',
            'canonical_retired_condition_unchanged=true',
            'activation_ready=false',
        ))

    def test_installer_files_and_symbols_are_physically_removed(self):
        report = self.dormant_report(Path.cwd())
        lines = report.splitlines()
        self.assertEqual(len(lines), 4)
        self.assertEqual(lines[0], 'canonical_retired_production_writers=0')
        self.assertEqual(lines[1], 'removed_retired_install_restore_retry_symbols=0')
        self.assertEqual(lines[2], 'canonical_retired_condition_unchanged=true')
        self.assertEqual(lines[3], 'activation_ready=false')
        print(report)

    def test_dormant_census_rejects_retired_restore_in_test_only_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'restore_tests.rs'
            prose = '// restore_retired_o_watchers\n'
            path.write_text(
                prose + '#[cfg(all(test, target_os = "windows"))]\n'
                'fn fixture() { restore_retired_o_watchers(); }\n'
            )
            error = self.retired_symbol_error(path, RustSource.read(path))
            self.assertIsNotNone(error)
            self.assertIn(str(path), error)
            self.assertIn('restore_retired_o_watchers', error)

            path.write_text(prose)
            self.assertIsNone(self.retired_symbol_error(path, RustSource.read(path)))

    def test_installer_direct_call_function_value_alias_and_reexport_fail(self):
        for source in (
            'fn startup() { install_retired_o_watcher(request); }',
            'fn startup() { let f = install_retired_o_watcher; }',
            'use crate::services::discord::install_retired_o_watcher as hidden;',
            'pub use hidden::OOnlyInstallRequest as Request;',
            'fn startup() { claim_retired_o_watcher_for_host(args); }',
            '#[cfg(test)] struct OOnlyInstallReason;',
        ):
            with self.subTest(source=source):
                self.assertTrue(self.inspect(source))

    def test_installer_reinclude_fails_in_every_cfg(self):
        for item in (
            '#[path = "watchers/lifecycle/o_only_install.rs"] mod hidden;',
            'include!("watchers/lifecycle/o_only_install.rs");',
            'pub use hidden::install_retired_o_watcher;',
        ):
            with self.subTest(item=item):
                self.assertTrue(self.inspect('#[cfg(test)]\n' + item))
                self.assertTrue(self.inspect(item))
                self.assertTrue(self.inspect('#[cfg(any(test, target_os = "linux"))]\n' + item))

    def test_installer_prose_is_ignored_but_test_only_symbols_are_removed(self):
        source = ('// install_retired_o_watcher\n'
                  'fn prose() { let a = r#"include!(\"o_only_install.rs\");"#; }\n')
        self.assertEqual(self.inspect(source), [])
        self.assertTrue(self.inspect(
            '#[cfg(test)] fn fixture() { install_retired_o_watcher(request); }'))


class DormantCensusTests(unittest.TestCase):
    def test_check_reads_each_source_once_and_reports_production_caller(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "src").mkdir()
            fixture = root / "src/fixture.rs"
            consumer = root / "src/consumer.rs"
            fixture.write_text('fn prose() { let text = "BootCohort"; }\n')
            consumer.write_text(
                "#[cfg(test)]\nfn fixture() { wait_released(); }\n"
                "fn start() {\n    install_process();\n}\n")
            files = [fixture, consumer]
            with (
                patch.object(guard.classifier, "_scan_inputs", return_value=(files, frozenset())),
                patch.dict(guard.PROTECTED, clear=True),
                patch.object(Path, "open", autospec=True, side_effect=Path.open) as opened,
            ):
                ok, report = guard.check(root)
            self.assertFalse(ok)
            self.assertEqual(report, "B1_DORMANT=FAIL\nsrc/consumer.rs:4:start: external install_process")
            self.assertCountEqual([call.args[0] for call in opened.call_args_list], files)

    def inspect(self, source, name="src/consumer.rs"):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "fixture.rs"
            path.write_text(source)
            code = guard.classifier._production_text(path)
            return guard.audit({name: code}, entries={}, protected={})

    def test_external_install_and_function_value_fail_with_owner(self):
        errors = self.inspect("fn start() { let f = BootCohort::install_process; }")
        self.assertEqual(len(errors), 2)
        self.assertTrue(all("src/consumer.rs:1:start:" in error for error in errors))

    def test_external_findings_keep_source_order_with_one_function_scan(self):
        source = (
            "use crate::BootCohort;\n"
            "fn start() { BootCohort::install_process(); }\n"
            "fn unrelated() {}\n"
            "fn boot_status() {\n"
            "    legacy_retired();\n"
            "    BootCohort::wait_released();\n"
            "}\n"
        )
        with patch.object(guard, "FN", wraps=guard.FN) as functions:
            errors = guard.audit({"src/quiet.rs": "fn quiet() {}", "src/consumer.rs": source},
                                 entries={}, protected={})
        self.assertEqual(errors, [
            "src/consumer.rs:1:<item>: external BootCohort",
            "src/consumer.rs:2:start: external BootCohort",
            "src/consumer.rs:2:start: external install_process",
            "src/consumer.rs:4:unrelated: external boot_status",
            "src/consumer.rs:5:boot_status: external legacy_retired",
            "src/consumer.rs:6:boot_status: external BootCohort",
            "src/consumer.rs:6:boot_status: external wait_released",
        ])
        self.assertEqual(functions.findall.call_count + functions.finditer.call_count, 1)

    def test_comment_strings_and_raw_strings_are_not_callers(self):
        source = '\n'.join(['// BootCohort::install_process', '/* nested /* BootPublication */ */',
            'fn prose() { let text = "BootCohort::install_process";',
            'let raw = r###"{ #[cfg(test)] BootPublication"###; }'])
        self.assertEqual(self.inspect(source), [])

    def test_prose_cannot_hide_real_caller_afterward(self):
        source = 'fn start() { let raw = r###"{ #[cfg(test)]"###; BootCohort::install_process(); }'
        self.assertEqual(len(self.inspect(source)), 2)

    def test_test_name_and_test_attribute_do_not_hide_production(self):
        for source in ('fn tests() { BootCohort::install_process(); }',
                       '#[test] fn tests() { BootCohort::install_process(); }'):
            with self.subTest(source=source):
                self.assertEqual(len(self.inspect(source)), 2)

    def test_test_basename_cannot_hide_an_unregistered_production_caller(self):
        self.assertEqual(len(self.inspect('fn start() { BootCohort::install_process(); }', 'src/fake_tests.rs')), 2)

    def test_cfg_test_and_all_test_are_excluded(self):
        for attr in ('#[cfg(test)]', '#[cfg(all(test, unix))]'):
            with self.subTest(attr=attr):
                self.assertEqual(self.inspect(attr + ' fn fixture() { BootCohort::install_process(); }'), [])

    def test_cfg_any_and_not_test_are_production(self):
        for attr in ('#[cfg(any(test, feature = "live"))]', '#[cfg(not(test))]'):
            with self.subTest(attr=attr):
                self.assertEqual(len(self.inspect(attr + ' fn start() { BootCohort::install_process(); }')), 2)

    def test_alias_reexport_and_macro_fail_closed(self):
        for source in ('use crate::services::discord::boot_retirement as hidden;',
                       'pub use hidden::BootCohort as Other;',
                       'macro_rules! hidden { () => { BootCohort::install_process() } }'):
            with self.subTest(source=source):
                self.assertTrue(self.inspect(source))

    def test_registered_test_module_is_excluded(self):
        self.assertEqual(guard.audit({'src/registered.rs': 'BootCohort'}, entries={}, protected={}, skips={'src/registered.rs'}), [])

    def test_canonical_and_other_retired_symbols_are_distinct(self):
        self.assertEqual(self.inspect('fn unrelated() { RETIRED.insert(key); }'), [])
        errors = self.inspect('fn writer() { legacy_supervision::RETIRED.get_or_init(make); }')
        self.assertEqual(len(errors), 1)
        self.assertIn(':writer: external legacy_supervision', errors[0])

    def test_protected_body_and_helper_manifest_drift_fail(self):
        errors = guard.audit({'primitive.rs': 'fn extra() {}', 'canonical.rs': 'changed'},
            entries={'primitive.rs': ''}, protected={'canonical.rs': {'*': guard.digest('original')}})
        self.assertEqual(len(errors), 2)
        self.assertIn('manifest drift', errors[0])
        self.assertIn('protected boot/RETIRED body', errors[1])

    # Narrowed pins run on the real main sources: what each function pin catches and what it lets pass.
    TURN = 'src/services/discord/tui_direct_pending_start/turn_retirement.rs'

    def protected_audit(self, path, edit=lambda code: code):
        code = edit(guard.classifier._production_text(Path(path)))
        return guard.audit({path: code}, entries={}, protected={path: guard.PROTECTED[path]})

    def test_main_sources_match_every_pin(self):
        for path in guard.PROTECTED:
            with self.subTest(path=path):
                self.assertEqual(self.protected_audit(path), [])

    def test_call_added_to_protected_function_fails_with_repin_digest(self):
        errors = self.protected_audit(self.TURN, lambda code: code.replace(
            'confirm_turn_channels(provider, config.map', 'drop(0);\n    confirm_turn_channels(provider, config.map', 1))
        self.assertEqual(len(errors), 1)
        self.assertIn(self.TURN + '::confirm_at_boot: protected boot/RETIRED body changed', errors[0])
        self.assertRegex(errors[0], r"re-pin 'confirm_at_boot': '[0-9a-f]{64}'")

    def test_edit_outside_protected_functions_passes(self):
        edited = lambda code: code.replace('let retire = |channel|',
                                           'let retire = |channel: u64|', 1)
        self.assertNotEqual(edited(guard.classifier._production_text(Path(self.TURN))),
                            guard.classifier._production_text(Path(self.TURN)))
        self.assertEqual(self.protected_audit(self.TURN, edited), [])

    def test_protected_function_renamed_or_deleted_fails(self):
        for edit in (lambda code: code.replace('fn confirm_at_boot(', 'fn confirm_on_boot(', 1),
                     lambda code: code[:code.index('pub fn confirm_at_boot(')]):
            with self.subTest(edit=edit):
                errors = self.protected_audit(self.TURN, edit)
                self.assertEqual(len(errors), 1)
                self.assertIn('::confirm_at_boot: protected function extraction failed (0 definitions)', errors[0])

    def test_extraction_failure_fails_closed(self):
        pins = {'f.rs': {'start': guard.digest('fn start() {}')}}
        for source, reason in (('fn start() {} fn start() {}', '2 definitions'),
                               ('fn start() { if x {', 'unbalanced body'),
                               ('fn start();', 'no body')):
            with self.subTest(source=source):
                errors = guard.audit({'f.rs': source}, entries={}, protected=pins)
                self.assertEqual(errors, [f'f.rs::start: protected function extraction failed ({reason})'])
        errors = guard.audit({}, entries={}, protected=pins)
        self.assertIn('f.rs: protected file missing or unpinned', errors)
        self.assertEqual(guard.audit({'f.rs': ''}, entries={}, protected={'f.rs': {}}),
                         ['f.rs: protected file missing or unpinned'])

    def test_braces_in_strings_and_comments_do_not_end_a_body(self):
        source = 'fn start(a: [u8; 2]) { let s = "}"; let c = \'}\'; // }\n /* } */ run(); }\nfn later() {}'
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'fixture.rs'
            path.write_text(source)
            code = guard.classifier._production_text(path)
        self.assertTrue(guard.function_text(code, 'start').endswith('run(); }'))

    def test_restored_retired_gate_fails(self):
        legacy = 'src/services/discord/health/legacy_supervision.rs'
        errors = guard.audit({legacy: 'static RETIRED: Set = Set::new();'}, entries={}, protected={})
        self.assertEqual(errors, [legacy + ': deleted RETIRED owner restored'])
        for reader in ('legacy_retired(p, c, "site")', 'retired_in(&cell, p, c)',
                       'RetiredForTest::new(p, c)'):
            with self.subTest(reader=reader):
                errors = self.inspect('fn backstop() { ' + reader + '; }')
                self.assertEqual(len(errors), 1)
                self.assertIn(':backstop: external ' + reader.split('(')[0].split('::')[0], errors[0])
        self.assertEqual(self.inspect('fn count() { counters.retired_incarnation += 1; }'), [])

    def test_new_primitive_macro_or_hidden_file_fails(self):
        entries = {guard.R + '.rs': ''}
        errors = guard.audit({guard.R + '.rs': 'macro_rules! spawn {}'}, entries=entries, protected={})
        self.assertTrue(any('activation syntax' in error for error in errors))
        errors = guard.audit({guard.R + '/hidden.rs': 'fn new() {}'}, entries={}, protected={})
        self.assertTrue(any('unclassified primitive file' in error for error in errors))

    def test_ci_wires_both_gate_and_self_tests(self):
        code = registry_text()
        self.assertIn('scripts/check_legacy_supervision_census.py', code)
        self.assertIn('tests.test_check_legacy_supervision_census', code)
