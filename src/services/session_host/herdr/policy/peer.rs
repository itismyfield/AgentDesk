//! Typed peer observations are verified without consulting AgentDesk's own HOME or PATH.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::super::contract::{ServerHello, ServerWitness};
use super::super::model::supported_herdr_server;
use super::super::provenance::{self, PeerToken, ProcessStart, StartIdentity};
use super::PeerSource;
use super::Unverified;
use super::file::{self, FileToken};

#[path = "loaded_image.rs"]
mod loaded_image;
pub(crate) use loaded_image::{LoadedImage, SUPPORTED};

/// Match this process's mapped executable and generation to the already pinned image token.
pub fn verify_current_image(checker: &FileToken) -> Result<(), Unverified> {
    let pid = std::process::id();
    let start = provenance::process_start(pid).map_err(|_| Unverified::Peer)?;
    #[cfg(target_os = "macos")]
    let generation = || {
        let (stream, _peer) =
            std::os::unix::net::UnixStream::pair().map_err(|_| Unverified::Peer)?;
        provenance::socket_peer_token(&stream)
            .filter(|token| token.pid == pid)
            .ok_or(Unverified::Changed)
    };
    #[cfg(target_os = "macos")]
    let before = Some(generation()?);
    #[cfg(not(target_os = "macos"))]
    let before = None;
    let loaded = loaded_image::for_process(pid, &start, before.as_ref())?;
    #[cfg(target_os = "macos")]
    if Some(generation()?) != before {
        return Err(Unverified::Changed);
    }
    if !loaded.matches(checker) {
        return Err(Unverified::Identity);
    }
    checker.fast_unchanged()
}

#[cfg(target_os = "macos")]
pub fn verify_current_release_image(checker: &FileToken) -> Result<(), Unverified> {
    if !loaded_image::for_current_release()?.matches(checker) {
        return Err(Unverified::Identity);
    }
    checker.fast_unchanged()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PeerEnvironment {
    pub home: Vec<String>,
    pub xdg_config_home: Vec<String>,
    pub herdr_config_path: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExecutableImage {
    pub checker: PathBuf,
    pub checker_token: FileToken,
    /// This must identify the loaded image, rather than only statting its pathname; a refusal
    /// keeps its reason for diagnostics.
    pub loaded: Result<LoadedImage, Unverified>,
}

pub(crate) struct PeerObservation {
    pub expected_socket: PathBuf,
    pub socket_dir: (u64, u64),
    pub hello: ServerHello,
    /// Reread after the environment and loaded-image observations.
    pub current: ServerWitness,
    pub process: ProcessStart,
    pub environment: PeerEnvironment,
    pub executable: ExecutableImage,
}

#[derive(Debug, Clone, Eq)]
pub struct PeerSnapshot {
    pub witness: ServerWitness,
    pub socket_dir: (u64, u64),
    pub started: SystemTime,
    pub home: PathBuf,
    pub config: PathBuf,
    pub checker: PathBuf,
    pub image: FileToken,
}

impl PartialEq for PeerSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.witness == other.witness
            && self.socket_dir == other.socket_dir
            && self.home == other.home
            && self.config == other.config
            && self.checker == other.checker
            && self.image == other.image
    }
}

pub(crate) fn validate(observed: PeerObservation) -> Result<PeerSnapshot, Unverified> {
    let PeerObservation {
        expected_socket,
        socket_dir,
        hello,
        current,
        process,
        environment,
        executable,
    } = observed;
    if !supported_herdr_server(&hello.version, hello.protocol) {
        tracing::warn!(socket = %expected_socket.display(), version = %hello.version,
            protocol = hello.protocol, "herdr user-default server version or protocol unsupported");
        return Err(Unverified::Unsupported);
    }
    if hello.witness != current
        || hello.witness.socket != expected_socket
        || process.identity != hello.witness.start
        || hello.started > hello.connected_at
        || hello.witness.pid == 0
        || !hello.witness.socket.is_absolute()
    {
        return Err(Unverified::Peer);
    }
    if !match hello.witness.start {
        StartIdentity::Darwin { seconds, micros } => seconds != 0 && micros < 1_000_000,
        StartIdentity::LinuxTicks(ticks) => ticks != 0,
    } {
        return Err(Unverified::Peer);
    }
    let home = absolute(&environment.home)?.ok_or(Unverified::Peer)?;
    let default = home.join(".config/herdr/config.toml");
    let xdg = absolute(&environment.xdg_config_home)?;
    let explicit = absolute(&environment.herdr_config_path)?;
    if xdg
        .as_ref()
        .is_some_and(|path| path.join("herdr/config.toml") != default)
        || explicit.as_ref().is_some_and(|path| path != &default)
    {
        return Err(Unverified::Ambiguous);
    }
    let image = executable.checker_token;
    let loaded = executable.loaded?;
    if !executable.checker.is_absolute()
        || executable.checker.as_path() != image.logical_path()
        || !loaded.matches(&image)
    {
        return Err(Unverified::Identity);
    }
    image.fast_unchanged()?;
    Ok(PeerSnapshot {
        witness: hello.witness,
        socket_dir,
        started: hello.started.min(process.wall_clock),
        home,
        config: default,
        checker: executable.checker,
        image,
    })
}

