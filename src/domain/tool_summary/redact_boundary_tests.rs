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
        "sk-ant-api03-abcDEF123",
        "ghp_abcdef0123456789",
        "xoxb-1234-5678-abcd",
        "eyJhbGciOi.eyJzdWIi.c2lnbmF0dXJl",
        "AKIAIOSFODNN7EXAMPLE",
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

    let session_key_input = format!("cache_{}{}", "ASIA", "IOSFODNN7EXAMPLE");
    for input in ["cache-AKIAIOSFODNN7EXAMPLE", &session_key_input] {
        let (head, _) = input.split_at(6);
        assert_eq!(
            redact_token_prefixes(input),
            format!("{head}***"),
            "must mask {input}"
        );
    }
}

#[test]
fn registered_secret_with_an_embedded_aws_key_id_stays_masked_on_tool_cards() {
    let secret = "cache-AKIAIOSFODNN7EXAMPLE-q7n2p8v4w5";
    crate::utils::redact::register_known_secret(secret);
    let input = serde_json::json!({ "description": secret }).to_string();
    let card = super::safe_tool_summary("Task", &input, None);
    let card = card.expect("the description still renders a masked card");
    assert!(
        !card.contains("q7n2p8v4w5") && !card.contains("AKIA"),
        "{card}"
    );
}
