use super::discarded_tx_result_scan_tests::{collect_rs_files, is_test_file, production_text};
use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::AssertSqlSafe;
use std::path::Path;

const SQL_CALLS: [&str; 7] = [
    "query",
    "query_as",
    "query_scalar",
    "query_with",
    "query_as_with",
    "query_scalar_with",
    "raw_sql",
];
const UNTYPED_PARAMETER: [&str; 2] = ["42P18", "42725"];
const PREPARABLE: [&str; 7] = [
    "SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "VALUES", "MERGE",
];

#[derive(PartialEq)]
enum Tok {
    Ident(String),
    Punct(char),
    Str(String),
    Other,
}

struct Token {
    tok: Tok,
    line: usize,
}

struct StaticSql {
    site: String,
    sql: String,
}

struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.pos + ahead).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let next = self.peek(0)?;
        self.pos += 1;
        if next == '\n' {
            self.line += 1;
        }
        Some(next)
    }

    fn tokens(mut self) -> Vec<Token> {
        let mut out = Vec::new();
        while let Some(next) = self.peek(0) {
            let line = self.line;
            let tok = match next {
                _ if next.is_whitespace() => {
                    self.bump();
                    continue;
                }
                '/' if self.peek(1) == Some('/') => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.bump();
                    }
                    continue;
                }
                '/' if self.peek(1) == Some('*') => {
                    self.block_comment();
                    continue;
                }
                '"' => {
                    self.bump();
                    Tok::Str(self.cooked_string())
                }
                '\'' => {
                    self.quote();
                    Tok::Other
                }
                _ if next.is_alphabetic() || next == '_' => {
                    let mut ident = String::new();
                    while let Some(c) = self.peek(0).filter(|c| c.is_alphanumeric() || *c == '_') {
                        ident.push(c);
                        self.bump();
                    }
                    match (ident.as_str(), self.peek(0)) {
                        ("r" | "br", Some('"' | '#')) if self.opens_raw_string() => {
                            Tok::Str(self.raw_string())
                        }
                        ("b", Some('"')) => {
                            self.bump();
                            Tok::Str(self.cooked_string())
                        }
                        _ => Tok::Ident(ident),
                    }
                }
                _ if next.is_ascii_digit() => {
                    while self
                        .peek(0)
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    {
                        self.bump();
                    }
                    Tok::Other
                }
                _ => {
                    self.bump();
                    Tok::Punct(next)
                }
            };
            out.push(Token { tok, line });
        }
        out
    }

    fn block_comment(&mut self) {
        let mut depth = 0usize;
        while let Some(c) = self.bump() {
            if c == '/' && self.peek(0) == Some('*') {
                self.bump();
                depth += 1;
            } else if c == '*' && self.peek(0) == Some('/') {
                self.bump();
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
        }
    }

    fn quote(&mut self) {
        self.bump();
        if self.peek(0) == Some('\\') {
            self.bump();
            self.bump();
            while self.bump().is_some_and(|c| c != '\'') {}
        } else if self.peek(1) == Some('\'') {
            self.bump();
            self.bump();
        }
    }

    fn cooked_string(&mut self) -> String {
        let mut out = String::new();
        while let Some(c) = self.bump() {
            match c {
                '"' => break,
                '\\' => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('0') => out.push('\0'),
                    Some('x') => {
                        let hex: String =
                            [self.bump(), self.bump()].into_iter().flatten().collect();
                        out.extend(u8::from_str_radix(&hex, 16).ok().map(char::from));
                    }
                    Some('u') => {
                        let mut hex = String::new();
                        while let Some(c) = self.bump().filter(|c| *c != '}') {
                            hex.extend(Some(c).filter(char::is_ascii_hexdigit));
                        }
                        out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    Some('\n') => {
                        while self.peek(0).is_some_and(char::is_whitespace) {
                            self.bump();
                        }
                    }
                    Some(other) => out.push(other),
                    None => break,
                },
                other => out.push(other),
            }
        }
        out
    }

    fn opens_raw_string(&self) -> bool {
        let hashes = self.chars[self.pos..]
            .iter()
            .take_while(|c| **c == '#')
            .count();
        self.peek(hashes) == Some('"')
    }

    fn raw_string(&mut self) -> String {
        let mut hashes = 0usize;
        while self.peek(0) == Some('#') {
            self.bump();
            hashes += 1;
        }
        self.bump();
        let mut out = String::new();
        while let Some(c) = self.bump() {
            if c == '"' && (0..hashes).all(|offset| self.peek(offset) == Some('#')) {
                for _ in 0..hashes {
                    self.bump();
                }
                break;
            }
            out.push(c);
        }
        out
    }
}

