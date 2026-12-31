#![cfg(unix)]
use std::sync::Arc;

use super::cold::{ColdFailure, Settled, Settler, observe};
use super::refusal::{Attempt, Cause, Failure, NoKey};

use crate::services::claude_tui::host_input::busy::BusyWait as Wait;
use crate::services::claude_tui::owner_input;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef;

pub struct PreparedPayload {
    pub frame: String,
    pub sources: Vec<String>,
    pub attempt: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completion {
    Submitted,
    Held(NoKey),
    ReadinessHeld(NoKey),
    NotSent(NoKey),
    Refused(NoKey),
    WriteUncertain(String),
}

pub const MODAL: &str = crate::services::claude_tui::input::PreparationHold::MODAL;

fn refused(reason: NoKey, wait: Wait, pre_key_hold: bool) -> Completion {
    owner_input::vetoed(reason.as_str());
    match wait {
        Wait::Turn => Completion::Held(reason),
        Wait::Unproven if pre_key_hold => Completion::ReadinessHeld(reason),
        Wait::Unproven => Completion::Held(reason),
        Wait::Never => Completion::NotSent(reason),
    }
}

impl Completion {
    fn not_sent(self) -> Self {
        Self::NotSent(match self {
            Self::Held(reason)
            | Self::ReadinessHeld(reason)
            | Self::NotSent(reason)
            | Self::Refused(reason) => reason,
            other => NoKey::new(Cause::Other, format!("{other:?}")),
        })
    }

    fn frame_mismatch() -> Self {
        owner_input::vetoed("frame_mismatch");
        Self::NotSent(NoKey::new(Cause::FrameMismatch, "frame_mismatch"))
    }

