"""The unbounded-wait check of `scripts/ci/rust_test_sources.py check`: test-only `.join()`/`.recv()` fail,
the allowlist only shrinks against its base, and the real tree passes against its current allowlist."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
spec = importlib.util.spec_from_file_location("rust_test_sources", ROOT / "scripts/ci/rust_test_sources.py")
rts = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rts)

LIB = """\
#[cfg(test)]
mod joins_tests;
#[cfg(all(test, unix))]
mod recv_tests;
mod prod;

pub fn production(handle: std::thread::JoinHandle<()>) {
    handle.join().unwrap();
}

#[cfg(test)]
mod tests {
    #[test]
    fn capped() {
        let (tx, rx) = std::sync::mpsc::channel::<u8>();
        drop(tx);
        let _ = crate::test_support::wait::recv_within(&rx, std::time::Duration::from_secs(1));
        let _ = tokio::time::timeout(d, async { rx2.recv().await });
    }
    #[test]
    fn bare_recv() {
        let (_tx, rx) = std::sync::mpsc::channel::<u8>();
        rx.recv().unwrap(); // "a comment with .join()"
    }
}

pub struct Probe {
    #[cfg(test)]
    pub seen: u8,
    pub real: u8,
}

pub fn gather(handle: std::thread::JoinHandle<()>) {
    handle.join().unwrap();
}
"""
JOINS = "#[test]\nfn joins() {\n    std::thread::spawn(|| 1).join().unwrap();\n}\n"
RECVS = "#[test]\nfn recvs() {\n    let (_tx, rx) = std::sync::mpsc::channel::<u8>();\n    let _ = rx.recv();\n}\n"
PROD = "pub fn gather(handle: std::thread::JoinHandle<()>) {\n    handle.join().unwrap();\n}\n"
INTEGRATION = "#[test]\nfn integration() {\n    std::thread::spawn(|| 1).join().expect(\"ok\");\n}\n"
ALLOW_ALL = "src/joins_tests.rs\nsrc/lib.rs\nsrc/recv_tests.rs\ntests/smoke.rs\n"

# (production-module source, lines the check must report; () means the file must pass)
REGION_CASES = {
    "parameter gate ends at its comma": (
        "pub fn observe(#[cfg(test)] probe: Option<u8>, rx: std::sync::mpsc::Receiver<u8>) {\n"
        "    rx.recv().unwrap();\n}\n", ()),
    "parameter gate ends at its paren": (
        "pub fn observe(rx: std::sync::mpsc::Receiver<u8>, #[cfg(test)] probe: Option<u8>) {\n"
        "    rx.recv().unwrap();\n}\n", ()),
    "test-only fn with generic commas": (
        "#[cfg(test)]\nfn only<A, B>(h: std::thread::JoinHandle<Result<(), A>>) where A: Send, B: Send {\n"
        "    h.join().unwrap();\n}\n", (3,)),
    "direct #[test] in a production module": (
        "pub fn real(h: std::thread::JoinHandle<()>) { h.join().unwrap(); }\n"
        "#[test]\nfn t() { let (_tx, rx) = std::sync::mpsc::channel::<u8>(); rx.recv().unwrap(); }\n"
        "#[tokio::test]\nasync fn a() { let (_tx, mut rx) = tokio::sync::mpsc::channel::<u8>(1); rx.recv().await; }\n",
        (3, 5)),
    "inner cfg block": ("mod tests {\n    #![cfg(test)]\n    fn t(h: std::thread::JoinHandle<()>) { h.join().unwrap(); }\n}\n", (3,)),
    "test-only statement": (
        "pub fn real(rx: std::sync::mpsc::Receiver<u8>) {\n    #[cfg(test)]\n    let seen = rx.recv().unwrap();\n"
        "    let _ = rx.recv_timeout(std::time::Duration::from_secs(1));\n}\n", (3,)),
    "comment inside the call": ("#[cfg(test)]\nfn t(rx: std::sync::mpsc::Receiver<u8>) { rx.recv(/* first */).unwrap(); }\n", (2,)),
    "only comments and strings mention the call": (
        "#[cfg(test)]\nfn t() -> &'static str {\n    // rx.recv()\n    \"h.join()\"\n}\n", ()),
    "test-only let whose closure block comes before the wait": (
        "pub fn production() {\n    #[cfg(test)]\n    let answer = std::thread::spawn(|| { 7 })\n"
        "        .join()\n        .unwrap();\n    let _ = answer;\n}\n", (4,)),
    "unicode char literal before the wait": (
        "pub fn production(h: std::thread::JoinHandle<()>) {\n    #[cfg(test)]\n    let pair = ('\\u{28}', h.join());\n}\n", (3,)),
    "comment between the name and its parens": (
        "#[cfg(test)]\nfn t(rx: std::sync::mpsc::Receiver<u8>) {\n    rx.recv/* comment */();\n}\n", (3,)),
    "a gate followed by another attribute": (
        "#[cfg(test)]\n#[derive(Default)]\npub struct Probe {\n    pub seen: u8,\n}\n"
        "pub fn production(rx: std::sync::mpsc::Receiver<u8>) {\n    rx.recv().unwrap();\n}\n", ()),
    "a bare test-only block gates only itself": (
        "pub fn production(h: std::thread::JoinHandle<()>) {\n    #[cfg(test)]\n    { let _only_test = 1; }\n    h.join();\n}\n", ()),
    "a bare test-only block with a wait": (
        "pub fn production(h: std::thread::JoinHandle<()>) {\n    #[cfg(test)]\n    { h.join(); }\n}\n", (3,)),
    "tokens inside stringify! are not code": (
        "pub fn production() -> &'static str {\n    stringify!(\n        #[test]\n        fn imagined() { h.join(); }\n    )\n}\n"
        "macro_rules! waits { ($h:expr) => { #[cfg(test)] fn t() { $h.join(); } }; }\n", (7,)),
    "test-support gate is test-only": (
        "#[cfg(all(any(test, feature = \"test-support\"), unix))]\nfn t(h: std::thread::JoinHandle<()>) { h.join().unwrap(); }\n", (2,)),
    "negated test-support gate is production": (
        "#[cfg(not(any(test, feature = \"test-support\")))]\nfn t(h: std::thread::JoinHandle<()>) { h.join().unwrap(); }\n", ()),
}


def wait_problems(repo: Path) -> list[str]:
    return rts.test_wait_findings(repo, rts.lib_inventory(repo))


def git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, check=True).stdout


class UnboundedWaitCheckTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        (self.repo / "src").mkdir()
        (self.repo / "scripts/ci").mkdir(parents=True)
        (self.repo / "tests/fixtures").mkdir(parents=True)
        (self.repo / "Cargo.toml").write_text("[package]\nname = \"fixture\"\n", encoding="utf-8")
        (self.repo / "src/lib.rs").write_text(LIB, encoding="utf-8")
        (self.repo / "src/joins_tests.rs").write_text(JOINS, encoding="utf-8")
        (self.repo / "src/recv_tests.rs").write_text(RECVS, encoding="utf-8")
        (self.repo / "src/prod.rs").write_text(PROD, encoding="utf-8")
        (self.repo / "tests/smoke.rs").write_text(INTEGRATION, encoding="utf-8")
        (self.repo / "tests/fixtures/sample.rs").write_text(INTEGRATION, encoding="utf-8")
        self.allowlist = self.repo / rts.WAIT_ALLOWLIST

    def tearDown(self):
        self.tmp.cleanup()

    def test_walk_resolves_prod_once_per_visit(self):
        src = self.repo.resolve() / "src"
        lib, prod = src / "lib.rs", src / "prod.rs"
        test_files = {src / "joins_tests.rs", src / "recv_tests.rs"}
        test_ids = {"joins_tests::joins", "recv_tests::recvs", "tests::capped", "tests::bare_recv"}
        for production in (False, True):
            with self.subTest(production=production):
                with patch.object(Path, "resolve", autospec=True, side_effect=Path.resolve) as resolve:
                    inv = rts.walk(lib, self.repo, production=production)
                self.assertEqual(sum(call.args[0] == prod for call in resolve.call_args_list), 1)
                self.assertEqual(inv.reached, {lib, prod} if production else {lib, prod} | test_files)
                self.assertEqual(inv.modules[prod], {("prod",)})
                self.assertEqual(inv.module_dirs[prod], {src / "prod"})
                self.assertEqual(inv.file_cfgs[prod], {()})
                self.assertEqual(inv.file_cfg_texts[prod], {()})
                self.assertEqual(set(inv.tests), set() if production else test_ids)
                if production:
                    self.assertIn((prod, ("prod",), ()), inv.sources)
                    self.assertEqual(inv.source_texts[prod], PROD)
                    self.assertTrue(inv.source_tokens[prod])

    def test_only_test_code_waits_are_found_and_the_allowlist_passes_them(self):
        found = wait_problems(self.repo)
        sites = sorted(line.split(" ")[2] for line in found)
        self.assertEqual(sites, ["src/joins_tests.rs:3", "src/lib.rs:23", "src/recv_tests.rs:4", "tests/smoke.rs:3"])
        self.assertTrue(all("without a cap" in line for line in found), found)
        self.allowlist.write_text("# rows leave only\n" + ALLOW_ALL, encoding="utf-8")
        self.assertEqual(wait_problems(self.repo), [])

    def test_test_only_regions_follow_cfg_test_and_test_attributes(self):
        for name, (source, lines) in REGION_CASES.items():
            with self.subTest(name):
                (self.repo / "src/prod.rs").write_text(source, encoding="utf-8")
                found = [line for line in wait_problems(self.repo) if "src/prod.rs" in line]
                self.assertEqual([int(line.split(" ")[2].rsplit(":", 1)[1]) for line in found], list(lines), found)

    def test_a_module_mounted_under_the_test_support_gate_is_test_code(self):
        gate, join = 'any(test, feature = "test-support")', "fn t(h: std::thread::JoinHandle<()>) { h.join().unwrap(); }"
        (self.repo / "src/support.rs").write_text(join, encoding="utf-8")
        raw = 'any(test, feature = r#"test-support"#)'  # not the feature spelling the gate rule reads
        for cfg, test_only in ((gate, True), (f"all({gate}, unix)", True), (f"not({gate})", False), (raw, False),
                               ('all(unix /*, feature = "test-support" */)', False)):
            for lib, rel in ((f"#[cfg({cfg})]\nmod support;\n", "src/support.rs:1"),
                             (f"#[cfg({cfg})]\nmod inline {{ {join} }}\n", "src/lib.rs:2")):
                (self.repo / "src/lib.rs").write_text(lib, encoding="utf-8")
                found = [line.split(" ")[2] for line in wait_problems(self.repo) if "support.rs" in line or "lib.rs" in line]
                prod = rts.walk(self.repo / "src/lib.rs", self.repo, production=True)
                joins = [t for tokens in prod.source_tokens.values() if tokens for t in tokens if t.value == "join"]
                self.assertEqual((found, len(joins)), (([rel], 0) if test_only else ([], 1)), (cfg, rel))

    def test_cfg_attr_test_declares_a_test(self):
        source = "#[cfg_attr(test, test)]\nfn t() {\n    let (_tx, rx) = std::sync::mpsc::channel::<u8>();\n    rx.recv();\n}\n"
        self.assertEqual(rts.unbounded_waits(source, rts.rust_tokens(source, extended=True), False), [(4, "channel recv")])

    def test_a_new_bare_join_in_a_test_file_fails(self):
        self.allowlist.write_text(ALLOW_ALL, encoding="utf-8")
        (self.repo / "src/lib.rs").write_text(LIB + "#[cfg(test)]\nmod late_tests;\n", encoding="utf-8")
        (self.repo / "src/late_tests.rs").write_text(JOINS, encoding="utf-8")
        found = wait_problems(self.repo)
        self.assertEqual(len(found), 1, found)
        self.assertIn("unbounded wait: src/late_tests.rs:3 thread join", found[0])

    def test_an_allowlist_row_for_a_clean_file_fails(self):
        self.allowlist.write_text(ALLOW_ALL + "src/prod.rs\n", encoding="utf-8")
        found = wait_problems(self.repo)
        self.assertEqual(len(found), 1, found)
        self.assertIn("src/prod.rs has no unbounded wait left; remove from", found[0])
        self.allowlist.write_text("# fixed in #1234\nsrc/joins_tests.rs\n" + ALLOW_ALL, encoding="utf-8")
        found = wait_problems(self.repo)
        self.assertEqual([line.split(" ", 1)[0] for line in found],
                         [f"{rts.WAIT_ALLOWLIST}:1", f"{rts.WAIT_ALLOWLIST}:3"])

    def test_the_allowlist_only_shrinks_against_its_base(self):
        base = {"src/joins_tests.rs", "src/lib.rs"}
        self.assertEqual(rts.allowlist_growth(["src/lib.rs"], base, {}), [])
        self.assertEqual(rts.allowlist_growth(["src/lib.rs", "src/late_tests.rs"], base, {}),
                         ["unbounded wait allowlist: src/late_tests.rs is new against the base allowlist; "
                          "the allowlist only shrinks, use test_support::wait instead"])
        # A row swapped for a new path keeps the row count and still fails.
        self.assertEqual(len(rts.allowlist_growth(["src/lib.rs", "src/late_tests.rs"], {"src/lib.rs", "src/old.rs"}, {})), 1)
        # Through git: the committed allowlist is the base, a new violation plus its row fails the whole check.
        self.allowlist.write_text(ALLOW_ALL, encoding="utf-8")
        git(self.repo, "init", "-q")
        git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "add", "-A")
        git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "base")
        self.assertEqual(rts.check_findings(self.repo, "HEAD")[1], [])
        (self.repo / "src/lib.rs").write_text(LIB + "#[cfg(test)]\nmod late_tests;\n", encoding="utf-8")
        (self.repo / "src/late_tests.rs").write_text(JOINS, encoding="utf-8")
        self.allowlist.write_text(ALLOW_ALL + "src/late_tests.rs\n", encoding="utf-8")
        found = rts.check_findings(self.repo, "HEAD")[1]
        self.assertEqual(len(found), 1, found)
        self.assertIn("src/late_tests.rs is new against the base allowlist", found[0])
        self.assertTrue(any("unreadable" in line for line in rts.check_findings(self.repo, "no-such-rev")[1]))

    def test_a_base_without_an_allowlist_accepts_only_the_approved_first_list(self):
        # CI checks the PR's synthetic merge: HEAD^1 is the base (no allowlist yet), HEAD^2 the PR head.
        self.allowlist.unlink(missing_ok=True)
        (self.repo / "src/lib.rs").write_text(LIB.replace("mod joins_tests;\n", "mod joins_tests;\n#[cfg(test)]\nmod late_tests;\n"),
                                              encoding="utf-8")
        (self.repo / "src/late_tests.rs").write_text(JOINS, encoding="utf-8")
        git(self.repo, "init", "-q", "-b", "main")
        commit = lambda message: (git(self.repo, "add", "-A"),
                                  git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", message))
        commit("base without an allowlist")
        git(self.repo, "checkout", "-q", "-b", "pr")
        # The PR caps late_tests.rs and lists exactly the files that still wait without a cap.
        (self.repo / "src/late_tests.rs").write_text(JOINS.replace(".join().unwrap()", ".is_finished()"), encoding="utf-8")
        approved = ALLOW_ALL
        self.allowlist.write_text(approved, encoding="utf-8")
        commit("introduce the allowlist")
        git(self.repo, "checkout", "-q", "main")
        git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "merge", "-q", "--no-ff", "--no-edit", "pr")
        digest = rts.allowlist_digest(approved.split())
        self.assertEqual(rts.check_findings(self.repo, "HEAD^1", approved=digest)[1], [])
        self.assertTrue(any("differ from the approved first allowlist" in line
                            for line in rts.check_findings(self.repo, "HEAD^1", approved="0" * 64)[1]))
        # Restoring a bare join the PR had capped, plus its row, is not the approved list either.
        (self.repo / "src/late_tests.rs").write_text(JOINS, encoding="utf-8")
        self.allowlist.write_text(approved + "src/late_tests.rs\n", encoding="utf-8")
        found = rts.check_findings(self.repo, "HEAD^1", approved=digest)[1]
        self.assertEqual(found, ["unbounded wait allowlist: 5 rows differ from the approved first allowlist "
                                 f"(sha256 {rts.allowlist_digest(approved.split() + ['src/late_tests.rs'])[:12]}); "
                                 "it cannot change in the PR that introduces it"])
        # A violation that did not exist on the base cannot buy itself a row in the same PR either.
        (self.repo / "src/late_tests.rs").write_text(JOINS.replace(".join().unwrap()", ".is_finished()"), encoding="utf-8")
        (self.repo / "src/lib.rs").write_text((self.repo / "src/lib.rs").read_text(encoding="utf-8")
                                              + "#[cfg(test)]\nmod added_tests;\n", encoding="utf-8")
        (self.repo / "src/added_tests.rs").write_text(JOINS, encoding="utf-8")
        self.allowlist.write_text(approved + "src/added_tests.rs\n", encoding="utf-8")
        found = rts.check_findings(self.repo, "HEAD^1", approved=digest)[1]
        self.assertEqual(len(found), 1, found)
        self.assertIn("5 rows differ from the approved first allowlist", found[0])
        # The first list must also name exactly the files that wait without a cap now.
        self.allowlist.write_text(approved, encoding="utf-8")
        found = rts.check_findings(self.repo, "HEAD^1", approved=digest)[1]
        self.assertIn("unbounded wait allowlist: src/added_tests.rs waits without a cap but is not listed; "
                      "the first allowlist names exactly the files that wait without one", found)

    def test_rows_in_their_own_files_drop_on_two_branches_without_a_merge_conflict(self):
        entries = self.repo / "scripts/ci/test_wait_allowlist.d"
        entries.mkdir()
        self.allowlist.write_text("src/lib.rs\ntests/smoke.rs\n", encoding="utf-8")
        for rel in ("src/joins_tests.rs", "src/recv_tests.rs"):
            (entries / (rel.replace("/", "__") + ".txt")).write_text(rel + "\n", encoding="utf-8")
        git(self.repo, "init", "-q", "-b", "main")
        commit = lambda message: (git(self.repo, "add", "-A"),
                                  git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", message))
        commit("base with two rows in their own files")
        base = git(self.repo, "rev-parse", "HEAD").strip()
        self.assertEqual(rts.check_findings(self.repo, "HEAD")[1], [])
        for branch, rel, capped in (("a", "src/joins_tests.rs", JOINS.replace(".join().unwrap()", ".is_finished()")),
                                    ("b", "src/recv_tests.rs", RECVS.replace("rx.recv()", "rx.try_recv()"))):
            git(self.repo, "checkout", "-q", "-b", branch, base)
            (self.repo / rel).write_text(capped, encoding="utf-8")
            (entries / (rel.replace("/", "__") + ".txt")).unlink()
            commit(f"cap {rel}")
        merged = subprocess.run(["git", "-C", str(self.repo), "merge-tree", "--write-tree", "a", "b"],
                                capture_output=True, text=True, check=False)
        self.assertEqual(merged.returncode, 0, merged.stdout)
        tree = merged.stdout.split()[0]
        head = git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit-tree", tree, "-p", "a", "-p", "b",
                   "-m", "synthetic merge").strip()
        git(self.repo, "checkout", "-q", "--detach", head)
        self.assertEqual(rts.check_findings(self.repo, base)[1], [])
        # A row the base never had stays new, in its own file as in the list.
        (self.repo / "src/lib.rs").write_text(LIB + "#[cfg(test)]\nmod late_tests;\n", encoding="utf-8")
        (self.repo / "src/late_tests.rs").write_text(JOINS, encoding="utf-8")
        entries.mkdir(exist_ok=True)  # the merge removed both files, so git dropped the empty directory
        (entries / "src__late_tests.rs.txt").write_text("src/late_tests.rs\n", encoding="utf-8")
        found = rts.check_findings(self.repo, base)[1]
        self.assertEqual(len(found), 1, found)
        self.assertIn("src/late_tests.rs is new against the base allowlist", found[0])
        (entries / "fixture-two-paths.txt").write_text("src/lib.rs\ntests/smoke.rs\n", encoding="utf-8")
        problems = rts.wait_allowlist(self.repo)[1]
        self.assertEqual(len(problems), 2, problems)
        self.assertTrue(any("duplicate entry src/lib.rs" in p for p in problems), problems)
        self.assertTrue(any("duplicate entry tests/smoke.rs" in p for p in problems), problems)
        self.allowlist.write_text("", encoding="utf-8")
        allowed, problems = rts.wait_allowlist(self.repo)
        self.assertEqual(problems, [])
        self.assertEqual(allowed["src/lib.rs"], "scripts/ci/test_wait_allowlist.d/fixture-two-paths.txt")
        self.assertEqual(allowed["tests/smoke.rs"], allowed["src/lib.rs"])

    def test_a_symlinked_entry_file_reads_the_same_from_the_checkout_and_from_git(self):
        entries = self.repo / "scripts/ci/test_wait_allowlist.d"
        entries.mkdir()
        self.allowlist.write_text("tests/smoke.rs\n", encoding="utf-8")
        (self.repo / "outside.txt").write_text("src/lib.rs\n", encoding="utf-8")
        (entries / "src__lib.rs.txt").symlink_to("../../../outside.txt")
        git(self.repo, "init", "-q")
        git(self.repo, "add", "-A")
        git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "symlinked row")
        rows, problems = rts.wait_allowlist(self.repo)
        self.assertEqual(set(rows), rts.base_allowlist(self.repo, "HEAD"))
        self.assertEqual(set(rows), {"tests/smoke.rs"})
        self.assertIn("scripts/ci/test_wait_allowlist.d/src__lib.rs.txt must be a regular file", problems)
        # A symlinked entry directory counts for neither reader.
        (entries / "src__lib.rs.txt").unlink()
        entries.rmdir()
        (self.repo / "linked").mkdir()
        (self.repo / "linked/src__lib.rs.txt").write_text("src/lib.rs\n", encoding="utf-8")
        entries.symlink_to("../../linked")
        git(self.repo, "add", "-A")
        git(self.repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "symlinked directory")
        rows, problems = rts.wait_allowlist(self.repo)
        self.assertEqual((set(rows), rts.base_allowlist(self.repo, "HEAD")), ({"tests/smoke.rs"}, {"tests/smoke.rs"}))
        self.assertIn("scripts/ci/test_wait_allowlist.d must be a regular directory", problems)


if __name__ == "__main__":
    unittest.main()
