use std::collections::HashMap;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::identity::{ProcessIdentity, ProcessIdentityProbe, pid_is_zombie};
use super::reaping::output_within;

pub(crate) fn parents() -> io::Result<HashMap<u32, u32>> {
    let unreadable = || io::Error::other("process list is unreadable");
    let child = Command::new("/bin/ps")
        .args(["-eo", "pid=,ppid="])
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
    let processes = std::str::from_utf8(&output.stdout).map_err(|_| unreadable())?;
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

pub(crate) struct Detached(u32, ProcessIdentity);

impl Detached {
    pub(crate) fn runs(&self) -> bool {
        self.1.probe(self.0) != ProcessIdentityProbe::GoneOrReused && !pid_is_zombie(self.0)
    }

    pub(crate) fn signal(&self, force: bool) -> bool {
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        self.1.probe(self.0) == ProcessIdentityProbe::Same
            && unsafe { libc::kill(self.0 as i32, signal) } == 0
    }
}

pub(crate) fn detached(agent: u32) -> io::Result<Vec<Detached>> {
    let parents = parents()?;
    let mut owned = vec![agent];
    let mut read = 0;
    while let Some(&parent) = owned.get(read) {
        let children = parents.iter().filter(|(_, of)| **of == parent);
        owned.extend(children.map(|(pid, _)| *pid));
        read += 1;
    }
    let tools = owned.into_iter().skip(1);
    Ok(tools
        .filter(|pid| unsafe { libc::getpgid(*pid as i32) } != agent as i32)
        .map(|pid| Detached(pid, ProcessIdentity::capture(pid)))
        .collect())
}

pub(crate) fn end_group(group: u32, session: i32) -> io::Result<bool> {
    let group = i32::try_from(group).ok().filter(|group| *group > 1);
    let group = group.ok_or(io::ErrorKind::InvalidData)?;
    let left = || {
        let owned =
            |pid: i32| unsafe { libc::getpgid(pid) == group && libc::getsid(pid) == session };
        let runs = |pid: &u32| owned(*pid as i32) && !pid_is_zombie(*pid);
        parents().map(|parents| parents.keys().any(runs))
    };
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        if !left()? {
            return Ok(true);
        }
        unsafe { libc::kill(-group, signal) };
        std::thread::sleep(Duration::from_secs(1));
    }
    left().map(|left| !left)
}
