//! One `agy acp` child per destination: its own process group, a child-only kill
//! token, and a `child.json` record so a restarted AgentDesk can clear an orphan.

use std::collections::HashSet;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::{fs, io};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::platform::apply_binary_resolution;
use crate::services::process::reaping::CommandReapExt;
use crate::services::process::stream_child::StreamChild;
use crate::services::process::{ProcessIdentity, configure_child_process_group};
use crate::services::provider::CancelToken;

use super::Launch;
use super::actor::Event;
use super::rpc;

pub(super) const RECORD: &str = "child.json";

pub(super) struct Owned {
    pub stdin: Option<ChildStdin>,
    pub transcript_profile: Option<PathBuf>,
    kill: Arc<CancelToken>,
}

impl Owned {
    /// Forced stop: the child-only token makes `StreamChild::wait` run its platform terminate.
    pub(super) fn terminate(&mut self) {
        self.stdin = None;
        self.kill.publish_cancel("agy_acp_terminate");
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    pid: u32,
    pgid: u32,
    starttime: Option<u128>,
    macos_lstart_hash: Option<u128>,
    conversation: Option<uuid::Uuid>,
}

/// Lines and exit are reported as `incarnation` events so a later child never reads them; the
/// actor removes the record on its own child's exit.
pub(super) fn spawn(
    launch: &Launch,
    record: Option<&Path>,
    incarnation: u64,
    events: Sender<Event>,
) -> Result<Owned, String> {
    let mut command = Command::new(&launch.program);
    if let Some(resolution) = &launch.resolution {
        apply_binary_resolution(&mut command, resolution);
    }
    configure_child_process_group(&mut command);
    for key in &launch.unset_env {
        command.env_remove(key);
    }
    command.envs(launch.env.iter().map(|(key, value)| (key, value)));
    crate::config::test_instance::environment::configure_child_command(&mut command)?;
    command.args(&launch.args);
    let transcript_profile = transcript_profile(&command);
    let mut child = command
        .current_dir(&launch.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn_reaping()
        .map_err(|error| format!("Failed to start agy acp: {error}"))?;
    let kill = Arc::new(CancelToken::new());
    let mut lifecycle = StreamChild::new(&child, Some(kill.clone()), None);
    let recorded = record.map(|path| write_record(path, child.id()));
    let (Some(stdout), None | Some(Ok(()))) = (child.stdout.take(), &recorded) else {
        lifecycle.terminate(&mut child);
        return Err(match recorded {
            Some(Err(error)) => format!("could not record the agy acp child: {error}"),
            _ => "agy acp stdout is not piped".into(),
        });
    };
    let stdin = child.stdin.take();
    let lines = events.clone();
    std::thread::spawn(move || {
        rpc::read_lines(BufReader::new(stdout), |inbound| {
            lines
                .send(Event::Line {
                    incarnation,
                    inbound,
                })
                .is_ok()
        });
        let _ = lines.send(Event::Eof { incarnation });
    });
    std::thread::spawn(move || {
        let _ = lifecycle.wait(&mut child);
        let _ = events.send(Event::Exited { incarnation });
    });
    Ok(Owned {
        stdin,
        transcript_profile,
        kill,
    })
}

fn transcript_profile(command: &Command) -> Option<PathBuf> {
    if !command.get_args().eq(super::ACP_ARGS) {
        return None;
    }
    let child_env = |key: &str| match command.get_envs().find(|(name, _)| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(key)
        } else {
            *name == key
        }
    }) {
        Some((_, value)) => value.map(ToOwned::to_owned),
        None if crate::config::test_instance::requested() => None,
        None => std::env::var_os(key),
    };
    if ["GEMINI_HOME", "GEMINI_CLI_HOME"]
        .into_iter()
        .any(|key| child_env(key).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = PathBuf::from(child_env(home_key)?);
    home.is_absolute().then(|| home.join(".gemini"))
}

fn write_record(path: &Path, pid: u32) -> Result<(), String> {
    let identity = ProcessIdentity::capture(pid);
    let body = serde_json::to_string(&Record {
        pid,
        pgid: pid,
        starttime: identity.persisted_starttime(),
        macos_lstart_hash: identity.persisted_macos_lstart_hash(),
        conversation: None,
    })
    .map_err(|error| error.to_string())?;
    crate::domain::atomic_write::prepare(path, &body)
        .and_then(|prepared| prepared.publish())
        .map(drop)
        .map_err(|error| format!("{error:?}"))
}

pub(super) fn record_session(path: &Path, conversation: uuid::Uuid) -> std::io::Result<()> {
    let mut record = read_record(path)?;
    record.conversation = Some(conversation);
    let body = serde_json::to_string(&record)?;
    crate::domain::atomic_write::prepare(path, &body)
        .and_then(|prepared| prepared.publish())
        .map(drop)
        .map_err(|error| std::io::Error::other(format!("{error:?}")))
}

fn read_record(path: &Path) -> std::io::Result<Record> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
    }
    Ok(serde_json::from_reader(file.take(4097))?)
}

