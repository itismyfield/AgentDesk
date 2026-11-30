"""test_support_codemod.py, test_support_verify.py and the `test-support` cfg equivalence (#7353 KRX-TS)."""

import io
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import unittest
from contextlib import redirect_stdout
from unittest import mock
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parents[1] / "ci"))
import equiv_check  # noqa: E402
import equiv_class  # noqa: E402
import rust_test_sources as rts  # noqa: E402
import test_support_codemod as codemod  # noqa: E402
import test_support_verify as verify  # noqa: E402

TS = 'any(test, feature = "test-support")'
PARTITION = {"base": "fixture", "order": ["KRX", "DL"], "crates": {"KRX": ["core", "decoy"], "DL": ["(root)", "app"]}}
CORE = """\
pub(crate) struct Point;

#[cfg(test)]
pub(crate) fn helper() {}

    #[cfg(all(test, unix))] // trailing note stays
    pub(crate) fn unix_helper() {}

#[cfg(test)]
#[cfg(unix)]
pub(crate) fn two_line() {}

#[cfg(test)]
pub(crate) struct Guard;

#[cfg(test)]
impl Drop for Guard {
    fn drop(&mut self) {}
}

#[cfg(test)]
impl Guard {
    pub(crate) fn set() -> Self {
        Guard
    }
}

pub(crate) fn render() -> String {
    format!(
        "{}", 1
    )
}

#[cfg(test)]
pub(crate) fn after_macro() {}

#[cfg(test)]
mod spy {
    pub(crate) struct Spy;
}

#[cfg(test)]
pub(crate) use spy::Spy;

#[cfg(test)]
pub(crate) fn kept() {}

#[cfg(test)]
pub(crate) fn unused() {}

#[cfg(test)]
impl Point {
    pub(crate) fn probes_mut(&mut self) {}
}

#[cfg(test)]
pub(crate) mod fixtures {
    #[cfg(test)]
    pub(crate) fn seeded() {}
}
"""
APP = """\
#[cfg(test)]
mod tests {
    use crate::core::{helper, kept, two_line, unix_helper, Guard, Point};
    use crate::core::fixtures::seeded;
    use crate::core::Spy;

    #[test]
    fn uses() {
        helper();
        unix_helper();
        two_line();
        kept();
        seeded();
        let _g = Guard;
        let _s = Guard::set();
        crate::core::Point::probe();
        Point.probes_mut();
    }
}
"""
# A private namesake in another module's tests: `Point::probe` in app must not reach it (it would open `tests`).
DECOY = """\
#[cfg(test)]
mod tests {
    pub(crate) struct Point;

    impl Point {
        pub(crate) fn probe() {}
    }

    #[test]
    fn t() {}
}
"""
# Three targets of one re-export under different gates (Sol krxts-1 P1 shape: cutover.rs:26-29).
REEXPORT = """
pub(crate) mod gate {
    #[cfg(test)]
    pub(crate) fn first() {}

    #[cfg(all(test, unix))]
    pub(crate) fn second() {}

    #[cfg(test)]
    pub(crate) fn third() {}
}

#[cfg(test)]
pub(crate) use gate::{
    first, second, third,
};
"""
# claims_judged shape: a reader, the static it reads and the gated statement that records into it.
BUNDLE = """
pub(crate) fn record(value: u64) {
    #[cfg(test)]
    RECORDS.lock().unwrap().push(value);
    let _ = value;
}

#[cfg(test)]
static RECORDS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn judged() -> Vec<u64> {
    RECORDS.lock().unwrap().clone()
}
"""
# A namesake of `helper` as macro tokens and raw string text: data, not attributes.
FAKE = """
pub(crate) fn text() -> &'static str {
    stringify! {
        #[cfg(test)]
        pub(crate) fn helper() {}
    }
}

pub(crate) const RAW: &str = r#"
#[cfg(test)]
pub(crate) fn helper() {}
"#;
"""
COMPOUND = """
#[cfg(all(test, test))]
pub(crate) fn twice() {}

#[cfg(not(all(test, unix)))]
pub(crate) fn plat() {}

#[cfg(all(test, unix))]
pub(crate) fn plat() {}

#[cfg_attr(not(test), cfg(unix))]
pub(crate) fn attr_twin() {}

#[cfg(test)]
pub(crate) fn attr_twin() {}
"""
# Review krxts-3 §2-3 shapes. A field that a gated initialiser fills and a gated statement records into.
FIELD_BUNDLE = """
pub(crate) struct Facts {
    pub(crate) seen: u64,
    #[cfg(test)]
    pub(crate) records: Vec<u64>,
}

impl Facts {
    pub(crate) fn new() -> Self {
        Self {
            seen: 0,
            #[cfg(test)]
            records: Vec::new(),
        }
    }

    pub(crate) fn observe(&mut self, value: u64) {
        self.seen += 1;
        #[cfg(test)]
        self.records.push(value);
        let _ = value;
    }

    #[cfg(test)]
    pub(crate) fn recorded(&self) -> &[u64] {
        &self.records
    }
}
"""
# A helper that reads a fixture of an excluded `mod tests`.
TESTS_FIXTURE = """
#[cfg(test)]
pub(crate) fn with_fixture() -> u64 {
    tests::fixture()
}

#[cfg(test)]
mod tests {
    pub(crate) fn fixture() -> u64 {
        3
    }

    #[test]
    fn t() {}
}
"""
# A setter, the store it writes and the production branch that reads it: the value must be observed.
CONSUMER = """
#[cfg(test)]
thread_local! {
    static INSTALLED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn install(value: u64) {
    INSTALLED.with(|slot| slot.set(Some(value)));
}

pub fn read() -> u64 {
    #[cfg(test)]
    if let Some(value) = INSTALLED.with(|slot| slot.get()) {
        return value;
    }
    7
}
"""
CONSUMER_MEMBERS = ("thread_local!{INSTALLED}", "fn install",
                    "fn read > stmt if let Some(value) = INSTALLED.with(|slot| slot.get()) {")
# Statement-level production/test arms in one fn, and a setter that only the test arm reads.
STMT_TWIN = """
#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_generation(value: u64) {
    OVERRIDE.with(|o| o.set(Some(value)));
}

pub(crate) fn generation() -> u64 {
    #[cfg(not(test))]
    {
        7
    }
    #[cfg(test)]
    {
        if let Some(value) = OVERRIDE.with(|o| o.get()) {
            return value;
        }
        8
    }
}
"""
# A re-export whose module exists but whose target is a static inside a gated `thread_local!`.
TLS_REEXPORT = """
pub(crate) mod clear {
    #[cfg(test)]
    thread_local! {
        pub(crate) static AFTER: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }
}

#[cfg(test)]
pub(crate) use clear::AFTER;
"""
# A glob target and a macro-built path: the tool cannot follow them, so the declaration holds whole.
GLOB_USE = """#[cfg(test)]
pub(crate) mod extra {
    pub(crate) fn fourth() {}
}

#[cfg(test)]
pub(crate) use self::{gate::first, extra::*};
"""
MACRO_USE = """macro_rules! reexport {
    ($name:ident) => {
        pub(crate) use $crate::core::gate::$name;
    };
}
"""
HELD_DROP = """
#[cfg(test)]
pub(crate) struct Restore;

#[cfg(all(test, test))]
impl Drop for Restore {
    fn drop(&mut self) {}
}
"""
TWO_TYPES = """
pub(crate) struct Alpha;
pub(crate) struct Beta;

impl Alpha {
    #[cfg(test)]
    pub(crate) fn probe() {}
}

impl Beta {
    #[cfg(not(all(test, unix)))]
    pub(crate) fn probe() {}
}
"""
TESTS_MOD = """
#[cfg(test)]
pub(crate) mod tests {
    pub(crate) fn rig() {}

    #[test]
    fn inner() {}
}
"""
TWIN = """
#[cfg(not(test))]
pub(crate) fn registry() {}

#[cfg(test)]
pub(crate) fn registry() {}
"""


CORE_SUBS = 11  # gates the base fixture opens (helper .. Spy); new shapes are counted on top of it


def exclusions(*items, bundles=()):
    """Entries in src/core.rs: a label (one item gated `test`) or (label, [cfg of each item it must match])."""
    rows = [(i, ["test"]) if isinstance(i, str) else i for i in items]
    return {"entries": [{"file": "src/core.rs", "item": i, "cfg": c, "reason": "fixture"} for i, c in rows],
            "bundles": [{"name": n, "file": "src/core.rs",
                         "items": [{"item": i, "cfg": "test"} if isinstance(i, str) else {"item": i[0], "cfg": i[1]}
                                   for i in m]} for n, m in bundles]}


