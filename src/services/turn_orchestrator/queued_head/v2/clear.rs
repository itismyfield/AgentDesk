//! Builds the queue change for an explicit clear.
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::turn_orchestrator::clear_channel::ActivePolicy;
use poise::serenity_prelude::MessageId;

impl Owner {
    pub(super) fn plan_clear(
        &self,
        protected: &[MessageId],
        active: ActivePolicy,
    ) -> (SnapshotV2, Vec<MessageId>) {
        let mut next = self.snapshot.clone();
        let at = origin::now_ms();
        let head = next.head_injection.take().filter(|head| {
            head.phase != HeadPhase::Reserved
                && head.members().all(|item| {
                    sources::identity(item)
                        .sources
                        .iter()
                        .all(|source| protected.contains(&MessageId::new(source.message_id)))
                })
        });
        let kept = head.as_ref().map_or(0, |head| head.members().count());
        if let Some(input) = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| head.phase == HeadPhase::Reserved)
        {
            next.owe_attempt(input, TerminalOutcome::Cancelled, at);
        }
        next.owe_queued(
            control::untried(self)..next.items.len(),
            TerminalOutcome::Cancelled,
            at,
        );
        let inputs: Vec<_> = next
            .retained_inputs
            .iter()
            .filter(|entry| control::owes_cancelled(entry))
            .map(|entry| entry.input.clone())
            .collect();
        for input in inputs {
            next.owe_attempt(&input, TerminalOutcome::Cancelled, at);
        }
        let mut discarded: Vec<_> = next
            .items
            .iter()
            .skip(kept)
            .chain(
                next.retained_inputs
                    .iter()
                    .flat_map(|entry| entry.input.members()),
            )
            .map(sources::identity)
            .collect();
        if let Some(pending) = next
            .effort_restart
            .as_ref()
            .and_then(|intent| intent.pending())
        {
            discarded.push(sources::identity(&pending.original));
        }
        // An armed, protected input keeps all members and their exact attempt for late settlement.
        next.items.truncate(kept);
        next.head_injection = head;
        next.retained_inputs.clear();
        next.prune_readiness_holds();
        next.unfinished_handoff = None;
        effort_continue::close_dropped(&mut next, effort_continue::Dropped::All);
        // A clear starts the next session fresh; an unsubmitted continuation is `close_dropped`'s.
        if let Some(intent) = next.effort_restart.as_mut()
            && intent.pending().is_none()
        {
            intent.cancelled = true;
        }
        next.admission_binds.retain(|bind| match &bind.at {
            BindAt::Settled { .. } => true,
            BindAt::Queued { .. } => active == ActivePolicy::Release,
            BindAt::Attempt { identity, attempt } => {
                next.head_injection.as_ref().is_some_and(|head| {
                    head.members()
                        .any(|item| sources::identity(item) == *identity)
                        && head.attempt.as_ref() == Some(attempt)
                })
            }
            _ => false,
        });
        (
            next,
            discarded
                .into_iter()
                .flat_map(|identity| identity.sources)
                .map(|source| MessageId::new(source.message_id))
                .collect(),
        )
    }
}
