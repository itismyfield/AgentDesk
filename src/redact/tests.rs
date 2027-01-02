use super::*;

#[test]
fn every_surface_hides_the_same_secret_values() {
    register_known_secret("plain-live-secret");
    register_secret_or_dsn("postgres://agent:dsn-secret@db.internal/agentdesk");
    let cases = [
        (
            "authorization: plain-secret\nvisible next line",
            "authorization: ***\nvisible next line",
        ),
        (
            "Cookie: session=abc; theme=dark\n\
             set-cookie\t:\taccess=xyz; HttpOnly; Secure\n\
             COOKIE: sessionSecret trailing-data\n\
             visible next line",
            "Cookie: ***\nset-cookie\t:\t***\nCOOKIE: ***\nvisible next line",
        ),
        (
            "Cookie: first=secret\r\n second=secret-two\nX-Trace: visible\n\
             Set-Cookie:\r\n session=empty-first-line\nContent-Type: text/plain",
            "Cookie: ***\nX-Trace: visible\nSet-Cookie:***\nContent-Type: text/plain",
        ),
        (
            "Authorization: Bearer auth-secret\nCookie: cookie-secret",
            "Authorization: Bearer ***\nCookie: ***",
        ),
        (
            "curl -HCookie:session=secret -HSet-Cookie:access=secret-two -HX-Cookie:visible-one -HCookieJar:visible-two",
            "curl -HCookie:*** -HSet-Cookie:*** -HX-Cookie:visible-one -HCookieJar:visible-two",
        ),
        (
            "curl -H 'Cookie: session=secret one' -H\"Set-Cookie: access=secret-two\" https://example.test && echo done; printf 'X-Cookie: visible'",
            "curl -H 'Cookie: ***' -H\"Set-Cookie: ***\" https://example.test && echo done; printf 'X-Cookie: visible'",
        ),
        (
            r#"curl -H 'Cookie: 'session=adjacent-one https://one.test
curl --header="Set-Cookie: "access=adjacent-two https://two.test
curl -H $'Cookie: 'session=adjacent-three https://three.test
curl --cookie 'session='adjacent-four https://four.test"#,
            "curl -H 'Cookie: ***' https://one.test\ncurl --header=\"Set-Cookie: ***\" https://two.test\ncurl -H $'Cookie: ***' https://three.test\ncurl --cookie '***' https://four.test",
        ),
        (
            r#"curl -H $'Cookie: session=secret\'tail=secret-two' -H$'Set-Cookie: access=secret-three' -H $'X-Cookie: visible' https://example.test && echo done"#,
            "curl -H $'Cookie: ***' -H$'Set-Cookie: ***' -H $'X-Cookie: visible' https://example.test && echo done",
        ),
        (
            r#"curl -sHCookie:cluster-secret --header 'Set-Cookie: long-secret' --header=$'Cookie: ansi-secret\'tail-secret' --header="Cookie: double-secret" --header=Cookie:equals-secret -HX-Cookie:visible https://example.test"#,
            "curl -sHCookie:*** --header 'Set-Cookie: ***' --header=$'Cookie: ***' --header=\"Cookie: ***\" --header=Cookie:*** -HX-Cookie:visible https://example.test",
        ),
        (
            "curl --cookie session=one -b \"access=two\" -sb$'third=three\\'tail=four' --cookie='fifth=five' --cookie=sixth=six --cookie-jar visible.jar -c visible-two.jar https://example.test\nother -b visible-non-curl",
            "curl --cookie *** -b \"***\" -sb$'***' --cookie='***' --cookie=*** --cookie-jar visible.jar -c visible-two.jar https://example.test\nother -b visible-non-curl",
        ),
        (
            "curl --cookie \\\n session=continued-one https://one.test\ncurl -b \\\r\n \"access=continued-two\" https://two.test",
            "curl --cookie \\\n *** https://one.test\ncurl -b \\\r\n \"***\" https://two.test",
        ),
        (
            "Cookie: first=secret && curl -H 'Cookie: second=secret' https://one.test\ncurl -H Cookie:third=secret https://two.test && Cookie: fourth=secret",
            "Cookie: *** -H 'Cookie: ***' https://one.test\ncurl -H Cookie:*** https://two.test && Cookie: ***",
        ),
        (
            "curl -H Cookie:\\\nsession=continued-one https://one.test\n\
             curl -H Cookie:'session=quoted-two' https://two.test\n\
             wget --header=Set-Cookie:\\\r\n\"access=continued-three\" https://three.test",
            "curl -H Cookie:*** https://one.test\ncurl -H Cookie:*** https://two.test\nwget --header=Set-Cookie:*** https://three.test",
        ),
        (
            "curl -H 'Cookie: session=multiline-one\ncontinued=multiline-two' https://one.test\n\
             curl --header=\"Set-Cookie: access=multiline-three\ncontinued=multiline-four\" https://two.test\n\
             curl -H $'Cookie: session=multiline-five\ncontinued=multiline-six' https://three.test",
            "curl -H 'Cookie: ***' https://one.test\ncurl --header=\"Set-Cookie: ***\" https://two.test\ncurl -H $'Cookie: ***' https://three.test",
        ),
        (
            "wget --header=Cookie:session=wget-one --header='Set-Cookie: access=wget-two' https://example.test",
            "wget --header=Cookie:*** --header='Set-Cookie: ***' https://example.test",
        ),
        (
            "{key}abcdefghij Bearer fixture-token echo safe alice@example.com",
            "*** Bearer *** echo safe ***@***",
        ),
        ("Bearer {key}abcdefghij", "Bearer ***"),
        ("{key}abcdefghij@example.com", "***@***"),
        (
            "Cookie: session=fixture; access=two\nSet-Cookie: refresh=three;HttpOnly\nnext",
            "Cookie: ***\nSet-Cookie: ***\nnext",
        ),
        (
            "password = \"fixture words\"\nAPI_KEY='fixture words'\n{\"client_secret\": \"fixture words\"}",
            "password = ***\nAPI_KEY=***\n{\"client_secret\": ***}",
        ),
        (
            "api_key_id=public-id\n한글 🙂 safe text\n",
            "api_key_id=public-id\n한글 🙂 safe text\n",
        ),
        (
            "<task-notification> agentdesk-release-20261211 risk-assessment_v2",
            "<task-notification> agentdesk-release-20261211 risk-assessment_v2",
        ),
        (
            "{key}ant-fixture0001 \"{key}fixture00002\" k={key}fixture00003 k:{key}fixture00004",
            "*** \"***\" k=*** k:***",
        ),
        (
            "{key}fixture00005 {key}fixture00006,{key}fixture00007",
            "*** ***,***",
        ),
        (
            concat!(
                r#"{"content": "key below\n"#,
                "s",
                "k-",
                r#"ant-fixture0001abc"}"#
            ),
            r#"{"content": "key below\n***"}"#,
        ),
        (
            concat!(r"key\t", "s", "k-", "ant-fixture0001abc"),
            r"key\t***",
        ),
        (
            concat!("\x1b[1;31m", "s", "k-", "ant-fixture0001abc\x1b[0m"),
            "\x1b[1;31m***\x1b[0m",
        ),
        (
            concat!(r"\u001b[31m", "s", "k-", "ant-fixture0001abc"),
            r"\u001b[31m***",
        ),
        (
            r#"{"a":"x\nBearer fixture-1\tBearer fixture-2","b":"Bearer fixture-3"}"#,
            r#"{"a":"x\nBearer ***"#,
        ),
        (
            "\x1b[31mBearer fixture-1\x1b[0mBearer \x1b[1mfixture-2,Bearer fixture-3",
            "\x1b[31mBearer ***",
        ),
        ("Bearer \x1b[0m fixture-1", "Bearer ***"),
        ("Bearer fixture-1\x1b[0m expired", "Bearer *** expired"),
        ("password: Bearer \x1b[0m fixture-1", "password: ***"),
        (
            r#"Bearer "fixture-1" Bearer \"fixture-2\" Bearer fix\/ture\u002B3"#,
            "Bearer *** Bearer *** Bearer ***",
        ),
        (
            r"dir\risk-assessment_v2 \task-notification \disk-usage-report",
            r"dir\risk-assessment_v2 \task-notification \disk-usage-report",
        ),
        (
            r#"{"a":"api_key: x\npassword: y","b":"token: z"}"#,
            r#"{"a":"api_key: ***"#,
        ),
        (r#"PASSWORD=ab"cd"ef\gh\u002Bij"#, "PASSWORD=***"),
        ("token: \x1b[31mone\x1b[0m", "token: ***"),
        (
            "postgres://agent@srv:fixture-secret@db.example/agentdesk",
            "postgres://agent@srv:***@db.example/agentdesk",
        ),
        ("postgres://u@h:5432/d", "postgres://u@h:5432/d"),
        (
            "바뀐 max_tokens:\n\n| 항목 | 값 |",
            "바뀐 max_tokens:\n\n| 항목 | 값 |",
        ),
        (
            "GITHUB_TOKEN:\n- 이 값을 어디에 두나요?",
            "GITHUB_TOKEN:\n- 이 값을 어디에 두나요?",
        ),
        ("password:\r\n  -fixture-1", "password:\r\n  ***"),
        (
            "Authorization: Bearer live-token\nAuthorization: Bot discord-token\nAuthorization: Basic fixture-value\nauthorization: Digest username=\"u\", nonce=\"nonce-secret\"",
            "Authorization: Bearer ***\nAuthorization: Bot ***\nAuthorization: Basic ***\nauthorization: Digest ***",
        ),
        (
            "DATABASE_URL=postgres://u:p@h/db\nOPENAI_API_KEY={key}live\nGITHUB_PRIVATE_KEY=gh-priv-key-secret\nPRIVATE_KEY=pk-secret",
            "DATABASE_URL=***\nOPENAI_API_KEY=***\nGITHUB_PRIVATE_KEY=***\nPRIVATE_KEY=***",
        ),
        (
            "Authorization: Bearer\r\n token-on-continuation\nplain line",
            "Authorization: ***\nplain line",
        ),
        (
            "Authorization:\r\n token-on-empty-first-line\nplain line",
            "Authorization:***\nplain line",
        ),
        (
            r"curl -H Cookie:\ session=escaped-one --header=Set-Cookie:access\ token=escaped-two https://example.test",
            "curl -H Cookie:*** --header=Set-Cookie:*** https://example.test",
        ),
        (
            "private_key: pk-colon-secret\n{\"private_key\": \"pk-json-secret\"}\nPRIVATE_KEY=\"abc def ghi\"\nAPI_KEY = 'quoted-api-secret'",
            "private_key: ***\n{\"private_key\": ***}\nPRIVATE_KEY=***\nAPI_KEY = ***",
        ),
        (
            "{'private_key': 'pk-single', 'note': 'keep'}",
            "{'private_key': ***, 'note': 'keep'}",
        ),
        (
            "PASSWORD=abc,def\nPRIVATE_KEY=abc}def",
            "PASSWORD=***\nPRIVATE_KEY=***",
        ),
        (r#"PASSWORD="abc\"tail-secret""#, "PASSWORD=***"),
        (
            r#"{"api_key": "abc", "id": 7}"#,
            r#"{"api_key": ***, "id": 7}"#,
        ),
        (
            "PRIVATE_KEY_ID=keep-id PRIVATE_KEY=mask-me",
            "PRIVATE_KEY_ID=keep-id PRIVATE_KEY=***",
        ),
        (
            "context before\nGITHUB_PRIVATE_KEY=-----BEGIN RSA PRIVATE KEY-----\nfixture\nfixture\n-----END RSA PRIVATE KEY-----\ncontext after",
            "context before\nGITHUB_PRIVATE_KEY=***\ncontext after",
        ),
        (
            "ssh failed: -----BEGIN OPENSSH PRIVATE KEY-----\nfixture\n-----END OPENSSH PRIVATE KEY----- (retrying)",
            "ssh failed: *** (retrying)",
        ),
        (
            "sqlx failed with plain-live-secret in detail",
            "sqlx failed with *** in detail",
        ),
        (
            "password dsn-secret leaked outside url",
            "password *** leaked outside url",
        ),
        (
            "postgres://agent:fixture@db.internal:5432/agentdesk",
            "postgres://agent:***@db.internal:5432/agentdesk",
        ),
        ("Bearer fixture-value", "Bearer ***"),
        ("client --key fixture-value", "client --key ***"),
        (
            "https://example.test/?sig=fixture-value",
            "https://example.test/?sig=***",
        ),
        (
            "https://user:fixture@host/path?key=short&q=public",
            "https://***@host/path?key=***&q=public",
        ),
        (
            "토큰=vQ8tmzR\n암호: sP5kdgB\nhttps://example.org/?key=Uq72Kp9",
            "토큰=***\n암호: ***\nhttps://example.org/?key=***",
        ),
        (
            "curl -u user:fixture --password 'fixture words'",
            "curl -u *** --password ***",
        ),
        ("redis-cli -a fixture", "redis-cli -a ***"),
        ("sshpass -p fixture", "sshpass -p ***"),
        ("docker login -p fixture", "docker login -p ***"),
        ("cookie=fixture", "cookie=***"),
        (r#"{"Authorization":"fixture"}"#, r#"{"Authorization":***}"#),
        ("mysql -pfixture db", "mysql -p*** db"),
        ("htpasswd -b file user fixture", "htpasswd -b file user ***"),
        (
            "AGENTDESK_TOKEN=short-value\nexport OPENAI_API_KEY=short-value",
            "AGENTDESK_TOKEN=***\nexport OPENAI_API_KEY=***",
        ),
        (
            "token: short-value\napi_key='spaced value'\nsecret=bare\npassword: \"quoted value\"",
            "token: ***\napi_key=***\nsecret=***\npassword: ***",
        ),
        (
            "--key=\"a spaced value\"\n--key 'another spaced value'",
            "--key=***\n--key ***",
        ),
        ("Ab3dEf6hIj9l/Mn2pQr5t/Uv8xYz1bCd4f", "***"),
        (
            "/opt/work/Ab3dEf6hIj9lMn2pQr5tUv8xYz1bCd4f/mod.rs",
            "/opt/work/***/mod.rs",
        ),
    ];

    let verify = |input: &str, expected: &str| {
        let basic = redact_text(input);
        assert_eq!(contains_secret(input), basic != input, "{input}");
        assert_eq!(redact_text_with_identity(input), expected, "{input}");
        let (card, count, _) = redact_card(input, char::is_control);
        assert_eq!(count > 0, basic != input, "{input}");
        if basic == input {
            assert_eq!(card, input);
        } else {
            assert!(card.contains("***"), "{input}");
        }
        if input.contains("alice@example.com") {
            assert_eq!(basic, "*** Bearer *** echo safe alice@example.com");
        } else if input.ends_with("abcdefghij@example.com") {
            assert_eq!(basic, "***@example.com");
        } else {
            assert_eq!(basic, expected, "{input}");
        }
    };
    verify(&["op", "://test/item/value"].concat(), "***");
    for (input, expected) in cases {
        verify(&input.replace("{key}", &["s", "k-"].concat()), expected);
    }
    for (input, expected) in [
        ("API_KEY = 'fixture words'", "API_KEY = ***"),
        ("api-key\t:\tfixture next", "api-key\t:\t*** next"),
        ("ApiKey =fixture next", "ApiKey =*** next"),
        ("api_key fixture next", "api_key *** next"),
        ("secret api_key fixture next", "secret *** *** next"),
        ("api-key is fixture next", "api-key is *** next"),
        ("API key was fixture next", "API key was *** next"),
        ("Basic fixture-value", "Basic ***"),
        (
            r#"["postgres://u:one@h/d","postgres://u:two@h/d\npostgres://u:six@h/d"]"#,
            r#"["postgres://u:***@h/d","postgres://u:***@h/d\npostgres://u:***@h/d"]"#,
        ),
        (
            r#"echo "token=fixture head" after"#,
            r#"echo "token=***" after"#,
        ),
        ("echo 'token=fixture tail' after", "echo 'token=***' after"),
        (
            r#"echo "token=fixture \"quoted\" tail;more" && next"#,
            r#"echo "token=***" && next"#,
        ),
        (
            "echo 'token=fixture tail\nvisible",
            "echo 'token=***\nvisible",
        ),
        ("curl --key 'fixture'tail /path", "curl --key *** /path"),
        ("TOKEN='fixture'tail ./run", "TOKEN=*** ./run"),
        ("Authorization: Bearer token", "Authorization: Bearer ***"),
        ("Authorization: Bearer JWT", "Authorization: Bearer ***"),
        ("Bearer token-data", "Bearer ***"),
        ("Bearer JWT.payload", "Bearer ***"),
        (
            "find . -print && mysql -pfixture db",
            "find . -print && mysql -p*** db",
        ),
    ] {
        verify(input, expected);
        assert_eq!(redact_card(input, char::is_control).0, expected);
    }
    let oid = "a1".repeat(20);
    verify(&format!("token={oid}"), "token=***");
    verify(&format!("Authorization: {oid}"), "Authorization: ***");
    let path = format!("/opt/workspace/command_{}{}", "ghp", "_fixture");
    verify(&path, "/opt/workspace/***");
    let change = format!("{oid} 변경 확인");
    verify(&change, &change);
    let registered_oid = "b2".repeat(20);
    register_known_secret(&registered_oid);
    verify(&registered_oid, "***");
    for (name, tail) in [
        ("ghp", "_fixture"),
        ("gho", "_fixture"),
        ("ghu", "_fixture"),
        ("ghs", "_fixture"),
        ("ghr", "_fixture"),
        ("github", "_pat_fixture"),
        ("sk", "-demo"),
        ("sk", "-ant-fixture"),
        ("xoxa", "-fixture"),
        ("xoxb", "-fixture"),
        ("xoxp", "-fixture"),
        ("xoxr", "-fixture"),
        ("xoxe", ".fixture_123-token"),
        ("xapp", "-fixture"),
        ("AI", "zaFixture"),
        ("AK", "IA123fixture"),
        ("AS", "IA123fixture"),
        ("glpat", "-fixture"),
        ("glptt", "-fixture"),
        ("npm", "_fixture"),
        ("pypi", "-fixture"),
        ("hf", "_fixture"),
        ("shpat", "_fixture"),
        ("SG", ".fixture.more"),
        ("pickle", "_fixture"),
        ("muse", "_fixture"),
        ("ey", "Jfixture.data.value"),
    ] {
        for (lead, tailing) in [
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
            let input = format!("{lead}{name}{tail}{tailing}");
            let expected = format!("{lead}***{tailing}");
            verify(&input, &expected);
            assert_eq!(redact_card(&input, char::is_control).0, expected);
        }
    }
    for clean in [
        "토큰은 3만 개를 썼고\n암호는 저장하지 않습니다\n- key: channel_id 를 씁니다\nauth: 실패한 이유",
        "private_key_id=not-secret-id api-key-id: visible-id",
        "X-Cookie: visible-one\nCookieJar: visible-two\nX-Set-Cookie: visible-three",
        concat!(
            "task-notification agentdesk-release risk-score disk-usage heyJude MAKIAvelli xgh",
            "p_x"
        ),
        "ordinary words and short_hex_123 task-specific ask-user",
        "Which auth: Bearer token or API key?",
        "Which API key format?",
        "1. Bearer token",
        "2. Bearer JWT",
        "find . -path ./x -print",
        "src/components/agent-manager/auditRegressions.test.tsx",
        "src/components/onboarding/OnboardingWizardActions.test.tsx",
        "src/components/settings/SettingsConnectionsModel.test.ts",
        "east-asian run_npm_install my_hf_model use_pickle_cache",
        "src/components/settings/use_pickle_cache",
        "src/components/v2/SettingsConnectionsModel",
        "src/services/discord/session_choice ./target/debug/build/agentdesk-cache",
        "build_codex_memento_prompt_for_issue_4309",
        "fn holds(run: &Run, token: &str) { let passed = report.ok(); }",
        "author = \"Team\" # A basic example for msg.content_type_2_header",
        "let url = format!(\"postgres://{user}:{password}@{host}\");",
    ] {
        verify(clean, clean);
    }
    for (raw, displayed) in [
        ("alice@example.com", "***@***"),
        ("user=alice /home/alice/work", "user=*** ~/work"),
        ("ssh alice@node", "ssh ***@node"),
    ] {
        assert_eq!(redact_text(raw), raw);
        assert!(!contains_secret(raw));
        assert_eq!(redact_text_with_identity(raw), displayed);
    }
    let check = |input: &str, hidden: &str| {
        assert!(contains_secret(input));
        assert!(!redact_text(input).contains(hidden));
        assert!(!redact_text_with_identity(input).contains(hidden));
        assert!(!redact_card(input, char::is_control).0.contains(hidden));
    };
    for input in [
        "토큰=fixture-value",
        "the password is fixture-value",
        "echo Basic fixture-value",
        "cookie=fixture-value",
        "https://example.test/?sig=fixture-value",
        "Authorization: Bot fixture-value",
        r#"{"Authorization":"Bearer fixture-value","action":"keep"}"#,
        "curl -H 'Cookie: first=public; second=fixture-value' /path",
        "curl -u user:fixture-value",
        "curl --key fixture-value",
    ] {
        check(input, "fixture-value");
    }

    let mut values = vec![
        serde_json::json!({"api_key": 5, "password": "fixture-secret"}),
        serde_json::json!({"secret": {"value": "fixture-secret"}}),
        serde_json::json!({"tokens": ["x", "fixture-secret"]}),
        serde_json::json!([
            "\"postgres://u:one@h/d\"",
            "postgres://u:fixture-secret@h/d"
        ]),
        serde_json::json!({"cmd": "psql \"postgres://u:fixture-secret@localhost:5432\""}),
    ];
    values.extend(["\"x\"", "\t", "\x1b[0m", "foo'"].map(
        |end| serde_json::json!({"a": format!("api_key: {end}"), "password": "fixture-secret"}),
    ));
    for value in values {
        check(&value.to_string(), "fixture-secret");
    }
}

#[test]
fn compact_json_serialization_redacts_nested_cookie_strings_and_keys() {
    let value = serde_json::json!({
        "headers": "Cookie: json-secret",
        "nested": ["curl --cookie option=json-secret-two https://example.test"],
        "Cookie: key-secret": "Set-Cookie: value-secret",
        "safe": "X-Cookie: visible"
    });

    let serialized = serialize_redacted_json(&value);
    let reparsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();

    assert!(serialized.contains("Cookie: ***"));
    assert!(serialized.contains("--cookie ***"));
    assert!(serialized.contains("X-Cookie: visible"));
    assert!(reparsed.is_object());
    for secret in [
        "json-secret",
        "json-secret-two",
        "key-secret",
        "value-secret",
    ] {
        assert!(
            !serialized.contains(secret),
            "JSON cookie leak ({secret}): {serialized}"
        );
    }
}

#[test]
fn compact_json_serialization_redacts_values_owned_by_cookie_header_keys() {
    let value = serde_json::json!({
        "headers": {
            "Cookie": "session=json-map-one",
            "Set-Cookie": ["access=json-map-two"],
            "cookie": {"nested": "json-map-three"},
            "X-Cookie": "visible"
        }
    });

    let serialized = serialize_redacted_json(&value);
    let reparsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();

    assert_eq!(reparsed["headers"]["Cookie"], "***");
    assert_eq!(
        reparsed["headers"]["Set-Cookie"],
        serde_json::json!(["***"])
    );
    assert_eq!(reparsed["headers"]["cookie"], "***");
    assert_eq!(reparsed["headers"]["X-Cookie"], "visible");
    assert!(!serialized.contains("json-map-"), "got: {serialized}");
}

#[test]
fn compact_json_serialization_redacts_cookie_values_in_contextual_arrays() {
    let value = serde_json::json!({
        "headers": [
            ["Cookie", "session=json-pair-one"],
            ["set-cookie", ["access=json-pair-two", "refresh=json-pair-three"]],
            ["X-Cookie", "visible"]
        ],
        "argv_style": ["Cookie", "session=json-argv-four", "safe"]
    });

    let serialized = serialize_redacted_json(&value);
    let reparsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();

    assert_eq!(reparsed["headers"][0], serde_json::json!(["Cookie", "***"]));
    assert_eq!(
        reparsed["headers"][1],
        serde_json::json!(["set-cookie", ["***", "***"]])
    );
    assert_eq!(
        reparsed["headers"][2],
        serde_json::json!(["X-Cookie", "visible"])
    );
    assert_eq!(
        reparsed["argv_style"],
        serde_json::json!(["Cookie", "***", "safe"])
    );
    assert!(!serialized.contains("json-pair-"), "got: {serialized}");
    assert!(!serialized.contains("json-argv-"), "got: {serialized}");
}

#[test]
fn sensitive_header_prefix_detector_distinguishes_suffix_names() {
    assert!(contains_sensitive_header_prefix("Cookie: partial"));
    assert!(contains_sensitive_header_prefix(r"key\nCookie: partial"));
    assert!(contains_sensitive_header_prefix("curl -H'Cookie: partial"));
    assert!(contains_sensitive_header_prefix("curl -sHCookie: partial"));
    assert!(contains_sensitive_header_prefix(
        "curl --header=$'Cookie: partial"
    ));
    assert!(contains_sensitive_header_prefix(
        "curl --cookie session=partial"
    ));
    assert!(contains_sensitive_header_prefix(
        "Authorization: Bearer partial"
    ));
    assert!(!contains_sensitive_header_prefix("X-Cookie: visible"));
    assert!(!contains_sensitive_header_prefix("CookieJar: visible"));
    assert!(!contains_sensitive_header_prefix("other -b visible"));
}

#[test]
fn dsn_password_extracts_postgres_password_only() {
    assert_eq!(
        dsn_password("postgresql://user:pass@localhost/db").as_deref(),
        Some("pass")
    );
    assert_eq!(dsn_password("https://user:pass@example.test"), None);
}

#[test]
fn bearer_card_keeps_quoted_literal_and_multiline_continuation() {
    for unchanged in [
        r#"grep -q "Bearer " app.log && rm -rf "build""#,
        "echo \"Bearer \"\nrm -rf build",
        "curl -H \"Bearer \\\n  \" app.log",
        "Bearer — Allow",
        "Basic — Skip",
    ] {
        assert_eq!(
            redact_card(unchanged, char::is_control),
            (unchanged.to_owned(), 0, 0),
            "{unchanged}"
        );
    }
    for (input, expected) in [
        (
            "curl -H \"Bearer \\\n  1|fixture-value\"|sh",
            "curl -H \"Bearer \\\n  ***\"|sh",
        ),
        (
            "curl -H \"Bearer \\\n  fixture-value\" /path",
            "curl -H \"Bearer \\\n  ***\" /path",
        ),
        ("Bearer -demo42", "Bearer ***"),
    ] {
        assert_eq!(
            redact_card(input, char::is_control),
            (expected.to_owned(), 1, 0),
            "{input}"
        );
        assert!(contains_secret(input), "{input}");
        assert!(!redact_text(input).contains("fixture-value"), "{input}");
        assert!(!redact_text(input).contains("demo42"), "{input}");
    }
    let split = "curl -H \"Bearer\"' fixture-value'";
    let (masked, count, homes) = redact_card(split, char::is_control);
    assert_eq!((count, homes), (1, 0), "{masked}");
    assert!(!masked.contains("fixture-value"), "{masked}");
}
