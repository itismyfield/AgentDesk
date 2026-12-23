use std::time::{Duration, Instant};
use tokio::time::Instant as Deadline;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::{
    alarm::AlarmRouter,
    channel_policy::{self, BodyClaimed, BootChannels, ClaimReason},
    writer::WriterAlarm,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("writer boot snapshot is unavailable")]
    MissingSnapshot,
    #[error("Discord destination channel is unknown")]
    UnknownChannel,
    #[error("selected channel runtime kind is unknown")]
    UnknownKind,
    #[error("selected channel runtime kind {actual:?} differs from boot kind {expected:?}")]
    KindMismatch {
        expected: Option<RuntimeHandoffKind>,
        actual: RuntimeHandoffKind,
    },
    #[error("TUI-bound channel is outside the O writer selection")]
    UnselectedTui,
    #[error("thread child has no resolved parent policy or decided adoption")]
    ChildHeld,
    #[error("thread writer is waiting for its verified source and delivery fence")]
    ChildDeliveryHeld,
}

/// How a caller uses the answer: before a body Legacy would send, or only to read ownership.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// A pending adoption is released: Legacy takes the channel for this process.
    Body,
    /// A pending adoption reads as Legacy and stays pending.
    Peek,
}

#[track_caller]
pub fn o_owns_tui_output_for_channel_reserving(
    channel_id: u64,
    kind: Option<RuntimeHandoffKind>,
) -> Result<BodyClaimed, IdentityError> {
    BodyClaim::new(channel_id, kind).judge(Use::Body)
}

/// Test builds: the raw claim's answer alone, its send counted as finished at once.
#[cfg(any(test, feature = "test-support"))]
pub fn o_owns_tui_output_for_channel(
    channel_id: u64,
    kind: Option<RuntimeHandoffKind>,
) -> Result<bool, IdentityError> {
    o_owns_tui_output_for_channel_reserving(channel_id, kind).map(|claimed| claimed.owned)
}

#[cfg(any(test, feature = "test-support"))]
pub fn o_owns_tui_output_for_channel_tmux(
    channel_id: u64,
    session: Option<&str>,
) -> Result<bool, IdentityError> {
    BodyClaim::tmux(channel_id, session)
        .judge(Use::Body)
        .map(|claimed| claimed.owned)
}

/// For diagnostics and lifecycle checks that send no body: a pending adoption stays pending.
pub fn peek_o_owns_tui_output_for_channel(
    channel_id: u64,
    kind: Option<RuntimeHandoffKind>,
) -> Result<bool, IdentityError> {
    BodyClaim::new(channel_id, kind).peek()
}

/// Where a Legacy body goes, with how the destination's runtime kind is found.
#[derive(Clone, Copy)]
pub struct BodyClaim<'a> {
    channel_id: u64,
    kind: KindOf<'a>,
    origin: &'static std::panic::Location<'static>,
}

#[derive(Clone, Copy)]
enum KindOf<'a> {
    Known(Option<RuntimeHandoffKind>),
    Tmux(Option<&'a str>),
}

impl<'a> BodyClaim<'a> {
    #[track_caller]
    pub fn new(channel_id: u64, kind: Option<RuntimeHandoffKind>) -> Self {
        let kind = KindOf::Known(kind);
        Self {
            channel_id,
            kind,
            origin: std::panic::Location::caller(),
        }
    }

    #[track_caller]
    pub fn tmux(channel_id: u64, session: Option<&'a str>) -> Self {
        let kind = KindOf::Tmux(session);
        Self {
            channel_id,
            kind,
            origin: std::panic::Location::caller(),
        }
    }

    pub fn peek(self) -> Result<bool, IdentityError> {
        self.judge(Use::Peek).map(|claimed| claimed.owned)
    }

    /// Resolve the execution kind with the same evidence used for the ownership claim.
    pub fn runtime_kind(self) -> Option<RuntimeHandoffKind> {
        match self.kind {
            KindOf::Known(kind) => kind,
            KindOf::Tmux(session) => session_kind(self.channel_id, session),
        }
    }

