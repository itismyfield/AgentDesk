use super::{
    append_streamed_text_chunk, append_tool_boundary_separator, body_mutation_telemetry,
    streamed_text_inside_open_code_fence,
};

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

#[test]
fn semantic_sentence_boundary_separates_glued_korean_progress_chunks() {
    let mut inline_code = String::from("확인하겠습니다.");
    append_streamed_text_chunk(&mut inline_code, "`NullRHI`");
    assert_eq!(inline_code, "확인하겠습니다.\n\n`NullRHI`");

    let mut identifier = String::from("보겠습니다.");
    append_streamed_text_chunk(&mut identifier, "Monolith는");
    assert_eq!(identifier, "보겠습니다.\n\nMonolith는");

    let mut lower = String::from("완료.");
    append_streamed_text_chunk(&mut lower, "local");
    assert_eq!(lower, "완료.\n\nlocal");
}