/// Synchronous OS reads belong to the async owner's blocking task, never the gate.
pub(crate) struct SocketPeerSource {
    hello: Box<dyn Fn() -> Result<ServerHello, Unverified> + Send + Sync>,
    witness: Box<dyn Fn() -> Result<ServerWitness, Unverified> + Send + Sync>,
    /// The peer's exec generation, read before and after the snapshot where the OS offers it.
    generation: Box<dyn Fn() -> Result<Option<PeerToken>, Unverified> + Send + Sync>,
    expected_socket: PathBuf,
    checker: Mutex<Option<FileToken>>,
}

impl SocketPeerSource {
    pub(crate) fn new(
        expected_socket: PathBuf,
        hello: impl Fn() -> Result<ServerHello, Unverified> + Send + Sync + 'static,
        witness: impl Fn() -> Result<ServerWitness, Unverified> + Send + Sync + 'static,
    ) -> Self {
        Self {
            hello: Box::new(hello),
            witness: Box::new(witness),
            generation: Box::new(|| Ok(None)),
            expected_socket,
            checker: Mutex::new(None),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn with_generation(
        self,
        generation: impl Fn() -> Result<PeerToken, Unverified> + Send + Sync + 'static,
    ) -> Self {
        Self {
            generation: Box::new(move || generation().map(Some)),
            ..self
        }
    }
}

impl PeerSource for SocketPeerSource {
    fn snapshot(&self) -> Result<PeerSnapshot, Unverified> {
        let (resolved_socket, socket_dir) = socket_directory(&self.expected_socket)?;
        let before = (self.generation)()?;
        let hello = (self.hello)()?;
        let pid = hello.witness.pid;
        let process = provenance::process_start(pid).map_err(|_| Unverified::Peer)?;
        let entries = provenance::process_environ(pid).map_err(|_| Unverified::Peer)?;
        let values = |key: &str| {
            let prefix = format!("{key}=");
            entries
                .iter()
                .filter_map(|entry| entry.strip_prefix(prefix.as_str()).map(str::to_owned))
                .collect()
        };
        let checker: PathBuf = provenance::process_exec_path(pid)
            .ok_or(Unverified::Identity)?
            .into();
        let checker_token = {
            let mut cached = self.checker.lock().map_err(|_| Unverified::Cache)?;
            if cached.as_ref().is_none_or(|token| {
                token.logical_path() != checker || token.fast_unchanged().is_err()
            }) {
                *cached = Some(file::image(&checker)?);
            }
            cached.as_ref().ok_or(Unverified::Identity)?.clone()
        };
        let loaded = loaded_image::for_process(pid, &process, before.as_ref());
        #[cfg(test)]
        loaded_image::after_image_for_test();
        let current = (self.witness)()?;
        // An exec of the same pid keeps its pid and start but never its generation.
        if (self.generation)()? != before {
            return Err(Unverified::Changed);
        }
        if (resolved_socket, socket_dir) != socket_directory(&self.expected_socket)? {
            return Err(Unverified::Changed);
        }
        validate(PeerObservation {
            expected_socket: self.expected_socket.clone(),
            socket_dir,
            hello,
            current,
            process,
            environment: PeerEnvironment {
                home: values("HOME"),
                xdg_config_home: values("XDG_CONFIG_HOME"),
                herdr_config_path: values("HERDR_CONFIG_PATH"),
            },
            executable: ExecutableImage {
                checker,
                checker_token,
                loaded,
            },
        })
    }
}

fn socket_directory(path: &Path) -> Result<(PathBuf, (u64, u64)), Unverified> {
    let resolved = std::fs::canonicalize(path).map_err(|_| Unverified::Peer)?;
    let parent = resolved.parent().ok_or(Unverified::Peer)?;
    let identity = file::directory_identity(parent)?;
    Ok((resolved, identity))
}

fn absolute(values: &[String]) -> Result<Option<PathBuf>, Unverified> {
    match values {
        [] => Ok(None),
        [value] if !value.trim().is_empty() && Path::new(value).is_absolute() => {
            Ok(Some(value.into()))
        }
        _ => Err(Unverified::Peer),
    }
}

#[cfg(all(test, unix))]
#[path = "peer_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "peer_current_image_tests.rs"]
mod current_image_tests;
