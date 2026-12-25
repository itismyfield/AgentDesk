import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from tests.test_ci_script_checks_registry import ROOT, clean_env, runner_root, run_runner


CHECK = "scripts/check_error_string_ratchet.py"
BASELINE = "scripts/error_string_baseline.json"
SOURCE = "src/guard.rs"
DIRECT = 'fn check(error: &str) -> bool { error.contains("HTTP 409") }'
CHAIN = 'fn retry(err: &str) -> bool { err.to_string().starts_with("retry") }'
TYPED = '''
const RETRY_CODE: u16 = 425;
fn numeric(result: Result<(), u16>) -> bool {
    match result { Err(code) => code == RETRY_CODE, _ => false }
}
fn collection(result: Result<(), Vec<u16>>) -> bool {
    match result { Err(codes) => codes.contains(&425), _ => false }
}
'''


class UseTreeExpansionTest(unittest.TestCase):
    def test_nested_braces_expand_to_one_leaf_each(self):
        with patch.object(sys, "path", [str(ROOT / "scripts"), *sys.path]):
            from check_error_string_ratchet import expand_use_tree
        self.assertEqual(
            expand_use_tree(" crate::a::{b::{c, d as e}, f::*, self} "),
            [
                (("crate", "a", "b", "c"), "c"),
                (("crate", "a", "b", "d"), "e"),
                (("crate", "a", "f", "*"), None),
                (("crate", "a"), "a"),
            ],
        )


