//! Physical termination consumes its owner's proof and preserves the close reply.

use super::{HostKind, HostRefusal};
pub(super) use crate::services::termination_audit::host_terminate::CloseAuthority;
#[cfg(unix)]
use crate::services::termination_audit::host_terminate::herdr_terminate::{
    HerdrCloseProof, HerdrTerminateResult, TerminateRefusal,
};
use crate::services::termination_audit::host_terminate::{
    HostTerminateEffect, HostTerminateWarrant, TERMINATE_OP,
};

pub(super) fn terminate(kind: HostKind, warrant: HostTerminateWarrant<'_>) -> HostTerminateEffect {
    if warrant.kind() != kind {
        return HostTerminateEffect::Refused(HostRefusal::Precondition(format!(
            "warrant targets a {} session, host is {}",
            warrant.kind().as_str(),
            kind.as_str()
        )));
    }
    #[cfg(unix)]
    if let Some((proof, authority)) = warrant.into_herdr() {
        return HostTerminateEffect::Close(close_herdr(proof, authority));
    }
    HostTerminateEffect::Refused(HostRefusal::Unsupported {
        kind,
        op: TERMINATE_OP,
    })
}

#[cfg(unix)]
fn close_herdr(proof: HerdrCloseProof<'_>, authority: CloseAuthority) -> HerdrTerminateResult {
    if !authority.enabled() {
        if let HerdrCloseProof::Recorded(target, _) = proof {
            target.discard_pin();
        }
        return HerdrTerminateResult::Refused(TerminateRefusal::Disabled);
    }
    let judged = match proof {
        HerdrCloseProof::Recorded(target, Some(fence)) => {
            target.pin_terminate_fenced(fence).map(|()| (target, None))
        }
        HerdrCloseProof::Recorded(target, None) => target.pin_terminate().map(|()| (target, None)),
        HerdrCloseProof::Placed(placed, fence) => placed.pin(fence),
    };
    match judged {
        Ok((target, admission)) => target
            .send_close_pinned(authority, admission.as_deref())
            .into(),
        Err(why) => HerdrTerminateResult::Refused(TerminateRefusal::Gate(why)),
    }
}
