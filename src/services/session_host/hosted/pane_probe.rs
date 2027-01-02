use super::observe::RestoreUnverified;
use crate::db::dispatched_sessions::hosted_execution::ProcessStamp;
use crate::services::codex_tui::rollout_index::read_rollout_session_meta;
use crate::utils::process_image::provenance::{self, ProcessStart, start_text};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
pub const START_SLACK: Duration = Duration::from_secs(1);
pub trait ProcessOs: Send + Sync {
    #[cfg(unix)]
    fn has_children(&self, _pid: u32) -> Result<bool, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    fn argv(&self, _pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    fn exists(&self, _pid: u32) -> Result<bool, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified>;
    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified>;
    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified>;
    fn exec_path(&self, pid: u32) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedProcess {
    ExactAlive,
    ProvenAbsent,
    Replaced,
    Unreadable,
}

pub(crate) fn recorded_process(os: &dyn ProcessOs, stamp: &ProcessStamp) -> RecordedProcess {
    match os.exists(stamp.pid) {
        Ok(false) => RecordedProcess::ProvenAbsent,
        Ok(true) => match os.start(stamp.pid) {
            Ok(start) if start_text(start.identity) == stamp.start => RecordedProcess::ExactAlive,
            Ok(_) => RecordedProcess::Replaced,
            Err(_) => RecordedProcess::Unreadable,
        },
        Err(_) => RecordedProcess::Unreadable,
    }
}

pub(crate) fn process_ended(os: &dyn ProcessOs, stamp: &ProcessStamp) -> Result<bool, String> {
    match recorded_process(os, stamp) {
        RecordedProcess::ExactAlive => Ok(false),
        RecordedProcess::ProvenAbsent | RecordedProcess::Replaced => Ok(true),
        RecordedProcess::Unreadable => Err("provider unreadable".into()),
    }
}

pub(crate) struct HostOs;

impl ProcessOs for HostOs {
    #[cfg(unix)]
    fn has_children(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        let parents = crate::services::process::tree::parents()
            .map_err(|_| RestoreUnverified::ProcessUnreadable)?;
        if !parents.contains_key(&pid) {
            return Err(RestoreUnverified::ProcessUnreadable);
        }
        Ok(parents
            .iter()
            .any(|(&child, &parent)| child != pid && parent == pid))
    }
    fn argv(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        provenance::process_argv(pid)
    }
    fn exists(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        use crate::services::process::{ProcessGroupProbe, process_presence};
        match process_presence(pid) {
            ProcessGroupProbe::Live => Ok(true),
            ProcessGroupProbe::Gone => Ok(false),
            ProcessGroupProbe::ProbeError => Err(RestoreUnverified::ProcessUnreadable),
        }
    }

    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified> {
        provenance::process_parent(pid)
    }

    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        provenance::process_start(pid)
    }

    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        provenance::process_environ(pid)
    }

    fn exec_path(&self, pid: u32) -> Option<String> {
        provenance::process_exec_path(pid)
    }
}

enum ActiveRecord {
    Absent,
    Unattributed,
    Session(String),
}

fn active_record(pid: u32, started: SystemTime, home: &Path) -> ActiveRecord {
    let bytes = match std::fs::read(home.join("sessions").join(format!("{pid}.json"))) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ActiveRecord::Absent,
        Err(_) => return ActiveRecord::Unattributed,
    };
    let session = || {
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let own = value["pid"].as_u64() == Some(u64::from(pid));
        let written = UNIX_EPOCH + Duration::from_millis(value["startedAt"].as_u64()?);
        let current = written + START_SLACK >= started;
        let session = uuid::Uuid::parse_str(value["sessionId"].as_str()?).ok()?;
        (own && current).then(|| session.to_string())
    };
    session().map_or(ActiveRecord::Unattributed, ActiveRecord::Session)
}

