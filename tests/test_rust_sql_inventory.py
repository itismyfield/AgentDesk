from dataclasses import replace
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import rust_sql_inventory as sql
from audit_maintainability import rust_accessor_scan as scan


class RustSqlInventory(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.src = self.root / "src"
        self.src.mkdir()

    def run_cli(self, code, status=0, *args):
        (self.src / "lib.rs").write_text(code)
        proc = subprocess.run([sys.executable, sql.__file__, "--repo-root", self.root, *args],
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, status, proc.stderr)
        return proc

    def test_production_test_prefix_and_repeated_module_visits(self):
        (self.src / "test_phase.rs").write_text(
            'fn first() { sqlx::query("SELECT 1"); }\nfn second() { sqlx::query("SELECT 2"); }')
        (self.src / "ordinary.rs").write_text('fn ignored() { sqlx::query("SELECT 0"); }')
        code = '''mod test_phase;
            #[path="test_phase.rs"] mod other;
            #[cfg(test)] mod ordinary;
            #[test] fn ignored() { sqlx::query("SELECT 0"); }
            #[cfg(test)] mod inline { fn ignore() { sqlx::query("SELECT 0"); } }'''
        out = self.root / "out.json"
        self.run_cli(code, 0, "--json-out", out)
        result = json.loads(out.read_text())
        self.assertEqual(result["counts"], dict(candidates=2, literal=2, composed=0, nonliteral=0, unsupported_kind=0, error=0))
        self.assertEqual([r["function"] for r in result["rows"]], ["first", "second"])
        self.assertTrue(all(r["path"] == "src/test_phase.rs" for r in result["rows"]))

    def test_imports_offsets_and_decoding(self):
        (self.src / "child.rs").write_text('use super::q as run; fn child() { run("SELECT 2"); }')
        code = r'''use sqlx::{self as db, query as q, query_scalar_with as sw};
            mod child;
            fn active() {
                let _ = r#"sqlx::query("SELECT 0")"#;
                q("SELECT 1"); q("SELECT 1");
                db::query_as::<_, (i32, Vec<i32>)>(r##"SELECT "a"";b""##,);
                sw::<_,i32,_>("SEL\x45CT \u{31} \
                     AS \"col\", '\\'", args);
                ::sqlx::query_with("VALUES (1)", bind(a,b));
                db::query_as_with("TABLE users", args);
                #[cfg(test)] q("SELECT 0"); #[cfg(not(test))] db::raw_sql("SELECT 5");
                { use foreign::query as q; q("SELECT 0"); }
                client.query("SELECT 0"); foreign::query("SELECT 0"); stringify!(q("SELECT 0"));
                { use foreign as sqlx; sqlx::query("SELECT 0"); return ::sqlx::query("SELECT 6"); }
            }
            mod nested { use super::q; fn same_name() { q("SELECT 7"); } }'''
        rows = json.loads(self.run_cli(code).stdout)["rows"]
        self.assertEqual([r["sql"] for r in rows], ["SELECT 2", "SELECT 1", "SELECT 1", 'SELECT "a"";b"',
                         "SELECT 1 AS \"col\", '\\'", "VALUES (1)", "TABLE users", "SELECT 5", "SELECT 6", "SELECT 7"])
        self.assertEqual([r["offset"] for r in rows[1:3]], [code.index('q("SELECT 1'), code.rindex('q("SELECT 1')])
        self.assertEqual(rows[4]["call"], "sqlx::query_scalar_with")

    def test_unresolved_runtime_sql_stays_nonliteral(self):
        code = '''fn list(sql: &str) { sqlx::query(sql); }
            fn main() { list(&std::env::var("SQL").unwrap()); }
            fn others() {
                let mut text = String::from("SELECT 1"); text.push_str(tail()); sqlx::query(&text);
                let mut text = String::from("SELECT 1"); text.insert_str(0, head()); sqlx::query(&text);
                let mut text = String::from("SELECT 1"); extend(&mut text); sqlx::query(&text);
                let mut text = String::from("SELECT 1"); write!(text, "{}", tail()); sqlx::query(&text);
                let mut text = "SELECT 1"; if late() { text = tail(); } sqlx::query(text);
                sqlx::query(helper::<A,B>("SELECT 1", b)); sqlx::query(format!("SELECT {}", std::process::id()));
            }'''
        result = json.loads(self.run_cli(code).stdout)
        self.assertEqual(result["counts"]["nonliteral"], 8)
        self.assertTrue(all("sqls" not in row and row["reason"] for row in result["rows"]))

    def test_a_reassigned_variable_lists_every_text_that_reaches_its_call(self):
        code = '''fn read(flag: bool) {
                let mut sql = "SELECT id FROM agents";
                if flag { sql = "SELECT missing_column FROM agents"; }
                sqlx::query(sql);
            }
            fn replaced() { let mut sql = "SELECT 1"; sql = "SELECT 2"; sqlx::query(sql); sql = "SELECT 3"; }
            fn looped() { let mut sql = "SELECT 4"; loop { sqlx::query(sql); sql = "SELECT 5"; } }
            fn passed(mut sql: &str) { if late() { sql = "SELECT 6"; } sqlx::query(sql); sqlx::query::<_>(&sql); }
            fn caller() { passed("SELECT 7"); }'''
        rows = json.loads(self.run_cli(code).stdout)["rows"]
        self.assertEqual([row.get("sqls") for row in rows], [
            ["SELECT id FROM agents", "SELECT missing_column FROM agents"], ["SELECT 2"],
            ["SELECT 4", "SELECT 5"], ["SELECT 6", "SELECT 7"], ["SELECT 6", "SELECT 7"],
        ])

    def test_a_utility_branch_leaves_the_other_branch_to_prepare(self):
        code = '''fn read(flag: bool) {
                let sql = if flag { "SELECT missing_column FROM agents" } else { "SET TIME ZONE 'UTC'" };
                sqlx::query(sql);
            }'''
        row, = json.loads(self.run_cli(code).stdout)["rows"]
        self.assertEqual((row["kind"], row["line"], row.get("sqls")),
                         ("composed", 3, ["SELECT missing_column FROM agents"]))

    def test_composed_sql_lists_every_production_shape(self):
        code = '''const TABLE: &str = "agents";
            macro_rules! page { ($columns:literal) => { concat!("SELECT ", $columns, " FROM agents") }; }
            fn read(lock: &'static str) { sqlx::query(AssertSqlSafe(format!("SELECT id FROM {TABLE}{lock}"))); }
            fn callers() { read(""); read(" FOR UPDATE"); sqlx::query(page!("id, missing_column")); }
            fn sweep() {
                for (table, column) in [("a", "x"), ("b", "y")] { sqlx::query(&format!("SELECT {column} FROM {table}")); }
            }
            fn built(flag: bool) {
                let mut query = QueryBuilder::<Postgres>::new("SELECT id");
                if flag { query.push(", extra"); }
                query.push(" FROM agents WHERE id = ").push_bind(1);
                if flag { query.push(" FOR UPDATE"); }
                query.build();
            }'''
        rows = json.loads(self.run_cli(code).stdout)["rows"]
        self.assertEqual([row.get("sqls") for row in rows], [
            ["SELECT id FROM agents", "SELECT id FROM agents FOR UPDATE"],
            ["SELECT id, missing_column FROM agents"],
            ["SELECT x FROM a", "SELECT y FROM b"],
            ["SELECT id FROM agents WHERE id = $1", "SELECT id, extra FROM agents WHERE id = $1 FOR UPDATE"],
        ])

    def test_every_builder_in_a_function_is_listed_with_its_own_sql(self):
        code = '''fn read() {
                let mut a = QueryBuilder::<Postgres>::new("SELECT 1"); a.build();
                let mut b = QueryBuilder::<Postgres>::new("SELECT missing_column FROM agents"); b.build();
            }
            fn interleaved(flag: bool) {
                let mut a = QueryBuilder::<Postgres>::new("SELECT id FROM agents WHERE id = ");
                let mut b = QueryBuilder::<Postgres>::new("SELECT id FROM turns WHERE id = ");
                b.push_bind(2); a.push_bind(1); if flag { b.push(" FOR UPDATE"); }
                b.build(); a.push(" LIMIT 1"); a.build();
            }
            fn rebound() {
                let mut query = QueryBuilder::<Postgres>::new("SELECT 3"); query.build();
                let mut query = QueryBuilder::<Postgres>::new("SELECT 4"); query.push(", 5"); query.build();
            }'''
        rows = json.loads(self.run_cli(code).stdout)["rows"]
        self.assertEqual([row.get("sqls") for row in rows], [
            ["SELECT 1"], ["SELECT missing_column FROM agents"],
            ["SELECT id FROM agents WHERE id = $1 LIMIT 1"],
            ["SELECT id FROM turns WHERE id = $1", "SELECT id FROM turns WHERE id = $1 FOR UPDATE"],
            ["SELECT 3"], ["SELECT 4, 5"],
        ])

    def test_a_caller_behind_a_glob_import_adds_its_sql(self):
        code = '''mod retention {
                fn purge(table: &str) { sqlx::query(&format!("DELETE FROM {table}")); }
                fn own() { purge("turns"); }
                mod caps { use super::*; fn run() { purge("audit_logs"); } }
                mod other { use super::*; fn purge(table: &str) {} fn run() { purge("unrelated"); } }
            }'''
        rows = json.loads(self.run_cli(code).stdout)["rows"]
        self.assertEqual([row.get("sqls") for row in rows], [["DELETE FROM audit_logs", "DELETE FROM turns"]])

    def test_postgres_statement_boundaries(self):
        code = r'''fn f() {
            sqlx::query(r#"/* ; /* ; */ */ WITH a AS (SELECT $1) SELECT ';'';', E'\' ;', ";", $$;$$, $t$;$$$t$; -- ;"#);
            sqlx::raw_sql("SELECT 1; /*;*/ DELETE FROM t");
            sqlx::query("SET LOCAL x = 1");
            sqlx::query("SELECT name$tag$; SELECT name$tag$");
        }'''
        result = json.loads(self.run_cli(code).stdout)
        self.assertEqual(result["counts"], dict(candidates=4, literal=1, composed=0, nonliteral=0, unsupported_kind=3, error=0))
        for row in result["rows"][1:]:
            self.assertTrue(row["line"] and row["reason"] and "sql" not in row)

    def test_failed_extraction_never_counts_as_nonliteral(self):
        code = r'''fn f() {
            sqlx::query(); sqlx::query("SELECT \q"); sqlx::query("SELECT \u{D800}");
            sqlx::query(()); sqlx::query("SELECT 1""extra"); sqlx::query::<T("SELECT 1");
            sqlx::query("SELECT '"); sqlx::query("SELECT $tag$"); sqlx::query("SELECT /*");
            sqlx::query("-- comment"); sqlx::query("SELECT \0"); sqlx::query_with("SELECT 1",);
        }'''
        result = json.loads(self.run_cli(code, 1).stdout)
        self.assertEqual(result["counts"], dict(candidates=12, literal=0, composed=0, nonliteral=0, unsupported_kind=0, error=12))
        self.assertTrue(all(r["reason"] and r["offset"] for r in result["rows"]))

    def test_extraction_failure_and_all_walker_diagnostics_are_fatal(self):
        for code in ("mod missing;", 'fn broken() { sqlx::query("SELECT 1" }'):
            self.assertTrue(self.run_cli(code, 1).stderr)
        (self.src / "lib.rs").write_text('fn ok() { sqlx::query("SELECT 1"); }')
        for label in ("error", "failures", "errors", "read_failures", "unreadable"):
            with self.subTest(label=label):
                walked = scan.production_walk(self.root)
                if label in ("error", "failures"):
                    walked = replace(walked, **{label: ValueError(label) if label == "error" else ((label,),)})
                else:
                    getattr(walked.inventory, label).append(label)
                with patch.object(scan, "production_walk", return_value=walked), self.assertRaisesRegex(ValueError, label):
                    sql.collect_sql(self.root)
