//! The owner's effect for one reserved attempt: its provider leaf runs inside the owner scope and
//! the attempt settles from what the leaf proved, never from a resend.
#![cfg(unix)]
use std::sync::Arc;

use super::cold::{ColdFailure, NativeOwner, observe};
use super::refusal::{Attempt, Cause, Failure, NoKey};

use crate::services::claude_tui::host_input::busy::BusyWait as Wait;
use crate::services::claude_tui::owner_input;
use crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, SeedStopAuthority};

/// One attempt's input as the actor prepared it; the frame may carry several sources.
pub struct PreparedPayload {
    pub frame: String,
    pub sources: Vec<String>,
    pub attempt: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completion {
    Submitted,
    /// No key reached the pane for a reason a later look may clear; the original waits at the
    /// front. Only the leaf answers this: `run` reports it as a NotSent once the owner holds it.
    Held(NoKey),
    /// A tmux idle preparation held before any key; its original gets the owner's fixed due.
    ReadinessHeld(NoKey),
    /// No key reached the pane and the owner holds the proof; the original stays in custody.
    NotSent(NoKey),
    /// No key reached the pane and no later look can supply its evidence: the owner drops the
    /// input with one notice. Only the leaf answers this; `run` reports it as a NotSent.
    Refused(NoKey),
    /// Content may have reached the pane; it is never sent again.
    WriteUncertain(String),
}

/// The refusal of a pane showing a modal: the original is held at the front, not retained.
pub const MODAL: &str = "Modal";

/// Classifies the leaf's no-key evidence before the owner commits custody.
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

/// Runs `leaf` on the reserved head and settles it: Submitted delivers, a proven NotSent returns
/// to custody or, under a modal, to the front, a proven Refused ends for good, anything else
/// leaves the head Unknown.
#[cfg(any(test, feature = "test-support"))]
pub async fn run(
    mailbox: &ChannelMailboxHandle,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, Failure> {
    run_with_owner(mailbox, clock, leaf, None, None).await
}

async fn release(
    mailbox: &ChannelMailboxHandle,
    owner: Option<NativeOwner>,
    key: AttemptRef,
    failure: &ColdFailure,
    now: u64,
) -> Result<(), String> {
    let died = matches!(failure, ColdFailure::Worker(_));
    let Some(owner) = owner else {
        return mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if !died && owner.release_reserved(&key)? {
                    return Ok(());
                }
                match owner.active_attempt() {
                    Ok(active) if active == key => owner.settle(&key, false, now),
                    _ => Ok(()),
                }
            })
            .await;
    };
    let mut store = owner.lock().await;
    let mut ended = store.release_unissued(mailbox, &key).await;
    if died && ended.is_ok() {
        ended = store.recover_no_first_keys(mailbox).await;
    }
    ended.map_err(|error| format!("{error:?}"))
}

pub(super) async fn run_with_owner(
    mailbox: &ChannelMailboxHandle,
    clock: Clock,
    leaf: Leaf,
    owner: Option<NativeOwner>,
    reserved: Option<AttemptRef>,
) -> Result<Completion, Failure> {
    let at = (clock(), clock.clone());
    let observed = observe(mailbox, at, leaf, owner.clone(), reserved.as_ref()).await;
    let (identity, outcome) = match observed {
        Ok(observed) => observed,
        Err(failure) => {
            if let Some(key) = reserved
                && let Err(error) = release(mailbox, owner, key, &failure, clock()).await
            {
                tracing::warn!(%error, "an unsent attempt stays at the queue front");
            }
            return Err(match failure {
                ColdFailure::BeforeLeaf(refusal) => Failure::before_effect(refusal),
                ColdFailure::Worker(detail) => Failure::from(detail),
            });
        }
    };
    let completion = outcome.result.unwrap_or_else(Completion::WriteUncertain);
    if let Some(mut proof) = outcome.not_sent {
        let native_ticket = if let Some(native) = &outcome.native {
            let mut store = native.owner.lock().await;
            let ticket = store
                .native_ticket(&native.id)
                .ok_or("native no-key ticket unavailable")?;
            store
                .confirm_no_first_key(&native.id, &proof)
                .await
                .map_err(|error| format!("native no-key settlement held: {error:?}"))?;
            Some(ticket)
        } else {
            None
        };
        let pre_key_hold = owner_input::pre_key_hold_enabled(proof.channel());
        let readiness_held = matches!(&completion, Completion::ReadinessHeld(_))
            || (pre_key_hold
                && match &completion {
                    Completion::Refused(_) => true,
                    Completion::Held(_) => false,
                    // A proven pre-key refusal holds whatever the leaf reported, even its Err.
                    _ => !crate::services::turn_orchestrator::queued_head::v2::permanent_no_key(
                        proof.reason(),
                    ),
                });
        let held = readiness_held || matches!(&completion, Completion::Held(_));
        let refused = matches!(&completion, Completion::Refused(_));
        if !held {
            crate::logging::intake_timing::not_sent(&format!("{completion:?}"));
        }
        let watch = held.then(|| proof.take_preparation_watch()).flatten();
        let at = clock.clone();
        let stopped = proof.herdr_user_stop();
        let ended = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if let Some(ticket) = native_ticket {
                    owner.ack_source(&ticket, None)?;
                }
                let key = parse(identity)?;
                let ended = !pre_key_hold && owner.leaf_outlived_due(&key, &*at);
                match (held && !ended, refused || ended) {
                    // A restart greeting a Herdr stop closed is cancelled, never held to run later.
                    (true, _) if stopped && owner.seed_attempt(&key) => {
                        let attempt = key.clone();
                        let stop = SeedStopAuthority::Reserved { attempt, proof };
                        owner.cancel_seed_not_sent(stop)
                    }
                    (true, _) if readiness_held => owner.hold_readiness_not_sent(&key, proof, at()),
                    (true, _) => owner.hold_not_sent(&key, proof),
                    (_, true) => owner.refuse_not_sent(&key, proof),
                    _ => owner.retain_not_sent(&key, proof),
                }
                .map(|()| ended)
            })
            .await
            .map_err(Failure::before_key)?;
        if let Some(native) = &outcome.native {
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
        return Ok(match completion {
            Completion::Held(reason)
            | Completion::ReadinessHeld(reason)
            | Completion::NotSent(reason)
            | Completion::Refused(reason) => Completion::NotSent(reason),
            other => Completion::NotSent(NoKey::new(Cause::Other, format!("{other:?}"))),
        });
    }
    if let Some(native) = &outcome.native {
        native
            .owner
            .lock()
            .await
            .retain_native_custody(mailbox, &native.id)
            .await
            .map_err(|error| format!("native original custody held: {error:?}"))?;
    } else {
        let delivered = matches!(completion, Completion::Submitted);
        let now = clock();
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                owner.settle(&parse(identity)?, delivered, now)
            })
            .await?;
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