pub(crate) fn current_conversation(
    os: &dyn ProcessOs,
    provider: &str,
    pid: u32,
    home: &Path,
) -> Option<String> {
    match provider {
        "claude" => match active_record(pid, os.start(pid).ok()?.wall_clock, home) {
            ActiveRecord::Absent => argv_session(&os.argv(pid).ok()?),
            ActiveRecord::Unattributed => None,
            ActiveRecord::Session(session) => Some(session),
        },
        "antigravity" => {
            crate::services::agy_acp::session_files::open_conversation(home, open_files(pid)?)
        }
        _ => codex_transcript(pid, home).map(|(session, _)| session),
    }
}

pub(super) fn argv_session(argv: &[String]) -> Option<String> {
    let mut sessions = BTreeSet::new();
    let mut args = argv.iter().skip(1).peekable();
    while let Some(arg) = args.next() {
        if arg == "--fork-session" {
            return None;
        }
        let value = ["--session-id", "--resume", "-r"].iter().find_map(|flag| {
            match arg.strip_prefix(flag) {
                Some("") => args.peek().map(|value| value.as_str()),
                Some(rest) => rest.strip_prefix('='),
                None => None,
            }
        });
        if let Some(session) = value.and_then(|value| uuid::Uuid::parse_str(value).ok()) {
            sessions.insert(session.to_string());
        }
    }
    (sessions.len() == 1).then(|| sessions.pop_first())?
}

pub(super) fn codex_transcript(pid: u32, home: &Path) -> Option<(String, PathBuf)> {
    let sessions = std::fs::canonicalize(home.join("sessions")).ok()?;
    let rollouts: BTreeSet<PathBuf> = open_files(pid)?
        .into_iter()
        .filter(|path| path.starts_with(&sessions))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
        })
        .collect();
    let mut parents = rollouts.into_iter().filter_map(|path| {
        let meta = read_rollout_session_meta(&path).filter(|meta| !meta.is_subagent())?;
        let session = uuid::Uuid::parse_str(meta.id.as_deref()?).ok()?;
        Some((session.to_string(), path))
    });
    let parent = parents.next()?;
    parents.next().is_none().then_some(parent)
}

#[cfg(target_os = "linux")]
pub(super) fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(
        entries
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .collect(),
    )
}

#[cfg(not(target_os = "linux"))]
pub(super) fn process_cwd(pid: u32) -> Option<PathBuf> {
    lsof_names(pid, &["-d", "cwd"])?.pop()
}

#[cfg(not(target_os = "linux"))]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    lsof_names(pid, &[])
}

#[cfg(not(target_os = "linux"))]
fn lsof_names(pid: u32, extra: &[&str]) -> Option<Vec<PathBuf>> {
    use crate::services::process;
    use std::process::{Command, Stdio};
    let mut command = Command::new("/usr/sbin/lsof");
    command
        .args(["-nP", "-a", "-p", &pid.to_string(), "-Fn"])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure_child_process_group(&mut command);
    let child = command.spawn().ok()?;
    let output =
        process::wait_with_output_timeout(child, Duration::from_secs(5), "external session files")
            .ok()?;
    let listed = String::from_utf8(output.stdout).ok()?;
    Some(
        listed
            .lines()
            .filter_map(|line| line.strip_prefix('n'))
            .map(PathBuf::from)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use std::cell::RefCell;

    #[tokio::test]
    async fn host_os_exists_maps_live_gone_and_invalid_pid() {
        assert_eq!(HostOs.exists(std::process::id()), Ok(true));
        assert_eq!(HostOs.exists(0), Err(RestoreUnverified::ProcessUnreadable));
        assert_eq!(
            HostOs.exists(u32::MAX),
            Err(RestoreUnverified::ProcessUnreadable)
        );

        let child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit 0"])
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let dead_pid = child.id();
        let child = RefCell::new(child);
        poll_within(
            async || match child.borrow_mut().try_wait() {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("child has not exited yet".into()),
                Err(error) => Err(format!("try_wait failed: {error}")),
            },
            WAIT_CAP,
            "reap short-lived child process",
        )
        .await
        .unwrap();
        assert_eq!(HostOs.exists(dead_pid), Ok(false));
    }
}
