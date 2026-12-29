"""Disk-reader guard fixtures exercise references, and narrow exceptions."""
import copy
import os
import sys
import tempfile
import time
import unittest
import subprocess
from unittest.mock import patch
from pathlib import Path

from scripts import check_config_snapshot_readers as guard


class ConfigSnapshotReadersTests(unittest.TestCase):
    def entry(self, path, code, name='allowed'):
        refs, errors, items = guard.scan_text(path, code)
        self.assertEqual(errors, [])
        item, = [item for item in (items or guard.functions(code)) if item[0] == name]
        counts = guard.Counter(api for at, api in refs if item[1] <= at < item[2])
        return {'file': path, 'function': name, 'signature': item[3],
                'kind': 'shared-fallback', 'reason': 'A/B fixture',
                'tests': ['fixture_snapshot_A_disk_B'], 'apis': dict(counts),
                'sha256': guard.digest(code[item[1]:item[2]])}

    def fixture(self, extra=''):
        path = 'src/reader.rs'
        code = 'fn allowed() { crate::config::load(); }\n' + extra
        return path, code, self.entry(path, code)

    def errors(self, code, entries=()):
        return guard.audit({'src/reader.rs': code}, entries, required=())[0]

    def test_current_function_exception_is_narrow_and_nonempty(self):
        path, code, entry = self.fixture()
        errors, counts = guard.audit({path: code}, [entry], required=())
        self.assertEqual(errors, [])
        self.assertEqual(counts['production_files'], 1)
        self.assertEqual(counts['disk_references'], 1)

    def test_consumer_loader_reintroduction_is_red(self):
        path, code, entry = self.fixture('fn consumer() { crate::config::load_graceful(); }')
        errors, _ = guard.audit({path: code}, [entry], required=())
        self.assertTrue(any('consumer: unapproved' in error for error in errors), errors)

    def test_consumer_function_value_is_red_without_call_parenthesis(self):
        code = 'fn consumer() { spawn_blocking(crate::config::load_graceful); }'
        self.assertTrue(any('unapproved' in error for error in self.errors(code)))

    def test_scan_without_yaml_parser_visits_paths_once(self):
        code = 'fn plain() { let _ = 7; }'
        with patch.object(guard, 'PATH', wraps=guard.PATH) as paths:
            result = guard.scan_text('src/plain.rs', code)
        self.assertEqual(result, ([], [], []))
        paths.finditer.assert_called_once_with(code)

    def test_raw_yaml_config_read_is_red(self):
        code = ('fn consumer() { let path = crate::config::config_path::config_path_in(root); '
                'let bytes = read_optional(path); serde_yaml::from_slice::<Config>(&bytes); }')
        errors = self.errors(code)
        self.assertTrue(any('raw-config-yaml' in error for error in errors), errors)
        self.assertTrue(any('config_path_in' in error for error in errors), errors)

    def test_direct_reader_scans_paths_once_without_skipping_yaml(self):
        code = 'fn x(){ crate::config::load(); }'
        with patch.object(guard, 'PATH', wraps=guard.PATH) as paths:
            refs, errors, items = guard.scan_text('src/reader.rs', code)
        self.assertEqual(refs, [(code.index('crate::'), 'crate::config::load')])
        self.assertEqual(errors, [])
        self.assertEqual(items, [('x', 0, len(code), 'fnx()')])
        paths.finditer.assert_called_once_with(code)
        yaml = 'fn x() { let _: Config = serde_yaml::from_str(text); }'
        refs, errors, _ = guard.scan_text('src/reader.rs', yaml)
        self.assertEqual(refs, [(yaml.index('serde_yaml::'), 'raw-config-yaml')])
        self.assertEqual(errors, [])

    def test_absolute_path_raw_yaml_and_config_type_alias_are_red(self):
        for declaration, typename in (('', 'crate::config::Config'),
                                      ('use crate::config::Config as Candidate;', 'Candidate'),
                                      ('type Candidate = crate::config::Config;', 'Candidate')):
            code = (declaration + 'fn consumer() { let bytes = std::fs::read(path); '
                    'let value: ' + typename + ' = serde_yaml::from_str(&bytes); }')
            with self.subTest(typename=typename):
                self.assertTrue(any('raw-config-yaml' in error for error in self.errors(code)))

    def test_proof_mapping_is_bound_to_an_existing_source_function(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'src').mkdir()
            (root / 'src/proof.rs').write_text('#[test] fn check_contract() {}')
            rows = [{'tests': ['src/proof.rs::check_contract']}]
            self.assertEqual(guard.proof_errors(root, rows), [])
            for proof in ('src/proof.rs::missing', 'src/missing.rs::check_contract',
                          'src/../escape.rs::check_contract', 'TODO'):
                with self.subTest(proof=proof):
                    self.assertTrue(guard.proof_errors(root, [{'tests': [proof]}]))

    def test_proof_selector_requires_a_test_attribute_and_ignores_prose(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'src').mkdir()
            path = root / 'src/proof.rs'
            rows = [{'tests': ['src/proof.rs::check_contract']}]
            rejected = (
                '// #[test] fn check_contract() {}',
                'const TEXT: &str = "#[test] fn check_contract() {}";',
                'fn check_contract() {}',
                '#[test] fn another_contract() {} fn check_contract() {}',
            )
            for source in rejected:
                with self.subTest(source=source):
                    path.write_text(source)
                    self.assertTrue(guard.proof_errors(root, rows))
            for attribute in ('#[test]', '#[tokio::test]', '#[async_std::test]'):
                with self.subTest(attribute=attribute):
                    path.write_text(attribute + ' async fn check_contract() {}')
                    self.assertEqual(guard.proof_errors(root, rows), [])

    def test_aliased_yaml_parser_and_deserializer_constructor_are_red(self):
        for parser in ('use serde_yaml::from_str as decode; fn consumer() { let c: Config = decode(text); }',
                       'fn consumer() { serde_yaml::Deserializer::from_str(text); Config::deserialize(value) }',
                       self.production('fn reader(path: &std::path::Path) {\n    use serde::Deserialize;\n'
                                       '    let bytes = std::fs::read_to_string(path).unwrap();\n'
                                       '    let config = crate::config::Config::deserialize(\n'
                                       '        serde_yaml::Deserializer::from_str(&bytes),\n    )\n'
                                       '    .unwrap();\n    drop(config);\n}\n')):
            with self.subTest(parser=parser):
                self.assertTrue(any('raw-config-yaml' in error for error in self.errors(parser)))

    def test_range_operator_before_loader_is_not_member_access(self):
        for expression in ('0..crate::config::load_graceful().server.port',
                           '..crate::config::load_graceful().server.port',
                           '0..=crate::config::load_graceful().server.port'):
            with self.subTest(expression=expression):
                code = self.production('fn accidental_reader() { let _range = ' + expression + '; }')
                self.assertTrue(any('accidental_reader: unapproved' in error for error in self.errors(code)))
        errors = guard.audit({'src/config.rs': 'fn f(cache: &Cache) { cache.load(); }'}, [], required=())[0]
        self.assertFalse(any('unapproved' in error for error in errors), errors)

    def approved_reader(self, kind='boot'):
        path = 'src/services/discord_config_audit.rs'
        code = 'pub fn load_runtime_config(root: &Path) -> Loaded { crate::config::config_path::load_config_file(root) }\n'
        entry = self.entry(path, code, 'load_runtime_config')
        entry.update(kind=kind, callers={'src/bootstrap.rs::initialize': 1})
        sources = {path: code, 'src/bootstrap.rs':
                   'fn initialize() { crate::services::discord_config_audit::load_runtime_config(root); }'}
        return sources, entry

    def test_repeated_wrapper_calls_compute_caller_scopes_once_per_file(self):
        sources, entry = self.approved_reader()
        reader_call = 'crate::services::discord_config_audit::load_runtime_config(root); '
        code = 'fn initialize() { ' + reader_call * 3 + '}\nfn unrelated() {}'
        sources['src/bootstrap.rs'] = code
        caller = 'src/bootstrap.rs::initialize'
        entry['callers'][caller] = 3
        with patch.object(guard, 'enclosing', wraps=guard.enclosing) as enclosing:
            self.assertEqual(guard.audit(sources, [entry], required=())[0], [])
        offsets = [call.args[1] for call in enclosing.call_args_list]
        self.assertEqual(offsets.count(code.index('fn unrelated')), 1)
        entry['callers'][caller] -= 1
        errors, _ = guard.audit(sources, [entry], required=())
        self.assertEqual(errors, [f"{caller}: caller count mismatch for {entry['file']}:{entry['function']}: 3"])

    def test_new_caller_of_approved_fresh_reader_is_red(self):
        sources, entry = self.approved_reader()
        self.assertEqual(guard.audit(sources, [entry], required=())[0], [])
        reader = 'crate::services::discord_config_audit::load_runtime_config'
        cases = (
            ('', 'fn auth_token() -> Option<String> { ' + reader
             + '(&crate::config::runtime_root()?).ok()?.config.server.auth_token }'),
            ('', 'use ' + reader + ' as fresh; fn auth_token() { fresh(root); }'),
            ('', 'fn auth_token() { roots.map(' + reader + '); }'),
            ('', 'use crate::services::discord_config_audit as audit; fn auth_token() { audit::load_runtime_config(root); }'),
            ('', 'use crate::services::discord_config_audit::*; fn auth_token() { load_runtime_config(root); }'),
            ('pub use discord_config_audit::load_runtime_config as fresh;',
             'fn auth_token() { crate::services::fresh(root); }'),
        )
        for kind in ('boot', 'editor'):
            for reexport, client in cases:
                with self.subTest(kind=kind, client=client):
                    sources, entry = self.approved_reader(kind)
                    sources.update({'src/services/mod.rs': reexport, 'src/cli/client.rs': client})
                    errors = guard.audit(sources, [entry], required=())[0]
                    self.assertTrue(any('src/cli/client.rs::auth_token: unapproved caller' in error
                                        for error in errors), errors)
        sources, entry = self.approved_reader()
        path = 'src/services/discord_config_audit.rs'
        sources[path] += 'fn runtime_token() { load_runtime_config(root); }'
        self.assertTrue(any('runtime_token: unapproved caller' in error
                            for error in guard.audit(sources, [entry], required=())[0]))
        sources, entry = self.approved_reader()
        sources['src/bootstrap.rs'] = 'fn initialize() {}'
        self.assertTrue(any('caller count mismatch' in error
                            for error in guard.audit(sources, [entry], required=())[0]))
        del entry['callers']
        self.assertTrue(any('invalid function exception' in error
                            for error in guard.audit(sources, [entry], required=())[0]))

    def test_child_module_reader_path_and_associated_reader_fail_closed(self):
        path = 'src/cli/session_termination.rs'
        code = ('mod node { pub(super) fn run() { crate::config::load(); } }\n'
                'pub fn entry() { node::run(); }\n')
        entry = self.entry(path, code, 'run')
        entry.update(kind='standalone', callers={'src/cli/session_termination.rs::entry': 1})
        self.assertEqual(guard.audit({path: code}, [entry], required=())[0], [])
        errors = guard.audit({path: code + 'fn status() { node::run(); }'}, [entry], required=())[0]
        self.assertTrue(any('session_termination.rs::status: unapproved caller' in error for error in errors), errors)
        code = 'impl Reader { fn run() { crate::config::load(); } }\n'
        entry = self.entry(path, code, 'run')
        entry.update(kind='standalone', callers={})
        self.assertTrue(any('must be a module-level function' in error
                            for error in guard.audit({path: code}, [entry], required=())[0]))

    def mount_errors(self, lib, entries=()):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'src').mkdir()
            (root / 'src/lib.rs').write_text(lib)
            (root / 'src/extra_tests.rs').write_text('pub fn hidden() { crate::config::load(); }\n')
            (root / 'src/reader.rs').write_text('pub fn allowed() { crate::config::load(); }\n')
            files, skipped = guard.skip_pin.validated_scan_files(
                root, Path('src'), guard.skip_pin.is_basename_test_file)
            self.assertIn(root / 'src/extra_tests.rs', skipped)
            return guard.production_sources(root, files, skipped, list(entries))[1]

    def test_production_include_cannot_reuse_a_skipped_test_file(self):
        for lib in ('include!("extra_tests.rs");', 'include!(concat!(env!("OUT_DIR"), "/x.rs"));',
                    'include!("../outside.rs");'):
            with self.subTest(lib=lib):
                self.assertTrue(any('production include!' in error for error in self.mount_errors(lib)))
        for lib in ('#[cfg(test)]\ninclude!("extra_tests.rs");',
                    '#[cfg(test)]\nmod t { include!("extra_tests.rs"); }', 'include!("reader.rs");'):
            with self.subTest(lib=lib):
                self.assertEqual(self.mount_errors(lib), [])
        remount = '#[path = "reader.rs"]\nmod other;'
        self.assertEqual(self.mount_errors(remount), [])
        self.assertTrue(any('remounts approved reader' in error for error in
                            self.mount_errors(remount, [{'kind': 'boot', 'file': 'src/reader.rs'}])))
        nested = 'mod services { mod discord { #[path = "../../reader.rs"] mod other; } }'
        self.assertEqual(self.mount_errors(nested), [])
        self.assertTrue(any('remounts approved reader' in error for error in
                            self.mount_errors(nested, [{'kind': 'boot', 'file': 'src/reader.rs'}])))
        self.assertTrue(any('outside src/' in error for error in
                            self.mount_errors(nested.replace('reader.rs', '../reader.rs'))))
        alias = '#[path = "."] pub mod scan_alias { #[path = "extra_tests.rs"] pub mod hidden; }'
        with self.assertRaisesRegex(RuntimeError, 'production module mounts basename test file'):
            self.mount_errors(alias)
        remount = alias.replace('extra_tests.rs', 'reader.rs')
        self.assertTrue(any('remounts approved reader' in error for error in
                            self.mount_errors(remount, [{'kind': 'boot', 'file': 'src/reader.rs'}])))
        self.assertTrue(any('production include!' in error for error in
                            self.mount_errors('#[path = "other"] mod alias { include!("extra_tests.rs"); }')))

    def test_tracked_file_missing_and_empty_tracked_census_fail_closed(self):
        root = Path('/checkout')
        with patch.object(guard.subprocess, 'run') as run:
            run.return_value = subprocess.CompletedProcess([], 0, 'src/lib.rs\0src/missing.rs\0', '')
            self.assertEqual(guard.tracked_missing(root, [root / 'src/lib.rs']),
                             ['src/missing.rs: tracked source missing from scan'])
            run.return_value = subprocess.CompletedProcess([], 0, '', '')
            with self.assertRaisesRegex(RuntimeError, 'census is empty'):
                guard.tracked_missing(root, [])

    def test_grouped_alias_module_alias_and_reexport_are_red(self):
        cases = [
            'use crate::config::load as disk; fn consumer() { disk(); }',
            'use crate::{config::{load_graceful as disk}}; fn consumer() { disk(); }',
            'use crate::config as cfg; fn consumer() { cfg::load(); }',
            'pub use crate::config::load as disk;',
            'pub use crate::config as cfg;',
            'use crate::config::{self as cfg}; fn consumer() { cfg::load(); }',
            'fn consumer() { use crate::config::load; let function = load; }',
        ]
        for code in cases:
            with self.subTest(code=code):
                self.assertTrue(self.errors(code))

    def test_config_glob_is_fail_closed(self):
        for code in ('use crate::config::*; fn consumer() { load(); }',
                     'use crate::config as c; use c::*; fn consumer() { load(); }'):
            with self.subTest(code=code):
                self.assertTrue(any('glob' in error for error in self.errors(code)))

    def test_non_ascii_config_alias_and_raw_parser_outside_function_are_red(self):
        code = 'use crate::config as 설정; fn consumer() { 설정::load(); }'
        self.assertTrue(any('unsupported config import alias' in error for error in self.errors(code)))
        code = 'const PARSER: fn() -> Config = serde_yaml::from_str::<Config>;'
        self.assertTrue(any('unowned raw-config-yaml' in error for error in self.errors(code)))

    def test_conflicting_alias_is_fail_closed(self):
        code = 'use crate::config::load as x; mod inner { use other::thing as x; fn f() { x(); } }'
        self.assertTrue(any('ambiguous' in error for error in self.errors(code)))

    def test_parent_namespace_alias_cannot_hide_a_child_reader(self):
        path, code, entry = self.fixture()
        cases = (
            ('extern crate self as root;', 'root::config::load_graceful();'),
            ('use serde_yaml as yaml;',
             'let value: Config = yaml::from_str(text);'),
            ('use serde_yaml::from_str as decode;',
             'let value: Config = decode(text);'),
            ('use crate::config as cfg;', 'cfg::load_graceful();'),
            ('use crate as root;', 'root::config::load_graceful();'),
            ('use crate::config::Config as Candidate;',
             'let value: Candidate = serde_yaml::from_str(text);'),
            ('type Candidate = crate::config::Config;',
             'let value: Candidate = serde_yaml::from_str(text);'),
        )
        for declaration, reader in cases:
            with self.subTest(declaration=declaration):
                sources = {path: code + declaration + 'mod child;',
                           'src/reader/child.rs': 'use super::*; fn consumer() { ' + reader + ' }'}
                self.assertTrue(guard.audit(sources, [entry], required=())[0])

    def test_relative_imports_cannot_erase_the_parent_config_namespace(self):
        path, code, entry = self.fixture()
        cases = (
            ('use crate::config::config_path;',
             'use super::config_path; config_path::load_config_file(path);'),
            ('use crate::config;', 'use super::config as cfg; cfg::load_graceful();'),
            ('use crate::config;', 'use super::config; config::load_graceful();'),
            ('use crate::config;', 'use super as parent; parent::config::load_graceful();'),
            ('use crate::config;', 'use super::config::{load as disk}; disk();'),
            ('use crate::config::Config;',
             'use super::Config as Candidate; let c: Candidate = serde_yaml::from_str(text);'),
        )
        for parent, child in cases:
            with self.subTest(child=child):
                sources = {path: code + parent + 'mod child;',
                           'src/reader/child.rs': 'fn consumer() { ' + child + ' }'}
                self.assertTrue(guard.audit(sources, [entry], required=())[0])

    def test_dynamic_config_module_macro_is_unclassified(self):
        path, code, entry = self.fixture()
        source = code + ('macro_rules! read { ($module:path) => { $module::load(); }; } '
                         'fn consumer() { read!(crate::config); }')
        self.assertTrue(guard.audit({path: source}, [entry], required=())[0])

    def test_raw_identifiers_and_whitespace_paths_are_red(self):
        for code in ('fn f() { crate :: config :: load_graceful(); }',
                     'fn f() { crate::r#config::r#load(); }'):
            with self.subTest(code=code):
                self.assertTrue(any('unapproved' in error for error in self.errors(code)))

    def test_editor_exception_does_not_cover_runtime_neighbor(self):
        path, code, entry = self.fixture('fn runtime_voice() { crate::config::load(); }')
        errors, _ = guard.audit({path: code}, [entry], required=())
        self.assertTrue(any('runtime_voice: unapproved' in error for error in errors), errors)

    def test_indirect_editor_consumer_rollback_is_pinned_without_exception(self):
        code = 'fn allowed() { if let Some(live) = snapshot() { return live; } load_editable_config() }'
        entry = self.entry('src/reader.rs', code)
        entry['kind'] = 'snapshot-consumer'
        self.assertEqual(entry['apis'], {})
        errors, _ = guard.audit({'src/reader.rs': code}, [entry], required=())
        self.assertEqual(errors, ['disk API census is empty; producer/exception coverage disappeared'])
        altered = 'fn allowed() { load_editable_config() }'
        self.assertTrue(any('signature/body changed' in error
                            for error in guard.audit({'src/reader.rs': altered}, [entry], required=())[0]))
        altered = code.replace('load_editable_config()', 'crate::config::load()')
        self.assertTrue(any('API count mismatch' in error
                            for error in guard.audit({'src/reader.rs': altered}, [entry], required=())[0]))

    def test_added_reference_and_changed_body_are_red(self):
        path, code, entry = self.fixture()
        changed = code.replace('crate::config::load();',
                               'crate::config::load(); crate::config::load();')
        errors, _ = guard.audit({path: changed}, [entry], required=())
        self.assertTrue(any('API count mismatch' in error for error in errors), errors)
        self.assertTrue(any('signature/body changed' in error for error in errors), errors)

    def test_exception_expansion_without_repin_is_red(self):
        path, code, entry = self.fixture()
        changed = code.replace('load();', 'load_graceful();')
        errors, _ = guard.audit({path: changed}, [entry], required=())
        self.assertTrue(any('signature/body changed' in error for error in errors), errors)
        self.assertTrue(any('API count mismatch' in error for error in errors), errors)

    def test_empty_stale_duplicate_and_ambiguous_registry_are_red(self):
        path, code, entry = self.fixture()
        for field, value in [('function', ''), ('signature', ''), ('file', '*'),
                             ('apis', {}), ('apis', {'load': 0})]:
            altered = copy.deepcopy(entry)
            altered[field] = value
            with self.subTest(field=field, value=value):
                self.assertTrue(guard.audit({path: code}, [altered], required=())[0])
        self.assertTrue(guard.audit({path: code}, [entry, entry], required=())[0])
        self.assertTrue(guard.audit({}, [entry], required=())[0])
        duplicate = code + 'mod inner { fn allowed() { crate::config::load(); } }'
        self.assertTrue(any('expected one function' in error
                            for error in guard.audit({path: duplicate}, [entry], required=())[0]))

    def test_missing_anchor_and_empty_scan_never_pass_as_zero(self):
        self.assertTrue(any('required source missing' in error for error in guard.audit({}, [])[0]))
        self.assertTrue(any('target count is zero' in error for error in guard.audit({}, [])[0]))
        self.assertTrue(any('census is empty' in error
                            for error in guard.audit({'src/reader.rs': 'fn f() {}'}, [], required=())[0]))

    def production(self, source):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'case.rs'
            path.write_text(source)
            return guard._production_text(path)

    def test_nested_cfg_test_does_not_exempt_production_line_four(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'case.rs'
            for api in ('crate::config::load', 'crate::config::load_graceful'):
                source = 'mod nested {\n#![cfg(test)]\n}\n' + f'fn bypass() {{ {api}(); }}\n'
                path.write_text(source, encoding='utf-8')
                with patch.object(Path, 'read_text', autospec=True, side_effect=Path.read_text) as read:
                    code = guard._production_text(path)
                self.assertEqual([call.args[0] for call in read.call_args_list].count(path), 1)
                refs, errors, _ = guard.scan_text('src/reader.rs', code)
                self.assertEqual(errors, [])
                self.assertEqual(refs, [(source.index(api), api)])
                self.assertEqual([code[:at].count('\n') + 1 for at, _ in refs], [4])
                parsed = guard.RustSource.read(path)
                with patch.object(Path, 'read_text', autospec=True, side_effect=Path.read_text) as read:
                    self.assertEqual(guard._production_text(path, parsed=parsed), code)
                read.assert_not_called()

    def test_file_leading_cfg_test_stays_exempt(self):
        code = self.production('#![cfg(test)]\nfn helper() { crate::config::load(); }\n')
        self.assertEqual(guard.scan_text('src/reader.rs', code)[0], [])

    def test_mixed_cfg_and_macro_tokens_stay_production(self):
        for attribute in ('#[cfg(any(test, unix))]', '#[cfg(not(test))]',
                          '#[cfg(all(not(test), unix))]'):
            with self.subTest(attribute=attribute):
                code = self.production(attribute + '\nfn f() { crate::config::load(); }')
                self.assertTrue(guard.scan_text('src/reader.rs', code)[0])
        code = self.production('macro_rules! f { () => { crate::config::load(); }; }')
        self.assertTrue(guard.scan_text('src/reader.rs', code)[0])

    def test_test_module_prose_and_string_braces_are_masked(self):
        code = self.production('// crate::config::load();\n'
                               'fn f() { let text = r#"} crate::config::load();"#; }\n'
                               '#[cfg(test)]\nmod tests { fn t() { crate::config::load(); } }')
        self.assertEqual(guard.scan_text('src/reader.rs', code)[0], [])

    def test_unterminated_literals_and_comments_fail_closed(self):
        for source in ('fn f() { "unterminated', '/* comment', 'r###" raw'):
            with self.subTest(source=source):
                self.assertTrue(guard.lexical_errors('src/case.rs', source))

    @patch.dict(os.environ, GITHUB_ACTIONS='false')
    def test_production_cache_tracks_analyzer_imports_across_runs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            scripts = Path(guard.__file__).parent
            for path in scripts.rglob('*.py'):
                target = root / path.relative_to(scripts)
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(path.read_bytes())
            (root / 'lib.rs').write_text('fn f() { sqlx::query("SELECT 1"); }')
            program = """
import sys
from pathlib import Path
from ci.rust_test_sources import walk
root = Path.cwd()
def report_imports():
    for module in sys.modules.copy().values():
        path = getattr(module, '__file__', None)
        if path and Path(path).is_relative_to(root):
            print(path)
inventory = walk(root / 'lib.rs', root, production=True, cache_parent=root)
report_imports()
from rust_sql_inventory import collect_sql
result = collect_sql(root, inventory, cache_parent=root)
assert result['counts']['literal'] == 1
report_imports()
"""

            def scan():
                imports = subprocess.check_output([sys.executable, '-B', '-c', program], cwd=root, text=True)
                return imports.splitlines(), set((root / 'production').rglob('*.marshal'))

            imports, entries = scan()
            self.assertTrue(imports)
            self.assertTrue(entries)
            (root / 'unrelated.py').write_text('x = 1')
            self.assertEqual(scan()[1], entries)
            for name in sorted(set(imports)):
                with self.subTest(module=name):
                    with open(name, 'a') as script:
                        script.write('\n')
                    _, updated = scan()
                    self.assertEqual(len(updated - entries), imports.count(name))
                    entries = updated

    @patch.dict(os.environ, GITHUB_ACTIONS='false')
    def test_daily_cleanup_keeps_reused_sources_across_worktrees(self):
        with tempfile.TemporaryDirectory() as directory:
            parent = Path(directory)
            files = [parent / tree / 'lib.rs' for tree in ('old', 'active', 'other')]
            for path in files:
                path.parent.mkdir()
                path.write_text(f'fn {path.parent.name}() {{}}')

            def scan(path):
                guard.rust_test_sources.walk(path, path.parent, production=True, cache_parent=parent)
                return set(parent.rglob('*.marshal'))

            midnight = time.time() // 86400 * 86400
            with patch('time.time', return_value=midnight + 23 * 3600):
                old, = scan(files[0])
                active, = scan(files[1]) - {old}
                other, = scan(files[2]) - {old, active}
                for entry in (old, active):
                    os.utime(entry, (midnight - 1, midnight - 1))
                scan(files[1])
            with patch('time.time', return_value=midnight + 86400):
                self.assertEqual(scan(files[2]), {active, other})

    @patch.dict(os.environ, GITHUB_ACTIONS='false')
    def test_production_walk_reuses_only_unchanged_local_sources(self):
        from scripts import rust_sql_inventory as sql

        rust = guard.rust_test_sources
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            subprocess.run(['git', 'init', '-q', str(root)], check=True)
            lib, child = root / 'lib.rs', root / 'child.rs'
            lib.write_text('mod child; fn f(){ let g = |#[cfg(test)] x, y| y; sqlx::query("SELECT 1"); }')
            child.write_text('fn a() { sqlx::query("SELECT 2"); }')
            first = rust.walk(lib, root, production=True)
            self.assertTrue(first.unreadable)
            original = sql.collect_sql(root, first)
            self.assertEqual(original['counts']['literal'], 2)
            with patch.object(rust, 'production_tokens', wraps=rust.production_tokens) as analyze, \
                    patch.object(sql, 'tokens', wraps=sql.tokens) as lex:
                def analyzed():
                    return {call.kwargs['diagnostic_path'] for call in analyze.call_args_list}

                again = rust.walk(lib, root, production=True)
                self.assertEqual(again, first)
                self.assertEqual(sql.collect_sql(root, again), original)
                analyze.assert_not_called()
                lex.assert_not_called()
                child.write_text('fn b() { sqlx::query("SELECT 2"); }')
                changed = rust.walk(lib, root, production=True)
                updated = sql.collect_sql(root, changed)
                self.assertEqual({row['function'] for row in updated['rows']}, {'f', 'b'})
                self.assertEqual({call.args[0] for call in lex.call_args_list}, {child.read_text()})
                self.assertEqual(analyzed(), {child.name})
                self.assertIn('b', [t.value for t in changed.source_tokens[child]])
                cache = root / '.git/adk-module-layer-cache'
                for entry in cache.rglob('*'):
                    if entry.is_file():
                        entry.write_bytes(b'broken')
                analyze.reset_mock()
                self.assertEqual(rust.walk(lib, root, production=True), changed)
                self.assertEqual(sql.collect_sql(root, changed), updated)
                self.assertEqual(analyzed(), {lib.name, child.name})
                analyze.reset_mock()
                lex.reset_mock()
                self.assertEqual(rust.walk(lib, root, production=True), changed)
                self.assertEqual(sql.collect_sql(root, changed), updated)
                lex.assert_not_called()
                analyze.assert_not_called()
                before = {p: p.stat().st_mtime_ns for p in cache.rglob('*')}
                with patch.dict(os.environ, GITHUB_ACTIONS='true'), patch.object(
                        Path, 'open', autospec=True, side_effect=Path.open) as opened:
                    self.assertEqual(rust.walk(lib, root, production=True), changed)
                    self.assertEqual(sql.collect_sql(root, changed), updated)
                    self.assertFalse(any(cache in call.args[0].parents for call in opened.call_args_list))
                self.assertEqual(analyzed(), {lib.name, child.name})
                self.assertEqual({call.args[0] for call in lex.call_args_list}, {lib.read_text(), child.read_text()})
                self.assertEqual({p: p.stat().st_mtime_ns for p in cache.rglob('*')}, before)

    def test_production_sources_read_once_and_check_skipped_comments(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'src').mkdir()
            reader = root / 'src/reader.rs'
            skipped = root / 'src/reader_tests.rs'
            reader.write_text('fn live() { crate::config::load(); }\n#[cfg(test)]\nfn fixture() {}\n')
            skipped.write_text('/*')
            with patch.object(Path, 'read_text', autospec=True, side_effect=Path.read_text) as read:
                sources, errors = guard.production_sources(root, [reader, skipped], {skipped}, [])
            self.assertEqual([call.args[0] for call in read.call_args_list].count(reader), 1)
            self.assertEqual(list(sources), ['src/reader.rs'])
            self.assertEqual(sources['src/reader.rs'].strip(), 'fn live() { crate::config::load(); }')
            self.assertEqual(errors, ['src/reader_tests.rs: unterminated Rust literal/comment'])

    def test_basename_production_mount_and_double_mount_are_rejected(self):
        for declarations in ('mod helper_tests;',
                             '#[cfg(test)] mod helper_tests; mod prod { #[path="../helper_tests.rs"] mod helper; }'):
            with self.subTest(declarations=declarations), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / 'src').mkdir()
                lib = root / 'src/lib.rs'
                child = root / 'src/helper_tests.rs'
                lib.write_text(declarations)
                child.write_text('fn f() { crate::config::load(); }')
                with self.assertRaises(RuntimeError):
                    guard.skip_pin.validate_basename_mounts([lib, child], {child}, set())


if __name__ == '__main__':
    unittest.main()
