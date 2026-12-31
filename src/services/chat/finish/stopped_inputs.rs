use super::*;
use crate::services::claude::hosted_stop_restored::with_restored_composer;
use crate::services::claude_tui::host_input::InputRun;
use crate::services::session_host::hosted_run;
use crate::services::tui_input::human_frame::history::v2::native::Disposition::{
    TransferredUnverified, WithdrawnNotExecuted,
};

#[derive(Default)]
struct StoppedInputs {
    returns: BTreeMap<u64, (AttemptId, Vec<u64>)>,
    buttons: Vec<AttemptId>,
}

impl Port {
    fn stopped_inputs(
        &self,
        state: &ChannelStore,
        observed: &Observation,
        current: &Observation,
        origin: &NoticeOrigin,
        proof: &Evidence,
    ) -> Result<StoppedInputs, String> {
        let mut inputs = StoppedInputs::default();
        let removed =
            |e: &Evidence| matches!(e.disposition, WithdrawnNotExecuted | TransferredUnverified);
        if !(removed(proof) || proof.ticket.owning_episode.is_some()) {
            return Ok(inputs);
        }
        let ledger = state.settlement();
        let stopped = |id: &AttemptId| ledger.native_stop_requested(id);
        let target = &proof.ticket.source.as_ref().ok_or("missing source")?.target;
        let same = |ticket: &Ticket| ticket.source.as_ref().is_some_and(|s| s.target == *target);
        let closed = observed.evidence.iter().find_map(|e| {
            let id = attempt(&e.namespace, &e.ticket).ok()?;
            (same(&e.ticket) && stopped(&id)).then_some((e.run.as_ref()?.start, e.closer_range?.0))
        });
        let codex = self.shared.provider == ProviderKind::Codex;
        let registrations = registered(state, observed);
        let requested = closed.is_some()
            || registrations.iter().any(|r| {
                r.candidate
                    && same(&r.ticket)
                    && attempt(&r.namespace, &r.ticket).is_ok_and(|id| stopped(&id))
            });
        if !requested && !(codex && removed(proof)) {
            return Ok(inputs);
        }
        let ordinals = self.check(state, observed, current, origin)?;
        for r in registrations {
            let ticket = &r.ticket;
            if !r.candidate || r.not_sent || ticket.owning_episode.is_some() || !same(ticket) {
                continue;
            }
            let id = attempt(&r.namespace, ticket)?;
            let Some((attr, false)) = state.restart_group(&id, &origin.execution_nonce) else {
                continue;
            };
            let Some(bound) = ledger.attempt(&id).and_then(|a| a.phase.source()) else {
                continue;
            };
            if !ordinals.contains(&bound.ordinal) {
                continue;
            }
            let source = ticket.source.as_ref().ok_or("missing joined source")?;
            let evidence = observed
                .evidence
                .iter()
                .position(|e| e.ticket == *ticket)
                .map(|i| source_evidence(observed, current, i, target))
                .transpose()?;
            if evidence.as_ref().is_some_and(|e| !removed(e)) {
                continue;
            }
            let in_turn = match closed {
                Some((start, end)) => {
                    source.offset >= start && (source.offset <= end || evidence.is_some())
                }
                None => evidence.is_some(),
            };
            if !in_turn {
                continue;
            }
            if r.receipts.is_empty()
                && r.absorbed_membership.is_none()
                && evidence.is_some_and(|e| e.disposition == WithdrawnNotExecuted)
            {
                inputs
                    .returns
                    .insert(attr.key.identity.primary, (id, attr.originals().collect()));
            } else {
                inputs.buttons.push(id);
            }
        }
        Ok(inputs)
    }

    pub(super) async fn settle_stopped_inputs(
        &self,
        owner: &Owner,
        observed: &Observation,
        current: &Observation,
        origin: &NoticeOrigin,
        proof: &Evidence,
    ) -> Result<bool, String> {
        let state = owner.lock().await;
        let StoppedInputs {
            mut returns,
            mut buttons,
        } = self.stopped_inputs(&state, observed, current, origin, proof)?;
        if returns.is_empty() && buttons.is_empty() {
            return Ok(false);
        }
        let revision = state.settlement().revision();
        drop(state);
        let shared = self.shared.clone();
        let channel = ChannelId::new(self.channel);
        let clear = self.shared.provider == ProviderKind::Claude && !returns.is_empty();
        let target = proof.ticket.key.target();
        let owner = owner.clone();
        let origin = origin.clone();
        let logical = origin.logical_session.clone();
        let action = async move {
            let mailbox = shared.mailbox(channel);
            let mut store = owner.try_lock().map_err(|_| "native settlement busy")?;
            if store.settlement().revision() != revision {
                return Err("native stop superseded".into());
            }
            if clear {
                let pool = shared
                    .pg_pool
                    .as_ref()
                    .ok_or("hosted stop storage missing")?;
                let host = canonical_host(&shared, pool, channel).await;
                let source = &origin.record.source;
                let meta = std::fs::metadata(&source.path).map_err(|e| e.to_string())?;
                if meta.len() != origin.record.end
                    || crate::services::tui_o::shadow::capture::file_identity(&meta)
                        != (source.dev, source.ino)
                {
                    return Err("stopped transcript changed".into());
                }
                let cleared = matches!(host, HostedLookup::Found(row)
                    if matches!(&row.record, HostedRecord::Known(host)
                        if host.state == HostedState::Bound
                            && host.holds_target(&target)
                            && hosted_run::of(host).is_some_and(|pane| pane.empty_composer() == InputRun::Applied)));
                if !cleared {
                    buttons.extend(std::mem::take(&mut returns).into_values().map(|(id, _)| id));
                }
            }
            let mut queued = Vec::new();
            for (id, originals) in returns.into_values().rev() {
                store
                    .return_ended(&mailbox, id)
                    .await
                    .map_err(store_error)?;
                queued.extend(originals);
            }
            for id in &buttons {
                settle_unreceived(&mut store, id, Some(Cancellation::Ended)).await?;
            }
            Ok(queued)
        };
        let queued = if clear {
            with_restored_composer(logical, action).await?
        } else {
            action.await?
        };
        mark_returned(&self.shared, channel, queued).await;
        Ok(true)
    }
}
