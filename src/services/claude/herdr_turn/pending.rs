//! A Pending execution from an earlier turn: attached once its own start is logged, or refused
//! with a typed cause the owner waits on.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;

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
        if record.owner != turn.owner
            || context.channel_id != Some(turn.channel_id)
            || context.tmux_session != turn.owner.logical_key
            || context.owner_runtime_root
                != crate::services::session_host::current_tmux_owner_marker()
            || !matches!(crate::services::session_host::surface_policy::relation(turn.channel_id),
                crate::services::session_host::surface_policy::Relation::Child { parent: current } if current == parent)
        {
            return Err("pending child owner changed".into());
        }
        not_held(nonce)?;
    }
    if adopted && unplaced_resolved(turn, runtime, ports, nonce)? == Resolution::Retired {
        if parent.is_some() {
            let plan = successor(turn, runtime, nonce)?;
            let child = Some((plan, turn.child_original()?));
            return handoff::launch_planned(turn, runtime, ports, child);
        }
        return handoff::launched_source(turn, runtime, ports);
    }
    let session_id = context
        .expected_native_session_id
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
    } else {
        record
    };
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

type Original = (u64, u64);
type ClaimedOriginal = (u64, std::rc::Rc<dyn Fn() -> Result<Original, String>>);

thread_local! {
    static CLAIMED_ORIGINAL: std::cell::RefCell<Option<ClaimedOriginal>> =
        const { std::cell::RefCell::new(None) };
}

impl HerdrTurn<'_> {
    pub fn with_claimed_child_original<R>(
        channel: u64,
        read: impl Fn() -> Result<(u64, u64), String> + 'static,
        run: impl FnOnce() -> R,
    ) -> R {
        struct Restore(Option<ClaimedOriginal>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CLAIMED_ORIGINAL.set(self.0.take());
            }
        }
        let _restore = Restore(CLAIMED_ORIGINAL.replace(Some((channel, std::rc::Rc::new(read)))));
        run()
    }

    pub(super) fn child_original(&self) -> Result<Option<Original>, String> {
        use crate::services::claude_tui::owner_input;
        if owner_input::key_attempted() == Some(true) {
            return Err("child input may have been sent".into());
        }
        if let Some(original) = owner_input::original_identity() {
            return Ok(Some(original));
        }
        match CLAIMED_ORIGINAL.with_borrow(Clone::clone) {
            Some((channel, read)) if channel == self.channel_id => read().map(Some),
            Some(_) => Err("child original is for another channel".into()),
            None => Ok(None),
        }
    }

    pub fn plan_child(
        &self,
        plan: &crate::services::turn_host::HerdrTurnPlan,
        session_key: Option<&str>,
    ) -> Result<Option<crate::services::herdr_launch::ChildLaunchPlan>, String> {
        self.checked_child_plan(plan, session_key, false)
    }

    fn checked_child_plan(
        &self,
        plan: &crate::services::turn_host::HerdrTurnPlan,
        session_key: Option<&str>,
        require_unsent: bool,
    ) -> Result<Option<crate::services::herdr_launch::ChildLaunchPlan>, String> {
        use crate::services::herdr_launch::{self, ChildLaunchPlan};
        plan.child_for_execution(
            &crate::services::provider::ProviderKind::Claude,
            self.channel_id,
            session_key,
            &self.owner,
            |parent, read| {
                let unsent = match read {
                    Ok(Some(row))
                        if matches!(&row.record, HostedRecord::Known(record)
                        if record.state == HostedState::Retired
                            && record.location.is_none() && record.expected.is_none())
                            && (require_unsent
                                || !herdr_launch::o_writer_ready(
                                    self.channel_id,
                                    RuntimeHandoffKind::ClaudeTui,
                                )) =>
                    {
                        Some(unsent_child(self, parent, row)?)
                    }
                    _ if require_unsent => return Err("child retirement changed".into()),
                    _ => None,
                };
                ChildLaunchPlan::issue(
                    &self.owner,
                    &self.endpoint,
                    parent,
                    read,
                    unsent,
                    crate::services::tui_o::cutover::claude_thread::launch_policy,
                    herdr_launch::o_writer_ready,
                )
            },
        )
    }
}

fn unsent_child(
    turn: &HerdrTurn<'_>,
    parent: u64,
    row: &HostedObservation,
) -> Result<crate::services::herdr_launch::UnsentChild, String> {
    use crate::db::dispatched_sessions::hosted_execution::resume_plan;
    use crate::services::herdr_launch::UnsentChild;

    let original = turn.child_original()?.ok_or("no child attempt identity")?;
    let HostedRecord::Known(record) = &row.record else {
        return Err("no child retirement".into());
    };
    if record.owner != turn.owner {
        return Err("child retirement changed".into());
    }
    not_held(&record.execution_nonce)?;
    let proof = UnsentChild::from_unplaced(record, parent)?;
    let runtime = Handle::try_current().map_err(|error| error.to_string())?;
    let still_fresh = runtime.block_on(async {
        let Some(plan) = resume_plan::load_plan_pg(turn.pool, row.session_id(), original)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok::<_, String>(false);
        };
        let generation = resume_plan::clear_generation_pg(turn.pool, &turn.owner)
            .await
            .map_err(|error| error.to_string())?;
        Ok(plan["next_mode"] == "fresh" && plan["clear_generation"].as_i64() == Some(generation))
    })?;
    if !still_fresh {
        return Err("child resume plan changed".into());
    }
    Ok(proof)
}

fn successor(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    nonce: &str,
) -> Result<crate::services::herdr_launch::ChildLaunchPlan, String> {
    let HostedLookup::Found(row) = runtime.block_on(load(turn.pool, &turn.owner)) else {
        return Err("child retirement unreadable".into());
    };
    if !matches!(&row.record, HostedRecord::Known(record)
        if record.owner == turn.owner && record.execution_nonce == nonce
            && record.state == HostedState::Retired
            && record.location.is_none() && record.expected.is_none())
    {
        return Err("child retirement changed".into());
    }
    let key = row.session_key().map(str::to_owned);
    let plan = crate::services::turn_host::HerdrTurnPlan {
        endpoint: turn.endpoint.clone(),
        row: Some(row),
        bootstrap: false,
    };
    turn.checked_child_plan(&plan, key.as_deref(), true)?
        .ok_or_else(|| "child successor route changed".into())
}
