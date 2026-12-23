mod a0_characterization_tests {
    use super::super::{char_count, long_message_reply_builders, split_message};
    use crate::domain::message_split::DISCORD_MSG_LIMIT;

    #[test]
    fn a0_split_message_keeps_700_korean_chars_as_one_chunk_issue_4214() {
        let body = "가".repeat(700);
        assert!(
            body.len() > DISCORD_MSG_LIMIT,
            "UTF-8 byte length reproduces the old premature split condition"
        );
        assert_eq!(char_count(&body), 700);

        let chunks = split_message(&body);
        assert_eq!(chunks.len(), 1, "700 Korean chars fit one Discord message");
        assert_eq!(chunks[0], body);

        let replies = long_message_reply_builders(&body);
        assert_eq!(
            replies.len(),
            1,
            "reply builders must not enter the delayed multi-chunk path"
        );
        assert_eq!(
            serde_json::to_value(
                replies[0]
                    .1
                    .clone()
                    .to_slash_initial_response(Default::default())
            )
            .unwrap()["content"]
                .as_str(),
            Some(body.as_str()),
            "single reply preserves the original Korean body"
        );
    }

    #[test]
    fn a0_split_message_uses_semantic_sentence_boundary_when_no_newline_exists() {
        let head = format!("{}확인합니다.", "a".repeat(1480));
        let tail = format!("`NullRHI`{}", "b".repeat(1000));
        let body = format!("{head}{tail}");
        let chunks = split_message(&body);

        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks[0], head,
            "newline-free prose should split at a sentence boundary before hard-splitting"
        );
        assert_eq!(chunks[1], tail);
        assert_eq!(format!("{}{}", chunks[0], chunks[1]), body);
    }

    #[test]
    fn a0_split_message_leading_newline_does_not_emit_an_empty_chunk() {
        // Issue #1043 guard.
        let body = format!("\n{}", "a".repeat(2200));
        let chunks = split_message(&body);
        assert!(
            chunks.iter().all(|c| !c.is_empty()),
            "no empty chunk may be emitted (#1043)"
        );
        assert!(chunks.len() >= 2, "the long body still splits");
    }

    #[test]
    fn a0_long_message_reply_builders_split_without_continuation_markers() {
        let body = "a".repeat(2500);
        let replies = long_message_reply_builders(&body);
        assert_eq!(replies.len(), 2);
        let first = serde_json::to_value(
            replies[0]
                .1
                .clone()
                .to_slash_initial_response(Default::default()),
        )
        .unwrap();
        let second = serde_json::to_value(
            replies[1]
                .1
                .clone()
                .to_slash_initial_response(Default::default()),
        )
        .unwrap();
        let first = first["content"].as_str().expect("first content");
        let second = second["content"].as_str().expect("second content");

        // Continuation markers ([n/m]) were removed per operator request:
        // the relay must not prepend chunk-index prefixes.
        assert!(!first.starts_with('['));
        assert!(!second.starts_with('['));
        assert!(char_count(first) <= DISCORD_MSG_LIMIT);
        assert!(char_count(second) <= DISCORD_MSG_LIMIT);
    }
}
