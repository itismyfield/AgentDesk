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
        (self.src / "test_phase_runs.rs").write_text((ROOT / "src/server/test_phase_runs.rs").read_text())
        (self.src / "ordinary.rs").write_text('fn ignored() { sqlx::query("SELECT 0"); }')
        code = '''mod test_phase_runs;
            #[path="test_phase_runs.rs"] mod other;
            #[cfg(test)] mod ordinary;
            #[test] fn ignored() { sqlx::query("SELECT 0"); }
            #[cfg(test)] mod inline { fn ignore() { sqlx::query("SELECT 0"); } }'''
        out = self.root / "out.json"
        self.run_cli(code, 0, "--json-out", out)
        result = json.loads(out.read_text())
        self.assertEqual(result["counts"], dict(candidates=3, literal=3, nonliteral=0, unsupported_kind=0, error=0))
        self.assertEqual([r["function"] for r in result["rows"]],
                         ["upsert_test_phase_run", "list_test_phase_runs", "latest_passing_evidence"])
        self.assertTrue(all(r["path"] == "src/test_phase_runs.rs" for r in result["rows"]))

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

    def test_nonliteral_is_not_a_claim_about_runtime_sql(self):
        code = '''fn skill_usage_analytics() { sqlx::query(sql_all); sqlx::query(sql_window); }
            fn list_resource_locks() { sqlx::query(sql); }
            fn others() {
                sqlx::query_scalar(campaign_page_sql!("document")); sqlx::query_scalar(DIGEST_SQL);
                sqlx::query(helper::<A,B>("SELECT 1", b));
                sqlx::raw_sql(sqlx::AssertSqlSafe("SELECT 1"));
            }'''
        result = json.loads(self.run_cli(code).stdout)
        self.assertEqual(result["counts"]["nonliteral"], 7)
        self.assertEqual([r["argument"] for r in result["rows"]][3:],
                         ["campaign_page_sql!", "DIGEST_SQL", "helper", "sqlx::AssertSqlSafe"])
        self.assertTrue(all("sql" not in row and row["reason"] for row in result["rows"]))

    def test_postgres_statement_boundaries(self):
        code = r'''fn f() {
            sqlx::query(r#"/* ; /* ; */ */ WITH a AS (SELECT $1) SELECT ';'';', E'\' ;', ";", $$;$$, $t$;$$$t$; -- ;"#);
            sqlx::raw_sql("SELECT 1; /*;*/ DELETE FROM t");
            sqlx::query("SET LOCAL x = 1");
            sqlx::query("SELECT name$tag$; SELECT name$tag$");
        }'''
        result = json.loads(self.run_cli(code).stdout)
        self.assertEqual(result["counts"], dict(candidates=4, literal=1, nonliteral=0, unsupported_kind=3, error=0))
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
        self.assertEqual(result["counts"], dict(candidates=12, literal=0, nonliteral=0, unsupported_kind=0, error=12))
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
