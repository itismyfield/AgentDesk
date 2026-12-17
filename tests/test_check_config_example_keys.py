from __future__ import annotations

import io
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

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
                "#[derive(Deserialize)] struct Config { server: Server, new_setting: bool }",
                encoding="utf-8",
            )
            example = root / EXAMPLE
            example.write_text("server:\n  new_setting: false\n# new_setting: false\n", encoding="utf-8")
            with redirect_stderr(io.StringIO()) as diagnostic:
                self.assertEqual(main(root), 1)
            self.assertIn("missing top-level keys: new_setting", diagnostic.getvalue())
            self.assertNotIn("unknown", diagnostic.getvalue())

            example.write_text("server: {}\nnew_setting: false\n", encoding="utf-8")
            with redirect_stdout(io.StringIO()) as summary:
                self.assertEqual(main(root), 0)
            self.assertIn("PASS: 2 top-level keys", summary.getvalue())

    def test_tracked_example_matches_config_source(self):
        expected = RustConfigKeys((ROOT / SOURCE).read_text(encoding="utf-8")).keys()
        actual = yaml_keys((ROOT / EXAMPLE).read_text(encoding="utf-8"))
        self.assertEqual(problems(expected, actual), [])


if __name__ == "__main__":
    unittest.main()
