use crate::services::agent_protocol::{StreamMessage, TaskNotificationKind};
use crate::services::process::ProcessIdentity;
use serde_json::Value;
use std::collections::HashMap;
#[cfg(unix)]
use std::process::Command;
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOutputFailure {
    pub error: String,
    pub last_offset: u64,
    pub source_changed: bool,
}

impl ReadOutputFailure {
    pub fn new(error: impl Into<String>, last_offset: u64, source_changed: bool) -> Self {
        Self {
            error: error.into(),
            last_offset,
            source_changed,
        }
    }
}

#[cfg(unix)]
pub(crate) fn owned_cli_groups(wrapper_pid: u32) -> Vec<(u32, ProcessIdentity)> {
    let Ok(output) = Command::new("ps").args(["-axo", "pid=,ppid="]).output() else {
        return Vec::new();
    };
    let leads_group = |pid: u32| {
        #[allow(unsafe_code)]
        let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
        pgid == pid as libc::pid_t
    };
    let rows = String::from_utf8_lossy(&output.stdout).into_owned();
    rows.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(str::parse::<u32>);
            Some((fields.next()?.ok()?, fields.next()?.ok()?))
        })
        .filter(|&(pid, ppid)| ppid == wrapper_pid && leads_group(pid))
        .map(|(pid, _)| (pid, ProcessIdentity::capture(pid)))
        .collect()
}

#[cfg(not(unix))]
pub(crate) fn owned_cli_groups(_wrapper_pid: u32) -> Vec<(u32, ProcessIdentity)> {
    Vec::new()
}

#[path = "session_backend/stream_line.rs"]
mod stream_line;
pub use stream_line::{StreamLineState, process_claude_transcript_line};

#[path = "session_backend/terminal_usage.rs"]
mod terminal_usage;
pub use terminal_usage::adopt_terminal_result_usage;

#[cfg(all(test, unix))]
mod stream_tail_guard_tests {
    use crate::services::provider::output_reader::poll_output_file_until_result;

    #[test]
    fn larger_path_rotation_returns_recoverable_failure_without_foreign_terminal() {
        for alive in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("stream.jsonl");
            let complete = "original\n";
            std::fs::write(&path, format!("{complete}{{\"type\":")).unwrap();
            let mut lines = Vec::new();
            let mut offsets = Vec::new();
            let failure = poll_output_file_until_result(
                path.to_str().unwrap(),
                0,
                None,
                &mut lines,
                || alive,
                |offset| offsets.push(offset),
                |line: &str, lines: &mut Vec<String>| {
                    lines.push(line.to_owned());
                    std::fs::rename(&path, path.with_extension("captured")).unwrap();
                    std::fs::write(&path, format!("foreign\nDONE\n{}", " ".repeat(1024))).unwrap();
                    true
                },
                |lines| lines.iter().any(|line| line == "DONE"),
                |_| {},
            )
            .unwrap_err();
            assert!(failure.error.contains("rotated"), "{failure:?}");
            assert!(failure.source_changed);
            assert_eq!(failure.last_offset, complete.len() as u64);
            assert_eq!(offsets, [complete.len() as u64]);
            assert_eq!(lines, ["original"]);
        }
    }
}