    fn quiet_peek(self, snapshot: Option<&BootChannels>) -> Result<BodyClaimed, IdentityError> {
        let peek = decide_with_snapshot(snapshot, self, Use::Peek, None);
        if peek.is_ok()
            && let Some(boot) = snapshot
        {
            boot.with_child_alarm(self.channel_id, |wait| *wait = None);
        }
        peek
    }

    fn judge(self, usage: Use) -> Result<BodyClaimed, IdentityError> {
        super::test_override::with_channels(|snapshot| {
            let result = decide_with_snapshot(snapshot, self, usage, Some(self.origin));
            let error = result.as_ref().err().copied();
            let pending = error == Some(IdentityError::ChildHeld);
            let due =
                snapshot.is_some_and(|boot| child_alarm_due(boot, self.channel_id, pending, None));
            if let Some(error) = error
                && (!pending || due)
            {
                error.hold(self.channel_id);
            }
            result
        })
    }
}

fn session_kind(channel: u64, session: Option<&str>) -> Option<RuntimeHandoffKind> {
    session.and_then(|session| {
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
            .map(|binding| binding.runtime_kind)
            .or_else(|| crate::services::tmux_common::resolve_tmux_runtime_kind_marker(session))
            .or_else(|| {
                super::claude_thread::held_runtime_context(channel, session)
                    .then_some(RuntimeHandoffKind::ClaudeTui)
            })
    })
}

const CHILD_POLICY_GRACE: Duration = Duration::from_secs(5);

fn child_alarm_due(boot: &BootChannels, channel: u64, held: bool, timer: Option<Deadline>) -> bool {
    let clock = held
        .then(|| {
            boot.child_alarm_clock
                .clone()
                .or_else(|| tokio::runtime::Handle::try_current().ok())
        })
        .flatten();
    let entered = clock.as_ref().map(|clock| clock.enter());
    let mut arm = None;
    let report = boot
        .with_child_alarm(channel, |wait| {
            if timer.is_some_and(|at| wait.map(|(due, _)| due) != Some(at)) {
                return false;
            }
            if !held {
                *wait = None;
                return false;
            }
            let now = Deadline::now();
            let (due, reported) = wait.get_or_insert_with(|| {
                let at = now + CHILD_POLICY_GRACE;
                arm = Some(at);
                (at, false)
            });
            now >= *due && !std::mem::replace(reported, true)
        })
        .unwrap_or(false);
    drop(entered);
    if let (Some(at), Some(clock)) = (arm, clock) {
        let boot = boot.clone();
        clock.spawn(async move {
            tokio::time::sleep_until(at).await;
            let claim = BodyClaim::new(channel, boot.kind(channel));
            let held = decide_with_snapshot(Some(&boot), claim, Use::Peek, None).err()
                == Some(IdentityError::ChildHeld);
            if child_alarm_due(&boot, channel, held, Some(at)) {
                IdentityError::ChildHeld.hold(channel);
            }
        });
    }
    report
}

impl IdentityError {
    fn hold(self, channel_id: u64) {
        let alarm = WriterAlarm::Halted {
            detail: self.to_string(),
        };
        AlarmRouter::for_process(None, None).raise_at(channel_id, &alarm, Instant::now());
        if self != Self::ChildDeliveryHeld {
            tracing::error!(channel_id, reason = ?ClaimReason::IdentityHeld, error = %self, "tui_o output identity held");
        }
    }
}

/// A channel outside the selection is Legacy's unless the boot config binds it as a TUI, whose
/// body is held rather than sent by Legacy.
fn outside_selection(
    snapshot: &BootChannels,
    channel_id: u64,
    reason: ClaimReason,
) -> Result<BodyClaimed, IdentityError> {
    if snapshot.tui_bound(channel_id) {
        return Err(IdentityError::UnselectedTui);
    }
    Ok(legacy(reason))
}

/// Legacy's answer for a channel with no adoption to count its send against.
fn legacy(reason: ClaimReason) -> BodyClaimed {
    BodyClaimed {
        owned: false,
        send: None,
        reason,
    }
}

