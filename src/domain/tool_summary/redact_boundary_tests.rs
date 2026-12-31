use super::redact_token_prefixes;

#[test]
fn prose_keeps_usage_and_field_names_but_masks_assigned_values_and_query_keys() {
    let public = "토큰은 3만 개를 썼고\n암호는 저장하지 않습니다\n- key: channel_id 를 씁니다\nauth: 실패한 이유";
    let shown = super::mask_prose(&format!(
        "{public}\n토큰=vQ8tmzR\n암호: sP5kdgB\nhttps://example.org/?key=Uq72Kp9"
    ));
    assert!(shown.starts_with(public));
    for private in ["vQ8tmzR", "sP5kdgB", "Uq72Kp9"] {
        assert!(!shown.contains(private));
    }
}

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
            (r"key\n", r"\n"),
            (r"key\t", ""),
            ("\x1b[31m", "\x1b[0m"),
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

#[test]
fn long_prefixed_paths_stay_visible() {
    for path in [
        "~/work/agentdesk/src/services/discord/mod.rs",
        "/opt/work/agentdesk/src/services/discord/mod.rs",
        "…/discord-live-events/tool-summary-accuracy.rs",
    ] {
        for row in [format!("└ Read {path}"), format!("└ Read '{path}' 1")] {
            assert_eq!(super::safe_section(&row), Some(row));
        }
        let input = serde_json::json!({"command":format!("cat {path}")}).to_string();
        let shown = super::safe_tool_summary("Bash", &input, None).unwrap();
        assert_eq!(shown, format!("cat {}", path.replace('~', "\\~")));
        assert_eq!(super::safe_section(&shown), Some(shown));
    }
}

#[test]
fn secrets_with_slashes_stay_masked() {
    let known = |prefix: &str| format!("{prefix}Mn2pQr5tEXAMPLE7");
    for row in [
        "/opt/work/Ab3dEf6hIj9lMn2pQr5tUv8xYz1bCd4f/mod.rs".to_string(),
        "Ab3dEf6hIj9l/Mn2pQr5t/Uv8xYz1bCd4f".into(),
        "--out=/Ab3dEf6hIj9l/Mn2pQr5t/Uv8xYz1bCd4f".into(),
        "/Ab3dEf6hIj9l/Mn2pQr5t/Uv8xYz1bCd4f==".into(),
        format!("/opt/work/{}/src/mod.rs", known("sk-")),
        format!("~/work/{}/src/mod.rs", known("ghp_")),
        format!("…/agentdesk/cache_{}/src", known("ASIA")),
    ] {
        let shown = super::safe_section(&format!("└ Read {row}")).unwrap();
        assert!(
            shown.contains("***") && !shown.contains("Mn2pQr5t"),
            "{shown}"
        );
    }
}

#[test]
fn read_paths_are_masked_before_separators_are_normalized() {
    for (path, expected) in [
        (
            concat!(r"/tmp/line\nsk-", "ant-fixture0001abc"),
            r"…/line/n\*\*\*",
        ),
        (
            concat!(r"/tmp/color\u001b[31msk-", "ant-fixture0001abc"),
            r"…/color/u001b\[31m\*\*\*",
        ),
        (
            concat!(r"/tmp/line\nBearer ", "fixture0001abc"),
            r"…/line/nBearer \*\*\*",
        ),
        (
            r"C:\risk-assessment\task-notification",
            "…/risk-assessment/task-notification",
        ),
    ] {
        let input = serde_json::json!({"file_path":path}).to_string();
        assert_eq!(
            super::safe_tool_summary("Read", &input, None).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn webfetch_urls_are_masked_before_url_normalization() {
    for (url, expected) in [
        (
            concat!(r"https://example.com/line\nsk-", "ant-fixture0001abc"),
            r"example.com/line/n\*\*\*",
        ),
        (
            concat!(
                r"https://example.com/color\u001b[31msk-",
                "ant-fixture0001abc"
            ),
            r"example.com/color/u001b\[31m\*\*\*",
        ),
        (
            concat!("https://example.com/line\nsk-", "ant-fixture0001abc"),
            r"example.com/line\*\*\*",
        ),
    ] {
        let input = serde_json::json!({"url":url}).to_string();
        assert_eq!(
            super::safe_tool_summary("WebFetch", &input, None).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn parent_relative_reads_do_not_reveal_private_or_secret_cwd() {
    for (cwd, expected) in [
        ("/work/secret-docs", "[비공개 파일]"),
        (
            concat!(r"/work/line\nsk-", "ant-fixture0001abc/sub"),
            r"…/n\*\*\*/README.md",
        ),
    ] {
        let input = serde_json::json!({"file_path":"../README.md"}).to_string();
        assert_eq!(
            super::safe_tool_summary("Read", &input, Some(cwd)).as_deref(),
            Some(expected)
        );
    }
}
