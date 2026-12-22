use super::{
    BindingTarget, Handle, HerdrTurn, HerdrTurnPorts, HostedLookup, HostedRecord, HostedState,
    binding_events_since, execution_context, load,
};

pub(super) struct Spent {
    pub(super) nonce: String,
    pub(super) session: String,
}

fn started(turn: &HerdrTurn<'_>, nonce: &str) -> Option<bool> {
    let logical = &turn.owner.logical_key;
    let events = binding_events_since(turn.channel_id, 0).ok()?;
    Some(events.iter().any(|event| {
        event.tmux_session == *logical
            && event.execution_nonce.as_deref() == Some(nonce)
            && !matches!(event.new, BindingTarget::Rejected { .. })
    }))
}

pub(super) fn spent(turn: &HerdrTurn<'_>, record: &HostedRecord) -> Option<Spent> {
    let HostedRecord::Known(record) = record else {
        return None;
    };
    if record.state != HostedState::Retired
        || record.owner != turn.owner
        || record.location.is_none()
    {
        return None;
    }
    let nonce = &record.execution_nonce;
    let launch = execution_context("claude", nonce).ok()?;
    let own = launch.tmux_session == turn.owner.logical_key;
    let unstarted = started(turn, nonce) == Some(false);
    let session = launch
        .expected_native_session_id
        .filter(|_| own && unstarted)?;
    Some(Spent {
        nonce: nonce.clone(),
        session,
    })
}

pub(super) fn fresh(
    turn: &HerdrTurn<'_>,
    record: &HostedRecord,
    plan: Option<&serde_json::Value>,
    spent: Option<&Spent>,
) -> bool {
    let Some(plan) = plan else {
        return false;
    };
    match plan["next_mode"] == "fresh" {
        true => !matches!(record, HostedRecord::Known(record)
            if started(turn, &record.execution_nonce) != Some(false)),
        false => {
            spent.is_some()
                && plan["resume_remaining"]
                    .as_i64()
                    .is_some_and(|left| left <= 1)
        }
    }
}

pub(super) fn watch_startup<'a>(
    turn: &'a HerdrTurn<'_>,
    runtime: &'a Handle,
    ports: &'a dyn HerdrTurnPorts,
    nonce: &'a str,
) -> impl FnMut() -> Result<bool, String> + 'a {
    let record_of = move || match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce => Some(record),
            _ => None,
        },
        _ => None,
    };
    let mut execution = None;
    let mut trust = crate::services::claude_tui::input::HerdrTrust::default();
    move || {
        if execution.is_none() {
            execution = record_of();
        }
        let Some(record) = &execution else {
            return Ok(false);
        };
        if ports.provider_exited(record) {
            return Ok(true);
        }
        if !trust.finished()
            && let Ok(target) = super::gate(record)
        {
            trust.poll(&target, turn.cancel.as_deref())?;
        }
        Ok(false)
    }
}
