//! Physical Herdr termination consumes its owner's proof and preserves the close reply.

pub(super) use crate::services::termination_audit::host_terminate::CloseAuthority;
#[cfg(unix)]
use crate::services::termination_audit::host_terminate::HerdrTermination;
#[cfg(unix)]
use crate::services::termination_audit::host_terminate::herdr_terminate::{
    HerdrCloseProof, HerdrTerminateResult, TerminateRefusal,
};

/// Consumes the existing owner's proof; close replies remain distinct from proven exit.
#[cfg(unix)]
pub(crate) fn terminate_herdr(termination: HerdrTermination<'_>) -> HerdrTerminateResult {
    match termination {
        HerdrTermination::Checked(proof, authority) => close(proof, authority),
        HerdrTermination::PlacedRecovery(warrant) => {
            warrant.proof.close(warrant.fence).map_or_else(
                |why| HerdrTerminateResult::Refused(TerminateRefusal::Gate(why)),
                Into::into,
            )
        }
    }
}

#[cfg(unix)]
fn close(proof: HerdrCloseProof<'_>, authority: CloseAuthority) -> HerdrTerminateResult {
    if !authority.enabled() {
        if let HerdrCloseProof::Recorded(target, _) = proof {
            target.discard_pin();
        }
        return HerdrTerminateResult::Refused(TerminateRefusal::Disabled);
    }
    let judged = match proof {
        HerdrCloseProof::Recorded(target, Some(fence)) => {
            target.pin_terminate_fenced(fence).map(|()| target)
        }
        HerdrCloseProof::Recorded(target, None) => target.pin_terminate().map(|()| target),
        HerdrCloseProof::Placed(placed, fence) => placed.pin(fence),
    };
    match judged {
        Ok(target) => target.send_close_pinned(authority).into(),
        Err(why) => HerdrTerminateResult::Refused(TerminateRefusal::Gate(why)),
    }
}
