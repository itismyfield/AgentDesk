use super::{
    BindingTarget, Handle, HerdrTurn, HerdrTurnPorts, HostedLookup, HostedRecord, HostedState,
    binding_events_since, execution_context, load,
};

pub(super) struct Spent {
    pub(super) nonce: String,
    pub(super) session: String,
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
    let logical = &turn.owner.logical_key;
    let launch = execution_context("claude", nonce).ok()?;
    let started = binding_events_since(turn.channel_id, 0)
        .ok()?
        .iter()
        .any(|event| {
            event.tmux_session == *logical
                && event.execution_nonce.as_deref() == Some(nonce.as_str())
                && !matches!(event.new, BindingTarget::Rejected { .. })
        });
    let own = launch.tmux_session == *logical;
    let session = launch
        .expected_native_session_id
        .filter(|_| own && !started)?;
    Some(Spent {
        nonce: nonce.clone(),
        session,
    })
}

pub(super) fn fresh(plan: Option<&serde_json::Value>, spent: Option<&Spent>) -> bool {
    let left = |plan: &serde_json::Value| plan["resume_remaining"].as_i64();
    spent.is_some()
        && plan.is_some_and(|plan| {
            plan["next_mode"] == "fresh" || left(plan).is_some_and(|left| left <= 1)
        })
}

pub(super) fn watch<'a>(
    turn: &'a HerdrTurn<'_>,
    runtime: &'a Handle,
    ports: &'a dyn HerdrTurnPorts,
    nonce: &'a str,
) -> impl FnMut() -> bool + 'a {
    let record_of = move || match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce => Some(record),
            _ => None,
        },
        _ => None,
    };
    let mut execution = None;
    move || {
        if execution.is_none() {
            execution = record_of();
        }
        execution
            .as_ref()
            .is_some_and(|record| ports.provider_exited(record))
    }
}
