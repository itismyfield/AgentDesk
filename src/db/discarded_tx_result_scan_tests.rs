//! Production code must not discard a sqlx result inside a transaction: a failed statement
//! aborts it, and COMMIT then rolls back while sqlx still returns `Ok`.

use crate::db::test_postgres_db::TestPostgresDb;
use crate::test_support::{rust_code_mask, strip_rust_comments};
use regex::Regex;
use sqlx::AssertSqlSafe;
use std::path::{Path, PathBuf};

const SQL_CALL: &str =
    r"\bsqlx::(?:query|query_as|query_scalar|query_with|query_as_with|query_scalar_with|raw_sql)\b";
const PREPARABLE: [&str; 7] = [
    "SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "VALUES", "MERGE",
];

#[test]
fn transaction_statements_never_discard_their_result() {
    let root = Path::new(crate::runtime_layout::REPO_ROOT).join("src");
    let mut files = Vec::new();
    collect_rs_files(&root, &mut files);
    let discarded = Regex::new(
        r"let\s+_\s*=\s*sqlx::query\w*(?:::<[^;]*?>)?\([^;]*?\.await\s*;|sqlx::query\w*(?:::<[^;]*?>)?\([^;]*?\.await\s*\.ok\(\)\s*;",
    )
    .expect("statement regex");
    let on_transaction =
        Regex::new(r"\.(?:execute|fetch\w*)\(\s*&mut\s+\*{1,2}\s*(?:tx|txn|transaction)\s*\)")
            .expect("executor regex");
    let mut offenders = Vec::new();
    for path in files.iter().filter(|path| !is_test_file(path)) {
        let text = production_text(&std::fs::read_to_string(path).expect("read Rust source"));
        for statement in discarded.find_iter(&text) {
            if on_transaction.is_match(statement.as_str()) {
                let line = text[..statement.start()].lines().count() + 1;
                let rel = path.strip_prefix(&root).expect("source-relative path");
                offenders.push(format!("src/{}:{line}", rel.to_string_lossy()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "propagate these transaction statement errors with `?` (or wrap a best-effort \
         write in a SAVEPOINT) instead of discarding them: {offenders:#?}"
    );
}

fn collect_rs_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read source dir") {
        let path = entry.expect("source dir entry").path();
        if path.is_dir() {
            collect_rs_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// Whole-file test modules by naming convention; inline `#[cfg(test)]` code is blanked instead.
fn is_test_file(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default();
    stem.ends_with("tests")
        || stem.ends_with("_test")
        || stem.starts_with("test_")
        || path.parent().is_some_and(|parent| {
            parent
                .components()
                .any(|part| part.as_os_str().to_string_lossy().ends_with("tests"))
        })
}

/// Blanks `#[cfg(test)]` items (rustfmt layout: a braced item closes at its own indent) and
/// keeps line numbers.
fn production_text(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut keep = vec![true; lines.len()];
    let mut index = 0;
    while index < lines.len() {
        if lines[index].trim() != "#[cfg(test)]" {
            index += 1;
            continue;
        }
        let column = indent(lines[index]);
        let mut end = index;
        while end + 1 < lines.len() && !lines[end].trim_end().ends_with(['{', ';', ',']) {
            end += 1;
        }
        if lines[end].trim_end().ends_with('{') {
            while end + 1 < lines.len()
                && !(indent(lines[end]) == column && lines[end].trim_start().starts_with('}'))
            {
                end += 1;
            }
        }
        keep[index..=end].fill(false);
        index = end + 1;
    }
    lines
        .iter()
        .zip(keep)
        .map(|(line, keep)| if keep { *line } else { "" })
        .collect::<Vec<_>>()
        .join("\n")
}

struct StaticSql {
    site: String,
    sql: Option<String>,
}

fn static_sql(
    text: &str,
    file: &str,
    call: &Regex,
    out: &mut Vec<StaticSql>,
    dynamic: &mut Vec<String>,
) {
    let code = rust_code_mask(text).unwrap_or_else(|error| panic!("{file}: {error}"));
    let bare = strip_rust_comments(text).unwrap_or_else(|error| panic!("{file}: {error}"));
    for found in call.find_iter(&code) {
        let mut cursor = found.end();
        if code[cursor..].starts_with("::<") {
            let mut depth = 0usize;
            for (offset, byte) in code.bytes().enumerate().skip(cursor + 2) {
                match byte {
                    b'<' => depth += 1,
                    b'>' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    cursor = offset + 1;
                    break;
                }
            }
        }
        let Some(open) = code[cursor..].strip_prefix('(').map(|_| cursor + 1) else {
            continue;
        };
        let start = open + bare[open..].len() - bare[open..].trim_start().len();
        let end = start + code[start..].len() - code[start..].trim_start().len();
        let site = format!("{file}:{}", text[..start].matches('\n').count() + 1);
        if end > start && code[end..].starts_with([',', ')']) {
            let sql = literal_value(bare[start..end].trim_end());
            out.push(StaticSql { site, sql });
        } else {
            dynamic.push(site);
        }
    }
}

fn literal_value(literal: &str) -> Option<String> {
    if let Some(raw) = literal.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        return raw
            .get(hashes + 1..raw.len().checked_sub(hashes + 1)?)
            .map(str::to_string);
    }
    let mut chars = literal
        .strip_prefix('"')?
        .strip_suffix('"')?
        .chars()
        .peekable();
    let mut out = String::new();
    while let Some(next) = chars.next() {
        if next != '\\' {
            out.push(next);
            continue;
        }
        match chars.next()? {
            '\n' => while chars.next_if(|c| c.is_whitespace()).is_some() {},
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            escaped @ ('\\' | '"' | '\'') => out.push(escaped),
            _ => return None,
        }
    }
    Some(out)
}

fn preparable(sql: &str) -> bool {
    let body = sql
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    let keyword = body
        .trim_start_matches('(')
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let unquoted: String = body.split('\'').step_by(2).collect();
    PREPARABLE.contains(&keyword.as_str())
        && !unquoted.trim_end().trim_end_matches(';').contains(';')
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_sql_prepares_against_migrated_schema_pg() {
    let repo = Path::new(crate::runtime_layout::REPO_ROOT);
    let mut files = Vec::new();
    collect_rs_files(&repo.join("src"), &mut files);
    files.sort();
    let call = Regex::new(SQL_CALL).expect("sql call regex");
    let mut statements = Vec::new();
    let mut dynamic = Vec::new();
    for path in files.iter().filter(|path| !is_test_file(path)) {
        let text = production_text(&std::fs::read_to_string(path).expect("read Rust source"));
        let rel = path.strip_prefix(repo).expect("repo-relative path");
        static_sql(
            &text,
            &rel.to_string_lossy(),
            &call,
            &mut statements,
            &mut dynamic,
        );
    }
    let test_db = TestPostgresDb::create().await;
    let pool = test_db.connect_and_migrate().await;
    let mut conn = pool.acquire().await.expect("acquire probe connection");
    let mut prepared = 0usize;
    let (mut skipped, mut failures) = (Vec::new(), Vec::new());
    for statement in &statements {
        let Some(sql) = &statement.sql else {
            failures.push(format!("{}: undecodable string literal", statement.site));
            continue;
        };
        if !preparable(sql) {
            skipped.push(statement.site.as_str());
            continue;
        }
        let probe = format!("PREPARE adk_rust_sql_probe AS {sql}");
        match sqlx::raw_sql(AssertSqlSafe(probe))
            .execute(&mut *conn)
            .await
        {
            Ok(_) => {
                prepared += 1;
                sqlx::raw_sql("DEALLOCATE adk_rust_sql_probe")
                    .execute(&mut *conn)
                    .await
                    .expect("deallocate rust sql probe");
            }
            Err(error) => failures.push(format!("{}: {error}", statement.site)),
        }
    }
    drop(conn);
    pool.close().await;
    test_db.drop().await;

    println!(
        "rust sql probe: prepared={prepared} skipped_kind={} dynamic={} failed={}\nskipped_kind: {skipped:?}\ndynamic: {dynamic:?}",
        skipped.len(),
        dynamic.len(),
        failures.len()
    );
    assert!(
        prepared >= 1853,
        "prepared only {prepared} Rust SQL statements"
    );
    assert!(
        failures.is_empty(),
        "Rust SQL that does not PREPARE on the migrated schema:\n{}",
        failures.join("\n")
    );
}
