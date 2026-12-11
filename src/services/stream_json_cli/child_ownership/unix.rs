use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::file_sync::fsync_parent_dir;
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::process::{
    ProcessGroupProbe, process_group_probe,
    reaping::{CommandReapExt, ReapingChild, wait_for_group_exit},
};
use crate::services::provider::{CancelToken, cancel_requested};

const EXIT_CAP: Duration = Duration::from_secs(3);

// The guardian is the group leader and stays in that group until it dies.
// EOF before activation means the daemon never admitted a provider to the group.
const GUARDIAN: &str = r#"
exec 3<>"$1"
printf R
exec >/dev/null
IFS= read -r start || exit 0
while IFS= read -r nonce <&3; do
    if [ "$nonce" = "$2" ]; then kill -KILL 0; fi
done
"#;

#[derive(Clone, Serialize, Deserialize)]
struct Generation {
    root: PathBuf,
    node: String,
    boot: Uuid,
    #[cfg(target_os = "linux")]
    pid_namespace: u64,
    #[serde(rename = "generation")]
    id: Uuid,
}

#[derive(Serialize, Deserialize)]
struct Record {
    owner: Generation,
    nonce: Uuid,
    pgid: i32,
    fifo_device: u64,
    fifo_inode: u64,
}

struct Runtime {
    generation: Generation,
    directory: PathBuf,
    held: AtomicBool,
    _singleton: OwnedRuntimeRoot,
}

static RUNTIME: OnceLock<io::Result<Runtime>> = OnceLock::new();

#[derive(Default)]
struct Fence {
    turns: Mutex<Turns>,
    drained: tokio::sync::Notify,
}

static FENCE: LazyLock<Fence> = LazyLock::new(Fence::default);

#[derive(Default)]
struct Turns {
    closed: bool,
    restart_fences: usize,
    active: HashMap<Uuid, Arc<CancelToken>>,
    unsettled: bool,
}

impl Turns {
    fn is_closed(&self) -> bool {
        self.closed || self.restart_fences != 0
    }
}

pub(super) struct Admission {
    id: Uuid,
    pub(super) unsettled: bool,
}

impl Drop for Admission {
    fn drop(&mut self) {
        let mut turns = FENCE.turns.lock().unwrap();
        turns.unsettled |= turns.is_closed() && self.unsettled;
        turns.active.remove(&self.id);
        if turns.active.is_empty() {
            FENCE.drained.notify_waiters();
        }
    }
}

impl Turns {
    fn admit(&mut self, token: &Arc<CancelToken>) -> Admission {
        let id = Uuid::new_v4();
        self.active.insert(id, token.clone());
        Admission {
            id,
            unsettled: false,
        }
    }
}

pub(super) fn admit(cancel: &mut Option<Arc<CancelToken>>) -> io::Result<Option<Admission>> {
    let Some(Ok(_)) = RUNTIME.get() else {
        return Ok(None);
    };
    let mut turns = FENCE.turns.lock().unwrap();
    if turns.is_closed() {
        return Err(shutting_down());
    }
    let token = cancel.get_or_insert_with(|| Arc::new(CancelToken::new()));
    Ok(Some(turns.admit(token)))
}

/// Spawns a daemon-owned group leader only while the fence is open; shutdown and restart cancel
/// `cancel` and wait until the returned admission drops.
pub(super) fn spawn_daemon_child(
    command: &mut Command,
    cancel: &Arc<CancelToken>,
) -> io::Result<(std::process::Child, Admission)> {
    let mut turns = FENCE.turns.lock().unwrap();
    if turns.is_closed() {
        return Err(io::Error::other("daemon child groups are shutting down"));
    }
    if cancel_requested(Some(cancel)) {
        return Err(io::Error::other("daemon child cancelled before launch"));
    }
    let admission = turns.admit(cancel);
    let child = command.process_group(0).spawn()?;
    Ok((child, admission))
}

pub(super) async fn shutdown() -> io::Result<()> {
    FENCE.turns.lock().unwrap().closed = true;
    cancel_and_drain("sigterm").await
}

/// Keeps daemon child groups fenced until the restart attempt exits or rolls back.
pub struct RestartDrain(());

