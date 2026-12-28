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

pub(crate) fn mark_tools(command: &mut Command, channel: u64) {
    let default = std::env::var_os("TMPDIR").filter(|_| cfg!(target_os = "linux"));
    let chosen = std::env::var_os("CLAUDE_CODE_TMPDIR").or(default);
    let tmp = std::path::Path::new("/tmp").join(chosen.unwrap_or_default());
    let marked = tmp.join(format!("{TOOL_DIR}{channel}"));
    let _ = std::os::unix::fs::symlink(".", &marked);
    command.env("CLAUDE_CODE_TMPDIR", marked);
}

pub(crate) fn end_orphaned_tools(channel: u64) -> io::Result<()> {
    let parents = parents()?;
    let parent = |pid: &u32| parents.get(pid).copied().filter(|parent| *parent != 0);
    let reapers: Vec<_> = std::iter::successors(Some(std::process::id()), parent).collect();
    let marked = format!("/{TOOL_DIR}{channel}/claude-");
    let orphan = |line: &str| {
        let pid = line.split_whitespace().next()?.parse::<u32>().ok()?;
        let tool = line.contains("pwd -P >| ") && line.contains(&marked);
        let leads = tool && unsafe { libc::getsid(pid as i32) } == pid as i32;
        (leads && reapers.contains(&parent(&pid)?)).then_some(pid as i32)
    };
    let processes = listed(&["-ewwo", "pid=,args="])?;
    let Some(group) = processes.lines().find_map(orphan) else {
        return Ok(());
    };
    let session = group;
    let ended = OwnedGroup { group, session }.end()?;
    ended.then_some(()).ok_or(io::ErrorKind::ResourceBusy)?;
    end_orphaned_tools(channel)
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