fn recorded_conversation(path: &Path) -> std::io::Result<Option<uuid::Uuid>> {
    let record = read_record(path)?;
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    if record.pid == 0
        || record.pgid == 0
        || record.pgid > i32::MAX as u32
        || record.pid > i32::MAX as u32
    {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use crate::services::process::{
            ProcessGroupProbe, ProcessIdentity, ProcessIdentityProbe, process_group_probe,
        };
        let identity = ProcessIdentity::from_persisted(record.starttime, record.macos_lstart_hash);
        if identity.probe(record.pid) == ProcessIdentityProbe::GoneOrReused
            && process_group_probe(record.pgid) == ProcessGroupProbe::Gone
        {
            return Ok(None);
        }
    }
    record
        .conversation
        .filter(|id| !id.is_nil())
        .map(Some)
        .ok_or_else(invalid)
}

pub(super) fn forget(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("could not remove {}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Clears a crashed predecessor before this destination's first spawn. `Err` keeps
/// the record and holds the spawn; the next input judges again.
pub(super) fn sweep_recorded(path: &Path) -> Result<(), String> {
    let body = match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        Ok(body) => body,
    };
    let Ok(record) = serde_json::from_slice::<Record>(&body) else {
        tracing::warn!(path = %path.display(), "unreadable agy acp child record removed");
        return forget(path);
    };
    tracing::info!(pid = record.pid, pgid = record.pgid, starttime = ?record.starttime, lstart = ?record.macos_lstart_hash, "agy acp child record found before spawn");
    // Windows: the dcserver job closed the tree; a recorded PID cannot be verified, so no signal.
    #[cfg(unix)]
    sweep_group(&record)?;
    forget(path)
}

#[cfg(unix)]
fn sweep_group(record: &Record) -> Result<(), String> {
    use crate::services::process::{
        ProcessGroupProbe as Group, ProcessIdentityProbe as Leader, kill_pid_tree,
        kill_pid_tree_if_identity_matches, process_group_probe, unix_process_presence,
    };
    use std::time::Duration;
    let identity = ProcessIdentity::from_persisted(record.starttime, record.macos_lstart_hash);
    match identity.probe(record.pid) {
        Leader::Same => {
            kill_pid_tree_if_identity_matches(record.pid, identity);
        }
        Leader::GoneOrReused => match unix_process_presence(record.pid) {
            // A live group keeps its number from being reissued, so it is still the old child's.
            Group::Gone if process_group_probe(record.pgid) == Group::Live => {
                kill_pid_tree(record.pgid)
            }
            Group::Gone => {}
            // A reused PID means the old group had already vanished.
            Group::Live => return Ok(()),
            Group::ProbeError => return Err("could not probe the previous agy process".into()),
        },
        Leader::ProbeError => return Err("could not verify the previous agy process".into()),
    }
    crate::services::process::reaping::wait_for_group_exit(
        Duration::from_secs(2),
        Duration::from_millis(50),
        || Ok(process_group_probe(record.pgid) != Group::Gone),
    )
    .map_err(|_| "the previous agy process group is still alive".into())
}

fn optional_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).map(Some),
        Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn live_conversation_ids(runtime_root: &Path) -> io::Result<HashSet<Uuid>> {
    if optional_directory(runtime_root)?.is_none() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    let mut ids = HashSet::new();
    for entry in optional_directory(&runtime_root.join("agy_acp"))?
        .into_iter()
        .flatten()
    {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.parse::<u64>().is_ok())
        {
            continue;
        }
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        let path = entry.path().join(RECORD);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                ids.extend(recorded_conversation(&path)?);
                Ok(())
            }
            Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }?;
    }
    Ok(ids)
}