/// The owner's own types, read back from the identity it handed out.
pub(super) fn parse<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// A hold waits at the front for the look that clears it; one no look clears is retained with
/// its resend ask, or refused for good when its readiness windows ended without evidence.
fn preparation_detail(
    hold: &crate::services::claude_tui::input::PreparationHold,
    prefix: &str,
    herdr: bool,
) -> NoKey {
    use crate::services::claude_tui::input::PreparationHold;
    let cause = if hold.modal {
        if herdr { Cause::Dialog } else { Cause::Modal }
    } else if hold.reason == PreparationHold::COLD_PANE_UNOBSERVED {
        Cause::PaneUnavailable
    } else {
        Cause::ComposerUnread
    };
    NoKey::new(cause, format!("{prefix}: {hold:?}"))
}

fn held(hold: &crate::services::claude_tui::input::PreparationHold, herdr: bool) -> Completion {
    use crate::services::claude_tui::{input::PreparationHold, readiness::Unproven};
    let evidence = |prefix| preparation_detail(hold, prefix, herdr);
    match hold.unproven {
        Some(Unproven::Refused) => Completion::Refused(evidence("unproven")),
        Some(Unproven::Retained | Unproven::Lost) => Completion::NotSent(evidence("unproven")),
        None if hold.reason == PreparationHold::COLD_PANE_UNOBSERVED => {
            Completion::ReadinessHeld(evidence("held"))
        }
        None => Completion::Held(evidence("held")),
    }
}

/// The first prompt a driver handed over, mapped as the cold submit ends; a Herdr pane's physical
/// writer is bound before the owner's first ready, so no fallback key is ever pinned.
pub fn created(person: bool, submit: owner_input::CreatedSubmit, writer: Option<String>) -> Leaf {
    use crate::services::claude_tui::guarded_outcome::SubmissionError;
    Box::new(move |frame| {
        if let Some(Err(refused)) = writer.as_deref().map(owner_input::bind_writer) {
            owner_input::vetoed(&refused);
            return Ok(Completion::NotSent(NoKey::new(Cause::Other, refused)));
        }
        if person {
            owner_input::admit_person();
        }
        Ok(match submit(frame) {
            Ok(()) => Completion::Submitted,
            Err(SubmissionError::Held(hold)) => held(&hold, writer.is_some()),
            Err(error) => Completion::WriteUncertain(format!("{error:?}")),
        })
    })
}

mod claude;
mod codex;
#[cfg(test)]
#[path = "effect/herdr_fixture_tests.rs"]
mod herdr;
#[cfg(any(test, feature = "test-support"))]
pub use claude::pause_capture as pause_claude_capture;
pub use claude::{BusyClaude, ProbeGuard};
pub use codex::{BusyCodexHerdr, CodexInput};

#[cfg(test)]
#[path = "effect_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "native_receipt_tests.rs"]
mod native_receipt_tests;
