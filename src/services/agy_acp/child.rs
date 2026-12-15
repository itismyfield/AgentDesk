//! One `agy acp` child per destination: its own process group, a child-only kill
//! token, and a `child.json` record so a restarted AgentDesk can clear an orphan.

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::services::platform::apply_binary_resolution;
use crate::services::process::configure_child_process_group;
use crate::services::process::reaping::CommandReapExt;
use crate::services::process::stream_child::StreamChild;
use crate::services::provider::CancelToken;

use super::Launch;
use super::actor::Event;
use super::child_record::write_record;
use super::rpc;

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
