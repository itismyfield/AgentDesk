//! The close of an execution on a session core: ended through its host, proven by its process.

use std::time::Instant;

use super::TerminationResult::{self, Indeterminate, ProviderSurvivedClose, Refused};
use super::{PROVIDER_EXIT_POLL, PROVIDER_EXIT_WAIT, UnsentClose};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use adk_runtime::services::session_host::herdr_gate::{HerdrGateRefusal, close_recorded};
use adk_runtime::services::session_host::registry::CoreExecution;
use adk_runtime::services::session_host::{
    HostLiveness, TerminateOutcome, TerminateRequest, TerminationFence,
};

/// Shuts the gate of an execution on a session core; `None` names no core.
pub(super) fn fence(
    record: &HostedExecution,
) -> Option<Result<TerminationFence, HerdrGateRefusal>> {
    CoreExecution::of(record)?;
    let at = record.location.as_ref()?;
    Some(close_recorded(at, &record.execution_nonce))
}

pub(super) async fn end(core: CoreExecution, unsent: UnsentClose) -> Result<(), TerminationResult> {
    let ended = tokio::task::spawn_blocking(move || close(&core))
        .await
        .unwrap_or_else(|error| Err(Indeterminate(error.to_string())));
    if !matches!(ended, Err(Refused(_))) {
        unsent.disarm();
    }
    ended
}

/// `Refused` proves that nothing was ended.
fn close(core: &CoreExecution) -> Result<(), TerminationResult> {
    match core.liveness() {
        HostLiveness::DeadOrAbsent => return Ok(()),
        HostLiveness::ProbeError => return Err(Refused("session host did not answer".into())),
        HostLiveness::Live => {}
    }
    let request = TerminateRequest {
        reason: "explicit termination",
        cleanup_record: true,
    };
    match core.host().terminate(core.session(), &request) {
        Ok(TerminateOutcome::Refused(why)) => return Err(Refused(format!("{why:?}"))),
        Err(error) => return Err(Refused(format!("{error:?}"))),
        Ok(_) => {}
    }
    let sent = Instant::now();
    loop {
        match core.liveness() {
            HostLiveness::DeadOrAbsent => return Ok(()),
            HostLiveness::Live if sent.elapsed() >= PROVIDER_EXIT_WAIT => {
                return Err(ProviderSurvivedClose);
            }
            HostLiveness::ProbeError if sent.elapsed() >= PROVIDER_EXIT_WAIT => {
                return Err(Indeterminate("session host did not answer".into()));
            }
            _ => std::thread::sleep(PROVIDER_EXIT_POLL),
        }
    }
}
