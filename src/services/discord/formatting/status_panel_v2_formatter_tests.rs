#[path = "status_panel_v2_formatter_tests/a0_characterization_tests"]
mod a0_characterization_tests {
    use super::super::{char_count, delivery::long_message_reply_builders, split_message};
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
    fn a0_split_message_leading_newline_does_not_emit_an_empty_chunk() {
        let body = format!("\n{}", "a".repeat(2200));
        let chunks = split_message(&body);
        assert!(
            chunks.iter().all(|c| !c.is_empty()),
            "no empty chunk may be emitted (#1043)"
        );
        assert!(chunks.len() >= 2, "the long body still splits");
    }
}
