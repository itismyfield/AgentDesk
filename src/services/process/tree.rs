use std::collections::HashMap;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::identity::{ProcessIdentity, ProcessIdentityProbe};
use super::reaping::output_within;

pub(crate) const RUN_ENV: &str = "AGENTDESK_ACP_RUN";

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
    String::from_utf8(output.stdout).map_err(|_| unreadable())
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

pub(crate) fn end_orphaned_tool_shells(run: uuid::Uuid) -> io::Result<()> {
    let parents = parents()?;
    let with_env = ["eww", "-Eww"][usize::from(cfg!(target_os = "macos"))];
    let processes = listed(&["-ewwo", "pid=,args="])?;
    let pid = |line: &str| line.split_whitespace().next()?.parse::<u32>().ok();
    let tool = |line: &&str| line.contains("/shell-snapshots/snapshot-");
    for shell in processes.lines().filter(tool).filter_map(pid) {
        let identity = ProcessIdentity::capture(shell);
        let (group, session) = (shell as i32, shell as i32);
        let in_session = |pid: &&u32| unsafe { libc::getsid(**pid as i32) } == session;
        let members = parents.keys().filter(in_session).map(u32::to_string);
        let members = members.collect::<Vec<_>>().join(",");
        let env = listed(&[with_env, "-o", "args=", "-p", &members]).unwrap_or_default();
        let has = |entry: String| env.split_whitespace().any(|word| word == entry);
        let orphaned = |cli| env.contains(" CLAUDE_PID=") && !has(format!("CLAUDE_PID={cli}"));
        let ours = has(format!("{RUN_ENV}={run}")) && parents.get(&shell).is_some_and(orphaned);
        if ours && identity.probe(shell) == ProcessIdentityProbe::Same {
            OwnedGroup { group, session }.end()?;
        }
    }
    Ok(())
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
