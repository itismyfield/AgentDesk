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

// Prompt, quoted and bash-mode rows and a prompt's indented continuation keep only a length and
// a hash; escapes and control characters are gone, and tool rows under a prompt stay readable.
#[test]
fn idle_evidence_tail_masks_user_input_and_strips_controls() {
    let screen = "❯ deploy the secret build please\n  second line of that prompt\n  ⎿  Interrupted · What should Claude do instead?\n\n> quoted user text\n! git push --force\n\x1b[1mbold\x1b[0m tab\there\x07bell\u{85}c1\r\n────────\n❯\u{a0}ghost text suggestion\u{a0}\n────────\n  status line\n";
    let (tail, below) = tail(screen);
    assert_eq!(
        tail,
        vec![
            format!(
                "❯ <masked chars=30 sha={}>",
                sha8("deploy the secret build please")
            ),
            format!(
                "<masked chars=26 sha={}>",
                sha8("second line of that prompt")
            ),
            "⎿  Interrupted · What should Claude do instead?".to_owned(),
            format!("> <masked chars=16 sha={}>", sha8("quoted user text")),
            format!("! <masked chars=16 sha={}>", sha8("git push --force")),
            "bold tabherebellc1".to_owned(),
            "─×8".to_owned(),
            format!("❯ <masked chars=21 sha={}>", sha8("ghost text suggestion")),
            "─×8".to_owned(),
            "status line".to_owned(),
        ]
    );
    assert_eq!(below, Some(2));
    assert_eq!(
        super::tail("x\n❯ \n").0,
        vec!["x", "❯"],
        "an empty composer is its marker"
    );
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
