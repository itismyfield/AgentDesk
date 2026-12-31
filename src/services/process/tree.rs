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
    process_tree(None).map(|(parents, _)| parents)
}

fn process_tree(provider: Option<u32>) -> io::Result<(HashMap<u32, u32>, Vec<u32>)> {
    let processes = listed(&["-eo", "pid=,ppid=,tty=,stat="])?;
    let mut parents = HashMap::new();
    let mut direct = Vec::new();
    for line in processes.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [pid, parent, tty, state] = fields.as_slice() else {
            return Err(unreadable());
        };
        let pid = pid.parse().map_err(|_| unreadable())?;
        let parent = parent.parse().map_err(|_| unreadable())?;
        if provider == Some(parent) && (state.contains('+') || tty.starts_with('?')) {
            direct.push(pid);
        }
        if parents.insert(pid, parent).is_some() {
            return Err(unreadable());
        }
    }
    Ok((parents, direct))
}

pub(crate) fn has_command_session(pid: u32) -> io::Result<bool> {
    command_roots(pid, None).map(|commands| !commands.is_empty())
}

pub(crate) fn command_roots(pid: u32, before: Option<&[u32]>) -> io::Result<Vec<u32>> {
    let (parents, direct) = process_tree(before.map(|_| pid))?;
    if !parents.contains_key(&pid) {
        return Err(unreadable());
    }
    let mut commands = Vec::new();
    let parent = |child: &u32| parents.get(child).copied().filter(|id| *id > 0);
    for &child in parents.keys() {
        let mut ancestors = std::iter::successors(parent(&child), parent).take(parents.len());
        let tracked = before.is_some_and(|pids| pids.contains(&child));
        if child == pid || !tracked && !ancestors.any(|id| id == pid) {
            continue;
        }
        let session = unsafe { libc::getsid(child as i32) };
        if session < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            return Err(unreadable());
        }
        if (tracked || session == child as i32 || session >= 0 && direct.contains(&child))
            && !super::pid_is_zombie(child)
        {
            commands.push(child);
        }
    }
    Ok(commands)
}

pub(crate) fn mark_tools(command: &mut Command, channel: u64) {
    let default = std::env::var_os("TMPDIR").filter(|_| cfg!(target_os = "linux"));
    let chosen = std::env::var_os("CLAUDE_CODE_TMPDIR").or(default);
    let tmp = std::path::Path::new("/tmp").join(chosen.unwrap_or_default());
    let marked = tmp.join(format!("{TOOL_DIR}{channel}"));
    let _ = std::os::unix::fs::symlink(".", &marked);
    command.env("CLAUDE_CODE_TMPDIR", marked);
}

fn shell(pid: u32) -> bool {
    use crate::utils::process_image::provenance::process_exec_path;
    process_exec_path(pid).is_some_and(|exe| {
        matches!(
            exe.rsplit('/').next(),
            Some("sh" | "dash" | "bash" | "zsh" | "fish" | "ksh")
        )
    })
}

pub(crate) fn end_orphaned_tools(channel: u64, agy: Option<&OwnedGroup>) -> io::Result<()> {
    let parents = parents()?;
    let parent = |pid: &u32| parents.get(pid).copied().filter(|parent| *parent != 0);
    let reapers: Vec<_> = std::iter::successors(Some(std::process::id()), parent).collect();
    let marked = format!("/{TOOL_DIR}{channel}/claude-");
    let orphan = |line: &str| {
        let pid = line.split_whitespace().next()?.parse::<i32>().ok()?;
        let orphaned = reapers.contains(&parent(&(pid as u32))?);
        let claude = line.contains("pwd -P >| ") && line.contains(&marked);
        if !orphaned || unsafe { libc::getsid(pid) } != pid {
            return None;
        }
        let tool = OwnedGroup::new(pid, pid);
        agy.map_or(claude, |group| group.owns_shell(pid as u32, channel))
            .then_some(tool)
    };
    let processes = listed(&["-ewwo", "pid=,args="])?;
    let Some(tool) = processes.lines().find_map(orphan) else {
        return Ok(());
    };
    let ended = tool.end()?;
    ended.then_some(()).ok_or(io::ErrorKind::ResourceBusy)?;
    end_orphaned_tools(channel, agy)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct OwnedGroup {
    group: i32,
    session: i32,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    shells: HashMap<u32, u128>,
    #[cfg(target_os = "macos")]
    #[serde(skip)]
    leader_start: Option<u128>,
}

impl OwnedGroup {
    pub(crate) fn of(leader: u32) -> Self {
        Self::new(leader as i32, unsafe { libc::getsid(0) })
    }

    fn new(group: i32, session: i32) -> Self {
        Self {
            group,
            session,
            #[cfg(target_os = "macos")]
            shells: HashMap::new(),
            #[cfg(target_os = "macos")]
            leader_start: super::identity::read_process_starttime(group as u32),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn observe_shells(&mut self) -> bool {
        use super::identity::read_process_starttime as start;
        use crate::utils::process_image::provenance::process_parent;
        if self.leader_start.is_none() || self.leader_start != start(self.group as u32) {
            return false;
        }
        let mut pending = vec![self.group];
        let mut changed = false;
        while let Some(parent) = pending.pop() {
            let mut children = [0i32; 256];
            let size = std::mem::size_of_val(&children) as i32;
            if unsafe { libc::proc_listchildpids(parent, children.as_mut_ptr().cast(), size) } <= 0
            {
                continue;
            }
            for pid in children.into_iter().take_while(|&pid| pid > 1) {
                if unsafe { libc::getpgid(pid) } == self.group {
                    pending.push(pid);
                } else if unsafe { libc::getsid(pid) } == pid
                    && let Some(stamp) = start(pid as u32)
                    && shell(pid as u32)
                    && process_parent(pid as u32) == Ok(parent as u32)
                    && unsafe { libc::getpgid(parent) } == self.group
                {
                    changed |= self.shells.insert(pid as u32, stamp) != Some(stamp);
                }
            }
        }
        if changed {
            self.shells.retain(|pid, stamp| start(*pid) == Some(*stamp));
        }
        changed
    }

    #[cfg(target_os = "macos")]
    fn owns_shell(&self, pid: u32, _: u64) -> bool {
        self.shells.get(&pid).is_some_and(|stamp| {
            shell(pid) && super::identity::read_process_starttime(pid) == Some(*stamp)
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn owns_shell(&self, pid: u32, channel: u64) -> bool {
        use crate::utils::process_image::provenance::process_environ;
        shell(pid)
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

    pub(crate) fn end(&self) -> io::Result<bool> {
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            if !self.runs()? {
                return Ok(true);
            }
            #[cfg(target_os = "macos")]
            if self.group == self.session
                && let Some(start) = super::identity::read_process_starttime(self.group as u32)
                && Some(start) != self.leader_start
            {
                return Err(unreadable());
            }
            unsafe { libc::kill(-self.group, signal) };
            std::thread::sleep(Duration::from_secs(1));
        }
        self.runs().map(|runs| !runs)
    }

    pub(crate) fn runs(&self) -> io::Result<bool> {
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
