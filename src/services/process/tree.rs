use std::collections::HashMap;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::pid_is_zombie;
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
        let member = |pid: &u32| {
            let id = *pid as i32;
            unsafe { libc::getpgid(id) == self.group && libc::getsid(id) == self.session }
            &&!pid_is_zombie(*pid)
        };
        Ok(self.group > 1 && parents()?.keys().any(member))
    }
}
