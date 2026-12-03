use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use uuid::Uuid;

use super::*;
use crate::domain::file_sync::fsync_parent_dir;
use crate::domain::lifecycle::InflightRestartMode;
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

const WAIT: Duration = Duration::from_secs(3);
const GUARD: &str = r#"
exec 3<>"$1"
printf 'ready\n'
exec >/dev/null
IFS= read -r start || exit
while IFS= read -r nonce <&3; do
    if [ "$nonce" = "$2" ]; then kill -KILL 0; fi
done
"#;

#[derive(Clone, Serialize, Deserialize)]
struct Generation {
    node: String,
    root: PathBuf,
    boot: Uuid,
    #[cfg(target_os = "linux")]
    pid_namespace: u64,
    generation: Uuid,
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
    owner: Generation,
    records: PathBuf,
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Default)]
struct State {
    blocked: bool,
    fences: usize,
    active: HashMap<Uuid, Active>,
}

struct Active {
    token: Arc<CancelToken>,
    discord_turn: bool,
    group_gone: bool,
    restart_requested: bool,
    owes_notice: bool,
}

static RUNTIME: OnceLock<io::Result<Runtime>> = OnceLock::new();

pub fn initialize(root: Option<&Path>, singleton: Option<&OwnedRuntimeRoot>) {
    if let Err(error) = RUNTIME.get_or_init(|| Runtime::boot(root, singleton)) {
        tracing::error!(%error, "agy --print ownership unavailable; execution held");
    }
}

impl Runtime {
    fn boot(root: Option<&Path>, singleton: Option<&OwnedRuntimeRoot>) -> io::Result<Self> {
        let root = root
            .filter(|root| singleton.is_some_and(|singleton| singleton.covers(root)))
            .ok_or_else(|| io::Error::other("agy --print ownership needs the runtime singleton"))?
            .canonicalize()?;
        let records = root.join("runtime/agy-print");
        match fs::DirBuilder::new().mode(0o700).create(&records) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        private_dir(&records)?;
        fsync_parent_dir(&records)?;
        let owner = Generation {
            node: command_output("/bin/hostname", &[])?.trim().to_owned(),
            root,
            boot: boot_id()?,
            #[cfg(target_os = "linux")]
            pid_namespace: fs::metadata("/proc/self/ns/pid")?.ino(),
            generation: Uuid::new_v4(),
        };
        let blocked = recover(&records, &owner)?;
        Ok(Self {
            owner,
            records,
            state: Mutex::new(State {
                blocked,
                ..State::default()
            }),
            changed: Notify::new(),
        })
    }
}