class ErrorStringRatchet(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        (self.root / "src").mkdir()
        (self.root / "scripts").mkdir()
        shutil.copy2(ROOT / CHECK, self.root / CHECK)
        self.env = dict(PYTHON=sys.executable, PYTHONPATH=str(ROOT / "scripts"), TEST_LANE_BASELINE_REF="HEAD")

    def write(self, code, counts=None):
        (self.root / SOURCE).write_text(code)
        if counts is not None:
            (self.root / BASELINE).write_text(json.dumps({SOURCE: counts} if counts else {}))

    def commit(self):
        for args in (("init", "-q"), ("add", "src", "scripts"),
                     ("-c", "user.name=test", "-c", "user.email=test@example.org", "commit", "-qm", "base")):
            subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)

    def check(self, expected, *options):
        env = clean_env()
        env.pop("TEST_LANE_BASELINE_REF", None)
        result = subprocess.run([sys.executable, CHECK, *options], cwd=self.root, text=True, capture_output=True,
                                env=env | self.env)
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result.stdout

    def test_guards_reject_new_calls_and_pass_after_revert(self):
        self.write(TYPED, {})
        self.commit()
        checks = runner_root(self.root)
        registration, = (ROOT / "scripts/ci/checks.d").glob("*-error-string-ratchet.sh")
        self_test = '"$PYTHON" -m unittest tests.test_error_string_ratchet\n'
        (checks / registration.name).write_text(registration.read_text().replace(self_test, ""))
        alias = 'fn copied(err: String) -> bool { let text = err; text.to_lowercase()\n.ends_with("busy") }'
        tuple_arm = '''fn check(result: Result<(), String>, armed: bool) -> bool {
    match (result, armed) { (Err(cause), false) => cause.starts_with("busy"), _ => false }
}'''
        moved = '''fn check(result: Result<(), String>) -> bool {
    result.is_err_and(move |cause| cause.contains("busy"))
}'''
        for code, location in ((DIRECT, "1 contains"), (CHAIN, "1 starts_with"), (alias, "2 ends_with"),
                               (tuple_arm, "2 starts_with"), (moved, "2 contains")):
            with self.subTest(code=code):
                self.write(code)
                failed = run_runner(self.root, "--shard", "guards", **self.env)
                self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
                self.assertIn(f"{SOURCE}:{location}", failed.stdout)
        self.write(TYPED)
        passed = run_runner(self.root, "--shard", "guards", **self.env)
        self.assertEqual(passed.returncode, 0, passed.stdout + passed.stderr)
        self.assertIn("ratchet PASS", passed.stdout)

    def test_error_origins_aliases_and_string_comparisons(self):
        (self.root / "src/retry.rs").write_text('pub const BUSY: &str = "busy";')
        self.write('''
use crate::retry::BUSY;
fn check(result: Result<(), String>, reply: Reply, cause: &io::Error) -> bool {
    let copied = reply.last_error.clone();
    let hit = copied
        .to_ascii_lowercase()
        .ends_with("timeout");
    if let Some(note) = reply.last_error.as_deref() {
        if note == retry::TRANSIENT { return true; }
    }
    let msg = format!("failed: {}", cause);
    if msg.contains("busy") || reply.error == "retry" { return hit; }
    match result {
        Err(why) if why.starts_with("later") => true,
        Err(ref detail) => {
            let text = format!("{detail:?}").to_lowercase();
            let alias = &text;
            return alias.contains("failed") || "closed" == alias.as_str();
        }
        Ok(_) => false,
    }
}
fn another(result: Result<(), String>) -> bool {
    if let Err(problem) = result {
        let copy = problem;
        return copy.contains("expired");
    }
    false
}
fn nested(result: Result<Result<(), String>, JoinError>) -> bool {
    match result {
        Ok(Err(reason)) => reason.ends_with("_remove_failed"),
        _ => false,
    }
}
fn typed(result: Result<(), String>) -> bool {
    result.is_err_and(move |cause| cause == BUSY)
}
fn fallback(result: Result<(), String>, expected: &str) -> bool {
    let Err(value) = result else { return false; };
    let lower = value.to_lowercase();
    lower == expected
}
''', {})
        del self.env["TEST_LANE_BASELINE_REF"]
        output = self.check(1)
        for kind in ("contains", "starts_with", "ends_with", "=="):
            self.assertIn(f" {kind}", output)
        self.write((self.root / SOURCE).read_text(), {"contains": 3, "starts_with": 1, "ends_with": 2, "==": 5})
        self.assertIn("ratchet PASS", self.check(0))

    def test_scoped_error_operands_and_constant_paths(self):
        del self.env["TEST_LANE_BASELINE_REF"]
        (self.root / "src/text.rs").write_text('pub const BUSY: &str = "busy";')
        (self.root / "src/codes.rs").write_text("pub const BUSY: u16 = 425;")
        (self.root / "src/lib.rs").write_text('''
#[path = "text.rs"] mod messages;
mod codes;
pub use messages::{BUSY as RETRY};
use messages::*;
mod guard;
''')
        nested = '''fn check(result: Result<String, Option<String>>, cause: &str) -> bool {
    match result {
        Err(Some(cause)) if cause.starts_with("busy") => true,
        Ok(cause) => cause.contains("input"),
        _ => cause.contains("input"),
    }
}'''
        extracted = '''fn check(result: Result<(), String>) -> Option<bool> {
    let cause = result.err()?;
    Some(cause.contains("busy"))
}'''
        scopes = '''fn check(result: Result<(), Option<String>>, cause: &str) -> bool {
    if let Err(Some(cause)) = &result {
        return cause.contains("busy");
    } else if cause.contains("input") { return false; }
    let Err(Some(cause)) = result else { return cause.contains("input"); };
    cause.is_empty()
}'''
        alias = '''fn check(input: &str, err: &str) -> bool {
    let error = input;
    let error = (&error).clone();
    error.contains("busy")
}'''
        numeric = '''mod text { pub const BUSY: &str = "busy"; }
use crate::codes;
fn check(result: Result<(), u16>) -> bool {
    match result { Err(code) => code == codes::BUSY, _ => false }
}'''
        string = 'fn check(result: Result<(), String>) -> bool { match result { Err(x) => x == RETRY, _ => false } }'
        for code, location in (
            (nested, "3 starts_with"), (extracted, "3 contains"), (scopes, "3 contains"),
            (alias, None), (alias.replace("= input;", "= err;"), "4 contains"),
            (numeric, None), ("use crate::messages::BUSY as RETRY;\n" + string, "2 =="),
            ("use crate::RETRY;\n" + string, "2 =="),
            ("use super::*;\n" + string.replace("RETRY", "BUSY"), "2 =="),
            ("use crate::messages::*; use crate::codes::*;\n" + string.replace("RETRY", "BUSY"), None),
            (string.replace("RETRY", "crate::messages::BUSY"), "1 =="),
            (string.replace("RETRY", "unknown::BUSY"), None),
            (extracted.replace("result.err()?", "(&result.err()?)"), "3 contains"),
            (nested.replace('cause.starts_with("busy") => true', 'String::is_empty(&cause) => cause.starts_with("busy")'),
             "3 starts_with"),
        ):
            with self.subTest(code=code):
                self.write(code, {})
                output = self.check(int(location is not None))
                if location:
                    self.assertIn("ratchet FAIL: 1/0", output)
                    self.assertIn(f"{SOURCE}:{location} exceeds baseline 0", output)

    def test_no_prose_test_code_typed_comparisons_or_unrelated_input(self):
        self.write(TYPED + r'''
fn scoped(result: Result<(), String>, cause: &str, armed: bool) -> bool {
    let hit = match (&result, armed) {
        (Err(cause), false) => cause.is_empty(),
        _ => cause.contains("input"),
    };
    hit || result.is_err_and(move |cause| cause.is_empty()) || cause.starts_with("input")
}
fn check(input: &str, result: Result<(), String>, err: io::Error) -> bool {
    let example = r#"error.contains("HTTP 409")"#;
    /* err.to_string().starts_with("retry") */
    if let Err(ref text) = result { log(text); }
    let mut note = err.to_string();
    log(&note);
    note = input.to_owned();
    log(note.starts_with("query"));
    match result {
        Err(detail) => log(detail),
        Ok(_) => { let detail = input; log(detail.contains("ok")); }
    }
    let text = format!("{input}").to_ascii_lowercase();
    text.contains("error") || input.ends_with("bad") || example == "error"
}
fn other(text: &str, err: io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || text.starts_with("bad")
}
#[cfg(test)]
mod samples;
#[test]
fn test_only() { assert!(err.contains("example")); }
#[cfg(test)]
mod cases { fn check(error: &str) -> bool { error.contains("bad") } }
#[cfg(all(unix, test))]
fn fixture(err: String) -> bool { err == "lost" }
''', {})
        (self.root / "src/guard_tests.rs").write_text(DIRECT)
        (self.root / "src/guard").mkdir()
        (self.root / "src/guard/samples.rs").write_text(DIRECT)
        (self.root / "src/tests").mkdir()
        (self.root / "src/tests/cases.rs").write_text(CHAIN)
        self.commit()
        self.assertIn("ratchet PASS", self.check(0))

    def test_admission_counts_only_product_calls_in_a_crlf_blob(self):
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True, capture_output=True)
        subprocess.run(["git", "config", "core.autocrlf", "false"], cwd=self.root,
                       check=True, capture_output=True)
        fixture = (
            "fn one() {}\nfn two() {}\nfn three() {}\nfn four() { prior(); }\n"
            "#[test]\nfn test_only() { let error = \"fixture\"; assert!(error.contains(\"fixture\")); }\n"
            + DIRECT + "\n"
        )
        raw = fixture.replace("\n", "\r\n").encode()
        (self.root / SOURCE).write_bytes(raw)
        self.commit()
        saved = subprocess.check_output(["git", "show", f"HEAD:{SOURCE}"], cwd=self.root)
        self.assertEqual(saved, raw)

        self.write(fixture, {"contains": 1})
        self.assertIn("ratchet PASS: 1/1", self.check(0))
        self.write(fixture + DIRECT.replace("check", "next") + "\n", {"contains": 2})
        self.assertIn("contains baseline increase over HEAD: 1 -> 2", self.check(1))

    def test_initial_and_existing_baselines_cannot_grow_and_prune_drops_stale_counts(self):
        self.write(DIRECT)
        self.commit()
        self.write(DIRECT, {"contains": 1})
        self.check(0)
        self.write(DIRECT + '\n' + CHAIN, {"contains": 1, "starts_with": 1})
        self.assertIn("baseline increase", self.check(1))
        self.write(DIRECT, {"contains": 1})
        self.commit()
        self.write(DIRECT + '\n' + DIRECT.replace("check", "again"), {"contains": 2})
        self.assertIn("baseline increase", self.check(1))
        self.write(DIRECT, {"contains": 2})
        self.assertIn("baseline increase over HEAD: 1 -> 2", self.check(1, "--prune"))
        self.assertEqual(json.loads((self.root / BASELINE).read_text()), {SOURCE: {"contains": 1}})
        self.check(0)
        self.write("fn clean() {}", {"contains": 1})
        self.assertIn("NOTE:", self.check(0))
        self.assertEqual(json.loads((self.root / BASELINE).read_text()), {SOURCE: {"contains": 1}})
        self.check(0, "--prune")
        self.assertEqual(json.loads((self.root / BASELINE).read_text()), {})
        self.check(0)

    def test_prune_lowers_only_the_decreased_kinds_on_failure(self):
        self.write(DIRECT, {"contains": 2, "starts_with": 1})
        self.commit()
        self.write(DIRECT + '\n' + CHAIN.replace("starts_with", "ends_with"))
        self.assertIn("ends_with exceeds baseline 0", self.check(1, "--prune"))
        self.assertEqual(json.loads((self.root / BASELINE).read_text()), {SOURCE: {"contains": 1}})
        self.assertIn("ends_with exceeds baseline 0", self.check(1, "--prune"))