impl Drop for RestartDrain {
    fn drop(&mut self) {
        FENCE.turns.lock().unwrap().restart_fences -= 1;
    }
}

pub async fn drain_for_restart() -> io::Result<RestartDrain> {
    FENCE.turns.lock().unwrap().restart_fences += 1;
    let drain = RestartDrain(());
    cancel_and_drain("deferred-restart").await?;
    Ok(drain)
}

async fn cancel_and_drain(source: &str) -> io::Result<()> {
    let active: Vec<_> = FENCE
        .turns
        .lock()
        .unwrap()
        .active
        .values()
        .cloned()
        .collect();
    for token in active {
        token.publish_cancel_if_source_absent(source);
    }

    loop {
        let drained = FENCE.drained.notified();
        {
            let turns = FENCE.turns.lock().unwrap();
            if turns.active.is_empty() {
                let held = matches!(RUNTIME.get(), Some(Ok(runtime)) if runtime.held.load(Ordering::Acquire));
                if held || turns.unsettled {
                    return Err(io::Error::other(
                        "agy --print shutdown settlement unconfirmed",
                    ));
                }
                return Ok(());
            }
        }
        drained.await;
    }
}

fn shutting_down() -> io::Error {
    io::Error::other("agy --print is shutting down")
}

pub fn initialize(root: Option<&Path>, singleton: Option<&OwnedRuntimeRoot>) {
    initialize_with_node(root, singleton, || {
        Ok(command_output("/bin/hostname", &[])?.trim().to_owned())
    });
}

pub(in crate::services::stream_json_cli) fn initialize_with_node(
    root: Option<&Path>,
    singleton: Option<&OwnedRuntimeRoot>,
    node: impl FnOnce() -> io::Result<String>,
) {
    if let Err(error) = RUNTIME.get_or_init(|| Runtime::boot(root, singleton, node)) {
        tracing::error!(%error, "agy --print ownership unavailable; execution held");
    }
}

impl Runtime {
    fn boot(
        root: Option<&Path>,
        singleton: Option<&OwnedRuntimeRoot>,
        node: impl FnOnce() -> io::Result<String>,
    ) -> io::Result<Self> {
        let (Some(root), Some(singleton)) = (root, singleton) else {
            return Err(io::Error::other("agy --print needs a runtime singleton"));
        };
        if !singleton.covers(root) {
            return Err(io::Error::other(
                "agy --print root does not match the singleton",
            ));
        }
        let root = root.canonicalize()?;
        let directory = root.join("runtime/agy-print");
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        verify_private_directory(&directory)?;
        fsync_parent_dir(&directory)?;

        let generation = Generation {
            root,
            node: node()?,
            boot: boot_id()?,
            #[cfg(target_os = "linux")]
            pid_namespace: fs::metadata("/proc/self/ns/pid")?.ino(),
            id: Uuid::new_v4(),
        };
        let held = recover(&directory, &generation)?;
        Ok(Self {
            generation,
            directory,
            held: AtomicBool::new(held),
            _singleton: singleton.clone(),
        })
    }
}

fn verify_private_directory(path: &Path) -> io::Result<()> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.mode() & 0o077 != 0 || info.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "agy --print ownership directory is not private",
        ));
    }
    Ok(())
}

fn command_output(program: &str, args: &[&str]) -> io::Result<String> {
    let output = Command::new(program).args(args).env_clear().output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{program} exited with {}",
            output.status
        )));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

fn boot_id() -> io::Result<Uuid> {
    #[cfg(target_os = "linux")]
    let value = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    #[cfg(target_os = "macos")]
    let value = command_output("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"])?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let value = String::new();
    Uuid::parse_str(value.trim()).map_err(io::Error::other)
}

