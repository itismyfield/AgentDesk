//! A Pending execution from an earlier turn: attached once its own start is logged, or refused
//! with a typed cause the owner waits on.
use super::*;

/// A Pending execution from an earlier turn, attached once the log holds its own start; a pane
/// without evidence is proven first, and each refusal is typed by its cause for the owner's wait.
pub(super) fn pending_source(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
    record: &HostedExecution,
) -> Result<Attached, String> {
    use crate::domain::retry_wait::RetryCause as Cause;
    let nonce = &record.execution_nonce;
    let adopted = record.location.is_none() && record.expected.is_none();
    let context = execution_context("claude", nonce)?;
    let parent = context.claude_thread_writer_parent();
    if let Some(parent) = parent {
        if record.owner != turn.owner || context.channel_id != Some(turn.channel_id)
            || context.tmux_session != turn.owner.logical_key
            || context.owner_runtime_root != crate::services::session_host::current_tmux_owner_marker()
            || !matches!(crate::services::session_host::surface_policy::relation(turn.channel_id),
                crate::services::session_host::surface_policy::Relation::Child { parent: current } if current == parent)
        {
            return Err("pending child owner changed".into());
        }
        crate::services::session_host::thread_host::record_judged(turn.channel_id, None);
        not_held(nonce)?;
    }
    if adopted && unplaced_resolved(turn, runtime, ports, nonce)? == Resolution::Retired {
        if let Some(parent) = parent {
            let plan = successor(turn, runtime, nonce, parent)?;
            return handoff::launch_planned(turn, runtime, ports, Some(plan));
        }
        return handoff::launched_source(turn, runtime, ports);
    }
    let session_id = context.expected_native_session_id
        .ok_or("herdr turn: the pending launch named no session")?;
    let refused =
        |cause: Cause, detail: String| retry_probe::refused(turn, &session_id, cause, &detail);
    let unproven = || Cause::PendingUnproven {
        nonce: nonce.clone(),
    };
    let proven;
    let resolved;
    let record = if adopted && parent.is_some() {
        resolved = reloaded(turn, runtime, nonce)?;
        &resolved
    } else { record };
    let record = match record.location {
        Some(_) if record.expected.is_none() => {
            if let Err(gap) = never_attached::probe_again(turn, runtime, ports) {
                let detail = never_attached::refusal(turn, record, &session_id, Err(gap));
                return Err(refused(unproven(), detail));
            }
            proven = reloaded(turn, runtime, nonce).map_err(|e| refused(unproven(), e))?;
            &proven
        }
        _ => record,
    };
    let logical = turn.owner.logical_key.as_str();
    if !start_logged(turn.channel_id, logical, nonce, &session_id) {
        let (cause, detail) = match adopted {
            true => (
                Cause::PendingUnplaced {
                    nonce: nonce.clone(),
                },
                format!(
                    "herdr turn: pending execution {nonce} took its launched pane; no start of \
                     {session_id} is logged yet"
                ),
            ),
            false => {
                let evidence = record
                    .expected
                    .as_ref()
                    .map(drop)
                    .ok_or("no evidence recorded");
                let evidence = evidence.map_err(str::to_owned);
                let detail = never_attached::refusal(turn, record, &session_id, evidence);
                (
                    Cause::PendingUnstarted {
                        nonce: nonce.clone(),
                    },
                    detail,
                )
            }
        };
        return Err(refused(cause, detail));
    }
    attach(turn, runtime, ports, nonce, (&session_id, false))
}

/// Pending execution `nonce` read again once its probe recorded the evidence it lacked.
fn reloaded(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    nonce: &str,
) -> Result<HostedExecution, String> {
    match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record)
                if record.execution_nonce == nonce && record.state == HostedState::Pending =>
            {
                Ok(record)
            }
            other => Err(format!("herdr turn: row moved on: {other:?}")),
        },
        other => Err(format!("herdr turn: row unreadable: {other:?}")),
    }
}

/// The turn's resolution of its unplaced Pending `nonce`: adopted, or retired for a fresh launch.
fn unplaced_resolved(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
    nonce: &str,
) -> Result<Resolution, String> {
    let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
    let target = Unplaced {
        pool: turn.pool,
        owner: &turn.owner,
        nonce,
        endpoint: &turn.endpoint,
        host,
        quiet: unplaced::quiet(),
        close_unrecorded: ports.owner_port().close_unrecorded,
    };
    unplaced::resolve_for_turn(runtime, ports.unplaced_lease(&turn.owner), target)
}

fn successor(
    turn: &HerdrTurn<'_>, runtime: &Handle, nonce: &str, parent: u64,
) -> Result<crate::services::herdr_launch::ChildLaunchPlan, String> {
    use crate::db::dispatched_sessions::hosted_execution::resume_plan;
    use crate::services::claude_tui::owner_input;
    use crate::services::herdr_launch::UnsentChild;
    use crate::services::session_host::thread_launch::{ThreadLaunchFacts, ThreadLaunchQuery, ThreadLaunch, HerdrLaunchKind};
    let original = owner_input::original_identity().ok_or("no child attempt identity")?;
    if owner_input::key_attempted() != Some(false) { return Err("child input may have been sent".into()); }
    not_held(nonce)?;
    let HostedLookup::Found(row) = runtime.block_on(load(turn.pool, &turn.owner)) else {
        return Err("child retirement unreadable".into());
    };
    let HostedRecord::Known(record) = &row.record else { return Err("no child retirement".into()); };
    if record.owner != turn.owner || record.execution_nonce != nonce {
        return Err("child retirement changed".into());
    }
    let proof = UnsentChild::from_unplaced(record, parent)?;
    let plan = runtime.block_on(resume_plan::load_plan_pg(turn.pool, row.session_id(), original))
        .map_err(|error| error.to_string())?.ok_or("no original child plan")?;
    if plan["next_mode"] != "fresh" || plan["clear_generation"].as_i64() != Some(runtime.block_on(
        resume_plan::clear_generation_pg(turn.pool, &turn.owner)).map_err(|error| error.to_string())?) {
        return Err("child resume plan changed".into());
    }
    let key = row.session_key().map(str::to_owned);
    let read = Ok(Some(row));
    let judge = ThreadLaunchFacts::new(turn.channel_id, ThreadLaunchQuery::Turn)
        .with_observation(key.as_deref(), &read).judge(&ProviderKind::Claude);
    if !matches!(judge, ThreadLaunch::Herdr { kind: HerdrLaunchKind::ChildFresh, endpoint }
        if endpoint.key == turn.endpoint.config_key && endpoint.socket_path == Path::new(&turn.endpoint.socket_addr)
            && endpoint.herdr_session == turn.endpoint.herdr_session && endpoint.execution_node == turn.endpoint.execution_node) {
        return Err("child successor route changed".into());
    }
    crate::services::herdr_launch::ChildLaunchPlan::issue(&turn.owner, &turn.endpoint, parent, &read, Some(proof))
}
