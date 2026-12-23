use super::*;

/// Inline footer appended to a summary when a long message is delivered as a
/// `.txt` attachment via `/api/discord/send`.
const ATTACHMENT_FOOTER_PREFIX: &str = "📎 전문은 첨부 파일 참고";

/// Send a message using poise Context, splitting if necessary
pub async fn send_long_message_ctx(ctx: Context<'_>, text: &str) -> Result<(), Error> {
    if !needs_multiple_messages(text) {
        tracing::debug!(
            target: "discord::chunker",
            path = "send_long_message_ctx",
            chunk_index = 0usize,
            byte_len = text.len(),
            total_chunks = 1usize,
            "discord send single"
        );
        text_reply::say(ctx, text).await?;
        return Ok(());
    }

    let chunks = split_message(text);
    let total = chunks.len();
    for (i, chunk) in chunks.iter().enumerate() {
        tracing::debug!(
            target: "discord::chunker",
            path = "send_long_message_ctx",
            chunk_index = i,
            byte_len = chunk.len(),
            total_chunks = total,
            "discord send chunk"
        );
        if i == 0 {
            text_reply::say(ctx, chunk).await?;
        } else {
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            super::super::http::dispatch_channel_message(
                &ctx.serenity_context().http,
                ctx.channel_id(),
                serenity::CreateMessage::new().content(chunk),
            )
            .await?;
        }
    }

    Ok(())
}

pub fn long_message_reply_builders(text: &str) -> Vec<(usize, poise::CreateReply)> {
    if !needs_multiple_messages(text) {
        return vec![(text.len(), poise::CreateReply::default().content(text))];
    }

    split_message(text)
        .into_iter()
        .map(|chunk| (chunk.len(), poise::CreateReply::default().content(chunk)))
        .collect()
}

/// Send a long command response through poise's reply abstraction.
///
/// In slash-command contexts, poise maps the first call to an interaction
/// response and later calls to interaction followups. That avoids direct
/// channel sends from slash command handlers while preserving chunking.
pub async fn send_long_message_reply_ctx(ctx: Context<'_>, text: &str) -> Result<(), Error> {
    let replies = long_message_reply_builders(text);
    let total = replies.len();

    for (i, (byte_len, reply)) in replies.into_iter().enumerate() {
        tracing::debug!(
            target: "discord::chunker",
            path = "send_long_message_reply_ctx",
            chunk_index = i,
            byte_len,
            total_chunks = total,
            "discord command reply chunk"
        );
        if i > 0 {
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        }
        text_reply::send(ctx, reply).await?;
    }

    Ok(())
}

use crate::domain::message_split::{needs_multiple_messages, split_message};

/// Build an `(inline_message, attachment)` pair for content that exceeds
/// `DISCORD_MSG_LIMIT`. The attachment carries the full unmodified `text` as a
/// `.txt` file. The inline message uses `summary` when provided (so the sender
/// controls what humans see); otherwise it falls back to a short generic notice
/// pointing at the attachment instead of dumping a blind byte-prefix of `text`.
pub fn build_long_message_attachment(
    text: &str,
    summary: Option<&str>,
) -> (String, CreateAttachment) {
    let filename = format!(
        "response-{}.txt",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    let attachment = CreateAttachment::bytes(text.as_bytes().to_vec(), filename);
    let inline = build_attachment_inline(text, summary);
    (inline, attachment)
}

fn build_attachment_inline(text: &str, summary: Option<&str>) -> String {
    let footer = format!("\n\n{ATTACHMENT_FOOTER_PREFIX} ({} bytes)", text.len());
    let has_operational_alert_origin =
        crate::domain::outbound::alert_origin::strip_operational_alert_origin(text).1;
    let trimmed_summary = summary.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then_some(t)
    });

    // Re-apply provenance before checking the limit. The hidden marker uses one
    // Unicode scalar per bit: `[origin=operational_alert]` is 26 UTF-8 bytes,
    // so the current marker contributes 208 characters. A summary that fits
    // without the marker must therefore be allowed to fall back to the short
    // generic notice instead of producing an over-limit inline message.
    let with_provenance = |inline: String| {
        if has_operational_alert_origin {
            crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&inline)
        } else {
            inline
        }
    };

    if let Some(summary) = trimmed_summary {
        let candidate = with_provenance(format!("{summary}{footer}"));
        // Keep the caller-provided summary only when the fully composed inline
        // candidate fits the shared Discord message-unit limit.
        if !needs_multiple_messages(&candidate) {
            return candidate;
        }
    }

    let fallback = with_provenance(format!(
        "📎 내용이 길어 전문을 파일로 첨부했습니다. ({} bytes)",
        text.len()
    ));
    // The fixed fallback is currently well below the remaining budget after
    // the 208-character marker. If either wording or marker grows past the
    // Discord limit, this attachment path has no second inline fallback and
    // the send will surface Discord's length rejection; keep this assertion so
    // that such a change is caught in debug/test builds rather than hidden.
    debug_assert!(!needs_multiple_messages(&fallback));
    fallback
}

