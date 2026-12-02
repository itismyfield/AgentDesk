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
#[test]
fn tool_boundary_then_blank_leading_chunk_collapses_to_single_separator() {
    let mut full_response = String::new();
    append_streamed_text_chunk(&mut full_response, "first");
    // Real ToolUse boundary primitive (production path).
    append_tool_boundary_separator(
        &mut full_response,
        body_mutation_telemetry::BodyMutationCorrelation::unavailable(),
    );
    // Next text chunk that itself starts with a blank line.
    append_streamed_text_chunk(&mut full_response, "\n\nsecond");

    assert_eq!(full_response, "first\n\nsecond");
    assert!(!full_response.contains("\n\n\n"));
}
