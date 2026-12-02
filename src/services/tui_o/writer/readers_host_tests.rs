//! Installed reader policy through the real host, with one BOOT per child process.

use super::*;
#[path = "archived_host_tests.rs"]
mod archived_host;
#[path = "current_host_tests.rs"]
mod current_host;
use crate::services::tui_o::channel_policy;
use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink, Successor};
use crate::services::tui_o::store::spool::source_key;
use sha2::Digest;
use std::time::{Duration, SystemTime};

fn child_case(name: &str) -> bool {
    const CHILD: &str = "ADK_TEST_READERS_HOST_BOOT_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let qualified = name.split_once("::").unwrap().1;
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", qualified, "--nocapture"])
        .env(CHILD, name)
        .env("AGENTDESK_ROOT_DIR", root.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("1 passed; 0 failed; 0 ignored;"),
        "{stdout}"
    );
    false
}

fn logged(seq: u64, old: Option<&SourceId>, new: &SourceId) -> Vec<u8> {
    logged_on(CHANNEL, seq, old, new)
}

fn logged_on(channel: u64, seq: u64, old: Option<&SourceId>, new: &SourceId) -> Vec<u8> {
    let event = p5::BindingEvent {
        seq,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: "readers-host".into(),
        execution_nonce: None,
        old: old.cloned(),
        new: p5::BindingTarget::Source(new.clone()),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: None,
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    };
    let mut bytes = serde_json::to_vec(&event).unwrap();
    bytes.push(b'\n');
    bytes
}
