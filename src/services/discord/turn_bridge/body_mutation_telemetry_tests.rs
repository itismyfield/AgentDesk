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