fn is_punct(tokens: &[Token], index: usize, punct: char) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| token.tok == Tok::Punct(punct))
}

fn extract_static_sql(text: &str, file: &str, out: &mut Vec<StaticSql>) -> usize {
    let tokens = Lexer {
        chars: text.chars().collect(),
        pos: 0,
        line: 1,
    }
    .tokens();
    let mut dynamic = 0;
    for index in 0..tokens.len() {
        let is_call = matches!(&tokens[index].tok, Tok::Ident(name) if name == "sqlx")
            && is_punct(&tokens, index + 1, ':')
            && is_punct(&tokens, index + 2, ':')
            && matches!(
                tokens.get(index + 3).map(|token| &token.tok),
                Some(Tok::Ident(name)) if SQL_CALLS.contains(&name.as_str())
            );
        if !is_call {
            continue;
        }
        let mut cursor = index + 4;
        if is_punct(&tokens, cursor, ':') && is_punct(&tokens, cursor + 2, '<') {
            let mut depth = 0usize;
            cursor += 2;
            while let Some(token) = tokens.get(cursor) {
                cursor += 1;
                match token.tok {
                    Tok::Punct('<') => depth += 1,
                    Tok::Punct('>') if depth == 1 => break,
                    Tok::Punct('>') => depth -= 1,
                    _ => {}
                }
            }
        }
        if !is_punct(&tokens, cursor, '(') {
            continue;
        }
        match tokens.get(cursor + 1) {
            Some(Token {
                tok: Tok::Str(sql),
                line,
            }) if is_punct(&tokens, cursor + 2, ',') || is_punct(&tokens, cursor + 2, ')') => out
                .push(StaticSql {
                    site: format!("{file}:{line}"),
                    sql: sql.clone(),
                }),
            _ => dynamic += 1,
        }
    }
    dynamic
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
    PREPARABLE.contains(&keyword.as_str()) && !body.trim_end_matches(';').contains(';')
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_sql_prepares_against_migrated_schema_pg() {
    let repo = Path::new(crate::runtime_layout::REPO_ROOT);
    let mut files = Vec::new();
    collect_rs_files(&repo.join("src"), &mut files);
    files.sort();
    let mut statements = Vec::new();
    let mut dynamic = 0;
    for path in files.iter().filter(|path| !is_test_file(path)) {
        let text = production_text(&std::fs::read_to_string(path).expect("read Rust source"));
        let rel = path.strip_prefix(repo).expect("repo-relative path");
        dynamic += extract_static_sql(&text, &rel.to_string_lossy(), &mut statements);
    }
    let test_db = TestPostgresDb::create().await;
    let pool = test_db.connect_and_migrate().await;
    let mut conn = pool.acquire().await.expect("acquire probe connection");
    let (mut prepared, mut skipped, mut untyped) = (0usize, 0usize, 0usize);
    let mut failures = Vec::new();
    for statement in &statements {
        if !preparable(&statement.sql) {
            skipped += 1;
            continue;
        }
        let probe = format!("PREPARE adk_rust_sql_probe AS {}", statement.sql);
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
            Err(error)
                if error
                    .as_database_error()
                    .and_then(|db| db.code())
                    .is_some_and(|code| UNTYPED_PARAMETER.contains(&code.as_ref())) =>
            {
                untyped += 1
            }
            Err(error) => failures.push(format!("{}: {error}", statement.site)),
        }
    }
    drop(conn);
    pool.close().await;
    test_db.drop().await;

    println!(
        "rust sql probe: prepared={prepared} skipped_kind={skipped} untyped={untyped} dynamic={dynamic} failed={}",
        failures.len()
    );
    assert!(
        prepared >= 1845,
        "prepared only {prepared} Rust SQL statements"
    );
    assert!(
        failures.is_empty(),
        "Rust SQL that does not PREPARE on the migrated schema:\n{}",
        failures.join("\n")
    );
}
