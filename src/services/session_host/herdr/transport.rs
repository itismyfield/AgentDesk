//! Unix-socket transport. Herdr answers one request per connection, so every call, the
//! hello included, dials its own; nothing connects until a caller asks.
#![cfg_attr(not(test), allow(dead_code))]

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::contract::{
    HERDR_IO_TIMEOUT, HerdrOutcome, HerdrTransport, HerdrTransportError, ServerHello,
    ServerWitness, Witnessed, WriteAdmission,
};
use super::model::{HERDR_PROTOCOL, HerdrCall, HerdrEndpoint, HerdrRequest};
use super::observe::{self, RestoreUnverified};
use super::provenance::{self, ProcessStart};
use super::wire::{self, HerdrFraming, LineJsonFraming, MAX_FRAME_BYTES};
use crate::config::test_instance;

pub(crate) fn socket_witness(socket: &Path) -> Witnessed {
    let stream = UnixStream::connect(socket).map_err(|_| RestoreUnverified::NoPeer)?;
    let (pid, start) = provenance::socket_peer(&stream)?;
    Ok(ServerWitness {
        socket: socket.to_owned(),
        pid,
        start: start.identity,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HerdrSocketConfig {
    /// Per read or write on the socket.
    pub io_timeout: Duration,
    /// Total budget for one read-only call, retries included.
    pub read_deadline: Duration,
    pub retry_backoff: Duration,
    pub max_frame_bytes: usize,
}

impl Default for HerdrSocketConfig {
    fn default() -> Self {
        Self {
            io_timeout: HERDR_IO_TIMEOUT,
            read_deadline: Duration::from_secs(5),
            retry_backoff: Duration::from_millis(200),
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }
}

/// Names the process that accepted a connection: its pid and start.
pub type PeerReader =
    Box<dyn Fn(&UnixStream) -> Result<(u32, ProcessStart), RestoreUnverified> + Send + Sync>;

/// One dialled connection and the server it reached, read before anything is written.
struct Dialled {
    stream: UnixStream,
    connected_at: SystemTime,
    server: Result<(ServerWitness, SystemTime), RestoreUnverified>,
}

pub struct HerdrSocketTransport<F: HerdrFraming = LineJsonFraming> {
    socket_path: PathBuf,
    config: HerdrSocketConfig,
    framing: F,
    read_peer: PeerReader,
    /// Held from a mutation's server check to its reply, so mutations go out one at a time.
    mutations: Mutex<()>,
    hellos: AtomicU64,
}

impl<F: HerdrFraming> HerdrSocketTransport<F> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(endpoint: &HerdrEndpoint, config: HerdrSocketConfig, framing: F) -> Self {
        Self::new(endpoint, config, framing)
    }

    /// No I/O: every call dials its own connection.
    pub(crate) fn new(endpoint: &HerdrEndpoint, config: HerdrSocketConfig, framing: F) -> Self {
        Self {
            socket_path: endpoint.socket_path().to_path_buf(),
            config,
            framing,
            read_peer: Box::new(provenance::socket_peer),
            mutations: Mutex::new(()),
            hellos: AtomicU64::new(0),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_peer_reader(self, read_peer: PeerReader) -> Self {
        Self { read_peer, ..self }
    }

    fn dial(&self) -> Result<Dialled, HerdrTransportError> {
        let owner =
            test_instance::owned_herdr(&self.socket_path).map_err(HerdrTransportError::NotSent)?;
        let not_sent = |error: std::io::Error| HerdrTransportError::NotSent(error.to_string());
        let stream = UnixStream::connect(&self.socket_path).map_err(not_sent)?;
        if let Some(owner) = &owner
            && provenance::socket_peer_pid(&stream) != Some(owner.pid())
        {
            return Err(HerdrTransportError::NotSent(
                "test Herdr peer is not its owned daemon".into(),
            ));
        }
        stream
            .set_read_timeout(Some(self.config.io_timeout))
            .map_err(not_sent)?;
        stream
            .set_write_timeout(Some(self.config.io_timeout))
            .map_err(not_sent)?;
        let connected_at = SystemTime::now();
        let peer = (self.read_peer)(&stream);
        if let Some(owner) = &owner
            && !peer
                .as_ref()
                .is_ok_and(|(pid, start)| owner.matches_peer(*pid, &start.identity))
        {
            return Err(HerdrTransportError::NotSent(
                "test Herdr daemon start identity changed".into(),
            ));
        }
        let server = peer.map(|(pid, start)| {
            let witness = ServerWitness {
                socket: self.socket_path.clone(),
                pid,
                start: start.identity,
            };
            (witness, start.wall_clock)
        });
        Ok(Dialled {
            stream,
            connected_at,
            server,
        })
    }

    /// Writes one request on `stream` and reads one reply; the stream is not reused.
    fn exchange(
        &self,
        stream: UnixStream,
        call: &HerdrCall,
        witness: Option<&ServerWitness>,
        admission: Option<&WriteAdmission>,
    ) -> HerdrOutcome {
        let frame = self
            .framing
            .encode(call)
            .map_err(HerdrTransportError::NotSent)?;
        if let Some(owner) =
            test_instance::owned_herdr(&self.socket_path).map_err(HerdrTransportError::NotSent)?
        {
            if witness.is_none_or(|witness| !owner.matches_witness(witness)) {
                return Err(HerdrTransportError::NotSent(
                    "test Herdr owner changed before its request".into(),
                ));
            }
            let admitted = match &call.request {
                HerdrRequest::Ping {} | HerdrRequest::SessionSnapshot {} => true,
                HerdrRequest::WorkspaceCreate { cwd, label, .. } => {
                    test_instance::validate_herdr_create_target(Path::new(cwd), label)
                        .map_err(HerdrTransportError::NotSent)?;
                    true
                }
                HerdrRequest::TabCreate {
                    workspace_id,
                    cwd,
                    label,
                    focus,
                } => {
                    test_instance::validate_herdr_create_target(Path::new(cwd), label)
                        .map_err(HerdrTransportError::NotSent)?;
                    !*focus
                        && label.contains('#')
                        && owner.contains_workspace(workspace_id)
                        && LineJsonFraming
                            .encode(call)
                            .map_err(HerdrTransportError::NotSent)?
                            == frame
                }
                _ => {
                    let wire: serde_json::Value = serde_json::from_slice(&frame)
                        .map_err(|error| HerdrTransportError::NotSent(error.to_string()))?;
                    match &call.request {
                        HerdrRequest::WorkspaceReportMetadata { .. }
                        | HerdrRequest::WorkspaceRename { .. } => wire
                            .pointer("/params/workspace_id")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|workspace_id| owner.contains_workspace(workspace_id)),
                        _ => wire
                            .pointer("/params/pane_id")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|pane_id| owner.contains_pane(pane_id)),
                    }
                }
            };
            if !admitted {
                return Err(HerdrTransportError::NotSent(
                    "test Herdr request names an unowned workspace".into(),
                ));
            }
        }
        let write = || {
            wire::write_frame(&mut &stream, &frame).map_err(|failure| {
                let detail = format!(
                    "{} of {} bytes: {}",
                    failure.written,
                    frame.len(),
                    failure.error
                );
                if failure.written == 0 {
                    HerdrTransportError::NotSent(detail)
                } else {
                    HerdrTransportError::AfterWrite(detail)
                }
            })
        };
        if let Some(admit) = admission {
            stream
                .set_nonblocking(true)
                .map_err(|error| HerdrTransportError::NotSent(error.to_string()))?;
            admit(Box::new(write))?;
            stream
                .set_nonblocking(false)
                .map_err(|error| HerdrTransportError::AfterWrite(error.to_string()))?;
        } else {
            write()?;
        }
        let reply = self
            .framing
            .read_frame(&mut BufReader::new(&stream), self.config.max_frame_bytes)
            .map_err(|error| HerdrTransportError::AfterWrite(error.to_string()))?;
        wire::decode_reply(&reply).map_err(HerdrTransportError::AfterWrite)
    }

    /// The peer's exec generation over a connection that carries no request.
    #[cfg(target_os = "macos")]
    pub(crate) fn peer_generation(&self) -> Result<provenance::PeerToken, RestoreUnverified> {
        let dialled = self.dial().map_err(|_| RestoreUnverified::NoPeer)?;
        provenance::socket_peer_token(&dialled.stream).ok_or(RestoreUnverified::NoPeer)
    }

    fn attempt(&self, call: &HerdrCall) -> (HerdrOutcome, Witnessed) {
        match self.dial() {
            Ok(dialled) => {
                let witness = dialled.server.map(|(witness, _)| witness);
                (
                    self.exchange(dialled.stream, call, witness.as_ref().ok(), None),
                    witness,
                )
            }
            Err(error) => (Err(error), Err(RestoreUnverified::NoPeer)),
        }
    }
}

impl<F: HerdrFraming> HerdrTransport for HerdrSocketTransport<F> {
    fn call(&self, call: &HerdrCall) -> (HerdrOutcome, Witnessed) {
        if !call.request.is_read_only() {
            let error = "a mutation needs a verified server witness".to_string();
            return (
                Err(HerdrTransportError::NotSent(error)),
                Err(RestoreUnverified::NoPeer),
            );
        }
        let deadline = Instant::now() + self.config.read_deadline;
        observe::retry_read(deadline, self.config.retry_backoff, || self.attempt(call))
    }

    fn call_with_witness(&self, call: &HerdrCall, expected: &ServerWitness) -> HerdrOutcome {
        self.call_with_admission(call, expected, None)
    }

    fn call_with_admission(
        &self,
        call: &HerdrCall,
        expected: &ServerWitness,
        admission: Option<&WriteAdmission>,
    ) -> HerdrOutcome {
        if expected.socket != self.socket_path {
            return Err(HerdrTransportError::NotSent(format!(
                "witness for {} on {}",
                expected.socket.display(),
                self.socket_path.display()
            )));
        }
        let _one_at_a_time = self
            .mutations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dialled = self.dial()?;
        match &dialled.server {
            Ok((witness, _)) if witness == expected => {
                self.exchange(dialled.stream, call, Some(witness), admission)
            }
            Ok((witness, _)) => Err(HerdrTransportError::NotSent(format!(
                "server changed: {witness:?} is not the verified {expected:?}"
            ))),
            Err(why) => Err(HerdrTransportError::NotSent(format!(
                "server unreadable: {why:?}"
            ))),
        }
    }

    fn hello(&self) -> Result<ServerHello, RestoreUnverified> {
        let dialled = self.dial().map_err(|_| RestoreUnverified::NoPeer)?;
        let (witness, started) = dialled.server?;
        // A process that started after this connection was made is a reused pid: no ping.
        if started > dialled.connected_at {
            return Err(RestoreUnverified::ProcessChanged);
        }
        let ping = HerdrCall {
            id: format!(
                "adk-hello-{}",
                self.hellos.fetch_add(1, Ordering::Relaxed) + 1
            ),
            request: HerdrRequest::Ping {},
        };
        let outcome = self.exchange(dialled.stream, &ping, Some(&witness), None);
        let hello = observe::hello_result(&ping, outcome).map_err(|error| {
            tracing::debug!(?error, "herdr hello refused");
            RestoreUnverified::NoPeer
        })?;
        super::policy::diagnostics::server(&self.socket_path, &hello.version, hello.protocol);
        // A readable pong of another protocol names an unsupported server, not a missing one.
        if hello.protocol != HERDR_PROTOCOL {
            tracing::warn!(socket = %self.socket_path.display(), version = %hello.version,
                protocol = hello.protocol, "herdr server speaks another protocol");
            return Err(RestoreUnverified::VersionNotVerified);
        }
        Ok(ServerHello {
            witness,
            started,
            version: hello.version,
            protocol: hello.protocol,
            connected_at: dialled.connected_at,
        })
    }

    fn server_witness(&self) -> Witnessed {
        let dialled = self.dial().map_err(|_| RestoreUnverified::NoPeer)?;
        dialled.server.map(|(witness, _)| witness)
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
