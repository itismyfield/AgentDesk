pub use unicode_width::UnicodeWidthStr;
mod literal_code_block;
pub mod semantic_boundaries;
pub use literal_code_block::bounded_raw_code_block_notice;
use std::ops::Range;

pub const DISCORD_MSG_LIMIT: usize = 2000;
/// Plain-text budget after the shared splitter reserves its repair margin.
pub const PLAIN_MESSAGE_SPLIT_LIMIT: usize = DISCORD_MSG_LIMIT - 10;
const FENCE_CLOSER: &str = "\n```";

/// Conservative unit policy for Discord's documented 2000-character limit.
///
/// Discord does not document a Unicode counting model, and this repository has
/// no observed-delivery evidence that establishes one. The production-call
/// inventory is: `formatting::{split_message, needs_multiple_messages}`;
/// the streaming split, snapshot, and status truncation helpers in this module;
/// `outbound::decision::decide_length`; `outbound::manual_delivery`'s oversize routing;
/// `outbound::delivery::{truncate_with_marker, split_content}`;
/// `single_message_panel::{compose_completion_footer_text,
/// clamp_footer_status_block}`; `placeholder_live_events::status_panel`;
/// `turn_end_wip_warning`'s bounded merge helpers;
/// `tui_task_card::truncate_preview_at_boundary`; `tmux_placeholder_suppression`; and
/// `http::discord_content_or_zwsp`. This is a caller index, not a claim about a
/// Discord guarantee or a repository-wide invariant: `markdown_preview`
/// uses scalar count while collecting candidate lines before its final
/// unit-based clamp.
pub fn discord_message_units(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn byte_index_at_discord_message_units(s: &str, max_units: usize) -> usize {
    let mut units = 0;
    for (index, character) in s.char_indices() {
        let next_units = units + character.len_utf16();
        if next_units > max_units {
            return index;
        }
        units = next_units;
    }
    s.len()
}

/// Split a message into chunks that fit within the shared Discord unit limit.
/// Handles code block boundaries correctly. Used by stream/slash-command/recovery
/// paths where overflow is delivered as additional inline messages. The manual
/// `/api/discord/send` route uses the shared outbound API length policy instead.
///
/// Emits structured `tracing::debug!` logs at `target: "discord::chunker"` for
/// every chunk produced (chunk_index, byte_len, boundary_kind, in_code_block).
/// This is the tracepoint referenced by issue #1043 to diagnose any case where
/// the tail of a long agent message fails to reach Discord (e.g. option block
/// A/B/C sections disappearing near the 2000-char boundary).
pub fn split_message(text: &str) -> Vec<String> {
    split(text, false, PLAIN_MESSAGE_SPLIT_LIMIT, None)
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

pub fn split_message_with_limit(text: &str, max_units: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if discord_message_units(text) <= max_units
        && !semantic_boundaries::text_ends_inside_open_code_fence(text)
    {
        return vec![text.to_string()];
    }
    split(text, true, max_units, Some(max_units))
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

/// Keep every original byte while adding display-only fence repairs.
pub(crate) fn split_with_source_ranges(text: &str) -> Vec<(String, Range<usize>)> {
    split(text, true, PLAIN_MESSAGE_SPLIT_LIMIT, None)
}

fn split(
    text: &str,
    preserve_newline: bool,
    first_limit: usize,
    hard_limit: Option<usize>,
) -> Vec<(String, Range<usize>)> {
    let total_bytes = text.len();
    let mut chunks = Vec::new();
    let mut remaining = text;
    let mut remaining_units = discord_message_units(text);
    let mut in_code_block = false;
    let mut code_block_lang = String::new();
    let mut raw_limit = first_limit;
    let next_limit = hard_limit.unwrap_or(PLAIN_MESSAGE_SPLIT_LIMIT);
    let repair_fences = hard_limit.is_none_or(|limit| limit >= 11);
    let lang_limit = hard_limit.map_or(DISCORD_MSG_LIMIT / 4, |limit| {
        (limit / 4).min(limit.saturating_sub(11))
    });
    let mut can_start_fence = true;

    while !remaining.is_empty() {
        let start = total_bytes - remaining.len();
        let reopen_units = if in_code_block {
            4 + discord_message_units(&code_block_lang)
        } else {
            0
        };
        let close_units = if hard_limit.is_some() && repair_fences {
            FENCE_CLOSER.len()
        } else if in_code_block {
            3
        } else {
            0
        };
        let effective_limit = raw_limit.saturating_sub(reopen_units + close_units);
        raw_limit = next_limit;
        // `code_block_lang` is capped when the opener is observed, so the
        // synthetic reopen/close tags can never consume the body budget. Every
        // Unicode scalar needs at most two UTF-16 units, hence a non-empty
        // `remaining` always has a non-zero hard-split boundary here.
        debug_assert!(hard_limit.is_some() || effective_limit >= 2);

        if hard_limit.is_none() && remaining_units <= effective_limit {
            let mut chunk = String::new();
            if in_code_block {
                chunk.push_str("```");
                chunk.push_str(&code_block_lang);
                chunk.push('\n');
            }
            chunk.push_str(remaining);
            let byte_len = chunk.len();
            let was_in_code_block = in_code_block;
            chunks.push((chunk, start..total_bytes));
            tracing::debug!(
                target: "discord::chunker",
                chunk_index = chunks.len() - 1,
                byte_len,
                boundary_kind = "final",
                in_code_block = was_in_code_block,
                total_bytes,
                "split_message emit"
            );
            break;
        }

        // Find a safe split point.
        //
        // Issue #1043 root cause #1: when the input begins with a leading `\n`
        // and the next ~2000 chars contain no other newline, `rfind('\n')`
        // returns `Some(0)`. That made `raw_chunk` empty, the chunker emitted a
        // zero-byte chunk, and Discord's REST API rejected the send with HTTP
        // 400 ("Cannot send an empty message"). The error short-circuited
        // `send_long_message_raw` / `replace_long_message_raw`, so every later
        // chunk — including the trailing A/B/C option block users were
        // reporting missing — never reached the channel.
        //
        // Fix: if a newline split would yield a zero-byte `raw_chunk`, fall
        // back to a hard split at `safe_end` (or skip the orphan newline when
        // `safe_end` is also 0 due to a multi-byte char on the boundary).
        let safe_end = byte_index_at_discord_message_units(remaining, effective_limit);
        assert!(safe_end != 0, "limit cannot hold the next UTF-16 scalar");
        let (mut split_at, mut boundary_kind) = if remaining_units <= effective_limit {
            (remaining.len(), "final")
        } else {
            semantic_boundaries::message_split_boundary(remaining, safe_end, in_code_block)
        };
        if split_at == 0 {
            split_at = safe_end;
            boundary_kind = "hard_after_leading_newline";
        }
        if hard_limit.is_some() && repair_fences && split_at == safe_end {
            let partial_line_start = remaining[..split_at].rfind('\n').map_or(0, |i| i + 1);
            let line = &remaining[partial_line_start..];
            if (partial_line_start > 0 || can_start_fence)
                && line.trim_start().starts_with("```")
                && !remaining[partial_line_start..split_at]
                    .trim_start()
                    .starts_with("```")
            {
                let marker_start = remaining.len() - line.trim_start().len();
                if marker_start > 0 && marker_start <= split_at {
                    split_at = marker_start;
                }
            }
        }

        // The splitter's repair margin has room for the boundary LF.
        if preserve_newline
            && (hard_limit.is_none() || split_at < safe_end)
            && remaining[split_at..].starts_with('\n')
        {
            split_at += 1;
        }
        let (raw_chunk, rest) = remaining.split_at(split_at);
        let raw_chunk_units = discord_message_units(raw_chunk);
        let stripped_boundary_units = usize::from(!preserve_newline && rest.starts_with('\n'));

        let mut chunk = String::new();
        if in_code_block {
            chunk.push_str("```");
            chunk.push_str(&code_block_lang);
            chunk.push('\n');
        }
        chunk.push_str(raw_chunk);

        // Track code blocks across chunk boundaries
        for (index, line) in raw_chunk.lines().enumerate() {
            let trimmed = line.trim_start();
            if repair_fences
                && (hard_limit.is_none() || index > 0 || can_start_fence)
                && trimmed.starts_with("```")
            {
                if in_code_block {
                    in_code_block = false;
                    code_block_lang.clear();
                } else {
                    in_code_block = true;
                    let full_lang = trimmed.strip_prefix("```").unwrap_or("");
                    // Only synthetic continuation fences use this copy. Cap it
                    // to a fraction of the message budget so continuation body
                    // text always makes progress. An unusually long info string
                    // can therefore lose syntax-highlighting fidelity after the
                    // first chunk, while the original opener and body survive.
                    let lang_end = byte_index_at_discord_message_units(full_lang, lang_limit);
                    code_block_lang = full_lang[..lang_end].to_string();
                }
            }
        }

        if hard_limit.is_some() {
            can_start_fence = raw_chunk.rsplit_once('\n').map_or(
                can_start_fence && raw_chunk.trim().is_empty(),
                |(_, line)| line.trim().is_empty(),
            );
        }

        // Close unclosed code block at end of chunk
        if in_code_block {
            chunk.push_str(FENCE_CLOSER);
        }

        let byte_len = chunk.len();
        let fence_was_open_at_emit = in_code_block;
        // Defensive: never emit an empty chunk to the Discord send path.
        // (split_at == 0 is handled above; this guard catches any future
        // rewrite that could regress.)
        if chunk.is_empty() {
            tracing::warn!(
                target: "discord::chunker",
                boundary_kind,
                total_bytes,
                "split_message would have emitted an empty chunk; skipping (issue #1043 guard)"
            );
            remaining_units = remaining_units
                .saturating_sub(raw_chunk_units)
                .saturating_sub(stripped_boundary_units);
            remaining = &rest[stripped_boundary_units..];
            continue;
        }
        chunks.push((chunk, start..start + split_at));
        tracing::debug!(
            target: "discord::chunker",
            chunk_index = chunks.len() - 1,
            byte_len,
            boundary_kind,
            in_code_block = fence_was_open_at_emit,
            total_bytes,
            "split_message emit"
        );
        remaining_units = remaining_units
            .saturating_sub(raw_chunk_units)
            .saturating_sub(stripped_boundary_units);
        remaining = &rest[stripped_boundary_units..];
    }

    tracing::debug!(
        target: "discord::chunker",
        total_chunks = chunks.len(),
        total_bytes,
        "split_message done"
    );

    chunks
}

/// Whether `text` exceeds what one Discord message can carry.
///
/// Discord documents the limit as characters without defining a Unicode
/// counting model. [`discord_message_units`] records this repository's
/// conservative UTF-16 policy and its evidentiary limitation.
///
/// The predicate uses the hard limit. [`split_message`] retains its smaller
/// effective limit so code-fence repair has room; callers that invoke the
/// chunker unconditionally can therefore split a hard-limit-fitting message.
pub fn needs_multiple_messages(text: &str) -> bool {
    discord_message_units(text) > DISCORD_MSG_LIMIT
}

/// Legacy split pieces and their UTF-16 unit counts, reused unchanged by the output shadow.
pub(crate) fn split_for_shadow(text: &str) -> Vec<(String, usize)> {
    split_for_shadow_with_prefix_budget(text, 0)
}

/// Reserve a display prefix and any fence closer without feeding the prefix to the splitter.
pub(crate) fn split_for_shadow_with_prefix_budget(
    text: &str,
    prefix_units: usize,
) -> Vec<(String, usize)> {
    let first_limit =
        PLAIN_MESSAGE_SPLIT_LIMIT.min(DISCORD_MSG_LIMIT - prefix_units - FENCE_CLOSER.len());
    split(text, false, first_limit, None)
        .into_iter()
        .map(|(piece, _)| {
            let units = discord_message_units(&piece);
            (piece, units)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_message_with_limit_caps_every_chunk_and_preserves_code_fences() {
        let body = "한🧪".repeat(2_000);
        let text = format!("선두\n```rust\n{body}\n```\n꼬리");
        let max_units = 1680;
        let chunks = split_message_with_limit(&text, max_units);

        assert!(chunks.len() >= 4);
        for chunk in &chunks {
            assert!(
                !chunk.is_empty() && discord_message_units(chunk) <= max_units,
                "chunk has {} UTF-16 units",
                discord_message_units(chunk)
            );
            assert!(!semantic_boundaries::text_ends_inside_open_code_fence(
                chunk
            ));
        }
        assert!(chunks.first().unwrap().starts_with("선두\n"));
        assert!(chunks.last().unwrap().ends_with("꼬리"));
        let reproduced: String = chunks
            .iter()
            .flat_map(|chunk| chunk.chars())
            .filter(|&ch| matches!(ch, '한' | '🧪'))
            .collect();
        assert_eq!(reproduced, body);
    }

    #[test]
    fn strict_split_ranges_are_contiguous_when_the_fence_language_exceeds_the_budget() {
        let text = format!(
            "\n```{}\n{}\n    ```\n끝",
            "한🧪".repeat(60),
            "📦".repeat(100)
        );
        let max_units = 21;
        let pieces = split(&text, true, max_units, Some(max_units));
        let mut next_start = 0;
        for (display, source) in pieces {
            assert_eq!(source.start, next_start);
            assert!(display.contains(&text[source.clone()]));
            assert!(discord_message_units(&display) <= max_units);
            assert!(!semantic_boundaries::text_ends_inside_open_code_fence(
                &display
            ));
            next_start = source.end;
        }
        assert_eq!(next_start, text.len());
    }

    #[test]
    fn strict_split_preserves_newlines_and_utf16_scalars_at_small_limits() {
        let text = "🧪\n한\n🧪";
        let chunks = split_message_with_limit(text, 2);
        assert_eq!(chunks.concat(), text);
        assert!(chunks.iter().all(|chunk| discord_message_units(chunk) <= 2));
        assert_eq!(split_message_with_limit("1\n3", 3), ["1\n3"]);
        assert!(split_message_with_limit("", 0).is_empty());
    }
}
