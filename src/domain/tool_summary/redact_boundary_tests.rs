//! Known token prefixes are masked only at a
//! token boundary, so ordinary words containing `sk-`/`eyJ`/`AKIA`/`ghp_` stay intact.

use super::redact_token_prefixes;

#[test]
fn known_token_prefixes_respect_word_boundary() {
    for word in [
        "task-notification",
        "agentdesk-release",
        "risk-score",
        "disk-usage",
        "heyJude",
        "MAKIAvelli",
        "xghp_x",
    ] {
        assert_eq!(redact_token_prefixes(word), word, "must not mask {word}");
    }

    let tokens = [
        concat!("sk-", "ant-api03-abcDEF123"),
        concat!("ghp_", "abcdef0123456789"),
        concat!("xoxb-", "1234-5678-abcd"),
        "eyJhbGciOi.eyJzdWIi.c2lnbmF0dXJl",
        concat!("AKIA", "IOSFODNN7EXAMPLE"),
    ];
    for token in tokens {
        for (prefix, suffix) in [
            ("", ""),
            ("run ", " now"),
            ("'", "'"),
            ("\"", "\""),
            ("token=", ""),
            ("auth:", ""),
        ] {
            let input = format!("{prefix}{token}{suffix}");
            let masked = redact_token_prefixes(&input);
            assert_eq!(masked, format!("{prefix}***{suffix}"), "must mask {input}");
        }
    }
}

#[test]
fn rejected_shell_keeps_safe_exec_description() {
    for cmd in ["python3 - <<'PY'\nprivate\nPY", r"unknown private\argument"] {
        let source = format!(
            "// 결과 확인\nawait tools.exec_command({});",
            serde_json::json!({"cmd":cmd})
        );
        assert_eq!(
            super::safe_tool_summary("exec", &source, None).as_deref(),
            Some("Bash · 결과 확인")
        );
    }
}

#[test]
fn rejected_shell_shows_only_known_executable() {
    for (cmd, expected) in [
        (
            "python3 - <<'PY'\nprint(\"hello world\")\nPY",
            Some("python3"),
        ),
        ("cargo test \\\n  --lib foo", Some("cargo")),
        (
            r"cd dir && MODE=test git diff private\argument",
            Some("git"),
        ),
        (r"unknown git private\argument", None),
        (r"git\suffix private", None),
        (r"TOKEN=FixtureValue cargo check private\argument", None),
        (
            "# 목록 확인\npython3 - <<PY\nprivate\nPY",
            Some("목록 확인"),
        ),
        ("cargo test\nprivate <<EOF", Some("cargo")),
        (r"gh auth login private\argument", None),
    ] {
        let input = serde_json::json!({"command":cmd}).to_string();
        assert_eq!(
            super::safe_tool_summary("run_command", &input, None).as_deref(),
            expected
        );
        let source = format!(
            "await tools.exec_command({});",
            serde_json::json!({"cmd":cmd})
        );
        for prefix in ["", "// TOKEN=FixtureValue\n"] {
            assert_eq!(
                super::safe_tool_summary("exec", &format!("{prefix}{source}"), None),
                Some(expected.map_or_else(|| "Bash".to_owned(), |name| format!("Bash · {name}")))
            );
        }
    }
}

#[test]
fn rejected_shell_does_not_label_assignment_subcommands() {
    for cmd in [r"A=$(sudo git x) cargo \y", r"A=`sudo git x` cargo \y"] {
        let input = serde_json::json!({"command":cmd}).to_string();
        assert_eq!(super::safe_tool_summary("run_command", &input, None), None);
    }
}
