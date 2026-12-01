use super::{
    append_streamed_text_chunk, append_tool_boundary_separator, body_mutation_telemetry,
    streamed_text_inside_open_code_fence,
};

// #3608 regression: Text("first") → ToolUse(...) → Text("\n\nsecond") must
// compose `first\n\nsecond`, NOT `first\n\n\n\nsecond`.
//
// codex review on PR #3609: the boundary is now driven through the *real*
// production composition primitives — `append_tool_boundary_separator` for
// the ToolUse arm and `append_streamed_text_chunk` for the Text arm —
// instead of hand-rolling the trim+push_str. This ties the test to the
// same helpers the production loop calls, so a logic regression in either
// primitive (e.g. the separator no longer collapsing, or the chunk
// trimming dropped) fails here.
// #3608 call-site wiring: the full Text → ToolUse → Text composition
// sequence, driven end-to-end through BOTH production primitives, must
// yield a single paragraph separator. This is the matched-pair contract —
// `append_tool_boundary_separator` only ever leaves a `\n\n` suffix, which
// is exactly the suffix `append_streamed_text_chunk` keys off to trim the
// next chunk's leading blank run. If the separator primitive stops
// emitting `\n\n`, or the text primitive stops collapsing the boundary,
// the two no longer compose and this assertion fails.
#[test]
fn text_tooluse_text_sequence_composes_single_separator_via_real_primitives() {
    let mut full_response = String::new();
    // Text arm chunk 1.
    append_streamed_text_chunk(&mut full_response, "first");
    // ToolUse arm separator.
    append_tool_boundary_separator(
        &mut full_response,
        body_mutation_telemetry::BodyMutationCorrelation::unavailable(),
    );
    assert_eq!(full_response, "first\n\n");
    // Text arm chunk 2 (provider re-emits its own leading blank lines).
    append_streamed_text_chunk(&mut full_response, "\n\nsecond");

    assert_eq!(full_response, "first\n\nsecond");
    assert!(!full_response.contains("\n\n\n"));
}

// `append_tool_boundary_separator` collapses pre-existing trailing
// whitespace to exactly one `\n\n` separator (idempotent boundary): a body
// that already ends in blank lines must not stack a second separator.
#[test]
fn tool_boundary_separator_collapses_trailing_whitespace() {
    for (initial, expected) in [
        ("", ""),
        ("first\n\n", "first\n\n"),
        ("first  \n  \n", "first\n\n"),
    ] {
        let mut body = initial.to_string();
        append_tool_boundary_separator(
            &mut body,
            body_mutation_telemetry::BodyMutationCorrelation::unavailable(),
        );
        assert_eq!(body, expected, "initial={initial:?}");
    }
}

// A single intentional `\n\n` separator with a non-blank-leading follow-up
// chunk must pass through untouched (no over-trimming).
#[test]
fn tool_boundary_then_plain_chunk_is_unchanged() {
    let mut full_response = String::from("first\n\n");
    append_streamed_text_chunk(&mut full_response, "second");
    assert_eq!(full_response, "first\n\nsecond");
}

// Without a preceding `\n\n` boundary, a chunk's own leading newlines are
// preserved verbatim — the normalization is boundary-only.
#[test]
fn no_boundary_separator_preserves_chunk_leading_newlines() {
    let mut full_response = String::from("first");
    append_streamed_text_chunk(&mut full_response, "\nsecond");
    assert_eq!(full_response, "first\nsecond");

    let mut single_nl = String::from("first\n");
    append_streamed_text_chunk(&mut single_nl, "\nsecond");
    // ends with only one `\n`, so not a `\n\n` boundary → no trim.
    assert_eq!(single_nl, "first\n\nsecond");
}

// Intentional larger gaps INSIDE a single chunk are preserved; only the
// cross-chunk boundary is normalized.
#[test]
fn intentional_gap_within_single_chunk_is_preserved() {
    let mut full_response = String::new();
    append_streamed_text_chunk(&mut full_response, "a\n\n\n\nb");
    assert_eq!(full_response, "a\n\n\n\nb");
}

// Blank lines inside an OPEN code fence must not be touched: when the
// accumulated body ends inside a fence, the incoming chunk's leading
// newlines are intentional fenced content and are preserved.
#[test]
fn open_code_fence_preserves_chunk_leading_newlines() {
    for (initial, chunk, open, expected) in [
        (
            "```\ncode line\n\n",
            "\n\nmore code",
            true,
            "```\ncode line\n\n\n\nmore code",
        ),
        (
            "```\ncode\n```\n\n",
            "\n\nafter",
            false,
            "```\ncode\n```\n\nafter",
        ),
    ] {
        let mut body = initial.to_string();
        assert_eq!(streamed_text_inside_open_code_fence(&body), open);
        append_streamed_text_chunk(&mut body, chunk);
        assert_eq!(body, expected, "initial={initial:?}");
    }
}

#[test]
fn semantic_sentence_boundary_separates_glued_korean_progress_chunks() {
    for (initial, chunk, expected) in [
        (
            "확인하겠습니다.",
            "`NullRHI`",
            "확인하겠습니다.\n\n`NullRHI`",
        ),
        ("보겠습니다.", "Monolith는", "보겠습니다.\n\nMonolith는"),
        ("완료.", "local", "완료.\n\nlocal"),
        (
            "Review complete.",
            "VERDICT: CLEAN",
            "Review complete.\n\nVERDICT: CLEAN",
        ),
        (
            "Review complete.",
            "log follows",
            "Review complete.\n\nlog follows",
        ),
        ("version 1.", "2", "version 1.2"),
        ("config.", "yaml", "config.yaml"),
        ("Open config.", "yaml", "Open config.yaml"),
        ("Use `done.", "` now", "Use `done.` now"),
        ("- item.", "- next", "- item.- next"),
        ("| Col |", "| Next |", "| Col || Next |"),
        (
            "```text\ncomplete.\n",
            "VERDICT",
            "```text\ncomplete.\nVERDICT",
        ),
    ] {
        let mut body = initial.to_string();
        append_streamed_text_chunk(&mut body, chunk);
        assert_eq!(body, expected, "initial={initial:?}, chunk={chunk:?}");
    }
}
