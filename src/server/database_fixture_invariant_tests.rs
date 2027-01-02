#[cfg(test)]
mod tests {
    use crate::test_support::{rust_code_mask, strip_rust_comments};

    const PG_FIXTURE_SOURCES: &[(&str, &str)] = &[
        (
            "db::test_postgres_db",
            include_str!("../db/test_postgres_db.rs"),
        ),
        (
            "db::dispatch_test_db_tests",
            include_str!("../db/dispatch_test_db_tests.rs"),
        ),
        (
            "db::dispatched_sessions",
            include_str!("../db/dispatched_sessions.rs"),
        ),
        (
            "db::dispatched_sessions::canonical_identity_pg_tests",
            include_str!("../db/dispatched_sessions/canonical_identity_pg_tests.rs"),
        ),
        (
            "db::postgres::tests",
            include_str!("../db/postgres/tests/mod.rs"),
        ),
        (
            "db::postgres::advisory_lock_tests",
            include_str!("../db/postgres/advisory_lock_tests.rs"),
        ),
        (
            "db::postgres::test_db_reclaim",
            include_str!("../db/postgres/test_db_reclaim.rs"),
        ),
        (
            "db::prompt_manifests::tests",
            include_str!("../db/prompt_manifests/tests.rs"),
        ),
        (
            "server::routes::memory_api",
            include_str!("routes/memory_api.rs"),
        ),
        (
            "services::chat::tests::idle_cleanup_selector_tests",
            include_str!("../services/chat/tests/idle_cleanup_selector_tests.rs"),
        ),
        (
            "services::discord::connect::gateway_handback_integration_tests",
            include_str!("../services/discord/connect/gateway_handback_integration_tests.rs"),
        ),
        (
            "services::discord::connect::gateway_lease_recovery_tests",
            include_str!("../services/discord/connect/gateway_lease_recovery_tests.rs"),
        ),
        (
            "services::observability::turn_lifecycle",
            include_str!("../services/observability/turn_lifecycle.rs"),
        ),
        (
            "services::settings",
            include_str!("../services/settings.rs"),
        ),
    ];

    const PG_SHARED_BASE_SOURCE: (&str, &str) = ("db::postgres", include_str!("../db/postgres.rs"));

    fn shared_base_checked_sources() -> impl Iterator<Item = &'static (&'static str, &'static str)>
    {
        PG_FIXTURE_SOURCES
            .iter()
            .chain(std::iter::once(&PG_SHARED_BASE_SOURCE))
    }

    fn forbidden_address() -> String {
        format!("{}:{}", "127.0.0.1", "5432")
    }

    fn code_text(source: &str) -> String {
        strip_rust_comments(source).unwrap_or_else(|error| panic!("fixture source: {error}"))
    }

    fn code_mask(source: &str) -> String {
        rust_code_mask(source).unwrap_or_else(|error| panic!("fixture source: {error}"))
    }

    const HOST_PORT_KEYS: [&str; 2] = ["PGHOST", "PGPORT"];

    fn names_forbidden_address(source: &str) -> bool {
        code_text(source).contains(&forbidden_address())
    }

