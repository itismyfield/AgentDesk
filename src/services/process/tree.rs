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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Tool(u32, ProcessIdentity);

impl Tool {
    fn runs(&self) -> bool {
        self.1.probe(self.0) != ProcessIdentityProbe::GoneOrReused && !pid_is_zombie(self.0)
    }

    fn signal(&self, force: bool) -> bool {
        self.1.probe(self.0) == ProcessIdentityProbe::Same
            && unsafe { libc::kill(self.0 as i32, ending(force)) } == 0
    }
}

fn ending(force: bool) -> i32 {
    if force { libc::SIGKILL } else { libc::SIGTERM }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Owned {
    group: i32,
    session: i32,
    tools: Vec<Tool>,
}

impl Owned {
    pub(crate) fn of(agent: u32) -> Self {
        Self {
            group: agent as i32,
            session: unsafe { libc::getsid(0) },
            tools: Vec::new(),
        }
    }

    fn holds(&self, pid: u32) -> bool {
        let pid = pid as i32;
        self.group > 1
            && (pid == self.group || unsafe { libc::getpgid(pid) } == self.group)
            && unsafe { libc::getsid(pid) } == self.session
    }

    pub(crate) fn follow(&mut self) -> io::Result<bool> {
        let parents = parents()?;
        let known = self.tools.len();
        self.tools.retain(Tool::runs);
        let kept = self.tools.len();
        let mut owned: Vec<u32> = parents.keys().copied().collect();
        owned.retain(|pid| self.holds(*pid));
        owned.extend(self.tools.iter().map(|tool| tool.0));
        let mut read = 0;
        while let Some(&parent) = owned.get(read) {
            for (&pid, _) in parents.iter().filter(|(_, of)| **of == parent) {
                if !owned.contains(&pid) {
                    owned.push(pid);
                    let tool = Tool(pid, ProcessIdentity::capture(pid));
                    if tool.1.has_baseline() && tool.runs() {
                        self.tools.push(tool);
                    }
                }
            }
            read += 1;
        }
        Ok(kept != known || self.tools.len() != kept)
    }

    pub(crate) fn signal_tools(&self, force: bool) -> bool {
        self.tools.iter().filter(|tool| tool.signal(force)).count() != 0
    }

    pub(crate) fn tools_run(&self) -> bool {
        self.tools.iter().any(Tool::runs)
    }

    pub(crate) fn end(&mut self) -> io::Result<bool> {
        for force in [false, true] {
            self.follow()?;
            let grouped = self.group_runs()?;
            if !grouped && !self.tools_run() {
                return Ok(true);
            }
            if grouped {
                unsafe { libc::kill(-self.group, ending(force)) };
            }
            self.signal_tools(force);
            std::thread::sleep(Duration::from_secs(1));
        }
        Ok(!self.group_runs()? && !self.tools_run())
    }

    fn group_runs(&self) -> io::Result<bool> {
        let runs = |pid: &u32| self.holds(*pid) && !pid_is_zombie(*pid);
        parents().map(|parents| parents.keys().any(runs))
    }
}