#[cfg(test)]
mod attachment_delivery_tests {
    use super::build_long_message_attachment;
    use crate::domain::message_split::DISCORD_MSG_LIMIT;
    use crate::domain::outbound::alert_origin::prepend_operational_alert_origin;
    use crate::services::discord::turn_admission::{
        has_non_turn_provenance, is_allowed_turn_sender,
    };

    const ANNOUNCE_ID: u64 = 1_001;

    #[test]
    fn oversize_operational_alert_attachment_inline_remains_non_turn() {
        let operational_alert = prepend_operational_alert_origin(&format!(
            "DISPATCH:operational alert\n{}",
            "x".repeat(DISCORD_MSG_LIMIT)
        ));
        assert!(operational_alert.chars().count() > DISCORD_MSG_LIMIT);

        let (inline, _attachment) = build_long_message_attachment(&operational_alert, None);

        assert!(has_non_turn_provenance(&inline));
        assert!(!is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            ANNOUNCE_ID,
            true,
            &inline,
        ));
        assert!(inline.chars().count() <= DISCORD_MSG_LIMIT);
    }
}

#[cfg(test)]
mod discord_unit_tests {
    use super::discord_message_units;
    use crate::domain::message_split::DISCORD_MSG_LIMIT;
    use crate::domain::message_split::{needs_multiple_messages, split_message};

    #[test]
    fn utf16_fit_predicate_pins_units_with_ascii_control_5178() {
        let korean_under_limit = "한".repeat(900);
        assert_eq!(
            discord_message_units(&korean_under_limit),
            900,
            "Korean under-limit fixture unit count"
        );
        assert!(
            korean_under_limit.len() > DISCORD_MSG_LIMIT,
            "fixture must exceed the limit in UTF-8 bytes"
        );
        assert!(
            !needs_multiple_messages(&korean_under_limit),
            "900 UTF-16 units must remain a single message"
        );

        // ASCII has equal UTF-8 byte, Unicode scalar, and UTF-16 unit counts, so
        // these 2000/2001 controls pin only the strict boundary. The Korean and
        // supplementary witnesses distinguish byte- and scalar-count regressions.
        let ascii_at_limit = "x".repeat(DISCORD_MSG_LIMIT);
        let ascii_over_limit = format!("{ascii_at_limit}x");
        assert!(
            !needs_multiple_messages(&ascii_at_limit),
            "ASCII control at 2000 units must fit"
        );
        assert!(
            needs_multiple_messages(&ascii_over_limit),
            "ASCII control at 2001 units must route multi"
        );

        let supplementary_at_limit = "📦".repeat(DISCORD_MSG_LIMIT / 2);
        assert_eq!(
            discord_message_units(&supplementary_at_limit),
            DISCORD_MSG_LIMIT,
            "supplementary fixture must be exactly 2000 UTF-16 units"
        );
        assert!(
            !needs_multiple_messages(&supplementary_at_limit),
            "exactly 2000 UTF-16 units must fit"
        );
        let supplementary_over_limit = format!("{supplementary_at_limit}x");
        assert_eq!(
            discord_message_units(&supplementary_over_limit),
            DISCORD_MSG_LIMIT + 1,
            "supplementary fixture must be exactly 2001 UTF-16 units"
        );
        assert!(
            needs_multiple_messages(&supplementary_over_limit),
            "2001 UTF-16 units must route multi"
        );
    }

    #[test]
    fn utf16_fit_predicate_and_chunker_agree_on_supplementary_overflow_5177() {
        let body = format!("{}{}", "한".repeat(1_965), "📦".repeat(20));
        assert_eq!(
            discord_message_units(&body),
            2_005,
            "mixed over-limit fixture unit count"
        );
        assert!(
            needs_multiple_messages(&body),
            "2005 units must route multi"
        );

        let chunks = split_message(&body);
        assert_eq!(chunks.len(), 2, "2005 units must produce two chunks");
        assert_eq!(chunks.concat(), body, "chunking must preserve every scalar");
        assert!(
            chunks
                .iter()
                .all(|chunk| discord_message_units(chunk) <= DISCORD_MSG_LIMIT)
        );
    }

    #[test]
    fn long_supplementary_fence_info_does_not_discard_body_5177() {
        let body = "TAIL".repeat(300);
        let message = format!("```{}\n{}\n```", "😀".repeat(995), body);
        assert_eq!(discord_message_units(&message), 3_198, "fixture unit count");

        let chunks = split_message(&message);

        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.matches("TAIL").count())
                .sum::<usize>(),
            300,
            "every fenced body token must survive chunking"
        );
        assert!(
            chunks.len() > 1,
            "fixture must exercise continuation chunks"
        );
        assert!(
            chunks
                .iter()
                .all(|chunk| discord_message_units(chunk) <= DISCORD_MSG_LIMIT),
            "every continuation must fit the shared unit limit"
        );
    }
}