class Fixture:
    """A git repository with one KRX module (core) and one DL module (app) whose test uses core's gates."""

    def __init__(self, root, core=CORE, app=APP, exclude=("fn kept",), bundles=()):
        self.repo = Path(root) / "repo"
        files = {"Cargo.toml": '[package]\nname = "fx"\nversion = "0.1.0"\nedition = "2021"\n',
                 "src/lib.rs": "mod app;\nmod core;\nmod decoy;\n", "src/core.rs": core, "src/app.rs": app,
                 "src/decoy.rs": DECOY,
                 "scripts/crate_split/partition.json": json.dumps(PARTITION),
                 verify.EXCLUDE: json.dumps(exclusions(*exclude, bundles=bundles))}
        for rel, text in files.items():
            (self.repo / rel).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / rel).write_text(text)
        self.git("init", "-q")
        self.commit("base")

    def git(self, *args):
        cmd = ["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.hooksPath=/dev/null"]
        return subprocess.run([*cmd, *args], check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def codemod(self, *args):
        out = io.StringIO()
        with redirect_stdout(out):
            rc = codemod.main(["--tree", str(self.repo), "--exclude", str(self.repo / verify.EXCLUDE),
                               "--bundles", str(self.repo / verify.BUNDLES), *args])
        return rc, out.getvalue()

    def verify(self, base, head, compile_package=None):
        out = io.StringIO()
        with redirect_stdout(out):
            rc = verify.verify(self.repo, base, head, compile_package)
        return rc, out.getvalue()

    def core(self):
        return (self.repo / "src/core.rs").read_text()


class DlCrate(unittest.TestCase):
    def test_unowned_test_hosts_read_dl_gates_and_stay_closed(self):
        # `host` (mounted by DL's discord/mod.rs) has no partition key: it reads DL's gates, its own `mod` gate stays.
        files = {"src/lib.rs": "mod cli;\nmod low;\nmod services;\n", "src/low.rs": "", "src/services/mod.rs": "pub mod discord;\n",
                 "src/cli.rs": "#[cfg(test)]\nmod t {\n    use crate::services::discord::host::helper;\n}\n",
                 "src/services/discord/mod.rs": "pub mod lease;\n#[cfg(test)]\nmod host;\n",
                 "src/services/discord/lease.rs": "#[cfg(test)]\npub(crate) fn seed() {}\n#[cfg(test)]\npub(crate) fn unused() {}\n",
                 "src/services/discord/host.rs": "use crate::services::discord::lease::seed;\npub(crate) fn helper() {\n    seed();\n}\n",
                 "scripts/crate_split/partition.json": json.dumps({"base": "fixture", "order": ["KRX", "DL", "ROOT"], "crates": {
                     "KRX": ["low"], "DL": ["discord::(mod.rs)", "discord::lease"], "ROOT": ["(root)", "cli", "services"]}}),
                 "ex.json": '{"entries": []}'}
        with tempfile.TemporaryDirectory() as tmp:
            for rel, text in files.items():
                (Path(tmp) / rel).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / rel).write_text(text)
            for crate, want in (("DL", ["src/services/discord/lease.rs :: fn seed"]), ("KRX", [])):
                out = Path(tmp) / f"{crate}.json"
                with redirect_stdout(io.StringIO()):
                    codemod.main(["--tree", tmp, "--crate", crate, "--dry-run", "--exclude", tmp + "/ex.json", "--plan",
                                  str(out), *(["--bundles", tmp + "/none"] if crate == "KRX" else [])])
                got = [f"{e['file']} :: {e['item']}" for e in json.loads(out.read_text())["edits"]]
                self.assertEqual(got, want, crate)
            self.assertEqual((Path(tmp) / "src/services/discord/lease.rs").read_text(), files["src/services/discord/lease.rs"])
            self.assertEqual(codemod.Tree(tmp).crate_of("src/services/discord/host.rs"), "DL")


class Rewrite(unittest.TestCase):
    def test_line_rules(self):
        cases = [("#[cfg(test)]", f"#[cfg({TS})]"),
                 ("    #[cfg(test)] // why", f"    #[cfg({TS})] // why"),
                 ("#[cfg(all(test, unix))]", f"#[cfg(all({TS}, unix))]"),
                 ('#[cfg(all(unix, test, target_os = "linux"))]', f'#[cfg(all(unix, {TS}, target_os = "linux"))]'),
                 ("#[cfg(any(test, unix))]", None), ("#[cfg(not(test))]", None), ("#[cfg(unix)]", None),
                 (f"#[cfg({TS})]", None), (f"#[cfg(all({TS}, unix))]", None),
                 ("// #[cfg(test)]", None), ("#[allow(dead_code)] // only under #[cfg(test)]", None),
                 ("#[cfg(any(test, all(unix, test)))]", None)]
        for line, want in cases:
            self.assertEqual(codemod.rewrite(line), want, line)
            # The verifier's own rule agrees on every rewrite the codemod makes.
            if want:
                self.assertTrue(verify.allowed(line, want), line)

    def test_verifier_rule_rejects_near_misses(self):
        old = "    #[cfg(all(test, unix))]"
        for new in (f"    #[cfg(all({TS}, unix ))]", f"   #[cfg(all({TS}, unix))]",
                    f'    #[cfg(all(test, any(unix, feature = "test-support")))]',
                    f"    #[cfg(all({TS}, unix))] ", old.replace("test", "tests")):
            self.assertFalse(verify.allowed(old, new), new)
        self.assertFalse(verify.allowed("#[cfg(any(test, unix))]", f"#[cfg(any({TS}, unix))]"))
        self.assertFalse(verify.allowed("#[cfg(not(test))]", f"#[cfg(not({TS}))]"))
        self.assertFalse(verify.allowed("let test = 1;", f"let {TS} = 1;"))