fn recover(directory: &Path, current: &Generation) -> io::Result<bool> {
    let before = orphaned_print_groups();
    let mut selected = Vec::new();
    let (mut retired, mut held) = (0, 0);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().as_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        let result = (|| {
            let record = read_record(&path)?;
            let previous = &record.owner;
            if previous.root != current.root
                || previous.node != current.node
                || previous.id == current.id
            {
                return Ok(false);
            }
            if previous.boot == current.boot {
                #[cfg(target_os = "linux")]
                if previous.pid_namespace != current.pid_namespace {
                    return Err(io::Error::other(
                        "agy --print PID namespace changed within this boot",
                    ));
                }
                selected.push(record.pgid);
                stop_group(&path, &record)?;
            }
            retire(&path)?;
            tracing::info!(generation = %previous.id, run = %record.nonce, "agy --print ownership retired");
            Ok::<_, io::Error>(true)
        })();
        match result {
            Ok(true) => retired += 1,
            Ok(false) => {}
            Err(error) => {
                held += 1;
                tracing::error!(%error, path = %path.display(), "agy --print ownership retained");
            }
        }
    }
    let after = orphaned_print_groups();
    let unmarked = |groups: &[i32]| {
        groups
            .iter()
            .filter(|group| !selected.contains(group))
            .count()
    };
    tracing::info!(
        node = %current.node, root = %current.root.display(), generation = %current.id,
        retired, held, before_ppid1_agy_print = ?before.as_ref().ok().map(Vec::len),
        before_unmarked_ppid1_agy_print = ?before.as_deref().ok().map(unmarked),
        ppid1_agy_print = ?after.as_ref().ok().map(Vec::len),
        unmarked_ppid1_agy_print = ?after.as_deref().ok().map(unmarked),
        "agy --print boot recovery"
    );
    Ok(held != 0)
}

fn read_record(path: &Path) -> io::Result<Record> {
    verify_private_directory(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.join("owner.json"))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(
            "agy --print ownership record is not a file",
        ));
    }
    let record: Record = serde_json::from_reader(file)?;
    if record.pgid <= 1
        || path.file_name().and_then(|name| name.to_str()) != Some(&record.nonce.to_string())
    {
        return Err(io::Error::other(
            "agy --print ownership record identity mismatch",
        ));
    }
    Ok(record)
}

fn retire(path: &Path) -> io::Result<()> {
    let tombstone = path.with_file_name(format!(".retired-{}", Uuid::new_v4()));
    fs::rename(path, &tombstone)?;
    fsync_parent_dir(path)?;
    let _ = fs::remove_dir_all(tombstone);
    Ok(())
}

fn stop_group(path: &Path, record: &Record) -> io::Result<()> {
    if !group_is_live(record.pgid)? {
        return Ok(());
    }
    // Only the guardian may signal its own group. The persisted PGID is a probe, not a target.
    let fifo = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.join("stop"));
    let mut fifo = match fifo {
        Err(error) if error.raw_os_error() == Some(libc::ENXIO) && !group_is_live(record.pgid)? => {
            return Ok(());
        }
        result => result?,
    };
    let metadata = fifo.metadata()?;
    if !metadata.file_type().is_fifo()
        || (metadata.dev(), metadata.ino()) != (record.fifo_device, record.fifo_inode)
    {
        return Err(io::Error::other("agy --print FIFO identity mismatch"));
    }
    // A UUID plus newline fits in one atomic FIFO write.
    fifo.write_all(format!("{}\n", record.nonce).as_bytes())?;
    wait_for_group_exit(EXIT_CAP, Duration::from_millis(25), || {
        group_is_live(record.pgid)
    })
}

fn group_is_live(pgid: i32) -> io::Result<bool> {
    match process_group_probe(pgid as u32) {
        ProcessGroupProbe::Gone => return Ok(false),
        ProcessGroupProbe::ProbeError => {
            return Err(io::Error::other("agy --print group probe failed"));
        }
        ProcessGroupProbe::Live => {}
    }
    // A killed orphan may remain a zombie until its new parent reaps it.
    let listing = command_output("/bin/ps", &["-ax", "-o", "pgid=,stat="])?;
    let pgid = pgid.to_string();
    Ok(listing.lines().any(|line| {
        let mut fields = line.split_whitespace();
        fields.next() == Some(pgid.as_str())
            && fields.next().is_none_or(|state| !state.starts_with('Z'))
    }))
}

