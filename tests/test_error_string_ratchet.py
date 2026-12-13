import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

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

    def check(self, expected):
        env = clean_env()
        env.pop("TEST_LANE_BASELINE_REF", None)
        result = subprocess.run([sys.executable, CHECK], cwd=self.root, text=True, capture_output=True,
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

    def test_initial_and_existing_baselines_cannot_grow_and_stale_counts_must_drop(self):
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
        self.write("fn clean() {}", {"contains": 1})
        self.assertIn("stale baseline", self.check(1))
        self.write("fn clean() {}", {})
        self.check(0)
