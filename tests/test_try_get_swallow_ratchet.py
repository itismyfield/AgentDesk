import io
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from scripts import check_try_get_swallow_ratchet as gate


SWALLOW = 'row.try_get("a").ok();'


class TryGetSwallowRatchetTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.lib = self.root / "src/lib.rs"
        self.lib.parent.mkdir()
        self.baseline = self.root / gate.BASELINE
        self.baseline.parent.mkdir()
        self.git("init", "-q", "-b", "main")
        self.source(SWALLOW)
        self.pin(1)
        self.commit()

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Tester", "-c", "user.email=test@example.com", *args],
            cwd=self.root, text=True, stderr=subprocess.PIPE,
        ).strip()

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "Refs #9104")

    def source(self, body):
        self.lib.write_text("fn load() { " + body + " }", encoding="utf-8")

    def pin(self, count):
        self.baseline.write_text(json.dumps({"schema_version": 1, "count": count}), encoding="utf-8")

    def check(self, status, message, base="HEAD", **env):
        output = io.StringIO()
        env["PATH"] = os.environ["PATH"]
        with patch.dict(os.environ, env, clear=True), redirect_stdout(output), redirect_stderr(output):
            rc = gate.main(["--base-ref", base], root=self.root)
        self.assertEqual(rc, status, output.getvalue())
        self.assertIn(message, output.getvalue())

    def test_chain_counts(self):
        for chain, expected in [
            ('row.try_get("a").unwrap_or(false)', 1),
            ('row.try_get::<Option<T>, _>("a")\n.ok().flatten()', 1),
            ('row.try_get("a").map(|v| f(v)).unwrap_or_default()', 1),
            ('row.try_get::<Option<T>, _>("a")? .unwrap_or_default()', 0),
            ('row.try_get("a").map_err(|e| wrap(e))?', 0),
            ('(row.try_get("a")).map_err(f).unwrap_or_else(|_| g())', 1),
            ('Row::try_get(&row, "a").ok().unwrap_or_default()', 1),
            ('row.try_get("a").map(|_| row.try_get("b").ok())?', 1),
            ('row.try_get("a").unwrap().unwrap_or_default()', 0),
            ('Some(row.try_get("a")).unwrap_or_default()', 0),
            ('wrap::<_>((row.try_get("a"))).unwrap_or_default()', 0),
            ('factory()(row.try_get("a")).unwrap_or_default()', 0),
            ('wrap!(row.try_get("a")).unwrap_or_default()', 0),
            ('pipeline::try_get().map(f).unwrap_or_default()', 0),
            ('row.r#try_get::<_, _>("a").inspect_err(f).unwrap_or_else(g)', 1),
            ('row.try_get("a").map(|_| row.try_get("b").ok()).ok()', 2),
        ]:
            with self.subTest(chain=chain):
                self.source(chain)
                self.assertEqual(sum(map(len, gate.collect(self.root).values())), expected)

    def test_added_then_propagated(self):
        self.source(SWALLOW * 2)
        self.check(1, "actual=2")
        self.source(SWALLOW + 'row.try_get("b")?;')
        self.check(0, "PASS")

    def test_negated_group_increases_count(self):
        self.source(SWALLOW + 'let free = !(row.try_get("busy")).unwrap_or(false);')
        self.check(1, "actual=2 baseline=1 base=1")

    def test_test_only_generic_arm_preserves_production_arm(self):
        self.source('''match key {
            #[cfg(test)]
            n if n < 1 => row.try_get::<Option<bool>, _>("b").ok().or_else(|| {
                row.try_get("c").ok()
            }),
            _ => row.try_get("a").ok(),
        }''')
        self.check(0, "actual=1 baseline=1 base=1")
        self.assertEqual(gate.collect(self.root), {"src/lib.rs": [6]})

    def test_uncertain_generic_boundary_fails(self):
        self.source(SWALLOW + 'match key { #[cfg(test)] 0 => row.try_get::<bool, _ ("b"), _ => None }')
        self.check(1, "ERROR")

    def test_removed_requires_lower_baseline(self):
        self.source("")
        self.check(1, "lower")
        self.pin(0)
        self.check(0, "PASS")

    def test_cannot_raise_both(self):
        self.source(SWALLOW * 2)
        self.pin(2)
        self.check(1, "base=1")
        self.source(SWALLOW)
        self.pin(1)
        self.check(0, "PASS")

    def test_cannot_restore_old_count(self):
        self.source("")
        self.pin(0)
        self.commit()
        self.source(SWALLOW)
        self.pin(1)
        self.check(1, "base=0")
        self.source("")
        self.pin(0)
        self.check(0, "PASS")

    def test_production_offsets_and_multiline(self):
        self.lib.write_text("mod test_query; #[cfg(test)] mod helper;")
        (self.lib.parent / "helper.rs").write_text("fn test() {" + SWALLOW + "}")
        (self.lib.parent / "test_query.rs").write_text(
            '#[test] fn a() {' + SWALLOW + '} #[cfg(test)] fn b() {' + SWALLOW + '}\n'
            'fn real() { let _ = r#"' + SWALLOW + '"#; /* ' + SWALLOW + ' */\n'
            'row\n.try_get::<Option<Vec<T>>, _>("a")\n.unwrap_or_else(|_| None); }'
        )
        self.assertEqual(gate.collect(self.root), {"src/test_query.rs": [4]})
        self.check(0, "PASS")

    def test_bad_inputs_never_pass_as_zero(self):
        self.pin(0)
        self.check(1, "ERROR", "HEAD^1")
        for text in ("mod missing;", "fn f() {", 'include!(unknown!());'):
            self.lib.write_text(text)
            self.check(1, "ERROR")
        self.lib.write_bytes(b"\xff")
        self.check(1, "ERROR")
        self.lib.unlink()
        self.check(1, "ERROR")
        self.source("")
        self.baseline.unlink()
        self.check(1, "ERROR")
        for text in ("{", "[]", '{"schema_version":true,"count":0}', '{"schema_version":1,"count":false}'):
            self.baseline.write_text(text)
            self.check(1, "ERROR")
        self.commit()
        self.pin(0)
        self.check(1, "ERROR")

    def test_first_baseline_requires_valid_base(self):
        self.baseline.unlink()
        self.commit()
        self.pin(1)
        self.check(1, "ERROR", "")
        self.check(1, "ERROR", "missing")
        self.check(1, "ERROR", GFP_EVENT_NAME="pull_request")
        self.check(0, "PASS")
