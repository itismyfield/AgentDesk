//! #5938 body-mutation telemetry tests.
//!
//! Four things have to keep being true and each has its own section below:
//! every mutation site emits a record, the self-duplication predicate separates
//! a doubled body from ordinary text AT THE SIZES THIS DEPLOYMENT ACTUALLY
//! PRODUCES, multi-byte UTF-8 across the midpoint does not panic, and the
//! observation never changes the body.
//!
//! The predicate tests deliberately drive the REAL composers
//! (`append_streamed_text_chunk`, `append_tool_boundary_separator`) instead of
//! hand-rolling separators, because the first revision of this fingerprint was
//! fitted to a single observed body whose halves happened to abut with no
//! separator, and hand-rolled fixtures are exactly what let that pass review.

use super::*;
use crate::services::discord::turn_bridge::bridge_entry_persist::adopt_full_response_from_inflight_row;
use crate::services::discord::turn_bridge::chunk_compose::{
    append_streamed_text_chunk, append_tool_boundary_separator,
};
use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct CapturingWriter {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl Write for CapturingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buffer.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::writer::MakeWriter<'a> for CapturingWriter {
    type Writer = CapturingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `body` with a thread-local tracing subscriber and return what it logged.
///
/// Shared with the per-site tests that live next to their production functions
/// (`tool_arms/authority_tests`, `queue_retry_silence`,
/// `empty_response_recovery/handler`), so all of them assert the same emitted
/// artifact instead of re-deriving a capture harness each.
pub(in crate::services::discord::turn_bridge) fn captured_logs<F: FnOnce()>(body: F) -> String {
    let writer = CapturingWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer.clone())
        .with_ansi(false)
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, body);
    let bytes = writer.buffer.lock().unwrap().clone();
    String::from_utf8(bytes).expect("captured log is utf-8")
}

/// Same, but through the filter the SHIPPED process installs.
///
/// `tracing_env_filter()` itself folds in `RUST_LOG`, which a developer or CI
/// lane may have set to anything, so the directive constant is applied on its
/// own here: this asks the exact question "does the shipped directive admit this
/// target", with no ambient input that could answer it accidentally.
fn captured_logs_under_production_filter<F: FnOnce()>(body: F) -> String {
    let writer = CapturingWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer.clone())
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            crate::logging::DEFAULT_TRACING_DIRECTIVE,
        ))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, body);
    let bytes = writer.buffer.lock().unwrap().clone();
    String::from_utf8(bytes).expect("captured log is utf-8")
}

fn correlation() -> BodyMutationCorrelation<'static> {
    BodyMutationCorrelation::new("codex", 4_259_612)
}

/// A body long enough to clear `SELF_DUPLICATION_MIN_LEN` without being a
/// self-duplicate: 70 bytes, even length, both halves different.
const ORDINARY_EVEN_BODY: &str =
    "The quick brown fox jumps over the lazy dog while the cat naps nearby.";

// ---------------------------------------------------------------------------
// Target admission (MS3): a target without the `agentdesk` prefix is dropped by
// the shipped filter, so the record would never exist in production while every
// unfiltered test still passed.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Emission (MS2): the invariant violation must actually fire on a duplicate and
// must stay silent otherwise.
// ---------------------------------------------------------------------------

#[test]
fn a_self_duplicated_body_raises_the_invariant_violation() {
    let half = "알겠습니다. 바로 진행할게요.";
    let doubled = half.repeat(2);
    assert!(body_is_exact_self_duplicate(&doubled));

    let logs = captured_logs(|| {
        observe_body_mutation(
            BodyMutationSite::ReconcileFromInflightState,
            correlation(),
            "",
            &doubled,
        );
    });

    assert!(
        logs.contains(BODY_NOT_SELF_DUPLICATED_INVARIANT),
        "a doubled body must raise `{BODY_NOT_SELF_DUPLICATED_INVARIANT}`; got: {logs}"
    );
    assert!(
        logs.contains("self_duplicate=true"),
        "the tracing record must carry the verdict too; got: {logs}"
    );
}

// ---------------------------------------------------------------------------
// Per-site emission.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The fingerprint itself.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Observation-only.
// ---------------------------------------------------------------------------

/// The instrumentation is observation only: it must not block, trim, rewrite or
/// otherwise touch the body at any site.
#[test]
fn observation_leaves_the_body_byte_identical() {
    // Append site: the #3608 boundary rules still decide the result, and the
    // observation adds nothing to it.
    let cases: [(&str, &str, &str); 4] = [
        ("", "hello", "hello"),
        ("a\n\n", "\n\nworld", "a\n\nworld"),
        (
            "```\ncode\n\n",
            "\n\nstill code",
            "```\ncode\n\n\n\nstill code",
        ),
        // Legitimately repeated text must survive verbatim — blocking it is the
        // #5941-class silent loss this PR refuses to create.
        ("REPEAT", "REPEAT", "REPEATREPEAT"),
    ];
    for (seed, chunk, expected) in cases {
        let mut body = String::from(seed);
        append_streamed_text_chunk(&mut body, chunk);
        assert_eq!(body, expected, "seed={seed:?} chunk={chunk:?}");
    }

    // Tool-boundary site: trim-then-separator is unchanged by the observation,
    // including when the result is a flagged self-duplicate.
    let mut boundary = String::from("네, 확인했습니다.\n\n네, 확인했습니다.   ");
    append_tool_boundary_separator(&mut boundary, correlation());
    assert_eq!(boundary, "네, 확인했습니다.\n\n네, 확인했습니다.\n\n");

    // Assignment site: the durable body is adopted whole, self-duplicate or
    // not, and the source is untouched.
    let durable = "COUNT-".to_string() + &"0123456789".repeat(6);
    let durable = durable.repeat(2);
    let mut local = String::from("COUNT-0123456789");
    adopt_full_response_from_inflight_row(
        &mut local,
        &durable,
        BodyMutationSite::ReconcileFromInflightState,
        correlation(),
    );
    assert_eq!(local, durable);
    assert!(body_is_exact_self_duplicate(&local));

    // And the pure record builders never mutate their inputs.
    let before = String::from("before");
    let after = String::from("before-after");
    let _ = body_mutation_record(BodyMutationSite::AppendStreamedTextChunk, &before, &after);
    let _ = body_append_record(
        BodyMutationSite::ReconcileFromInflightState,
        before.len(),
        &after,
    );
    assert_eq!(before, "before");
    assert_eq!(after, "before-after");
}

// ---------------------------------------------------------------------------
// Predicate cost that is accepted rather than hidden (#5938 r2 P2-1).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Stored-event correlation (#5938 r2 P2-2).
// ---------------------------------------------------------------------------
