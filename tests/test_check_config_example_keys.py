from __future__ import annotations

import io
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import yaml

from scripts.check_config_example_keys import EXAMPLE, ROOT, SOURCE, RustConfigKeys, main, problems, yaml_keys


class ConfigExampleKeysTests(unittest.TestCase):
    def test_derives_the_keys_from_rust_without_scanning_comments_nested_structs_or_types(self):
        source = r'''
const EXAMPLE: &str = r#"struct Config { quoted: bool }"#;
mod internal { struct Config { other: bool } }
/* struct Config { stale: bool } */
#[derive(serde::Deserialize)]
pub struct Config {
    #[serde(skip)]
    pub(crate) runtime_source: Option<RuntimeConfigSource>,
    #[serde(skip_deserializing)]
    write_only: bool,
    #[serde(skip_serializing)]
    secret_ref: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    live: BTreeMap<String, (Vec<Option<Value>>, [u8; 2])>,
    pub(in crate::config) r#type: Box<dyn Fn(usize, bool) -> String>,
}
'''
        self.assertEqual(RustConfigKeys(source).keys(), {"live", "secret_ref", "type"})

    def test_serde_uses_deserialization_renames_not_serialization_or_aliases(self):
        source = '''
#[derive(Deserialize)]
#[serde(rename_all(serialize = "UPPERCASE", deserialize = "kebab-case"))]
struct Config {
    relay_options: bool,
    #[serde(rename = r#"routines"#)]
    registry: bool,
    #[serde(rename(serialize = "write", deserialize = "read"))]
    io: bool,
    #[serde(rename(serialize = "published"), alias = "legacy", default)]
    effective_name: bool,
}
'''
        expected = {"relay-options", "routines", "read", "effective-name"}
        self.assertEqual(RustConfigKeys(source).keys(), expected)
        self.assertEqual(
            problems(expected, {"relay-options", "routines", "read", "legacy"}),
            [f"{EXAMPLE}: missing top-level keys: effective-name", f"{EXAMPLE}: unknown top-level keys: legacy"],
        )

    def test_uses_keys_from_the_flattened_type_and_its_serde_rules(self):
        source = '''
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    main_switch: bool,
    #[serde(flatten)]
    additional: Option<self::More>,
}
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING-KEBAB-CASE")]
struct More {
    #[serde(skip)]
    computed: bool,
    relay_options: bool,
}
'''
        self.assertEqual(RustConfigKeys(source).keys(), {"mainSwitch", "RELAY-OPTIONS"})

    def test_fails_closed_when_configuration_shape_cannot_be_inferred(self):
        cases = [
            ('#[serde(transparent)] struct Config { field: Other }', "mapping shape"),
            ('struct Config { #[serde(flatten)] extra: Map<String, Value> }', "cannot infer Serde flatten"),
            ('struct Config { #[serde(flatten)] extra: External }', "top-level named struct External, found 0"),
            ('struct Config { #[serde(flatten)] extra: Config }', "recursive Serde flatten"),
            ('struct Config { #[cfg_attr(unix, serde(rename = "unit"))] field: bool }', "conditional Serde"),
            ('struct Config { a: bool, #[serde(rename = "a")] b: bool }', "duplicate Serde keys"),
        ]
        for source, error in cases:
            with self.subTest(source=source), self.assertRaisesRegex(ValueError, error):
                RustConfigKeys("#[derive(Deserialize)] " + source).keys()
        with self.assertRaisesRegex(ValueError, "must derive Deserialize"):
            RustConfigKeys("struct Config { field: bool }").keys()

    def test_yaml_uses_only_active_top_level_mapping_keys(self):
        self.assertEqual(
            yaml_keys('server:\n  nested: {}\n# missing: {}\n"with-hyphen": null\n'),
            {"server", "with-hyphen"},
        )
        for malformed, error in (
            ("- server\n", "top-level YAML mapping"),
            ("server: {}\nserver: {}\n", "duplicate top-level key"),
            ("1: {}\n", "top-level keys must be strings"),
        ):
            with self.subTest(malformed=malformed), self.assertRaisesRegex(ValueError, error):
                yaml_keys(malformed)
        with self.assertRaises(yaml.YAMLError):
            yaml_keys("server: [")

    def test_added_field_fails_until_its_example_key_is_at_the_top_level(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / SOURCE).parent.mkdir()
            (root / SOURCE).write_text(
                "#[derive(Deserialize)] struct Config { server: Server, new_setting: bool }\n"
                "#[derive(Deserialize)] struct Server { new_setting: bool }",
                encoding="utf-8",
            )
            example = root / EXAMPLE
            example.write_text("server:\n  new_setting: false\n# new_setting: false\n", encoding="utf-8")
            with redirect_stderr(io.StringIO()) as diagnostic:
                self.assertEqual(main(root), 1)
            self.assertIn("missing top-level keys: new_setting", diagnostic.getvalue())
            self.assertNotIn("unknown", diagnostic.getvalue())

            example.write_text("server:\n  new_setting: false\nnew_setting: false\n", encoding="utf-8")
            with redirect_stdout(io.StringIO()) as summary:
                self.assertEqual(main(root), 0)
            self.assertIn("PASS: 2 top-level keys", summary.getvalue())

    def run_fixture(self, rust, example, modules=()):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / SOURCE).parent.mkdir()
            (root / SOURCE).write_text(rust, encoding="utf-8")
            for name, content in modules:
                module = root / "src" / name
                module.parent.mkdir(parents=True, exist_ok=True)
                module.write_text(content, encoding="utf-8")
            (root / EXAMPLE).write_text(example, encoding="utf-8")
            with redirect_stderr(io.StringIO()) as diagnostic, redirect_stdout(io.StringIO()):
                result = main(root)
            return result, diagnostic.getvalue()

    def test_nested_serde_keys_are_scoped_to_each_parent(self):
        rust = """
#[derive(Deserialize)]
struct Config {
    left: Option<Entry>,
    right: Entry,
}
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Entry {
    enabled_flag: bool,
    #[serde(rename(deserialize = "literal.dot", serialize = "published"))]
    internal_name: bool,
    #[serde(skip)]
    computed: bool,
    #[serde(skip_deserializing)]
    write_only: bool,
}
"""
        entry = '  enabled-flag: true\n  "literal.dot": true\n'
        self.assertEqual(self.run_fixture(rust, f"left:\n{entry}right:\n{entry}"), (0, ""))
        cases = (
            (
                f'left:\n  enabled-flag: true\n  # "literal.dot": true\nright:\n{entry}',
                ("missing", "left", "literal.dot"),
            ),
            (
                f"left:\n{entry}right:\n{entry}  computed: true\n",
                ("unknown", "right", "computed"),
            ),
            (
                f"left:\n{entry}right:\n{entry}  write_only: true\n",
                ("unknown", "right", "write_only"),
            ),
            (
                f"left:\n{entry}right:\n{entry}  published: true\n",
                ("unknown", "right", "published"),
            ),
            (
                f"left:\n{entry}right:\n{entry}  literal.dot: false\n",
                ("duplicate", "right", "literal.dot"),
            ),
            (
                f"left:\n{entry}right: {{}}\n",
                ("missing", "right", "enabled-flag", "literal.dot"),
            ),
            (
                f"left:\n{entry}right: null\n",
                ("right",),
            ),
        )
        for example, needles in cases:
            with self.subTest(example=example):
                code, diagnostic = self.run_fixture(rust, example)
                self.assertEqual(code, 1, diagnostic)
                for needle in needles:
                    self.assertIn(needle, diagnostic)

    def test_only_read_and_dropped_unit_fields_may_be_absent_from_the_example(self):
        for attribute, expected in (
            ('#[serde(deserialize_with = "ignore", skip_serializing)] ', (0, "")),
            ("", (1, "missing top-level keys: marker")),
            ("#[serde(skip_serializing)] ", (1, "missing top-level keys: marker")),
            ('#[serde(deserialize_with = "read")] ', (1, "missing top-level keys: marker")),
        ):
            with self.subTest(attribute=attribute):
                code, diagnostic = self.run_fixture(
                    f"#[derive(Deserialize)] struct Config {{ enabled: bool, {attribute}marker: () }}",
                    "enabled: true\n",
                )
                self.assertEqual(code, expected[0], diagnostic)
                self.assertIn(expected[1], diagnostic)

    def test_structured_collection_rows_supply_keys_as_a_union(self):
        rust = """
#[derive(Deserialize)]
struct Config {
    entries: Vec<Entry>,
    named: std::collections::BTreeMap<String, Entry>,
    freeform: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct Entry { mode: String, limit: Option<u32> }
"""
        example = """
entries:
  - mode: first
  - limit: 2
named:
  "arbitrary.name":
    mode: second
  another:
    limit: 3
freeform:
  any-name: a
  another: b
"""
        self.assertEqual(self.run_fixture(rust, example), (0, ""))
        for changed, parent, child, reason in (
            (example.replace("  - limit: 2\n", ""), "entries", "limit", "missing"),
            (example.replace("  another:\n    limit: 3\n", ""), "named", "limit", "missing"),
            (example.replace("  - limit: 2", "  - limit: 2\n    typo: 4"), "entries", "typo", "unknown"),
            (example.replace("    mode: second", "    mode: second\n    typo: 5"), "named", "typo", "unknown"),
        ):
            with self.subTest(changed=changed):
                code, diagnostic = self.run_fixture(rust, changed)
                self.assertEqual(code, 1, diagnostic)
                for needle in (parent, child, reason):
                    self.assertIn(needle, diagnostic)

    def test_resolves_nested_fields_through_group_alias_and_glob_reexports(self):
        rust = """
use crate::entrypoints::*;
#[derive(Deserialize)]
struct Config { external: DiskAlias, in_line: InlineAlias }
"""
        modules = (
            ("entrypoints/mod.rs", """
mod disk;
mod inline {
    #[derive(Deserialize)]
    pub struct Settings { inline_key: bool }
}
pub use self::{disk::Settings as DiskAlias, inline::Settings as InlineAlias};
"""),
            ("entrypoints/disk.rs", """
#[derive(Deserialize)]
pub struct Settings { disk_key: bool }
"""),
        )
        example = "external:\n  disk_key: true\nin_line:\n  inline_key: true\n"
        self.assertEqual(self.run_fixture(rust, example, modules), (0, ""))
        code, diagnostic = self.run_fixture(rust, example.replace("  inline_key: true", "  disk_key: true"), modules)
        self.assertEqual(code, 1, diagnostic)
        self.assertIn("missing in_line keys: inline_key", diagnostic)
        self.assertIn("unknown in_line keys: disk_key", diagnostic)

    def test_tracked_nested_keys_are_required_under_their_own_paths(self):
        tracked_example = (ROOT / EXAMPLE).read_text(encoding="utf-8")
        cases = (
            (("agy_acp",), "thinking_translate_endpoint"),
            (("decision_gate", "features", "api"), "deadline_ms"),
            (("agents", "*", "channels", "*"), "isolate_override"),
        )
        with tempfile.TemporaryDirectory() as temporary:
            copy = Path(temporary).resolve() / EXAMPLE
            with patch("scripts.check_config_example_keys.EXAMPLE", copy):
                for path, key in cases:
                    with self.subTest(path=path):
                        document = yaml.safe_load(tracked_example)
                        rows = [document]
                        for segment in path:
                            if segment == "*":
                                rows = [child for row in rows for child in (row.values() if isinstance(row, dict) else row)]
                            else:
                                rows = [row[segment] for row in rows if segment in row]
                        containing = [row for row in rows if key in row]
                        self.assertTrue(containing)
                        for row in containing:
                            del row[key]
                        copy.write_text(yaml.safe_dump(document), encoding="utf-8")
                        with redirect_stderr(io.StringIO()) as diagnostic, redirect_stdout(io.StringIO()):
                            self.assertEqual(main(ROOT), 1)
                        self.assertIn(f"missing {'.'.join(path)} keys: {key}", diagnostic.getvalue())

                copy.write_text(tracked_example, encoding="utf-8")
                with redirect_stdout(io.StringIO()):
                    self.assertEqual(main(ROOT), 0)

    def test_tracked_example_matches_config_source(self):
        expected = RustConfigKeys((ROOT / SOURCE).read_text(encoding="utf-8")).keys()
        actual = yaml_keys((ROOT / EXAMPLE).read_text(encoding="utf-8"))
        self.assertEqual(problems(expected, actual), [])


if __name__ == "__main__":
    unittest.main()