    pub fn for_handoff(self) -> Attempt {
        match self {
            Self::Submitted => Ok(()),
            Self::NotSent(reason) => Err(Failure::veto(reason)),
            other => Err(format!("{other:?}").into()),
        }
    }
}

pub type Leaf = Box<dyn FnOnce(String) -> Result<Completion, String> + Send>;
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

#[cfg(any(test, feature = "test-support"))]
pub async fn run(
    mailbox: &ChannelMailboxHandle,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, Failure> {
    let settler = Settler::Unowned(clock.clone());
    run_with_owner(mailbox, clock, leaf, settler, None).await
}

async fn release(
    mailbox: &ChannelMailboxHandle,
    settler: Settler,
    key: AttemptRef,
    failure: &ColdFailure,
) -> Result<(), String> {
    let died = matches!(failure, ColdFailure::Worker(_));
    let (owner, stopped) = match settler {
        Settler::Native(owner, _, stopped) => (owner, stopped),
        #[cfg(any(test, feature = "test-support"))]
        Settler::Unowned(clock) => return unowned::release(mailbox, key, died, clock()).await,
    };
    let stopped = !died && stopped.await?;
    let mut store = owner.lock().await;
    let mut ended = store.finish_unissued(mailbox, &key, stopped).await;
    if died && ended.is_ok() {
        ended = store.recover_no_first_keys(mailbox).await;
    }
    ended.map_err(|error| format!("{error:?}"))
}

pub(super) async fn run_with_owner(
    mailbox: &ChannelMailboxHandle,
    clock: Clock,
    leaf: Leaf,
    settler: Settler,
    reserved: Option<AttemptRef>,
) -> Result<Completion, Failure> {
    let at = (clock(), clock.clone());
    let observed = observe(mailbox, at, leaf, settler.clone(), reserved.as_ref()).await;
    let (identity, outcome) = match observed {
        Ok(observed) => observed,
        Err(failure) => {
            if let Some(key) = reserved
                && let Err(error) = release(mailbox, settler, key, &failure).await
            {
                tracing::warn!(%error, "an unsent attempt stays at the queue front");
            }
            return Err(match failure {
                ColdFailure::BeforeLeaf(refusal) => Failure::before_effect(refusal),
                ColdFailure::Worker(detail) => Failure::from(detail),
            });
        }
    };
    let completion = match outcome.result.unwrap_or_else(Completion::WriteUncertain) {
        Completion::NotSent(reason) if reason.cause == Cause::SourceAuthorityBusy => {
            Completion::Held(reason)
        }
        completion => completion,
    };
    if let Some(mut proof) = outcome.not_sent {
        let pre_key_hold = owner_input::pre_key_hold_enabled(proof.channel());
        let readiness_held = matches!(&completion, Completion::ReadinessHeld(_))
            || (pre_key_hold
                && match &completion {
                    Completion::Refused(_) => true,
                    Completion::Held(reason) => reason.cause == Cause::Modal,
                    _ => !crate::services::turn_orchestrator::queued_head::v2::permanent_no_key(
                        proof.reason(),
                    ),
                });
        let held = readiness_held
            || outcome.refused_by_shutdown
            || matches!(&completion, Completion::Held(_));
        let refused = matches!(&completion, Completion::Refused(_));
        let native_ticket = if let Some(native) = outcome.settled.native() {
            let stopped = match &settler {
                Settler::Native(_, _, stopped) => {
                    stopped.clone().await.map_err(Failure::before_key)?
                }
                #[cfg(any(test, feature = "test-support"))]
                Settler::Unowned(_) => false,
            };
            let mut store = native.owner.lock().await;
            if stopped {
                proof.mark_user_stop();
            }
            let ticket = store
                .native_ticket(&native.id)
                .ok_or("native no-key ticket unavailable")?;
            store
                .confirm_no_first_key(&native.id, &proof, held)
                .await
                .map_err(|error| format!("native no-key settlement held: {error:?}"))?;
            if stopped {
                crate::logging::intake_timing::note_cancelled();
                store
                    .finish_return(mailbox, &native.id)
                    .await
                    .map_err(|error| format!("native cancellation held: {error:?}"))?;
                return Ok(completion.not_sent());
            }
            Some(ticket)
        } else {
            None
        };
        if !held {
            crate::logging::intake_timing::not_sent();
        }
        let watch = held.then(|| proof.take_preparation_watch()).flatten();
        let at = clock.clone();
        let ended = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if let Some(ticket) = native_ticket {
                    owner.ack_source(&ticket, None)?;
                }
                let key = parse(identity)?;
                let ended = !pre_key_hold && owner.leaf_outlived_due(&key, &*at);
                match (held && !ended, refused || ended) {
                    _ if readiness_held => owner.hold_not_sent_with_due(&key, proof, Some(at())),
                    (true, _) => owner.hold_not_sent(&key, proof),
                    (_, true) => owner.refuse_not_sent(&key, proof),
                    _ => owner.retain_not_sent(&key, proof),
                }
                .map(|()| ended)
            })
            .await
            .map_err(Failure::before_key)?;
        if let Some(native) = outcome.settled.native() {
            native
                .owner
                .lock()
                .await
                .ack_no_first_key(&native.id)
                .await
                .map_err(|error| format!("native no-key queue acknowledgement held: {error:?}"))?;
        }
        if !ended && let Some((channel, probe)) = watch {
            super::held_watch::arm(channel, probe);
        }
        return Ok(completion.not_sent());
    }
    match &outcome.settled {
        Settled::Native(native) => native
            .owner
            .lock()
            .await
            .retain_native_custody(mailbox, &native.id)
            .await
            .map_err(|error| format!("native original custody held: {error:?}"))?,
        #[cfg(any(test, feature = "test-support"))]
        Settled::Unowned(..) => {
            let delivered = matches!(completion, Completion::Submitted);
            unowned::settle(mailbox, parse(identity)?, delivered, clock()).await?;
        }
    }
    crate::logging::intake_timing::settle(match &completion {
        Completion::Submitted => None,
        _ => Some(crate::logging::intake_timing::Outcome::Uncertain),
    });
    Ok(match completion {
        Completion::Held(reason)
        | Completion::ReadinessHeld(reason)
        | Completion::NotSent(reason)
        | Completion::Refused(reason) => Completion::WriteUncertain(format!("unproven: {reason}")),
        other => other,
    })
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn held(hold: &crate::services::claude_tui::input::PreparationHold) -> Completion {
    use crate::services::claude_tui::{input::PreparationHold, readiness::Unproven};
    let cold = hold.reason == PreparationHold::COLD_PANE_UNOBSERVED;
    let cause = match hold.reason {
        PreparationHold::COLD_PANE_UNOBSERVED => Cause::PaneUnavailable,
        MODAL => Cause::Modal,
        _ => Cause::ComposerUnread,
    };
    let evidence = |prefix| NoKey::new(cause, format!("{prefix}: {hold:?}"));
    match hold.unproven {
        Some(Unproven::Refused) => Completion::Refused(evidence("unproven")),
        Some(Unproven::Retained | Unproven::Lost) => Completion::NotSent(evidence("unproven")),
        None if cold => Completion::ReadinessHeld(evidence("held")),
        None => Completion::Held(evidence("held")),
    }
}

pub fn created(submit: owner_input::CreatedSubmit, writer: Option<String>) -> Leaf {
    use crate::services::claude_tui::guarded_outcome::SubmissionError;
    Box::new(move |frame| {
        if let Some(Err(refused)) = writer.as_deref().map(owner_input::bind_writer) {
            owner_input::vetoed(&refused);
            return Ok(Completion::NotSent(NoKey::new(Cause::Other, refused)));
        }
        Ok(match submit(frame) {
            Ok(()) => Completion::Submitted,
            Err(SubmissionError::Held(hold)) => held(&hold),
            Err(error) => Completion::WriteUncertain(format!("{error:?}")),
        })
    })
}

mod claude;
mod codex;
#[cfg(any(test, feature = "test-support"))]
#[path = "effect_unowned_test_support.rs"]
mod unowned;
#[cfg(any(test, feature = "test-support"))]
pub use claude::pause_capture as pause_claude_capture;
pub use claude::{BusyClaude, ProbeGuard};
pub use codex::{BusyCodex, CodexInput};

#[cfg(test)]
#[path = "effect_tests.rs"]
pub(in crate::services::chat) mod tests;
