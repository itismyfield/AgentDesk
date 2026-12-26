use std::path::Path;

use super::selector::Role;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbsentKind {
    NoFile,
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unknown {
    SocketDirMissing,
    NotSocket,
    ForeignOwner,
    Connect(i32),
    NotLocalFilesystem,
    ProcessTable(String),
    HerdrProcess { pid: u32, role: Role },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presence {
    Present,
    Absent(AbsentKind),
    Unknown(Unknown),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Socket,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub kind: EntryKind,
    pub uid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrProcess {
    pub pid: u32,
    pub argv: Option<Vec<String>>,
    pub environ: Option<Vec<String>>,
}

pub trait PresenceOs {
    fn euid(&self) -> u32;
    fn entry(&self, path: &Path) -> std::io::Result<Entry>;
    fn is_dir(&self, path: &Path) -> bool;
    fn connect(&self, path: &Path) -> std::io::Result<()>;
    fn pause(&self);
    fn herdr_processes(&self) -> Result<Vec<HerdrProcess>, String>;
    fn local_filesystem(&self, dir: &Path) -> bool;
}

const CONFIRMATIONS: usize = 3;

pub fn classify(socket: &Path, os: &dyn PresenceOs) -> Presence {
    classify_except(socket, os, &[])
}

pub(crate) fn classify_except(socket: &Path, os: &dyn PresenceOs, excused: &[u32]) -> Presence {
    scan(socket, os, excused).0
}

fn scan(socket: &Path, os: &dyn PresenceOs, excused: &[u32]) -> (Presence, Vec<u32>) {
    let mut kind = AbsentKind::NoFile;
    for reading in 0..CONFIRMATIONS {
        if reading > 0 {
            os.pause();
        }
        match once(socket, os) {
            Ok(absent) => kind = absent,
            Err(other) => return (other, Vec::new()),
        }
    }
    let Some(dir) = socket.parent() else {
        return (Presence::Unknown(Unknown::SocketDirMissing), Vec::new());
    };
    if !os.local_filesystem(dir) {
        return (Presence::Unknown(Unknown::NotLocalFilesystem), Vec::new());
    }
    let processes = match os.herdr_processes() {
        Ok(processes) => processes,
        Err(why) => return (Presence::Unknown(Unknown::ProcessTable(why)), Vec::new()),
    };
    let mut launchers = Vec::new();
    for process in processes {
        let selection = match (&process.argv, &process.environ) {
            (Some(argv), Some(environ)) => super::selector::select(argv, environ),
            _ => super::selector::Selection {
                role: Role::Unknown,
                socket: None,
            },
        };
        let waited_out = selection.role == Role::Launcher && excused.contains(&process.pid);
        let selects = selection
            .socket
            .as_deref()
            .is_none_or(|path| same_socket(path, socket));
        if selection.role == Role::Other || waited_out || !selects {
            continue;
        }
        if selection.role != Role::Launcher {
            let role = selection.role;
            return (
                Presence::Unknown(Unknown::HerdrProcess {
                    pid: process.pid,
                    role,
                }),
                Vec::new(),
            );
        }
        launchers.push(process.pid);
    }
    match launchers.first() {
        Some(&pid) => {
            let role = Role::Launcher;
            (
                Presence::Unknown(Unknown::HerdrProcess { pid, role }),
                launchers,
            )
        }
        None => (Presence::Absent(kind), launchers),
    }
}

pub(crate) const GRACE_ROUNDS: usize = 30;

pub(crate) fn settle(socket: &Path, os: &dyn PresenceOs, rounds: usize) -> (Presence, Vec<u32>) {
    let (mut presence, excused) = scan(socket, os, &[]);
    if excused.is_empty() {
        return (presence, excused);
    }
    presence = classify_except(socket, os, &excused);
    if !matches!(presence, Presence::Absent(_)) {
        return (presence, excused);
    }
    for _ in 0..rounds {
        os.pause();
        presence = classify_except(socket, os, &excused);
        if !matches!(presence, Presence::Absent(_)) {
            return (presence, excused);
        }
    }
    (presence, excused)
}

fn once(socket: &Path, os: &dyn PresenceOs) -> Result<AbsentKind, Presence> {
    let unknown = |why| Err(Presence::Unknown(why));
    match os.entry(socket) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return match socket.parent().is_some_and(|dir| os.is_dir(dir)) {
                true => Ok(AbsentKind::NoFile),
                false => unknown(Unknown::SocketDirMissing),
            };
        }
        Err(error) => return unknown(Unknown::Connect(error.raw_os_error().unwrap_or(0))),
        Ok(entry) if entry.kind != EntryKind::Socket => return unknown(Unknown::NotSocket),
        Ok(entry) if entry.uid != os.euid() => return unknown(Unknown::ForeignOwner),
        Ok(_) => {}
    }
    match os.connect(socket) {
        Ok(()) => Err(Presence::Present),
        Err(error) => match error.raw_os_error() {
            Some(libc::ECONNREFUSED) => Ok(AbsentKind::Refused),
            Some(libc::ENOENT) => Ok(AbsentKind::NoFile),
            errno => unknown(Unknown::Connect(errno.unwrap_or(0))),
        },
    }
}

fn same_socket(a: &Path, b: &Path) -> bool {
    let resolve = |path: &Path| {
        let parent = path
            .parent()
            .map(|dir| std::fs::canonicalize(dir).unwrap_or(dir.into()));
        (parent, path.file_name().map(ToOwned::to_owned))
    };
    a == b || resolve(a) == resolve(b)
}

pub(crate) fn describe(presence: &Presence) -> String {
    match presence {
        Presence::Present => "present".into(),
        Presence::Absent(AbsentKind::NoFile) => "absent:no_file".into(),
        Presence::Absent(AbsentKind::Refused) => "absent:refused".into(),
        Presence::Unknown(why) => format!(
            "unknown:{}",
            match why {
                Unknown::SocketDirMissing => "socket_dir_missing".into(),
                Unknown::NotSocket => "not_a_socket".into(),
                Unknown::ForeignOwner => "socket_owned_by_another_user".into(),
                Unknown::Connect(errno) => format!("connect_errno_{errno}"),
                Unknown::NotLocalFilesystem => "not_a_local_filesystem".into(),
                Unknown::ProcessTable(_) => "process_table_unreadable".into(),
                Unknown::HerdrProcess { pid, role } => {
                    format!("herdr_process_{pid}_{}", format!("{role:?}").to_lowercase())
                }
            }
        ),
    }
}

pub(crate) fn table(
    ps: &str,
    euid: u32,
    me: u32,
    read: impl Fn(u32) -> (Option<Vec<String>>, Option<Vec<String>>),
) -> Vec<HerdrProcess> {
    ps.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: u32 = fields.next()?.parse().ok()?;
            let uid: u32 = fields.next()?.parse().ok()?;
            let stat = fields.next()?;
            let name = fields.collect::<Vec<_>>().join(" ");
            let live = !stat.starts_with('Z');
            (name == "herdr" && live && uid == euid && pid != me).then(|| {
                let (argv, environ) = read(pid);
                HerdrProcess { pid, argv, environ }
            })
        })
        .collect()
}

