//! Rebuilds a cold submit on the execution named by the queue's proven pre-key hold.
use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::claude::first_input;
use crate::services::turn_orchestrator::queued_head::v2_types::{AttemptSource, ColdPaneHold};

pub(super) fn take(
    turn: &StreamingTurn<'_>,
    sender: &std::sync::mpsc::Sender<StreamMessage>,
    claim: FrontClaim,
    owner: Registration,
    reply: Reply,
) -> Option<Taken> {
    if *turn.provider != ProviderKind::Claude {
        return take_owned(turn, Some(claim), owner, reply);
    }
    let front = claim.front().clone();
    let held = tokio::runtime::Handle::current().block_on(owner.mailbox.v2_request(move |slot| {
        Ok(slot.as_ref().and_then(|owner| {
            if !owner.claimed(front.1.message_id, &front) {
                return None;
            }
            owner.front_hold()?.cold_pane.clone()
        }))
    }));
    match held {
        Ok(Some(held)) => Some(Taken::Done(resume(turn, sender, claim, owner, reply, held))),
        Ok(None) => take_owned(turn, Some(claim), owner, reply),
        Err(error) => Some(Taken::Done(Err(Failure::before_key(error)))),
    }
}

pub(super) fn resume(
    turn: &StreamingTurn<'_>,
    sender: &std::sync::mpsc::Sender<StreamMessage>,
    claim: FrontClaim,
    owner: Registration,
    reply: Reply,
    held: ColdPaneHold,
) -> Attempt {
    let AttemptSource::PreSource {
        expected_session_id: Some(sid),
        expected_transcript: Some(transcript),
        ..
    } = &held.attempt.source
    else {
        return Err(Failure::veto(NoKey::new(
            Cause::PaneUnavailable,
            "cold pane source unavailable",
        )));
    };
    let execution_mismatch = owner.attempt["target"] != json!(held.attempt.target);
    if execution_mismatch || owner.phase != target::Phase::Idle {
        let front = claim.front().clone();
        tokio::runtime::Handle::current().block_on(owner.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner missing")?;
            if execution_mismatch {
                owner.hold_cold_execution_mismatch(&front)
            } else {
                owner.hold_front(&front)
            }
        }))?;
        return Err(Failure::veto(NoKey::new(
            Cause::PaneUnavailable,
            "cold pane execution unavailable",
        )));
    }
    let cancel = turn.cancel.clone();
    let _capacity = crate::services::cluster::execution_capacity::acquire(
        turn.pool,
        turn.provider.as_str(),
        turn.channel_id,
        cancel.clone(),
    )
    .map_err(Failure::before_key)?;
    let session = held.attempt.target.owner.as_str();
    cancel.bind_claude_tmux_session(session);
    let at = (session.to_owned(), sid.clone(), transcript.clone());
    let ticket = std::sync::Arc::new(Mutex::new(None));
    let leaf = effect::created(
        Box::new({
            let (ticket, cancel) = (ticket.clone(), cancel.clone());
            move |frame| {
                let submitted =
                    first_input::submit_recovered_prompt((&at.0, &at.1, &at.2), &frame, &cancel)?;
                *ticket.lock().unwrap_or_else(|e| e.into_inner()) = Some(submitted);
                Ok(())
            }
        }),
        None,
    );
    let mut attempt = owner.attempt;
    attempt["source"] = json!(held.attempt.source);
    let payload = PreparedPayload {
        frame: turn.prompt.into(),
        sources: owner.sources,
        attempt,
    };
    let result = submit(
        (&owner.mailbox, owner.clock),
        Some(claim),
        payload,
        leaf,
        owner.native,
    );
    reply(&result);
    result?;
    let sent = ticket
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or("owner submitted without the first prompt's ticket")?;
    first_input::observe_recovered_prompt((session, sid, transcript), sender.clone(), cancel, sent)
        .map_err(Failure::from)
}