fn decide_with_snapshot(
    snapshot: Option<&BootChannels>,
    claim: BodyClaim<'_>,
    usage: Use,
    origin: Option<&'static std::panic::Location<'static>>,
) -> Result<BodyClaimed, IdentityError> {
    let channel_id = claim.channel_id;
    let session = match claim.kind {
        KindOf::Known(_) => None,
        KindOf::Tmux(session) => session,
    };
    let snapshot = snapshot.ok_or(IdentityError::MissingSnapshot)?;
    // A verified empty list is O off: decided before any destination or kind is resolved.
    if snapshot.channels().is_empty() {
        return outside_selection(snapshot, channel_id, ClaimReason::EmptySelection);
    }
    if channel_id == 0 {
        return Err(IdentityError::UnknownChannel);
    }
    // The body and its host share both state and sends.
    let judged = |candidate: &channel_policy::Candidate| match usage {
        Use::Body => match origin {
            Some(origin) => candidate.claim_body_from(channel_id, origin),
            None => candidate.claim_body(channel_id),
        },
        Use::Peek => {
            let state = candidate.peek();
            BodyClaimed {
                owned: state.owned(),
                send: None,
                reason: if state == channel_policy::Adoption::Pending {
                    ClaimReason::NoCandidate
                } else {
                    state.claim_reason()
                },
            }
        }
    };
    let fenced = |candidate: &channel_policy::Candidate, parent: Option<u64>| {
        let fence = (matches!(usage, Use::Body) && parent.is_some())
            .then(|| candidate.lock_thread_body());
        if fence.is_some()
            && !candidate.peek().owned()
            && super::claude_thread::resume_fenced(channel_id, session, parent)
        {
            return Err(IdentityError::ChildDeliveryHeld);
        }
        Ok(judged(candidate))
    };
    if snapshot.unresolved_child(channel_id).is_some() {
        return Err(IdentityError::ChildDeliveryHeld);
    }
    // The parent selects the policy. A known thread offers the kind of its own execution.
    let child = match snapshot.child(channel_id) {
        Some(child) => Some(child.map_err(|_| IdentityError::ChildHeld)?),
        None => {
            // Membership comes before runtime lookup so unrelated Legacy channels stay independent.
            if !snapshot.channels().contains(&channel_id)
                && session.is_some()
                && super::claude_thread::holds_body(snapshot, channel_id, session)
            {
                return Err(IdentityError::ChildDeliveryHeld);
            }
            if !snapshot.channels().contains(&channel_id) {
                return outside_selection(snapshot, channel_id, ClaimReason::NonMember);
            }
            None
        }
    };
    let expected = snapshot.kind(channel_id);
    if expected == Some(RuntimeHandoffKind::ClaudeTui)
        && let Some(child) = child.as_ref()
        && !child.candidate.peek().owned()
        && super::claude_thread::holds_body(snapshot, channel_id, session)
    {
        return Err(IdentityError::ChildDeliveryHeld);
    }
    // A committed member without a configured kind keeps Legacy out until its binding returns.
    if expected.is_none() {
        return Ok(BodyClaimed {
            owned: true,
            send: None,
            reason: ClaimReason::OwnedHeld,
        });
    }
    let kind = claim.runtime_kind().ok_or(IdentityError::UnknownKind)?;
    if expected != Some(kind) {
        return Err(IdentityError::KindMismatch {
            expected,
            actual: kind,
        });
    }
    // A member's boot kind is always a TUI kind, so from here the channel is selected.
    if let Some(execution) = snapshot.execution(channel_id) {
        return Ok(BodyClaimed {
            owned: true,
            send: None,
            reason: if execution.permit.is_err() {
                ClaimReason::OwnedHeld
            } else {
                ClaimReason::OwnedByO
            },
        });
    }
    if let Some(child) = child {
        if !child.body_owner() {
            return Err(IdentityError::ChildHeld);
        }
        let parent = (child.kind == RuntimeHandoffKind::ClaudeTui).then_some(child.parent);
        return fenced(&child.candidate, parent);
    }
    let Some(candidate) = snapshot.candidate(channel_id) else {
        return Ok(legacy(ClaimReason::NoCandidate));
    };
    fenced(candidate, None)
}

mod cleanup_reach;
pub use cleanup_reach::{CleanupReach, cleanup_reach};

#[cfg(test)]
mod tests;