fn orphaned_print_groups() -> io::Result<Vec<i32>> {
    #[cfg(target_os = "macos")]
    let columns = "ppid=,pgid=,stat=,ucomm=,args=";
    #[cfg(not(target_os = "macos"))]
    let columns = "ppid=,pgid=,stat=,comm=,args=";
    let listing = command_output("/bin/ps", &["-axww", "-o", columns])?;
    let mut groups = Vec::new();
    for line in listing.lines() {
        let mut fields = line.split_whitespace();
        let (Some("1"), Some(group), Some(state), Some(command), Some(argv0)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let is_agy = |name: &str| name.rsplit('/').next() == Some("agy");
        if !state.starts_with('Z')
            && (is_agy(command) || is_agy(argv0))
            && fields.any(|arg| arg == "--print")
        {
            groups.push(group.parse().map_err(io::Error::other)?);
        }
    }
    Ok(groups)
}

pub(super) struct Guardian {
    path: Option<PathBuf>,
    record: Record,
    child: ReapingChild,
    runtime: &'static Runtime,
}

impl Guardian {
    fn start(runtime: &'static Runtime) -> io::Result<Self> {
        let nonce = Uuid::new_v4();
        let stage = tempfile::Builder::new()
            .prefix(".stage-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&runtime.directory)?;
        let fifo = stage.path().join("stop");
        let name = CString::new(fifo.as_os_str().as_bytes()).map_err(io::Error::other)?;
        if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let info = fs::symlink_metadata(&fifo)?;
        let child = Command::new("/bin/sh")
            .args(["-ec", GUARDIAN, "agy-print-guardian"])
            .arg(&fifo)
            .arg(nonce.to_string())
            .env_clear()
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn_reaping()?;

        Self::activate(runtime, stage.path(), nonce, &info, child).inspect_err(|_| {
            // The guardian's group exists and its exit has not been confirmed.
            runtime.held.store(true, Ordering::Release);
        })
    }

    fn activate(
        runtime: &'static Runtime,
        stage: &Path,
        nonce: Uuid,
        info: &fs::Metadata,
        mut child: ReapingChild,
    ) -> io::Result<Self> {
        let mut ready_pipe = child.stdout.take().expect("guardian readiness pipe");
        let mut poll = libc::pollfd {
            fd: ready_pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&mut poll, 1, EXIT_CAP.as_millis() as i32) } {
            -1 => return Err(io::Error::last_os_error()),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "agy --print guardian did not start",
                ));
            }
            _ => {}
        }
        let mut ready = [0];
        ready_pipe.read_exact(&mut ready)?;
        if ready != [b'R'] {
            return Err(io::Error::other("agy --print guardian failed readiness"));
        }

        let record = Record {
            owner: runtime.generation.clone(),
            nonce,
            pgid: child.id() as i32,
            fifo_device: info.dev(),
            fifo_inode: info.ino(),
        };
        let owner_path = stage.join("owner.json");
        let mut file = File::create(&owner_path)?;
        serde_json::to_writer(&mut file, &record)?;
        file.sync_all()?;
        fsync_parent_dir(&owner_path)?;
        let path = runtime.directory.join(nonce.to_string());
        fs::rename(stage, &path)?;
        fsync_parent_dir(&path)?;
        writeln!(
            child.stdin.take().expect("guardian activation pipe"),
            "start"
        )?;

        Ok(Self {
            path: Some(path),
            record,
            child,
            runtime,
        })
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        if let Some(path) = &self.path {
            stop_group(path, &self.record)?;
            self.child.wait()?;
            retire(path)?;
            self.path = None;
        }
        Ok(())
    }
}

impl Drop for Guardian {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            self.runtime.held.store(true, Ordering::Release);
            tracing::error!(%error, path = ?self.path, "agy --print group termination unconfirmed");
        }
    }
}

pub(super) fn spawn(
    command: &mut Command,
    cancel: Option<&CancelToken>,
) -> Option<io::Result<(ReapingChild, Guardian)>> {
    let runtime = RUNTIME.get()?;
    Some((|| {
        let runtime = runtime
            .as_ref()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let turns = FENCE.turns.lock().unwrap();
        if turns.is_closed() {
            return Err(shutting_down());
        }
        if runtime.held.load(Ordering::Acquire) {
            return Err(io::Error::other("agy --print ownership is held"));
        }
        if cancel_requested(cancel) {
            return Err(io::Error::other("agy --print turn cancelled before launch"));
        }
        let guardian = Guardian::start(runtime)?;
        let child = command
            .process_group(guardian.record.pgid)
            .spawn_reaping()?;
        drop(turns);
        Ok((child, guardian))
    })())
}
