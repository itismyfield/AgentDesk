#![cfg_attr(not(test), allow(dead_code))]

use std::thread;
use std::time::{Duration, Instant};

use super::contract::{HerdrOutcome, Witnessed};
use super::model::{ExecutionState, HerdrCall, HerdrObservation, HerdrRequest, HerdrResult};
use crate::services::session_host::model::HostError;

pub const CANONICAL_CONFIG: &[u8] = b"[session]\nresume_agents_on_restore = false\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreUnverified {
    /// No connection, no handshake, or its peer process could not be read.
    NoPeer,
    /// The server answered, but its version or protocol is not one this adapter supports.
    VersionNotVerified,
    PlatformUnsupported,
    ProcessUnreadable,
    /// The peer pid's process changed while it was read, or started after the connection.
    ProcessChanged,
    /// A fresh connection reached another server than the one checked.
    ServerChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HerdrHello {
    pub version: String,
    pub protocol: u32,
}

/// A pong must echo the ping id; its version and protocol are returned as reported.
pub(crate) fn hello_result(
    call: &HerdrCall,
    outcome: HerdrOutcome,
) -> Result<HerdrHello, HostError> {
    if call.request != (HerdrRequest::Ping {}) {
        return Err(HostError::Protocol("handshake without ping".to_string()));
    }
    let reply = outcome.map_err(|error| HostError::Transport(format!("{error:?}")))?;
    if reply.id != call.id {
        return Err(HostError::Protocol(format!(
            "pong id {} for ping {}",
            reply.id, call.id
        )));
    }
    match reply.body {
        Ok(HerdrResult::Pong { version, protocol }) => Ok(HerdrHello { version, protocol }),
        Ok(other) => Err(HostError::Protocol(format!("ping answered with {other:?}"))),
        Err(body) => Err(HostError::Remote {
            code: body.code,
            message: body.message,
        }),
    }
}

/// Repeats a read-only attempt until it gets any reply or `deadline` passes; the result
/// keeps whatever the answering attempt returned alongside its outcome.
pub(crate) fn retry_read<W>(
    deadline: Instant,
    backoff: Duration,
    mut attempt: impl FnMut() -> (HerdrOutcome, W),
) -> (HerdrOutcome, W) {
    loop {
        let (outcome, seen) = attempt();
        if outcome.is_ok() || Instant::now() + backoff >= deadline {
            return (outcome, seen);
        }
        thread::sleep(backoff);
    }
}

/// Execution evidence joins a snapshot only when both replies name the same known server.
pub(crate) fn fence_witness(
    observation: HerdrObservation,
    snapshot: &Witnessed,
    process: &Witnessed,
) -> HerdrObservation {
    if matches!((snapshot, process), (Ok(a), Ok(b)) if a == b) {
        return observation;
    }
    HerdrObservation {
        execution: ExecutionState::Unknown,
        shell_pid: None,
        ..observation
    }
}
