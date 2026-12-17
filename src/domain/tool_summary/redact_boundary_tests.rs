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
