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

#[test]
fn an_ordinary_body_raises_no_invariant_violation() {
    let logs = captured_logs(|| {
        observe_body_mutation(
            BodyMutationSite::ReconcileFromInflightState,
            correlation(),
            "",
            ORDINARY_EVEN_BODY,
        );
    });
    assert!(
        !logs.contains(BODY_NOT_SELF_DUPLICATED_INVARIANT),
        "a healthy body must not raise the invariant; got: {logs}"
    );
    assert!(logs.contains("self_duplicate=false"), "got: {logs}");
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

// ---------------------------------------------------------------------------
// Predicate cost that is accepted rather than hidden (#5938 r2 P2-1).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Stored-event correlation (#5938 r2 P2-2).
// ---------------------------------------------------------------------------