pub struct HostOs;

impl PresenceOs for HostOs {
    fn euid(&self) -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }
    fn entry(&self, path: &Path) -> std::io::Result<Entry> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let meta = std::fs::symlink_metadata(path)?;
        let kind = match meta.file_type().is_socket() {
            true => EntryKind::Socket,
            false => EntryKind::Other,
        };
        Ok(Entry {
            kind,
            uid: meta.uid(),
        })
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn connect(&self, path: &Path) -> std::io::Result<()> {
        std::os::unix::net::UnixStream::connect(path).map(drop)
    }
    fn pause(&self) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    fn herdr_processes(&self) -> Result<Vec<HerdrProcess>, String> {
        let output = std::process::Command::new("/bin/ps")
            .args(["-axo", "pid=,uid=,stat=,ucomm="])
            .env_clear()
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("ps exited {}", output.status));
        }
        use super::super::provenance::{process_argv, process_environ};
        Ok(table(
            &String::from_utf8_lossy(&output.stdout),
            self.euid(),
            std::process::id(),
            |pid| (process_argv(pid).ok(), process_environ(pid).ok()),
        ))
    }
    fn local_filesystem(&self, dir: &Path) -> bool {
        super::candidate::filesystem(dir).is_some_and(|kind| kind == "apfs")
    }
}