    fn host_port_keys_read(source: &str) -> Vec<&'static str> {
        let code = code_text(source);
        HOST_PORT_KEYS
            .into_iter()
            .filter(|key| code.contains(key))
            .collect()
    }

    fn calls_shared_base(source: &str) -> bool {
        code_mask(source).contains("postgres_test_database_url_base()")
    }

    #[test]
    fn fixture_sources_never_hardcode_a_database_server_address() {
        let needle = forbidden_address();
        for (module, source) in shared_base_checked_sources() {
            assert!(
                !names_forbidden_address(source),
                "{module} hardcodes {needle}; fixture addresses must come from the lane (#5510)"
            );
        }
    }

    fn fixture_code_tokens(source: &str) -> Vec<&str> {
        static LEXEMES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let lexemes = LEXEMES.get_or_init(|| {
            regex::Regex::new(
                r#"(?s)//[^\n]*|/\*|(?:br|cr|r)(#*)"|(?:b|c)?"(?:\\.|[^"\\])*"|b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\])'|(?:r#)?[A-Za-z_][A-Za-z_0-9]*|[^\s]"#,
            )
            .expect("fixture source lexer")
        });
        let mut tokens = Vec::new();
        let mut offset = 0;
        while let Some(parts) = lexemes.captures(&source[offset..]) {
            let token = parts.get(0).expect("matched lexeme");
            offset += token.end();
            let token = token.as_str();
            if token == "/*" {
                let mut depth = 1;
                while depth > 0 {
                    let rest = &source[offset..];
                    assert!(!rest.is_empty(), "unterminated source comment");
                    if rest.starts_with("/*") {
                        depth += 1;
                        offset += 2;
                    } else if rest.starts_with("*/") {
                        depth -= 1;
                        offset += 2;
                    } else {
                        offset += rest.chars().next().expect("comment character").len_utf8();
                    }
                }
            } else if let Some(hashes) = parts.get(1) {
                let end = format!("\"{}", hashes.as_str());
                offset += source[offset..]
                    .find(&end)
                    .expect("unterminated raw source string")
                    + end.len();
            } else if !token.starts_with("//")
                && !token.contains('"')
                && !token.starts_with('\'')
                && !token.starts_with("b'")
            {
                tokens.push(token.strip_prefix("r#").unwrap_or(token));
            }
        }
        tokens
    }

    fn has_named_fixture_call(source: &str, name: &str) -> bool {
        if !source.contains(name) {
            return false;
        }
        let tokens = fixture_code_tokens(source);
        tokens
            .windows(2)
            .enumerate()
            .any(|(index, pair)| pair == [name, "("] && (index == 0 || tokens[index - 1] != "fn"))
    }

    #[test]
    fn fixture_constructor_sources_are_registered() {
        let constructors = [
            ["create", "test", "database"].join("_"),
            ["create", "migrated", "test", "database"].join("_"),
        ];
        let expected: std::collections::BTreeSet<_> = PG_FIXTURE_SOURCES
            .iter()
            .map(|(module, _)| module.to_string())
            .collect();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![root.clone()];
        let mut actual = std::collections::BTreeSet::new();
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).expect("read fixture source directory") {
                let entry = entry.expect("fixture source entry");
                let kind = entry.file_type().expect("fixture source type");
                let path = entry.path();
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).expect("read fixture source");
                    let relative = path.strip_prefix(&root).expect("source below root");
                    let mut module = relative.with_extension("");
                    if module.file_name().is_some_and(|name| name == "mod") {
                        module.pop();
                    }
                    let module = module
                        .iter()
                        .map(|part| part.to_str().expect("UTF-8 module"))
                        .collect::<Vec<_>>()
                        .join("::");
                    for (label, included) in shared_base_checked_sources() {
                        if *label == module {
                            assert!(
                                *included == source,
                                "{label} include_str source differs from physical file {} (#5756)",
                                relative.display()
                            );
                        }
                    }
                    if constructors
                        .iter()
                        .any(|name| has_named_fixture_call(&source, name))
                    {
                        actual.insert(module);
                    }
                }
            }
        }
        assert_eq!(
            actual, expected,
            "fixture constructor inventory drift (#5510)"
        );
    }

    #[test]
    fn fixture_sources_never_read_process_host_or_port() {
        for (module, source) in shared_base_checked_sources() {
            let read = host_port_keys_read(source);
            assert!(
                read.is_empty(),
                "{module} contains {read:?}; fixture URLs must come only from \
                 db::postgres::postgres_test_database_url_base() (#5229)"
            );
        }
    }

    #[test]
    fn fixture_sources_use_the_shared_base_authority() {
        for (module, source) in shared_base_checked_sources() {
            assert!(
                calls_shared_base(source),
                "{module} no longer calls the shared fixture-base authority (#5229)"
            );
        }
    }
}
