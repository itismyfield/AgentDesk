//! The owner's effect for one reserved attempt: its provider leaf runs inside the owner scope and
//! the attempt settles from what the leaf proved, never from a resend.
#![cfg(unix)]
use std::sync::Arc;

use super::cold::{NativeOwner, cold_observed};

use crate::services::claude_tui::busy_inject;
use crate::services::claude_tui::host_input::busy::BusyWait as Wait;
use crate::services::claude_tui::owner_input;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, SeedStopAuthority};

/// One attempt's input as the actor prepared it; the frame may carry several sources.
pub struct PreparedPayload {
    pub frame: String,
    pub sources: Vec<String>,
    pub attempt: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completion {
    /// Content and Enter went, whether or not the transcript receipt was observed.
    Submitted,
    /// No key reached the pane for a reason a later look may clear; the original waits at the
    /// front. Only the leaf answers this: `run` reports it as a NotSent once the owner holds it.
    Held(String),
    /// The owner verified a live turn that must finish before its original is retried.
    TurnHeld(String),
    /// A tmux idle preparation held before any key; its original gets the owner's fixed due.
    ReadinessHeld(String),
    /// No key reached the pane and the owner holds the proof; the original stays in custody.
    NotSent(String),
    /// No key reached the pane and no later look can supply its evidence: the owner drops the
    /// input with one notice. Only the leaf answers this; `run` reports it as a NotSent.
    Refused(String),
    /// C-s went but no content: a person's draft may be parked.
    Failed(String),
    /// Content may have reached the pane; it is never sent again.
    WriteUncertain(String),
}

/// The refusal of a pane showing a modal: the original is held at the front, not retained.
pub const MODAL: &str = "Modal";

/// Classifies the leaf's no-key evidence before the owner commits custody.
fn refused(reason: String, wait: Wait, pre_key_hold: bool) -> Completion {
    owner_input::vetoed(&reason);
    match wait {
        Wait::Turn => Completion::Held(reason),
        Wait::Unproven if pre_key_hold => Completion::ReadinessHeld(reason),
        Wait::Unproven => Completion::Held(reason),
        Wait::Never => Completion::NotSent(reason),
    }
}

fn codex_waits(veto: crate::services::codex_tui::busy_inject::Veto) -> Wait {
    use crate::services::codex_tui::busy_inject::Veto::*;
    match veto {
        InvalidInput => Wait::Never,
        Modal => Wait::Turn,
        LockContended
        | PaneUnavailable
        | ComposerUnread
        | DraftNavigationUnproven
        | DraftSelectionUnproven
        | DraftCommandUnproven
        | DraftPasteTransformUnproven
        | DraftPlaceholderUnproven
        | DraftNotFullyVisible
        | DraftImagePositionUnproven
        | NotSteerable
        | NotBusy
        | TurnUnknown
        | TurnChanged
        | TranscriptUnavailable
        | LoadFailed
        | LedgerFull
        | AmbiguousIdenticalPending => Wait::Unproven,
    }
}

/// A refusal before any key, marked so a caller never takes it for a write that may have landed.
pub fn unsent(error: String) -> String {
    match error.starts_with("NotSent(") {
        true => error,
        false => format!("NotSent({error:?})"),
    }
}

/// Whether a failed attempt surely put no content in the pane; anything else may have.
pub fn surely_unsent(error: &str) -> bool {
    error.starts_with("NotSent(") || error.starts_with("Failed(")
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
) -> Result<Completion, String> {
    run_with_owner(mailbox, clock, leaf, None).await
}

pub(super) async fn run_with_owner(
    mailbox: &ChannelMailboxHandle,
    clock: Clock,
    leaf: Leaf,
    owner: Option<NativeOwner>,
) -> Result<Completion, String> {
    // Only a panicked effect may have written; every other refusal here comes before the leaf.
    let (identity, outcome) = cold_observed(mailbox, clock(), clock.clone(), leaf, owner)
        .await
        .map_err(|e| {
            if e.starts_with("cold effect ") {
                e
            } else {
                unsent(e)
            }
        })?;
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
        let turn_held = matches!(&completion, Completion::TurnHeld(_));
        let readiness_held = proof.cold_pane_held()
            || matches!(&completion, Completion::ReadinessHeld(_))
            || (pre_key_hold
                && match &completion {
                    Completion::Refused(_) => true,
                    Completion::Held(_) => false,
                    // A proven pre-key refusal holds whatever the leaf reported, even its Err.
                    _ => !crate::services::turn_orchestrator::queued_head::v2::permanent_no_key(
                        proof.reason(),
                    ),
                });
        let held = turn_held || readiness_held || matches!(&completion, Completion::Held(_));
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
                // A proven live turn ends the preparation wait. Under the staged policy, the
                // owner's tick enforces the abnormal-wait cap. Other holds use the readiness due.
                let ended = !turn_held && !pre_key_hold && owner.leaf_outlived_due(&key, &*at);
                match (held && !ended, refused || ended) {
                    // A restart greeting a Herdr stop closed is cancelled, never held to run later.
                    (true, _) if stopped && owner.seed_attempt(&key) => {
                        let attempt = key.clone();
                        let stop = SeedStopAuthority::Reserved { attempt, proof };
                        owner.cancel_seed_not_sent(stop)
                    }
                    (true, _) if readiness_held => owner.hold_readiness_not_sent(&key, proof, at()),
                    (true, _) if turn_held => owner.hold_turn_not_sent(&key, proof),
                    (true, _) => owner.hold_not_sent(&key, proof),
                    (_, true) => owner.refuse_not_sent(&key, proof),
                    _ => owner.retain_not_sent(&key, proof),
                }
                .map(|()| ended)
            })
            .await
            .map_err(unsent)?;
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
            | Completion::TurnHeld(reason)
            | Completion::ReadinessHeld(reason)
            | Completion::NotSent(reason)
            | Completion::Refused(reason) => Completion::NotSent(reason),
            other => Completion::NotSent(format!("{other:?}")),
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
        Completion::Failed(_) => Some(crate::logging::intake_timing::Outcome::Failed),
        _ => Some(crate::logging::intake_timing::Outcome::Uncertain),
    });
    Ok(match completion {
        Completion::Held(reason)
        | Completion::TurnHeld(reason)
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

/// Raises the original's notice if its draft could not be parked.
pub type DraftNotice = Box<dyn FnOnce() + Send>;

/// Leaves a read of the Claude pane that refused under a screen Enter may not submit on, so its
/// recovery wakes the drive.
fn arm_screen(channel: u64, pane: busy_inject::BusyTarget) {
    super::held_watch::arm(
        channel,
        Box::new(move || busy_inject::screen_submits(&pane)),
    );
}

/// Leaves `clear`, a read of the refusal's own cause, with the held watch: its first clear look after
/// the hold wakes the drive once, even when the cause had cleared before, and a lost pane ends it.
pub(super) fn arm_cause(
    channel: u64,
    pane: busy_inject::BusyTarget,
    clear: impl FnMut() -> bool + Send + 'static,
) {
    let probe = crate::services::claude_tui::host_input::busy::cause(pane, clear);
    super::held_watch::arm(channel, probe);
}

/// Whether tmux loads a buffer for `pane` again; the probe's buffer is deleted and nothing pasted.
pub(super) fn loads(pane: busy_inject::BusyTarget) -> impl FnMut() -> bool + Send + 'static {
    crate::services::claude_tui::host_input::busy::loads(pane)
}

/// A hold waits at the front for the look that clears it; one no look clears is retained with
/// its resend ask, or refused for good when its readiness windows ended without evidence.
fn held(hold: &crate::services::claude_tui::input::PreparationHold) -> Completion {
    use crate::services::claude_tui::readiness::Unproven;
    match hold.unproven {
        Some(Unproven::Refused) => Completion::Refused(format!("unproven: {hold:?}")),
        Some(Unproven::Retained | Unproven::Lost) => {
            Completion::NotSent(format!("unproven: {hold:?}"))
        }
        None if hold.reason
            == crate::services::claude_tui::input::PreparationHold::COLD_PANE_UNOBSERVED =>
        {
            Completion::ReadinessHeld(format!("held: {hold:?}"))
        }
        None => Completion::Held(format!("held: {hold:?}")),
    }
}

/// An idle Claude tmux pane: main's warm submission, whose stash the owner scope admits.
pub fn idle_claude(
    pane: busy_inject::BusyTarget,
    session: String,
    channel: u64,
    receipt: Arc<crate::services::provider::CancelToken>,
) -> Leaf {
    use crate::services::claude_tui::{
        guarded_outcome::SubmissionError, host_input, input::PreparationHold, readiness,
    };
    Box::new(move |frame| {
        crate::services::claude_tui::guarded_outcome::with_receipt_sink(Some(&receipt), || {
            let sent = crate::services::claude_tui::input::send_warm_followup_owned(
                &session, &frame, None,
            );
            // A stop that took the writer's gate first left no key and nothing to send again.
            if sent.is_err() && receipt.native_stop.receipt_sink().stopped_before_key() {
                owner_input::stop_took_gate();
                return Ok(Completion::WriteUncertain("stopped_before_key".into()));
            }
            match sent {
                Ok(()) => Ok(Completion::Submitted),
                Err(SubmissionError::Held(hold)) if hold.modal => {
                    arm_screen(channel, pane.clone());
                    Ok(Completion::Held(MODAL.into()))
                }
                Err(SubmissionError::Held(hold)) if hold.confirmed_turn => {
                    Ok(Completion::TurnHeld(format!("held: {hold:?}")))
                }
                Err(SubmissionError::Held(hold))
                    if hold.reason == PreparationHold::OWNER_READINESS_DEADLINE =>
                {
                    Ok(Completion::Refused(format!("unproven: {hold:?}")))
                }
                Err(SubmissionError::Held(hold))
                    if hold.waits_for_idle_evidence()
                        && host_input::observe_draft(&session).as_deref().is_some_and(
                            |capture| {
                                !readiness::idle::focus_modal(capture)
                                    && readiness::empty_draft(capture)
                            },
                        ) =>
                {
                    Ok(Completion::ReadinessHeld(format!("held: {hold:?}")))
                }
                Err(SubmissionError::Held(hold)) => Ok(held(&hold)),
                Err(error) => Ok(Completion::WriteUncertain(format!("{error:?}"))),
            }
        })
    })
}

/// The first prompt a driver handed over, mapped as the cold submit ends; a Herdr pane's physical
/// writer is bound before the owner's first ready, so no fallback key is ever pinned.
pub fn created(submit: owner_input::CreatedSubmit, writer: Option<String>) -> Leaf {
    use crate::services::claude_tui::guarded_outcome::SubmissionError;
    Box::new(move |frame| {
        if let Some(Err(refused)) = writer.as_deref().map(owner_input::bind_writer) {
            owner_input::vetoed(&refused);
            return Ok(Completion::NotSent(refused));
        }
        Ok(match submit(frame) {
            Ok(()) => Completion::Submitted,
            Err(SubmissionError::Held(hold)) => held(&hold),
            Err(error) => Completion::WriteUncertain(format!("{error:?}")),
        })
    })
}

/// The first prompt of a Claude tmux execution the launch just created; `ticket` keeps what the
/// provider's observer reads next.
#[cfg(any(test, feature = "test-support"))]
pub fn cold_claude(
    session: String,
    transcript: String,
    offset: u64,
    ticket: Arc<std::sync::Mutex<Option<crate::services::claude::first_input::Submitted>>>,
) -> Leaf {
    use crate::services::claude::first_input::submit_created;
    created(
        Box::new(move |frame| {
            let submitted = submit_created(&transcript, offset, &session, &frame)?;
            *ticket.lock().unwrap_or_else(|e| e.into_inner()) = Some(submitted);
            Ok(())
        }),
        None,
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn cold_claude_fixture(
    fixture: &crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture,
    name: &str,
    channel: u64,
    frame: &str,
) -> (serde_json::Value, std::path::PathBuf) {
    use crate::services::claude_tui::input::submission::tests::{frame_renderer, screen};
    frame_renderer(
        fixture,
        name,
        frame,
        &screen(""),
        &screen(frame),
        &screen(""),
    );
    let target = publish_cold_execution(name, channel);
    let transcript = fixture.root.path().join(format!("{name}.jsonl"));
    crate::services::claude_tui::readiness::test_support::pre_source(name, &transcript);
    (target, transcript)
}

#[cfg(any(test, feature = "test-support"))]
pub fn publish_cold_execution(name: &str, channel: u64) -> serde_json::Value {
    use serde_json::json;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let root = crate::services::session_host::current_tmux_owner_marker();
    let context = json!({"schema":1,"provider":"claude","created_at":chrono::Utc::now(),
        "execution_nonce":nonce,"tmux_session":name,"channel_id":channel,
        "owner_runtime_root":root,"host":"owner-cold-test","expected_native_session_id":null,
        "launch_mode":"fresh","provider_root":null});
    crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(
        serde_json::from_value(context).unwrap(),
    )
    .unwrap();
    let marker = crate::services::session_host::session_temp_path(name, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    json!({"host":"tmux","owner":name,"root":root,"execution_nonce":nonce})
}

mod claude;
mod codex;
#[cfg(test)]
#[path = "effect/herdr_fixture_tests.rs"]
mod herdr;
#[cfg(any(test, feature = "test-support"))]
pub use claude::pause_capture as pause_claude_capture;
pub use claude::{BusyClaude, ProbeGuard};
pub use codex::{BusyCodex, BusyCodexHerdr, CodexInput, idle_codex};

#[cfg(test)]
#[path = "effect_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "native_receipt_tests.rs"]
mod native_receipt_tests;
