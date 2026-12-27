use super::{
    BindingTarget, HostedRecord, HostedState, HostedTurn, binding_events_since, execution_context,
};

pub(super) struct Spent {
    pub(super) nonce: String,
    pub(super) session: String,
}

fn started(turn: &HostedTurn<'_>, nonce: &str) -> Option<bool> {
    let logical = &turn.owner.logical_key;
    let events = binding_events_since(turn.channel_id, 0).ok()?;
    Some(events.iter().any(|event| {
        event.tmux_session == *logical
            && event.execution_nonce.as_deref() == Some(nonce)
            && !matches!(event.new, BindingTarget::Rejected { .. })
    }))
}

pub(super) fn spent(turn: &HostedTurn<'_>, record: &HostedRecord) -> Option<Spent> {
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
    turn: &HostedTurn<'_>,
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