fn private_dir(path: &Path) -> io::Result<()> {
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

/// The caller can observe a numeric PGID, but only the FIFO reader can signal its group.
fn live_group(pgid: i32) -> io::Result<bool> {
    use crate::services::process::{ProcessGroupProbe, process_group_probe};
    match process_group_probe(pgid as u32) {
        ProcessGroupProbe::Gone => return Ok(false),
        ProcessGroupProbe::ProbeError => {
            return Err(io::Error::other("agy --print group probe failed"));
        }
        ProcessGroupProbe::Live => {}
    }
    let listing = command_output("/bin/ps", &["-ax", "-o", "pgid=,stat="])?;
    let pgid = pgid.to_string();
    Ok(listing.lines().any(|line| {
        let mut fields = line.split_whitespace();
        fields.next() == Some(&pgid) && fields.next().is_none_or(|state| !state.starts_with('Z'))
    }))
}

fn stop_group(path: &Path, record: &Record) -> io::Result<()> {
    if !live_group(record.pgid)? {
        return Ok(());
    }
    let mut fifo = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.join("stop"))?;
    let info = fifo.metadata()?;
    if !info.file_type().is_fifo()
        || (info.dev(), info.ino()) != (record.fifo_device, record.fifo_inode)
    {
        return Err(io::Error::other("agy --print FIFO identity mismatch"));
    }
    // The authenticated request fits in one atomic FIFO write.
    fifo.write_all(format!("{}\n", record.nonce).as_bytes())?;
    let start = Instant::now();
    while live_group(record.pgid)? {
        if start.elapsed() >= WAIT {
            return Err(io::Error::other("agy --print group still live"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn retire(path: &Path) -> io::Result<()> {
    let retired = path.with_file_name(format!(".retired-{}", Uuid::new_v4()));
    fs::rename(path, &retired)?;
    fsync_parent_dir(path)?;
    let _ = fs::remove_dir_all(retired);
    Ok(())
}

fn read_record(path: &Path) -> io::Result<Record> {
    private_dir(path)?;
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

fn recover(records: &Path, owner: &Generation) -> io::Result<bool> {
    let before = orphan_groups();
    let mut reaped = 0;
    let mut held = 0;
    let mut marked = Vec::new();
    for entry in fs::read_dir(records)? {
        let path = entry?.path();
        if path
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(b"."))
        {
            continue;
        }
        let result = (|| {
            let record = read_record(&path)?;
            if record.owner.node != owner.node || record.owner.root != owner.root {
                return Ok(false);
            }
            if record.owner.boot == owner.boot {
                #[cfg(target_os = "linux")]
                if record.owner.pid_namespace != owner.pid_namespace {
                    return Err(io::Error::other(
                        "agy --print PID namespace changed within this boot",
                    ));
                }
                marked.push(record.pgid);
                if record.owner.generation == owner.generation {
                    return Ok(false);
                }
                stop_group(&path, &record)?;
            }
            retire(&path)?;
            tracing::info!(
                node = owner.node, root = %owner.root.display(),
                previous_generation = %record.owner.generation, run = %record.nonce,
                "agy --print previous ownership retired"
            );
            Ok::<_, io::Error>(true)
        })();
        match result {
            Ok(true) => reaped += 1,
            Ok(false) => {}
            Err(error) => {
                held += 1;
                tracing::error!(%error, path = %path.display(), "agy --print ownership retained");
            }
        }
    }
    let after = orphan_groups();
    let unmarked = |groups: &[i32]| {
        groups
            .iter()
            .filter(|group| !marked.contains(group))
            .count()
    };
    tracing::info!(
        node = owner.node, root = %owner.root.display(), generation = %owner.generation,
        reaped, held, before_ppid1_agy_print = ?before.as_ref().ok().map(Vec::len),
        before_unmarked_ppid1_agy_print = ?before.as_deref().ok().map(unmarked),
        ppid1_agy_print = ?after.as_ref().ok().map(Vec::len),
        unmarked_ppid1_agy_print = ?after.as_deref().ok().map(unmarked),
        "agy --print boot recovery"
    );
    Ok(held != 0)
}

fn orphan_groups() -> io::Result<Vec<i32>> {
    #[cfg(target_os = "macos")]
    let columns = "ppid=,pgid=,stat=,ucomm=,args=";
    #[cfg(not(target_os = "macos"))]
    let columns = "ppid=,pgid=,stat=,comm=,args=";
    let listing = command_output("/bin/ps", &["-axww", "-o", columns])?;
    let mut groups = Vec::new();
    for line in listing.lines() {
        let mut fields = line.split_whitespace();
        let (Some("1"), Some(group), Some(state), Some(command)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let name = |arg: &str| arg.rsplit('/').next() == Some("agy");
        let argv0 = fields.next();
        if !state.starts_with('Z')
            && (name(command) || argv0.is_some_and(name))
            && fields.any(|arg| arg == "--print")
        {
            groups.push(group.parse().map_err(io::Error::other)?);
        }
    }
    Ok(groups)
}

pub(super) struct Group {
    path: PathBuf,
    record: Record,
    guardian: ReapingChild,
    runtime: Option<&'static Runtime>,
    stopped: bool,
}

impl Group {
    fn prepare(runtime: &Runtime) -> io::Result<Self> {
        let nonce = Uuid::new_v4();
        let stage = tempfile::Builder::new()
            .prefix(".stage-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&runtime.records)?;
        let fifo = stage.path().join("stop");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).map_err(io::Error::other)?;
        if unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let info = fs::symlink_metadata(&fifo)?;
        let mut guardian = Command::new("/bin/sh")
            .args(["-ec", GUARD, "agy-print-guardian"])
            .arg(&fifo)
            .arg(nonce.to_string())
            .env_clear()
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn_reaping()?;
        let mut ready = String::new();
        BufReader::new(guardian.stdout.take().expect("guardian readiness pipe"))
            .read_line(&mut ready)?;
        if ready != "ready\n" {
            return Err(io::Error::other("agy --print guardian failed readiness"));
        }
        let record = Record {
            owner: runtime.owner.clone(),
            nonce,
            pgid: guardian.id() as i32,
            fifo_device: info.dev(),
            fifo_inode: info.ino(),
        };
        let mut file = File::create(stage.path().join("owner.json"))?;
        serde_json::to_writer(&mut file, &record)?;
        file.sync_all()?;
        File::open(stage.path())?.sync_all()?;
        let path = runtime.records.join(nonce.to_string());
        fs::rename(stage.path(), &path)?;
        fsync_parent_dir(&path)?;
        writeln!(
            guardian.stdin.take().expect("guardian activation pipe"),
            "start"
        )?;
        Ok(Self {
            path,
            record,
            guardian,
            runtime: None,
            stopped: false,
        })
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        if !self.stopped {
            stop_group(&self.path, &self.record)?;
            let _ = self.guardian.wait()?;
            retire(&self.path)?;
            self.stopped = true;
            if let Some(runtime) = self.runtime {
                let mut state = runtime.state.lock().unwrap();
                let active = state
                    .active
                    .get_mut(&self.record.nonce)
                    .expect("owned launch");
                active.group_gone = true;
                if !active.owes_notice {
                    state.active.remove(&self.record.nonce);
                }
                runtime.changed.notify_waiters();
            }
        }
        Ok(())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            if let Some(runtime) = self.runtime {
                runtime.state.lock().unwrap().blocked = true;
            }
            tracing::error!(%error, path = %self.path.display(), "agy --print group termination unconfirmed");
        }
    }
}

pub(super) fn launch(
    command: &mut Command,
    cancel: &mut Option<Arc<CancelToken>>,
) -> Option<io::Result<(ReapingChild, Group)>> {
    let runtime = RUNTIME.get()?;
    Some((|| {
        let runtime = runtime
            .as_ref()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut state = runtime.state.lock().unwrap();
        if state.blocked || state.fences != 0 {
            return Err(io::Error::other(
                "agy --print execution held by ownership or shutdown",
            ));
        }
        let token = cancel
            .get_or_insert_with(|| Arc::new(CancelToken::new()))
            .clone();
        if token.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(io::Error::other("agy --print turn cancelled before launch"));
        }
        let mut group = match Group::prepare(runtime) {
            Ok(group) => group,
            Err(error) => {
                state.blocked = true;
                return Err(error);
            }
        };
        let child = command.process_group(group.record.pgid).spawn_reaping();
        state.active.insert(
            group.record.nonce,
            Active {
                token,
                discord_turn: child.is_ok() && DISCORD_TURN.try_with(|_| ()).is_ok(),
                group_gone: false,
                restart_requested: false,
                owes_notice: false,
            },
        );
        group.runtime = Some(runtime);
        drop(state);
        Ok((child?, group))
    })())
}

pub(super) struct Fence(&'static Runtime);

pub(super) fn fence() -> Option<Fence> {
    let runtime = RUNTIME.get()?.as_ref().ok()?;
    runtime.state.lock().unwrap().fences += 1;
    Some(Fence(runtime))
}

impl Fence {
    pub(super) async fn drain(&self) {
        {
            let mut state = self.0.state.lock().unwrap();
            for active in state.active.values_mut() {
                if active.restart_requested {
                    continue;
                }
                active.restart_requested = true;
                if active.discord_turn {
                    active.owes_notice = true;
                    active
                        .token
                        .set_restart_mode(Some(InflightRestartMode::DrainRestart));
                }
                active
                    .token
                    .publish_cancel_if_source_absent("agy_print_shutdown");
            }
        }
        loop {
            let changed = self.0.changed.notified();
            if self.0.state.lock().unwrap().active.is_empty() {
                return;
            }
            changed.await;
        }
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().fences -= 1;
    }
}

pub(super) fn owes_restart_notice(token: &CancelToken) -> bool {
    RUNTIME
        .get()
        .and_then(|runtime| runtime.as_ref().ok())
        .is_some_and(|runtime| {
            runtime
                .state
                .lock()
                .unwrap()
                .active
                .values()
                .any(|active| active.owes_notice && std::ptr::eq(active.token.as_ref(), token))
        })
}

pub(super) fn restart_notice_secured(token: &CancelToken) {
    if let Some(Ok(runtime)) = RUNTIME.get() {
        runtime.state.lock().unwrap().active.retain(|_, active| {
            if std::ptr::eq(active.token.as_ref(), token) {
                active.owes_notice = false;
                return !active.group_gone;
            }
            true
        });
        runtime.changed.notify_waiters();
    }
}

#[cfg(feature = "test-support")]
pub fn rescan_for_test() -> io::Result<bool> {
    let runtime = RUNTIME
        .get()
        .expect("initialized ownership")
        .as_ref()
        .unwrap();
    recover(&runtime.records, &runtime.owner)
}
