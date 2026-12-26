use crate::services::agent_protocol::{StreamMessage, TaskNotificationKind};
use crate::services::process::ProcessIdentity;
use serde_json::Value;
use std::collections::HashMap;
#[cfg(unix)]
use std::process::Command;
use std::sync::mpsc::Sender;

#[cfg(any(test, feature = "test-support"))]
mod process_fixture {
    use super::*;
    use std::sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    pub enum SessionHandle {
        TestProcess { pid: u32, alive: Arc<AtomicBool> },
    }

    static FIXTURES: LazyLock<Mutex<HashMap<String, SessionHandle>>> =
        LazyLock::new(Default::default);

    pub fn insert_process_session(name: impl Into<String>, handle: SessionHandle) {
        FIXTURES.lock().unwrap().insert(name.into(), handle);
    }

    pub fn remove_process_session(name: &str) -> Option<SessionHandle> {
        FIXTURES.lock().unwrap().remove(name)
    }

    pub fn terminate_process_handle(SessionHandle::TestProcess { alive, .. }: SessionHandle) {
        alive.store(false, Ordering::SeqCst);
    }

    pub(super) fn registered_pid(name: &str) -> Option<u32> {
        let fixtures = FIXTURES.lock().unwrap();
        let SessionHandle::TestProcess { pid, .. } = fixtures.get(name)?;
        Some(*pid)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use process_fixture::{
    SessionHandle, insert_process_session, remove_process_session, terminate_process_handle,
};

pub fn process_session_pid(_name: &str) -> Option<u32> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(pid) = process_fixture::registered_pid(_name) {
        return Some(pid);
    }
    None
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
