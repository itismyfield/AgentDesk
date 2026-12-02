//! The idle-evidence line hides user input, stays bounded and survives the shipped log filter.

use super::*;
use std::sync::{Arc, Mutex};

fn sha8(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// A secret on a tool row is redacted before it reaches the tail.
#[test]
fn idle_evidence_tail_redacts_known_secrets() {
    let screen = "⏺ Bash(deploy)\n  ⎿  $ OPENAI_API_KEY=sk-live-abc123 psql postgres://agent:hunter2@db/x (3s · timeout 2m)\n";
    let joined = tail(screen).0.join("\n");
    assert!(!joined.contains("sk-live-abc123"), "{joined}");
    assert!(!joined.contains("hunter2"), "{joined}");
    assert!(joined.contains("OPENAI_API_KEY=***"), "{joined}");
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::writer::MakeWriter<'a> for Captured {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
