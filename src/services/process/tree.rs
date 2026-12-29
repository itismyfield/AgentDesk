use std::collections::HashMap;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::reaping::output_within;

const TOOL_DIR: &str = "agentdesk-";

fn unreadable() -> io::Error {
    io::Error::other("process list is unreadable")
}

fn listed(args: &[&str]) -> io::Result<String> {
    let child = Command::new("/bin/ps")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let output = output_within(child, Duration::from_secs(2), "process list", |child| {
        let _ = child.kill();
    })
    .map_err(|_| unreadable())?;
    if !output.status.success() || output.stdout.len() > 4 * 1024 * 1024 {
        return Err(unreadable());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn parents() -> io::Result<HashMap<u32, u32>> {
    let processes = listed(&["-eo", "pid=,ppid="])?;
    let mut parents = HashMap::new();
    for line in processes.lines() {
        let mut fields = line.split_whitespace().map(str::parse::<u32>);
        let (Some(Ok(pid)), Some(Ok(parent)), None) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(unreadable());
        };
        if parents.insert(pid, parent).is_some() {
            return Err(unreadable());
        }
    }
    Ok(parents)
}

pub(crate) fn has_command_session(pid: u32) -> io::Result<bool> {
    let parents = parents()?;
    if !parents.contains_key(&pid) {
        return Err(unreadable());
    }
    let parent = |child: &u32| parents.get(child).copied().filter(|id| *id > 0);
    for &child in parents.keys() {
        let mut ancestors = std::iter::successors(parent(&child), parent).take(parents.len());
        if child == pid || !ancestors.any(|id| id == pid) {
            continue;
        }
        let session = unsafe { libc::getsid(child as i32) };
        if session < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            return Err(unreadable());
        }
        if session == child as i32 && !super::pid_is_zombie(child) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn mark_tools(command: &mut Command, channel: u64) {
    let default = std::env::var_os("TMPDIR").filter(|_| cfg!(target_os = "linux"));
    let chosen = std::env::var_os("CLAUDE_CODE_TMPDIR").or(default);
    let tmp = std::path::Path::new("/tmp").join(chosen.unwrap_or_default());
    let marked = tmp.join(format!("{TOOL_DIR}{channel}"));
    let _ = std::os::unix::fs::symlink(".", &marked);
    command.env("CLAUDE_CODE_TMPDIR", marked);
}

fn agy_shell(pid: u32, channel: u64) -> bool {
    use crate::utils::process_image::provenance::{process_environ, process_exec_path};
    let Some(exe) = process_exec_path(pid) else {
        return false;
    };
    let shell = exe.rsplit('/').next();
    matches!(shell, Some("sh" | "dash" | "bash" | "zsh" | "fish" | "ksh"))
        && process_environ(pid).is_ok_and(|env| {
            env.iter().any(|entry| match entry.split_once('=') {
                Some(("CLAUDE_CODE_TMPDIR", dir)) => {
                    dir.ends_with(&format!("/{TOOL_DIR}{channel}"))
                }
                Some(("TMPDIR", dir)) => dir.ends_with(&format!("/agy_acp/{channel}/tmp")),
                _ => false,
            })
        })
}

pub(crate) fn end_orphaned_tools(channel: u64, agy: bool) -> io::Result<()> {
    let parents = parents()?;
    let parent = |pid: &u32| parents.get(pid).copied().filter(|parent| *parent != 0);
    let reapers: Vec<_> = std::iter::successors(Some(std::process::id()), parent).collect();
    let marked = format!("/{TOOL_DIR}{channel}/claude-");
    let orphan = |line: &str| {
        let pid = line.split_whitespace().next()?.parse::<i32>().ok()?;
        let orphaned = reapers.contains(&parent(&(pid as u32))?);
        let claude = line.contains("pwd -P >| ") && line.contains(&marked);
        (orphaned
            && unsafe { libc::getsid(pid) } == pid
            && (claude || agy && agy_shell(pid as u32, channel)))
        .then_some((pid, pid))
    };
    let processes = listed(&["-ewwo", "pid=,args="])?;
    let Some((group, session)) = processes.lines().find_map(orphan) else {
        return Ok(());
    };
    let ended = OwnedGroup { group, session }.end()?;
    ended.then_some(()).ok_or(io::ErrorKind::ResourceBusy)?;
    end_orphaned_tools(channel, agy)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct OwnedGroup {
    group: i32,
    session: i32,
}

impl OwnedGroup {
    pub(crate) fn of(leader: u32) -> Self {
        Self {
            group: leader as i32,
            session: unsafe { libc::getsid(0) },
        }
    }

    pub(crate) fn end(&self) -> io::Result<bool> {
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            if !self.runs()? {
                return Ok(true);
            }
            unsafe { libc::kill(-self.group, signal) };
            std::thread::sleep(Duration::from_secs(1));
        }
        self.runs().map(|runs| !runs)
    }

    fn runs(&self) -> io::Result<bool> {
        let member = |line: &str| {
            let mut fields = line.split_whitespace();
            let mut id = || fields.next()?.parse::<i32>().ok();
            let (Some(pid), Some(group)) = (id(), id()) else {
                return false;
            };
            group == self.group
                && fields.next().is_some_and(|state| !state.starts_with('Z'))
                && unsafe { libc::getsid(pid) } == self.session
        };
        Ok(self.group > 1 && listed(&["-eo", "pid=,pgid=,stat="])?.lines().any(member))
    }
}