class Codemod(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_three_rules_companion_exclusion_and_idempotence(self):
        fx = Fixture(self.tmp.name)
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        # helper, unix_helper, two_line, Guard (+ its Drop), impl Guard (`Guard::set` on a gated type), kept
        # (excluded), impl Point, fixtures mod + seeded, the `use spy::Spy` re-export and the `mod spy` it reads.
        # decoy's private namesake stays out.
        self.assertIn("scanned=12 excluded=1 (listed=1 deferred=0) subs=11 files=1 companions=1 pinned=0", out)
        core = fx.core()
        for want in (f"#[cfg({TS})]\npub(crate) fn helper()",
                     f"    #[cfg(all({TS}, unix))] // trailing note stays\n",
                     f"#[cfg({TS})]\n#[cfg(unix)]\npub(crate) fn two_line()",
                     f"#[cfg({TS})]\nimpl Drop for Guard", f"#[cfg({TS})]\nimpl Point {{",
                     f"#[cfg({TS})]\nimpl Guard {{", "#[cfg(test)]\npub(crate) fn after_macro()",
                     f"#[cfg({TS})]\nmod spy {{", f"#[cfg({TS})]\npub(crate) use spy::Spy;",
                     f"#[cfg({TS})]\npub(crate) mod fixtures {{\n    #[cfg({TS})]\n    pub(crate) fn seeded()",
                     "#[cfg(test)]\npub(crate) fn kept()", "#[cfg(test)]\npub(crate) fn unused()"):
            self.assertIn(want, core)
        before = core
        rc, out = fx.codemod()
        self.assertEqual((rc, fx.core()), (0, before), out)
        self.assertIn("subs=0", out)
        self.assertEqual(fx.codemod("--check")[0], 0)

    def test_count_and_check_write_nothing(self):
        fx = Fixture(self.tmp.name)
        self.assertEqual(fx.codemod("--count")[0], 0)
        self.assertEqual(fx.codemod("--check")[0], 1)
        self.assertEqual(fx.core(), CORE)

    def test_an_excluded_parent_gate_defers_the_items_under_it(self):
        fx = Fixture(self.tmp.name, exclude=("fn kept", "mod fixtures"))
        rc, out = fx.codemod()
        self.assertIn("scanned=12 excluded=3 (listed=2 deferred=1) subs=9", out)
        self.assertIn("#[cfg(test)]\npub(crate) mod fixtures {\n    #[cfg(test)]\n    pub(crate) fn seeded()", fx.core())

    def test_unlisted_test_module_fails_closed_and_a_not_test_twin_is_held(self):
        app = APP.replace("seeded();", "seeded();\n        crate::core::tests::rig();\n        crate::core::registry();")
        fx = Fixture(self.tmp.name, core=CORE + TESTS_MOD + TWIN, app=app)
        rc, out = fx.codemod()
        self.assertEqual(rc, 3, out)
        self.assertIn("opens a test module, not excluded: src/core.rs :: mod tests", out)
        self.assertEqual(fx.core(), CORE + TESTS_MOD + TWIN)
        (fx.repo / verify.EXCLUDE).write_text(json.dumps(exclusions("fn kept", "mod tests")))
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("held=1", out)
        self.assertIn("fn registry — namesake with an opposite gate", out)
        self.assertIn("#[cfg(not(test))]\npub(crate) fn registry() {}\n\n#[cfg(test)]\npub(crate) fn registry", fx.core())
        # Listing both sides with their gates is the other way; a wrong count is stale.
        (fx.repo / verify.EXCLUDE).write_text(json.dumps(exclusions("fn kept", "mod tests",
                                                                    ("fn registry", ["not(test)", "test"]))))
        self.assertIn("held=0", fx.codemod()[1])
        (fx.repo / verify.EXCLUDE).write_text(json.dumps(exclusions("fn kept", "mod tests", "fn registry")))
        rc, out = fx.codemod()
        self.assertEqual(rc, 2, out)
        self.assertIn("exclusion matches 2 items with cfg ['not(test)', 'test'], expected ['test']", out)
        # Both sides opened by hand (the manual commit): the entry still matches its two items.
        core = (fx.core().replace("#[cfg(not(test))]\npub(crate) fn registry", '#[cfg(not(any(test, feature = "test-support")))]\npub(crate) fn registry')
                .replace("#[cfg(test)]\npub(crate) fn registry", f"#[cfg({TS})]\npub(crate) fn registry"))
        (fx.repo / "src/core.rs").write_text(core)
        (fx.repo / verify.EXCLUDE).write_text(json.dumps(exclusions("fn kept", "mod tests",
                                                                    ("fn registry", ["not(test)", "test"]))))
        self.assertEqual(fx.codemod("--count")[0], 0, fx.codemod("--count")[1])

    def test_every_target_of_one_reexport_opens_or_holds_together(self):
        # Sol krxts-1 P1: `use gate::{a, b, c}` kept one path per line and opened only the last target.
        core = CORE + REEXPORT
        app = APP.replace("seeded();", "seeded();\n        crate::core::first();")
        fx = Fixture(self.tmp.name, core=core, app=app)
        self.assertEqual(fx.codemod()[0], 0)
        for want in (f"    #[cfg({TS})]\n    pub(crate) fn first()", f"    #[cfg(all({TS}, unix))]\n    pub(crate) fn second()",
                     f"    #[cfg({TS})]\n    pub(crate) fn third()", f"#[cfg({TS})]\npub(crate) use gate::{{"):
            self.assertIn(want, fx.core())
        # One excluded target holds the re-export and the other two with it.
        # Sol krxts-2 P1: a direct `gate::first()` next to the re-export must not open `first` on its own.
        direct = app.replace("crate::core::first();", "crate::core::first();\n        crate::core::gate::first();")
        fx = Fixture(Path(self.tmp.name) / "held", core=core, app=direct,
                     exclude=("fn kept", ("mod gate > fn second", ["all(test, unix)"])))
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        for kept in ("    #[cfg(test)]\n    pub(crate) fn first()", "    #[cfg(all(test, unix))]\n    pub(crate) fn second()",
                     "    #[cfg(test)]\n    pub(crate) fn third()"):
            self.assertIn(kept, fx.core())
        self.assertIn("#[cfg(test)]\npub(crate) use gate::{", fx.core())

    def test_a_target_in_a_macro_body_holds_the_reexport_even_though_its_module_exists(self):
        # krxts-3 P1-1 (readiness/source.rs:119 `clear::AFTER_PUBLICATION`): the module resolves, the static does not.
        app = APP.replace("seeded();", "seeded();\n        crate::core::AFTER.with(|after| after.get());")
        fx = Fixture(self.tmp.name, core=CORE + TLS_REEXPORT, app=app)
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("use declaration: in a macro body for `core::clear::AFTER`", out)
        self.assertTrue(fx.core().endswith(TLS_REEXPORT), fx.core()[-400:])

    def test_a_direct_reference_alone_still_holds_a_group_with_an_excluded_sibling(self):
        # krxts-3 P1-2: no upper test names the re-export; `second` is excluded and was never a hit.
        app = APP.replace("seeded();", "seeded();\n        crate::core::gate::first();")
        fx = Fixture(self.tmp.name, core=CORE + REEXPORT, app=app,
                     exclude=("fn kept", ("mod gate > fn second", ["all(test, unix)"])))
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertTrue(fx.core().endswith(REEXPORT), fx.core()[-400:])

    def test_a_field_opens_with_its_initialiser_and_record_statement(self):
        app = APP.replace("seeded();", "seeded();\n        let _ = crate::core::Facts::new().recorded();")
        members = ("struct Facts > field records", "impl Facts > fn new > field records",
                   "impl Facts > fn observe > stmt self.records.push(value);", "impl Facts > fn recorded")
        fx = Fixture(self.tmp.name, core=CORE + FIELD_BUNDLE, app=app, bundles=[("facts", members)])
        self.assertEqual(fx.codemod()[0], 0)
        self.assertEqual(fx.core().count(TS) - CORE_SUBS, 4, fx.core()[-900:])
        # Without the bundle only the reader opens: the field, its initialiser and the record stay test-only.
        fx = Fixture(Path(self.tmp.name) / "loose", core=CORE + FIELD_BUNDLE, app=app)
        self.assertEqual(fx.codemod()[0], 0)
        self.assertIn("    #[cfg(test)]\n    pub(crate) records: Vec<u64>,", fx.core())

    def test_a_bundle_on_an_excluded_tests_module_holds_its_helper(self):
        app = APP.replace("seeded();", "seeded();\n        crate::core::with_fixture();")
        fx = Fixture(self.tmp.name, core=CORE + TESTS_FIXTURE, app=app, exclude=("fn kept", "mod tests"),
                     bundles=[("fixture", ("fn with_fixture", "mod tests"))])
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertTrue(fx.core().endswith(TESTS_FIXTURE), fx.core()[-400:])

    def test_a_setter_opens_with_the_branch_that_consumes_it(self):
        app = APP.replace("seeded();", "seeded();\n        crate::core::install(5);")
        fx = Fixture(self.tmp.name, core=CORE + CONSUMER, app=app, bundles=[("installed", CONSUMER_MEMBERS)])
        self.assertEqual(fx.codemod()[0], 0)
        self.assertIn(f"    #[cfg({TS})]\n    if let Some(value) = INSTALLED", fx.core())
        # The store alone (no consuming branch) would build and silently read the production value.
        fx = Fixture(Path(self.tmp.name) / "loose", core=CORE + CONSUMER, app=app,
                     bundles=[("installed", CONSUMER_MEMBERS[:2])])
        self.assertEqual(fx.codemod()[0], 0)
        self.assertIn("    #[cfg(test)]\n    if let Some(value) = INSTALLED", fx.core())

    @unittest.skipUnless(os.environ.get("AGENTDESK_TS_E2E") == "1", "set AGENTDESK_TS_E2E=1 (cargo required)")
    def test_the_installed_value_is_observed_by_the_real_call_under_the_feature(self):
        # Built with `--features test-support` and run without `cfg(test)`: the production `read()` must return the
        # value the setter installed, so the bundled consuming branch really runs (and without it, 7).
        app = APP.replace("seeded();", "seeded();\n        crate::core::install(5);")
        for name, members, want in (("bundled", CONSUMER_MEMBERS, "5"), ("store-only", CONSUMER_MEMBERS[:2], "7")):
            root = Path(self.tmp.name) / name
            fx = Fixture(root, core=CORE + CONSUMER, app=app, bundles=[("installed", members)])
            self.assertEqual(fx.codemod()[0], 0)
            (fx.repo / "Cargo.toml").write_text(
                '[package]\nname = "fx"\nversion = "0.1.0"\nedition = "2021"\n\n[features]\ntest-support = []\n\n'
                '[lints.rust]\nunexpected_cfgs = "allow"\n')
            (fx.repo / "src/lib.rs").write_text("#![allow(dead_code, unused)]\nmod app;\npub mod core;\nmod decoy;\n")
            (fx.repo / "src/bin").mkdir()
            (fx.repo / "src/bin/probe.rs").write_text("fn main() {\n    fx::core::install(5);\n"
                                                      "    println!(\"{}\", fx::core::read());\n}\n")
            core = (fx.repo / "src/core.rs").read_text().replace("pub(crate) fn", "pub fn")
            (fx.repo / "src/core.rs").write_text(core)
            run = subprocess.run(["cargo", "run", "-q", "--features", "test-support", "--bin", "probe"], cwd=fx.repo,
                                 capture_output=True, text=True,
                                 env=dict(os.environ, CARGO_TARGET_DIR=str(root / "target")))
            if name == "bundled":
                self.assertEqual((run.returncode, run.stdout.strip()), (0, want), run.stderr[-2000:])
            else:
                # The store opened without its branch: it builds, and the real call never sees the value.
                self.assertEqual((run.returncode, run.stdout.strip()), (0, want), run.stderr[-2000:])

    def test_a_statement_next_to_an_opposite_gated_sibling_is_held(self):
        # runtime_store.rs `process_generation()`: `#[cfg(not(test))] { .. }` / `#[cfg(test)] { .. }` arms.
        app = APP.replace("seeded();", "seeded();\n        crate::core::set_generation(1);")
        fx = Fixture(self.tmp.name, core=CORE + STMT_TWIN, app=app,
                     bundles=[("gen", ("thread_local!{OVERRIDE}", "fn set_generation",
                                       "fn generation > stmt { if let Some(value) = OVERRIDE.with(|o| o.get()) {"))])
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("statement with an opposite-gated sibling at line", out)
        self.assertTrue(fx.core().endswith(STMT_TWIN), fx.core()[-500:])

    def test_a_comment_semicolon_inside_the_use_does_not_end_it(self):
        # Sol krxts-2 P1: `first, // note;` ended the declaration at the comment, so two targets stayed shut.
        core = CORE + REEXPORT.replace("    first, second, third,", "    first, // note; see below\n    second, third,")
        fx = Fixture(self.tmp.name, core=core, app=APP.replace("seeded();", "seeded();\n        crate::core::first();"))
        self.assertEqual(fx.codemod()[0], 0)
        for want in (f"    #[cfg({TS})]\n    pub(crate) fn first()", f"    #[cfg(all({TS}, unix))]\n    pub(crate) fn second()",
                     f"    #[cfg({TS})]\n    pub(crate) fn third()"):
            self.assertIn(want, fx.core())

    def test_a_glob_or_macro_target_holds_the_whole_declaration(self):
        app = APP.replace("seeded();", "seeded();\n        crate::core::first();")
        fx = Fixture(self.tmp.name, core=CORE + REEXPORT.split("#[cfg(test)]\npub(crate) use")[0] + GLOB_USE, app=app)
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("use declaration: glob target `self::extra::*`", out)
        self.assertIn("    #[cfg(test)]\n    pub(crate) fn first()", fx.core())
        self.assertTrue(fx.core().endswith(GLOB_USE))
        # A path a macro builds is never followed either.
        (fx.repo / "src/core.rs").write_text(CORE + MACRO_USE)
        line = (CORE + MACRO_USE).split("\n").index("        pub(crate) use $crate::core::gate::$name;") + 1
        self.assertEqual(codemod.Tree(fx.repo).use_text("src/core.rs", line)[1], "path built by a macro (`$` / `!`)")

    def test_a_drifted_bundle_member_holds_the_whole_bundle(self):
        # Sol krxts-2 P2: RECORDS under `any(test, windows)` opened the reader and the record without the store.
        core = CORE + BUNDLE.replace("#[cfg(test)]\nstatic RECORDS", "#[cfg(any(test, windows))]\nstatic RECORDS")
        members = ("fn judged", ("static RECORDS", "test"), "fn record > stmt RECORDS.lock().unwrap().push(value);")
        fx = Fixture(self.tmp.name, core=core, app=APP.replace("seeded();", "seeded();\n        crate::core::judged();"),
                     bundles=[("records", members)])
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("static RECORDS has cfg `any(test, windows)`, recorded `test`", out)
        self.assertTrue(fx.core().endswith(BUNDLE.replace("#[cfg(test)]\nstatic RECORDS",
                                                          "#[cfg(any(test, windows))]\nstatic RECORDS")))

    def test_an_automatically_held_drop_holds_its_type(self):
        # Sol krxts-2 P2: the type opened while `impl Drop` under `all(test, test)` stayed shut.
        app = APP.replace("seeded();", "seeded();\n        let _r = crate::core::Restore;")
        fx = Fixture(self.tmp.name, core=CORE + HELD_DROP, app=app)
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("its impl Drop is held", out)
        self.assertTrue(fx.core().endswith(HELD_DROP))

    def test_an_opposite_gate_on_another_types_method_is_not_a_twin(self):
        # Sol krxts-2 P2: `B::probe` under `not(all(test, unix))` held the `A::probe` upper tests use.
        app = APP.replace("seeded();", "seeded();\n        crate::core::Alpha::probe();")
        fx = Fixture(self.tmp.name, core=CORE + TWO_TYPES, app=app)
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("held=0", out)
        self.assertIn(f"impl Alpha {{\n    #[cfg({TS})]\n    pub(crate) fn probe()", fx.core())
        self.assertIn("impl Beta {\n    #[cfg(not(all(test, unix)))]\n    pub(crate) fn probe()", fx.core())

    def test_a_bundle_opens_its_reader_store_and_recording_statement_together(self):
        core, app = CORE + BUNDLE, APP.replace("seeded();", "seeded();\n        crate::core::judged();")
        members = ("fn judged", "static RECORDS", "fn record > stmt RECORDS.lock().unwrap().push(value);")
        fx = Fixture(self.tmp.name, core=core, app=app, bundles=[("records", members)])
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        for want in (f"#[cfg({TS})]\npub(crate) fn judged", f"#[cfg({TS})]\nstatic RECORDS",
                     f"    #[cfg({TS})]\n    RECORDS"):
            self.assertIn(want, fx.core())
        # Without the bundle only the reader opens: the store and the record would stay test-only.
        fx = Fixture(Path(self.tmp.name) / "loose", core=core, app=app)
        self.assertEqual(fx.codemod()[0], 0)
        self.assertIn("#[cfg(test)]\nstatic RECORDS", fx.core())
        fx = Fixture(Path(self.tmp.name) / "stale", core=core, app=app, bundles=[("records", ("fn gone",))])
        rc, out = fx.codemod()
        self.assertEqual((rc, "bundle records: src/core.rs :: fn gone matches 0 items, not 1" in out), (2, True), out)

    def test_an_excluded_type_holds_its_drop(self):
        fx = Fixture(self.tmp.name, exclude=("fn kept", "struct Guard"))
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("#[cfg(test)]\npub(crate) struct Guard;\n\n#[cfg(test)]\nimpl Drop for Guard", fx.core())

    def test_a_gate_inside_an_if_not_block_is_a_real_attribute(self):
        # `if !acked { #[cfg(test)] RECORDS.with(..) }` (replay.rs): `if !acked {` is not `name! name { .. }`.
        # `if !(a && b) {` / `while !(done) {`: `!` straight before a group is still a keyword's operand.
        src = ("fn f(acked: bool, done: bool) {\n    if !acked {\n        #[cfg(test)]\n        record();\n    }\n"
               "    if !(acked && done) {\n        #[cfg(test)]\n        record();\n    }\n"
               "    while !(done) {\n        #[cfg(test)]\n        record();\n    }\n}\n")
        root = Path(self.tmp.name) / "notmacro"
        (root / "src").mkdir(parents=True)
        (root / "src/a.rs").write_text(src)
        self.assertTrue({3, 7, 11} <= codemod.Tree(root).attr_lines("src/a.rs"))
        v = Equivalence.classify(None, src, src.replace("cfg(test)", f"cfg({TS})"))
        self.assertEqual((v.klass, v.cfg), ("cfg", 1))
        self.assertEqual(v.reasons, [])

    def test_attribute_text_in_a_macro_or_raw_string_is_never_a_gate(self):
        fx = Fixture(self.tmp.name, core=CORE + FAKE)
        self.assertEqual(fx.codemod()[0], 0)
        core = fx.core()
        self.assertIn(f"#[cfg({TS})]\npub(crate) fn helper()", core)
        self.assertTrue(core.endswith(FAKE), core[-300:])

    def test_compound_predicates_and_opposite_gates_are_held(self):
        app = APP.replace("seeded();", "seeded();\n        crate::core::twice();\n        crate::core::plat();\n"
                                       "        crate::core::attr_twin();")
        fx = Fixture(self.tmp.name, core=CORE + COMPOUND, app=app)
        rc, out = fx.codemod()
        self.assertEqual(rc, 0, out)
        self.assertIn("held=3", out)
        for why in ("fn twice — no rewrite rule: #[cfg(all(test, test))]",
                    "fn plat — namesake with an opposite gate at line", "fn attr_twin — namesake with an opposite gate"):
            self.assertIn(why, out)
        self.assertTrue(fx.core().endswith(COMPOUND))

    def test_exclusion_rematch_survives_moves_but_not_a_namesake_of_another_gate(self):
        fx = Fixture(self.tmp.name)
        (fx.repo / "src/core.rs").write_text("// moved\n\n" + CORE)
        self.assertEqual(fx.codemod("--count")[0], 0)
        (fx.repo / "src/core.rs").write_text(CORE.replace("#[cfg(test)]\npub(crate) fn kept", "#[cfg(unix)]\npub(crate) fn kept"))
        rc, out = fx.codemod("--count")
        self.assertEqual(rc, 2, out)
        self.assertIn("exclusion matches 1 items with cfg ['unix'], expected ['test']: src/core.rs :: fn kept", out)

    def test_stale_exclusion_fails(self):
        fx = Fixture(self.tmp.name, exclude=("fn kept", "fn gone"))
        rc, out = fx.codemod()
        self.assertEqual(rc, 2, out)
        self.assertIn("exclusion matches nothing: src/core.rs :: fn gone", out)

    def test_labels_name_the_item_inside_its_containers(self):
        fx = Fixture(self.tmp.name)
        tree = codemod.Tree(fx.repo)
        labels = {v[0]: k for k, v in codemod.cfg_items(tree, "src/core.rs").items()}
        self.assertEqual(labels[CORE.split("\n").index("    pub(crate) fn seeded() {}")],
                         "mod fixtures > fn seeded")
        self.assertIn("impl Drop for Guard", labels.values())
        self.assertIn("fn after_macro", labels.values())  # `format!(` opens no block
        self.assertIn("impl Point", labels.values())


class Verify(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.fx = Fixture(self.tmp.name)
        self.base = self.fx.git("rev-parse", "HEAD")

    def converted(self, edit=None):
        self.assertEqual(self.fx.codemod()[0], 0)
        if edit:
            path = self.fx.repo / "src/core.rs"
            path.write_text(edit(path.read_text()))
        return self.fx.commit("convert")

    def test_codemod_output_is_only_a_structural_pass_without_step_e(self):
        # krxts-3 P2-1: a-d alone never print the full PASS nor exit 0.
        rc, out = self.fx.verify(self.base, self.converted())
        self.assertEqual(rc, 3, out)
        self.assertTrue(out.startswith("TS_VERIFY STRUCTURAL_PASS subs=11 scanned=12 excluded=1 idem=0"), out)
        self.assertNotIn("TS_VERIFY PASS", out)

    def test_one_extra_character_fails_a(self):
        rc, out = self.fx.verify(self.base, self.converted(lambda t: t.replace("fn helper() {}", "fn helper() { }")))
        self.assertEqual((rc, out.split("\n")[0]), (1, "TS_VERIFY FAIL a"), out)
        self.assertIn("not an allowed substitution: 'pub(crate) fn helper() {}'", out)

    def test_whitespace_change_on_a_gate_fails_a(self):
        rc, out = self.fx.verify(self.base, self.converted(lambda t: t.replace(f"    #[cfg(all({TS}, unix))]",
                                                                               f"\t#[cfg(all({TS}, unix))]")))
        self.assertEqual(rc, 1)
        self.assertIn("not an allowed substitution", out)

    def test_another_cfg_atom_fails_a(self):
        rc, out = self.fx.verify(self.base, self.converted(
            lambda t: t.replace("#[cfg(unix)]", '#[cfg(any(unix, feature = "test-support"))]')))
        self.assertEqual(rc, 1)
        self.assertIn("not an allowed substitution: '#[cfg(unix)]'", out)

    def test_changing_an_excluded_item_fails_b_and_c(self):
        rc, out = self.fx.verify(self.base, self.converted(
            lambda t: t.replace("#[cfg(test)]\npub(crate) fn kept", f"#[cfg({TS})]\npub(crate) fn kept")))
        # c and b catch it; d does not (an entry still matches its item once opened, for the manual commit).
        self.assertEqual((rc, out.split("\n")[0]), (1, "TS_VERIFY FAIL c,b"), out)
        self.assertIn("excluded item changed or missing: src/core.rs :: fn kept", out)
        gate = CORE.split("\n").index("pub(crate) fn kept() {}")  # 0-based item line = 1-based gate line
        self.assertIn(f"diff line the codemod does not make: src/core.rs:{gate}", out)

    def test_a_missed_gate_fails_b_and_d(self):
        rc, out = self.fx.verify(self.base, self.converted(
            lambda t: t.replace(f"#[cfg({TS})]\npub(crate) fn helper", "#[cfg(test)]\npub(crate) fn helper")))
        self.assertEqual((rc, out.split("\n")[0]), (1, "TS_VERIFY FAIL b,d"), out)
        self.assertIn("subs 10 != scanned 12 - excluded 1", out)
        self.assertIn("edit left at head: src/core.rs:3", out)

    def test_an_exclusion_list_edit_fails(self):
        self.fx.codemod()
        (self.fx.repo / verify.EXCLUDE).write_text(json.dumps(exclusions("fn kept", "fn unused")))
        rc, out = self.fx.verify(self.base, self.fx.commit("convert"))
        self.assertEqual(rc, 1)
        self.assertIn("only modified .rs files may change", out)
        self.assertIn("differs between the commits", out)


FAKE_CARGO = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
core = Path("src/core.rs")
json.dump({"argv": sys.argv[1:], "cwd": os.getcwd(), "target": os.environ.get("CARGO_TARGET_DIR"),
           "color": os.environ.get("CARGO_TERM_COLOR"),
           "core": core.read_text() if core.is_file() else None}, open(os.environ["FAKE_LOG"], "w"))
sys.stderr.write(os.environ.get("FAKE_STDERR", ""))
sys.exit(int(os.environ.get("FAKE_RC", "0")))
"""


class Compile(unittest.TestCase):
    """Step e with a fake cargo: the command, where it runs, and how its rc and diagnostics are read."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.fx = Fixture(self.tmp.name)
        self.base = self.fx.git("rev-parse", "HEAD")
        self.assertEqual(self.fx.codemod()[0], 0)
        self.head = self.fx.commit("convert")
        cargo = Path(self.tmp.name) / "fake-cargo"
        cargo.write_text(FAKE_CARGO)
        cargo.chmod(0o755)
        self.log = Path(self.tmp.name) / "cargo.json"
        self.env = {"TS_VERIFY_CARGO": str(cargo), "FAKE_LOG": str(self.log),
                    "TS_VERIFY_TARGET_DIR": str(Path(self.tmp.name) / "tgt")}

    def run_e(self, **env):
        with mock.patch.dict(os.environ, {**self.env, **env}):
            return self.fx.verify(self.base, self.head, "fx")

    def test_it_builds_the_package_lib_with_test_support_on_a_checkout_of_head(self):
        rc, out = self.run_e()
        self.assertEqual(rc, 0, out)
        self.assertTrue(out.startswith("TS_VERIFY PASS subs=11 scanned=12 excluded=1 idem=0 compile=0"), out)
        self.assertIn("| e compile | PASS | rc=0 errors=0 cmd=`check -p fx --lib --features test-support "
                      "--message-format short --color never`", out)
        call = json.loads(self.log.read_text())
        # krxts-3 P2-2: the real Cargo feature (optional dependencies on), no colour codes in the diagnostics.
        self.assertEqual(call["argv"], ["check", "-p", "fx", "--lib", "--features", "test-support",
                                        "--message-format", "short", "--color", "never"])
        self.assertEqual(call["color"], "never")
        self.assertEqual(call["target"], self.env["TS_VERIFY_TARGET_DIR"])
        # The head commit's tree, not the working tree: a later uncommitted edit is not what gets built.
        self.assertNotEqual(Path(call["cwd"]).resolve(), self.fx.repo.resolve())
        self.assertIn(f"#[cfg({TS})]\npub(crate) fn helper()", call["core"])

    def test_a_failed_build_or_an_error_line_fails_e(self):
        stderr = ("src/core.rs:9:5: error[E0432]: unresolved import `gate::second`\n"
                  "error: could not compile `fx` (lib) due to 1 previous error\n")
        for rc_text, want in (("101", "rc=101 errors=1"), ("0", "rc=0 errors=1")):
            rc, out = self.run_e(FAKE_RC=rc_text, FAKE_STDERR=stderr)
            self.assertEqual((rc, out.split("\n")[0]), (1, "TS_VERIFY FAIL e"), out)
            self.assertIn(f"| e compile | FAIL | {want} ", out)
            self.assertIn("e  src/core.rs:9:5: error[E0432]: unresolved import `gate::second`", out)
        rc, out = self.run_e(FAKE_RC="1", FAKE_STDERR="warning: only a warning\n")
        self.assertIn("| e compile | FAIL | rc=1 errors=0 ", out)

    def test_a_cargo_that_does_not_start_fails_e_and_no_flag_runs_no_cargo(self):
        rc, out = self.run_e(TS_VERIFY_CARGO=str(Path(self.tmp.name) / "missing-cargo"))
        self.assertEqual((rc, out.split("\n")[0]), (1, "TS_VERIFY FAIL e"), out)
        self.assertIn("cargo did not start", out)
        with mock.patch.dict(os.environ, self.env):
            rc, out = self.fx.verify(self.base, self.head)
        self.assertEqual(rc, 3, out)
        self.assertNotIn("e compile", out)
        self.assertFalse(self.log.exists())


class Equivalence(unittest.TestCase):
    def classify(self, before, after, cfg_equiv=True):
        modules = {("-", "src/a.rs"): ("fx", "a"), ("+", "src/a.rs"): ("fx", "a")}
        return equiv_class.classify({"src/a.rs": before}, {"src/a.rs": after}, modules, {"fx"},
                                    {"src/a.rs"} if cfg_equiv else frozenset())

    def test_test_support_atom_is_the_cfg_class(self):
        before = "#[cfg(test)]\nfn a() {}\nimpl X {\n    #[cfg(all(test, unix))]\n    fn b() {}\n}\n#[cfg(test)]\nuse x::Y;\n"
        after = before.replace("cfg(test)", f"cfg({TS})").replace("all(test,", f"all({TS},")
        v = self.classify(before, after)
        self.assertEqual((v.klass, v.cfg, v.vis, v.reasons), ("cfg", 3, 0, []))
        swapped = before.replace("cfg(test)", 'cfg(any(feature = "test-support", test))')
        self.assertEqual(self.classify(before, swapped).klass, "cfg")
        # With visibility too, the class is vis; in a package that declares the feature it is C.
        self.assertEqual(self.classify(before, after.replace("fn a", "pub(crate) fn a")).klass, "vis")
        self.assertEqual(self.classify(before, after, cfg_equiv=False).klass, "C")

    def test_two_blocks_with_one_key_pair_by_their_tokens(self):
        before = "impl X {\n    #[cfg(test)]\n    fn a() {}\n}\nimpl X {\n    #[cfg(test)]\n    fn b() {}\n}\n"
        v = self.classify(before, before.replace("cfg(test)", f"cfg({TS})"))
        self.assertEqual((v.klass, v.cfg, v.reasons), ("cfg", 2, []))
        self.assertEqual(self.classify(before, before.replace("fn b() {}", "fn b() { 1; }")).klass, "C")

    def test_other_cfg_changes_stay_c(self):
        before = "#[cfg(test)]\nfn a() {}\n"
        for after in ('#[cfg(any(test, feature = "other"))]\nfn a() {}\n', "#[cfg(any(test, unix))]\nfn a() {}\n",
                      '#[cfg(not(any(test, feature = "test-support")))]\nfn a() {}\n',
                      f'fn a() {{ let _ = "{TS}"; }}\n'):
            self.assertEqual(self.classify(before, after).klass, "C", after)
        quoted = "fn a() -> &'static str {\n    stringify! {\n        #[cfg(test)]\n        fn h() {}\n    }\n}\n"
        self.assertEqual(self.classify(quoted, quoted.replace("cfg(test)", f"cfg({TS})")).klass, "C")
        body = 'fn a() { m!(any(test, feature = "test-support")); }\n'
        self.assertEqual(self.classify(body.replace(f"{TS}", "test"), body).klass, "C")

    def test_declaration_key_reads_the_atom_as_test(self):
        tokens = lambda text: tuple(t.value for t in rts.rust_tokens(text)[3:-1])
        self.assertEqual(rts.canonical_cfg(tokens(f"#[cfg({TS})]")), tokens("#[cfg(test)]"))
        self.assertEqual(rts.canonical_cfg(tokens(f"#[cfg(all({TS}, unix))]")), tokens("#[cfg(all(test, unix))]"))
        self.assertEqual(rts.canonical_cfg(tokens('#[cfg(any(test, feature = "other"))]')),
                         tokens('#[cfg(any(test, feature = "other"))]'))


def vis_units():
    """{name: (base, head)} of the excerpts in fixtures/equiv_vis/units.diff."""
    out = {}
    for chunk in (HERE / "fixtures" / "equiv_vis" / "units.diff").read_text().split("\n@@ ")[1:]:
        head, *lines = chunk.splitlines()
        out[head.split()[0]] = tuple("\n".join(ln[1:] for ln in lines if ln[:1] != other) + "\n" for other in "+-")
    return out


# The generic head ends the item scanner's unit at `Output =`; what follows up to `;` is one `other` unit.
TAIL = "fn cut<F: Future<Output = u8>>() {}\n"
LOCAL = "tokio::task_local! { pub(crate) static A: u8; }\n"


class VisibilityOnly(unittest.TestCase):
    def classify(self, before, after):
        modules = {("-", "src/a.rs"): ("fx", "a"), ("+", "src/a.rs"): ("fx", "a")}
        return equiv_class.classify({"src/a.rs": before}, {"src/a.rs": after}, modules, {"fx", "std"},
                                    tokio=lambda side, path: True)

    def test_real_units_that_differ_in_visibility_tokens_are_vis(self):
        units = vis_units()
        self.assertEqual(len(units), 11)
        for name, (before, after) in units.items():
            with self.subTest(name):
                v = self.classify(before, after)
                self.assertEqual((v.klass, v.reasons, v.moved, v.paths, v.cfg), ("vis", [], 0, 0, 0))

    def test_real_units_with_one_other_token_changed_stay_c(self):
        edits = {"owner_input_owner": ("ChannelMailboxHandle;", "ChannelMailboxRegistry;"),  # type
                 "owner_input_rejection": ("static REJECTION_TEST", "static REJECTED_TEST"),  # name
                 "persistent_target_pause": ('"test-support"', '"test-supports"'),  # string literal
                 "registry_purge_methods": (".enqueue_observed(", ".enqueue_unobserved("),  # call after the head
                 "registry_purge_fields": ("in 1..=", "in 2..="),  # number literal
                 "dispatch_create": ("T: Send + 'static", "T: Send + 'a"),  # lifetime
                 "dispatch_status": ("T: Send + 'static", "T: Sync + 'static"),  # where bound
                 "control_cancelable": ("Vec<(u64,", "Vec<(u32,"),  # return type
                 "control_claimed": ("TerminalOutcome::Failed", "TerminalOutcome::Refused"),  # path end
                 "admission": ("D: FnOnce() -> DF", "D: FnMut() -> DF"),  # where condition
                 "thread_gc": ("load_stale_thread_cleanup_rows_pg(pool)", "load_rows_pg(pool)")}  # call in the body
        units = vis_units()
        self.assertEqual(set(edits), set(units))
        for name, (old, new) in edits.items():
            with self.subTest(name):
                before, after = units[name]
                self.assertIn(old, after)
                self.assertEqual(self.classify(before, after.replace(old, new, 1)).klass, "C")

    def test_wider_visibility_is_vis_wherever_the_item_scanner_stops(self):
        for before, after in (
                (LOCAL, LOCAL.replace("pub(crate) ", "pub ")),
                ("tokio::task_local! { #[a] pub(self) static A: u8; static B: u8; }\n",
                 "tokio::task_local! { #[a] pub(super) static A: u8; pub(in crate::x) static B: u8; }\n"),
                ("tokio::task_local!(static A: u8;);\n", "tokio::task_local!(pub(crate) static A: u8;);\n"),
                (TAIL + "struct S { a: u8 }\nstruct T(u8, pub(super) u8);\nimpl S { fn f(&self) {} }\n",
                 TAIL + "pub struct S { pub a: u8 }\npub struct T(pub u8, pub(crate) u8);\n"
                        "impl S { pub(crate) fn f(&self) {} }\n"),
                (TAIL + "#[cfg(x)]\npub(in crate::x) fn f() { pick!(pub A); }\n",
                 TAIL + "#[cfg(x)]\npub fn f() { pick!(pub A); }\n"),
                ("struct D(Box<dyn Fn() -> u8>, u8);\n", "struct D(pub Box<dyn Fn() -> u8>, pub u8);\n")):
            with self.subTest(after):
                v = self.classify(before, after)
                self.assertEqual((v.klass, v.reasons), ("vis", []))
                self.assertEqual(v.vis, v.inplace)

    def test_everything_else_stays_c(self):
        in_tail = [  # (token text before, after) inside a widened `other` unit, judged in both directions
            ('"pub x"', '"x"'), ("'p'", "'q'"), ("public", "lic"), ("r#pub", "r#in"), ("<'pub>", "<'b>"),
            ("a + b", "b + a"), ("#[inline]", ""), ("#[cfg(unix)]", ""), ("#[deny(pub x)]", "#[deny(x)]"), ("#![warn(pub x)]", "#![warn(x)]"),
            ("fn f", "#[inline]\nfn f"), ("fn f", "#[cfg(unix)]\nfn f"), ("pick!(pub A)", "pick!(A)"),
            ("pick!(pub A)", "pick![pub A]"), ("default!(pub A)", "default!(A)"),
            ("r#try!{ pub A }", "r#try!{ A }"), ("macro_rules! m { () => { pub", "macro_rules! m { () => { "),
            ("task_local!{ pub static L", "task_local!{ static L"), ("fn f", "pub pub fn f")]
        # The unit ends at the last `;`: every edit is in the unit that `W` widens.
        body = TAIL + ("#[inline]\n#[cfg(unix)]\n#[deny(pub x)]\nfn f<'pub>(public: u8, r#pub: u8) {\n    #![warn(pub x)]\n"
                       "    macro_rules! m { () => { pub struct Z; } }\n    task_local!{ pub static L: u8; }\n"
                       "    let _ = (\"pub x\", 'p', a + b);\n    pick!(pub A); default!(pub A); r#try!{ pub A }\n}\n"
                       "pub(crate) struct W;\n")
        widen = lambda text: text.replace("pub(crate) struct W", "pub struct W")
        cases = [(a, widen(b), old) for old, new in in_tail
                 for a, b in ((body, body.replace(old, new, 1)), (body.replace(old, new, 1), body)) if a != b]
        self.assertEqual(len(cases), 2 * len(in_tail))
        self.assertEqual(self.classify(body, widen(body)).klass, "vis")
        # Narrower, or not comparable: what is C today stays C at the positions this definition opens.
        for old, new in (("pub ", "pub(crate) "), ("pub ", ""), ("pub(crate) ", ""), ("pub(crate) ", "pub(super) "),
                         ("pub(super) ", "pub(in crate::x) "), ("pub(in crate::x) ", "pub(super) "),
                         ("pub(in crate::x) ", "pub(in crate::y) "),
                         ("pub(super) ", "pub(self) "), ("pub(self) ", ""), ("pub(crate) ", "pub(in crate) ")):
            for item in ("tokio::task_local! { @static A: u8; }\n", TAIL + "@struct S;\n",
                         TAIL + "struct S { @a: u8 }\n"):
                cases.append((item.replace("@", old), item.replace("@", new), "narrow"))
        cases += [
            (TAIL + "struct T { a: u8 }\npub struct S;\n", TAIL + "struct T { pub a: u8 }\nstruct S;\n", "mixed"),
            (f"mod x {{\n{LOCAL}}}\nmod y {{}}\n",
             f"mod y {{\n{LOCAL}}}\nmod x {{}}\n".replace("pub(crate)", "pub"), "other module"),
            (f"mod x {{\n{TAIL}struct S;\n}}\nmod y {{}}\n", f"mod y {{\n{TAIL}pub struct S;\n}}\nmod x {{}}\n", "other module"),
            (LOCAL, "tokio::task_local!(pub static A: u8;);\n", "delimiter"),
            (LOCAL, "std::thread_local! { pub static A: u8; }\n", "macro name"),
            (LOCAL, "", "no counterpart"),
            (LOCAL + "fn f() {}\n", "fn f() {}\n" + LOCAL.replace("pub(crate)", "pub"), "unit order"),
            ("tokio::task_local! { pub(crate) static A: u8; static B: u8; }\n",
             "tokio::task_local! { static B: u8; pub static A: u8; }\n", "static order")]
        for local in ("crate::" + LOCAL, "::" + LOCAL, "fn f() { " + LOCAL + " }\n",
                      LOCAL.replace("static A: u8", "A: u8"), LOCAL.replace("pub(crate) static", "x!(pub(crate) static)"),
                      LOCAL.replace("pub(crate) static", "#[a(pub(crate) static)] static"), LOCAL[7:],
                      "// task_local\n" + LOCAL.replace("task_local", "pick"), LOCAL.replace("! {", "! x {"), "std" + LOCAL[5:], TAIL + "macro_rules! m { " + LOCAL + " }\n"):
            cases.append((local, local.replace("pub(crate)", "pub"), "macro input"))
        # `pub (crate::Old)` is `pub` and a parenthesized type, not a visibility group.
        cases += [(f"{t}struct S(pub (crate::Old));\n", f"{t}struct S(pub (crate::New));\n", "type") for t in ("", TAIL)]
        for before, after, why in cases:
            with self.subTest(why, after=after):
                self.assertNotEqual(before, after)
                self.assertEqual(self.classify(before, after).klass, "C")

    def test_operators_and_identifiers_keep_their_spelling(self):
        for old, new in (("a && b", "a & &b"), ("a & &b", "a && b"), ("a || b", "a | |b"), ("선pub", "선"), ("선", "선pub"),
                         ("x<<y", "x< <y"), ("pick!(a)", "pick!(a )"), ("if !(a)", "if !( a)"), ("!(a)", "!( a)")):
            body = TAIL + f"fn f() {{\n    let v = {old};\n}}\npub(crate) struct W;\n"
            with self.subTest(old):
                self.assertEqual(self.classify(body, body.replace("pub(crate)", "pub").replace(old, new)).klass, "C")
        local = "tokio::task_local! { pub(crate) static A: Vec<Vec<u8>>; static B: u8; }\n"
        for old, new in ((">>", "> >"), ("A: V", "A : V"), ("; static", ";  static"), ("; }", ";}")):
            with self.subTest(old):
                self.assertEqual(self.classify(local, local.replace("pub(crate)", "pub").replace(old, new)).klass, "C")
        for before, after in ((TAIL + "struct S(&'static u8, (u8,));\n", TAIL + "struct S(pub &'static u8, pub (u8,));\n"),
                              (TAIL + "fn f() { a && b }\n" + "struct S;\n", TAIL + "fn f() { a &&\n b }\npub struct S;\n"),
                              (TAIL + "fn f() { f(a) }\nstruct S;\n", TAIL + "fn f() { f( a ) }\npub struct S;\n"),
                              (TAIL + "fn f() { \"선\" }\nstruct S;\n", TAIL + "fn f() { \"선\" }\npub struct S;\n")):
            with self.subTest(after):
                self.assertEqual(self.classify(before, after).klass, "vis")

    def test_a_unit_in_another_file_of_the_module_is_not_at_its_place(self):
        modules = {("-", "src/a.rs"): ("fx", "a"), ("+", "src/a/mod.rs"): ("fx", "a")}
        v = equiv_class.classify({"src/a.rs": LOCAL, "src/a/mod.rs": None},
                                 {"src/a.rs": None, "src/a/mod.rs": LOCAL.replace("pub(crate)", "pub")}, modules, {"fx"},
                                 tokio=lambda side, path: True)
        self.assertEqual(v.klass, "C")
        # Without a proof that `tokio` is the dependency, its macro is like any other.
        modules = {(side, "src/a.rs"): ("fx", "a") for side in "-+"}
        v = equiv_class.classify({"src/a.rs": LOCAL}, {"src/a.rs": WIDE}, modules, {"fx"})
        self.assertEqual(v.klass, "C")

    def test_positions_the_item_scanner_marks_keep_accepting_a_narrower_group(self):
        v = self.classify("pub fn f() {}\npub struct S { pub a: u8 }\n", "fn f() {}\npub(crate) struct S { a: u8 }\n")
        self.assertEqual((v.klass, v.reasons), ("vis", []))


TOKIO_TOML = '[package]\nname = "fx"\n\n[dependencies]\ntokio = { version = "1", features = ["full"] }\n'
WIDE = LOCAL.replace("pub(crate)", "pub")


class VisibilityOnlyInARepository(unittest.TestCase):
    def verdict(self, base, head):
        """equiv_check's verdict on a throwaway repository; `head` holds only the files that change."""
        with tempfile.TemporaryDirectory() as repo:
            git = lambda *a: subprocess.run(["git", "-C", repo, "-c", "user.name=t", "-c", "user.email=t@t", "-c",
                                             "core.hooksPath=/dev/null", *a], check=True, capture_output=True, text=True)
            shas = []
            git("init", "-q")
            for files in ({"Cargo.toml": TOKIO_TOML, **base}, head):
                for path, text in files.items():
                    (Path(repo) / path).parent.mkdir(parents=True, exist_ok=True)
                    if isinstance(text, str) and text.startswith("-> "):
                        (Path(repo) / path).symlink_to(text[3:])
                    else:
                        (Path(repo) / path).write_bytes(text if isinstance(text, bytes) else text.encode())
                git("add", "-A")
                git("commit", "-q", "-m", "c")
                shas.append(git("rev-parse", "HEAD").stdout.strip())
            files = equiv_check.changed_files(repo, *shas, [])
            return equiv_check.classify(repo, files, *(equiv_check.Tree(repo, sha) for sha in shas))

    def assert_c(self, base, head):
        self.assertEqual(self.verdict(base, head).klass, "C", (base, head))

    def test_macro_input_seen_through_a_unicode_alias_is_c(self):
        base = "macro_rules! choose { () => {}; }\nuse choose as 선택;\n" + TAIL + "선택!(pub(crate) static A: u8;);\n"
        self.assert_c({"src/lib.rs": base}, {"src/lib.rs": base.replace("pub(crate)", "pub")})

    def test_token_joining_inside_macro_input_is_c(self):
        for old, new in ((">>", "> >"), ("> >", ">>"), ("a b", "a  b"), ("a b", "a /* */ b")):
            base = TAIL + f"fn f() {{\n    struct S;\n    pick!({old});\n}}\n"
            self.assert_c({"src/lib.rs": base},
                          {"src/lib.rs": base.replace("struct S", "pub struct S").replace(f"({old})", f"({new})")})

    def test_task_local_of_a_module_named_r_tokio_is_c(self):
        own = "mod r#tokio {\n    macro_rules! task_local { ($($t:tt)*) => {} }\n    pub(crate) use task_local;\n}\n"
        self.assert_c({"src/lib.rs": own + LOCAL}, {"src/lib.rs": own + WIDE})

    def test_task_local_reached_through_a_glob_re_export_in_an_unchanged_file_is_c(self):
        base = {"src/lib.rs": "mod compat;\nmod a;\n", "src/a.rs": "use crate::compat::*;\n" + LOCAL,
                "src/compat.rs": "pub mod tokio {\n    macro_rules! task_local { ($($t:tt)*) => {} }\n"
                                 "    pub(crate) use task_local;\n}\n"}
        self.assert_c(base, {"src/a.rs": "use crate::compat::*;\n" + WIDE})

    def test_task_local_of_the_tokio_dependency_is_vis(self):
        base = {"src/lib.rs": "mod a;\n", "src/a.rs": "use super::*;\n" + LOCAL}
        v = self.verdict(base, {"src/a.rs": "use super::*;\n" + WIDE})
        self.assertEqual((v.klass, v.vis, v.reasons), ("vis", 1, []))
        for files in ({"Cargo.toml": TOKIO_TOML.replace('{ version = "1", features = ["full"] }', '"1"')},
                      {"Cargo.toml": TOKIO_TOML.replace('{ version = "1", features = ["full"] }', "{ workspace = true }")},
                      {"Cargo.toml": TOKIO_TOML + '[features]\ntokio = []\n[[bin]]\nname = "x"\npath = "src/bin/x.rs"\n'},
                      {".cargo/config.toml": '[build]\nrustc-wrapper = ""\n'},
                      {"src/lib.rs": "mod a;\n#[derive(Debug)]\nstruct S;\nfn f() { info!(); }\nmod t { use x::*; }\n"},
                      {"src/lib.rs": "mod a;\nmod b;\n", "src/b.rs": "use x::*;\nuse tokio::{sync, task};\n"},
                      {"src/b.rs": '#[path = "z.rs"]\nmod z;\nfn f(path: u8) { let path = "x"; include!("y.rs") }\n', "src/y.rs": ""},
                      {"src/b/c.rs": "mod a;\n"}, {"tests/t.rs": "mod a;\n"},
                      {"src/main.rs": "mod a;\nfn main() {}\n"}):
            with self.subTest(files):
                v = self.verdict({**base, **files}, {"src/a.rs": "use super::*;\n" + WIDE})
                self.assertEqual((v.klass, v.reasons), ("vis", []))
        text = 'const K: &str = "선";\nfn f() { info!(); }\n' + LOCAL
        self.assertEqual(self.verdict({**base, "src/a.rs": text}, {"src/a.rs": text.replace("pub(crate)", "pub")}).klass, "vis")
        skip = {"src/lib.rs": "mod a;\nuse x::*;\n", "src/a.rs": "mod b;\n", "src/a/b.rs": "use super::super::*;\n" + LOCAL}
        self.assert_c(skip, {"src/a/b.rs": "use super::super::*;\n" + WIDE})
        twice = {"src/lib.rs": "mod a;\n", "src/a/mod.rs": LOCAL, "src/b.rs": "mod a;\n"}
        self.assert_c(twice, {"src/a/mod.rs": WIDE})
        # Through two `super` modules, and from an inline one.
        for path, text in (("src/a/b.rs", "use super::super::*;\nuse super::*;\n" + LOCAL),
                           ("src/a/b/mod.rs", "use super::*;\nmod i {\n    use super::*;\n" + LOCAL + "}\n")):
            files = {"src/lib.rs": "mod a;\n", "src/a.rs": "use super::*;\nmod b;\n", path: text}
            self.assertEqual(self.verdict(files, {path: text.replace("pub(crate)", "pub")}).klass, "vis")
            self.assert_c({**files, "src/lib.rs": "mod a;\nuse x::*;\n"}, {path: text.replace("pub(crate)", "pub")})

    def test_task_local_whose_tokio_is_not_proved_is_c(self):
        in_file = ["use x::*;", "use ::x::*;", "use ::super::*;", "use tokio::*;", "use crate::*;", "use self::m::*;",
                   "use super::m::*;", "use super::super::*;", "use x::{a, b::*};", "choose! {}", 'include!("c.rs");',
                   "#[ext]\nfn f() {}", "#[derive(Ext)]\nstruct S;", "#[cfg_attr(x, ext)]\nfn f() {}", "#![ext]",
                   "fn 선() {}", "mod i {\n    use x::*;\n}"]
        files = [{"src/a.rs": f"{text}\n{LOCAL}", "src/c.rs": ""} for text in in_file]
        files += [{"src/lib.rs": f"mod a;\n{text}\n"} for text in
                  ("use x::*;", "choose! {}", "fn f() {}\nchoose! {}", "#[ext]\nfn f() {}", "use tokio::*;", "fn 선() {}")]
        files += [{"src/main.rs": "mod a;\nuse x::*;\n"}]
        # Nothing names `src/b.rs`: what it binds may still reach the file.
        files += [{"src/b.rs": text + "\n"} for text in (
            "mod tokio {}", "use x as tokio;", "use x::tokio;", "use x::{tokio};", "use tokio;", "use x::{tokio::{self}};",
            "use x::{tokio::self};", "make!(tokio);", "extern crate x as tokio;", "use x::tokio::sync;", "fn f() { (",
            '#[path = "a.rs"]\nmod z;', '#[path = "../src/a.rs"]\nmod z;', '#[r#path = "a.rs"]\nmod z;',
            '#[cfg_attr(x, path = "a.rs")]\nmod z;', '#[path = concat!("a", ".rs")]\nmod z;', '#[path = "d"]\nmod z;',
            '#[path = "\\x61.rs"]\nmod z;', 'fn f() { include!(concat!("x", "/a.rs")) }', "mod a;", "mod r#a;",
            '#![path = "d"]', "macro_rules! d { ($x:ident) => { mod $x; } }")]
        files += [{"src/b.rs": "-> a.rs"}, {"src/b.rs": 'fn f() { include!("a.rs") }\n'}]
        files += [{"Cargo.toml": text} for text in (
            TOKIO_TOML.split("[dep")[0], TOKIO_TOML.replace("[dep", "[dev-dep"),
            *(TOKIO_TOML.replace("features", key) for key in ("git", "path", "package", "registry", "rev")),
            TOKIO_TOML + '[patch.crates-io]\ntokio = { path = "x" }\n', TOKIO_TOML + '[lib]\nname = "tokio"\n',
            TOKIO_TOML + '[patch.crates-io]\nt = { path = "x", package = "tokio" }\n',
            TOKIO_TOML + '[replace]\n"tokio:1.0.0" = { path = "x" }\n', TOKIO_TOML + '[lib]\npath = "src/root.rs"\n',
            TOKIO_TOML + '[[patch.x]]\ntokio = { path = "x" }\n',
            TOKIO_TOML + '[[bin]]\nname = "x"\npath = "src/x.rs"\n', TOKIO_TOML + '[[test]]\nname = "x"\npath = "./src/x.rs"\n')]
        files += [{"k/Cargo.toml": text} for text in (TOKIO_TOML.replace("features", "package"), TOKIO_TOML + "[")]
        files += [{".cargo/config.toml": text} for text in ('paths = ["x"]\n', '[patch.crates-io]\nx = "1"\n', "[source.x]\n", "# c\n[source.x]\n",
                                                            '[build]\nrustflags = ["--extern", "tokio=x"]\n')]
        files += [{".cargo/config": 'paths = ["x"]\n'}, {"k/.cargo/config.toml": 'paths = ["x"]\n'}]
        for extra in files:
            base = {"src/lib.rs": "mod a;\nmod m {}\n", "src/a.rs": "use super::*;\n" + LOCAL, **extra}
            with self.subTest(extra):
                self.assert_c(base, {"src/a.rs": base["src/a.rs"].replace("pub(crate)", "pub")})
        for path in ("src/bin/a.rs", "tests/a.rs", "a.rs", "src/bin/b/mod.rs"):
            with self.subTest(path):
                self.assert_c({"src/lib.rs": "mod bin;\n", path: LOCAL}, {path: WIDE})

    def test_task_local_in_a_tree_whose_included_code_is_not_all_read_is_c(self):
        own = "mod tokio {\n    macro_rules! task_local { ($($t:tt)*) => {} }\n    pub(crate) use task_local;\n}\n"
        computed = 'include!(concat!("a", ".rs"));\n'
        for extra in (
                {"src/shadow.rs": 'include!("shadow.inc");\n' + computed, "src/shadow.inc": own},
                {"src/shadow.rs": 'include!("shadow.inc");\n', "src/shadow.inc": own},
                {"src/shadow.rs": 'include!("shadow.inc");\n', "src/shadow.inc": 'include!("a.rs");\n'},
                {"src/shadow.rs": 'include!("d/one.inc");\n', "src/d/one.inc": 'include!("two.inc");\n', "src/d/two.inc": own},
                {"src/shadow.rs": 'include!("shadow.inc");\n'}, 
                {"src/shadow.rs": 'include!("/shadow.inc");\n', "src/shadow.inc": ""},
                {"src/shadow.rs": 'm! { x!(y) include!("b.rs") }\n', "src/b.rs": ""},
                {"src/shadow.rs": 'include!(x, "b.rs");\n', "src/b.rs": ""},
                {"src/d/b.rs": 'include!("../a.rs");\n'},
                {"src/shadow.rs": 'include!("shadow.inc");\n', "src/shadow.inc": "-> other.inc", "src/other.inc": "fn f() {}\n"},
                {"src/shadow.rs": computed}, {"examples/e.rs": computed}, {"src/shadow.inc": computed, "src/b.rs": 'include!("shadow.inc");'},
                {"src/shadow.rs": '#[path = "m.rs"]\nmod m;\n', "src/m.rs": computed},
                {"src/shadow.rs": '#[path = concat!("a", ".rs")]\nmod m;\n'},
                {"src/shadow.rs": 'include!((concat!("a", ".rs")));\n'}, {"src/shadow.rs": 'include!(env!("CODE"));\n'},
                {"src/shadow.rs": "include!(code!());\n"}, {"src/shadow.rs": 'std::include!{concat!("a", ".rs")}\n'},
                {"src/shadow.rs": 'include!(r#"b.rs"# "a.rs");\n', "src/b.rs": "fn f() {}\n"},
                {"src/shadow.rs": 'include!(("b.rs"));\n', "src/b.rs": "fn f() {}\n"},
                {"src/shadow.rs": 'include!("b\\x2ers");\n', "src/b\\x2ers": ""},
                {"src/shadow.rs": 'include!(b"b.rs");\n', "src/b.rs": "fn f() {}\n"},
                {"src/shadow.rs": "r#include!(code!());\n"}, {"src/shadow.rs": 'use std::include as put;\nput!(concat!("a", ".rs"));\n'},
                {"src/shadow.rs": 'macro_rules! m { () => { include!("b.rs"); } }\n', "src/b.rs": "fn f() {}\n"},
                {"src/shadow.rs": 'include!("b.rs");\n', "src/b.rs": b"// \xff\n"}):
            with self.subTest(extra):
                self.assert_c({"src/lib.rs": "mod a;\n", "src/a.rs": LOCAL, **extra}, {"src/a.rs": WIDE})
        data = 'fn f() { include_str!(concat!("a", ".rs")); include_bytes!(env!("X")); }\n'
        for extra in ({"src/b.rs": data}, {"src/lib.rs": "mod a;\n" + data}, {"src/a.rs": data + LOCAL},
                      {"src/b.rs": 'fn f() { include!("d/y.inc") }\n', "src/d/y.inc": 'include!("../z.rs");\n', "src/z.rs": ""},
                      {"src/b.rs": 'include!(r#"z.rs"#);\n', "src/z.rs": "fn f() {}\n"},
                      {"src/unread.inc": own}):
            with self.subTest(extra):
                base = {"src/lib.rs": "mod a;\n", "src/a.rs": LOCAL, **extra}
                v = self.verdict(base, {"src/a.rs": base["src/a.rs"].replace("pub(crate)", "pub")})
                self.assertEqual((v.klass, v.reasons), ("vis", []))

    def test_a_widened_unit_that_changes_side_of_a_macro_definition_is_c(self):
        rules = "macro_rules! choose { () => { 2 }; }\n"
        for body in ("fn {}() {{ {}struct S; choose!(); }}\n", "{}fn {}() {{ choose!(); }}\n"):
            unit = (lambda name, vis: body.format(name, vis)) if body.startswith("fn") else \
                (lambda name, vis: body.format(vis, name))
            base = "mod m {\n" + rules + unit("affected", "") + unit("filler", "") + "}\n"
            head = "mod m {\n" + unit("filler", "pub ") + unit("affected", "pub ") + rules + "}\n"
            self.assert_c({"src/lib.rs": base}, {"src/lib.rs": head})
            v = self.verdict({"src/lib.rs": base}, {"src/lib.rs": "mod m {\n" + rules + unit("affected", "pub ")
                                                    + unit("filler", "pub ") + "}\n"})
            self.assertEqual((v.klass, v.vis), ("vis", 2))

    def test_any_textual_macro_definition_fixes_the_order_of_its_file(self):
        for define in ("macro_rules! 선 { () => {}; }\n", "#[macro_use]\nmod d {}\n", 'include!("d.rs");\n',
                       "define! {}\n", "#[macro_use]\nmod d;\n", TAIL + 'include!("d.rs");\n', TAIL + "macro_rules! d { () => {}; }\nconst K: u8 = 1;\n"):
            base = define + "fn affected() {}\nuse x::Y;\n"
            head = "pub fn affected() {}\npub use x::Y;\n" + define
            with self.subTest(define):
                self.assert_c({"src/lib.rs": base}, {"src/lib.rs": head})
        # The unit that keeps its index while the definition passes it is paired by its place.
        rules = "macro_rules! d { () => {}; }\n"
        self.assert_c({"src/lib.rs": rules + "fn f() { struct S; d!() }\nmod z;\n"},
                      {"src/lib.rs": "mod y;\nfn f() { pub struct S; d!() }\n" + rules})
        # A file with no such pair is judged as before, by its `macro_rules!` items alone.
        v = self.verdict({"src/lib.rs": "define! {}\nfn f() {}\n"}, {"src/lib.rs": "fn f() {}\ndefine! {}\n"})
        self.assertEqual((v.klass, v.reasons), ("move", []))
        self.assert_c({"src/lib.rs": rules + "fn f() {}\n"}, {"src/lib.rs": "fn f() {}\n" + rules})
        plain = "fn holder() { macro_rules! d { () => {}; } }\n"
        v = self.verdict({"src/lib.rs": plain + "fn f() {}\n"}, {"src/lib.rs": "pub fn f() {}\n" + plain})
        self.assertEqual(v.klass, "vis")


class SourceLosses(unittest.TestCase):
    def test_a_test_moving_binaries_matches_across_the_spellings(self):
        # The same test file leaves the root lib for crate k, whose `mod` gate reads the test-support spelling.
        with tempfile.TemporaryDirectory() as tmp:
            roots = {}
            manifest = '[package]\nname = "{}"\nversion = "0.1.0"\n'
            # "repeat" keeps the old inner `cfg(test)` under the new outer gate, as an unchanged child module does.
            for side, gate in (("base", "test"), ("head", TS), ("repeat", f"{TS})]\n#[cfg(test"),
                               ("plain", "all(test, unix)")):
                root = Path(tmp) / side
                files = {"crates/k/src/t.rs": "#[test]\nfn one() {}\n",
                         "crates/k/Cargo.toml": manifest.format("k")}
                if side == "base":
                    files.update({"Cargo.toml": manifest.format("fx"), "crates/k/src/lib.rs": "\n",
                                  "src/lib.rs": '#[cfg(test)]\n#[path = "../crates/k/src/t.rs"]\nmod t;\n'})
                else:
                    files.update({"Cargo.toml": manifest.format("fx") + '[workspace]\nmembers = ["crates/k"]\n',
                                  "src/lib.rs": "\n", "crates/k/src/lib.rs": f"#[cfg({gate})]\nmod t;\n"})
                for rel, text in files.items():
                    (root / rel).parent.mkdir(parents=True, exist_ok=True)
                    (root / rel).write_text(text)
                roots[side] = root
            base, _, base_libs = rts.platform_tests(roots["base"])
            for side, moved in (("head", 1), ("repeat", 1), ("plain", 0)):
                head, _, head_libs = rts.platform_tests(roots[side])
                losses = rts._source_losses(roots["base"], roots[side], base, head, base_libs, head_libs)
                self.assertEqual(len(losses["relocated"]["linux"]), moved, (side, losses))
                self.assertEqual(losses["removed"]["linux"], [] if moved else ["t::one"], side)


if __name__ == "__main__":
    unittest.main()
