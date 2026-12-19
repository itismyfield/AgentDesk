use super::pending::pending_source;
use super::*;
use crate::services::herdr_launch::ChildLaunchPlan;

/// Runs one turn on a blocking thread inside the runtime; every error leaves the pane as it is.
pub fn execute(
    turn: HerdrTurn<'_>,
    ports: &dyn HerdrTurnPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    execute_planned(turn, None, ports, sender)
}

pub fn execute_planned(
    turn: HerdrTurn<'_>,
    child: Option<ChildLaunchPlan>,
    ports: &dyn HerdrTurnPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    crate::config::test_instance::environment::claude_launch_admission()?;
    let runtime = Handle::try_current().map_err(|error| format!("herdr turn: {error}"))?;
    if let Some(plan) = &child {
        plan.check(&turn.owner, &turn.endpoint)?;
        if !turn.force_fresh || !plan.admits(turn.row.unwrap_or(&HostedRecord::Legacy)) {
            return Err("child execution predecessor changed".into());
        }
    }
    let _launching = clear_epoch::Launching::enter(&turn.owner)?;
    if (herdr_stop_settlement_available()
        || crate::services::tui_o::exact_submission::logical_key().is_some())
        && let Some(token) = turn.cancel.as_deref()
        && token
            .try_prepare_herdr_interrupt(ProviderKind::Claude, &turn.owner)
            .is_none()
    {
        return Err(
            match token.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                true => {
                    crate::services::claude_tui::input::PROMPT_READY_CANCELLED_ERROR.to_string()
                }
                false => "herdr turn: the token holds another turn's stop state".to_string(),
            },
        );
    }
    before_start::observed_execution(turn.cancel.as_deref(), || {
        use crate::services::claude_tui::owner_input::Lineage;
        let (attached, lineage) = match turn.row {
            Some(HostedRecord::Known(record)) if record.state == HostedState::Bound => {
                legacy_not_held(&record.execution_nonce)?;
                (bound_source(&turn, ports, record)?, Lineage::Existing)
            }
            Some(HostedRecord::Known(record)) if record.state == HostedState::Pending => {
                legacy_not_held(&record.execution_nonce)?;
                first_input::pending_handover(record, |record| {
                    pending_source(&turn, &runtime, ports, record)
                })?
            }
            Some(HostedRecord::Unknown(_)) => {
                return Err("herdr turn: unreadable hosted record".into());
            }
            _ => {
                let child = match child {
                    Some(plan) => Some((plan, turn.child_original()?)),
                    None if crate::services::session_host::thread_host::herdr_parent(
                        turn.channel_id,
                    )?
                    .is_some() =>
                    {
                        return Err("child launch requires parent authority".into());
                    }
                    None => None,
                };
                (
                    handoff::launch_planned(&turn, &runtime, ports, child)?,
                    Lineage::Created,
                )
            }
        };
        if attached.bound {
            runtime.block_on(bind_once_logged(
                &turn,
                &attached.nonce,
                attached.child.as_deref(),
            ));
        }
        if attached.resumed {
            let _ = sender.send(StreamMessage::ProviderProcessResumed {
                session_id: attached.session_id.clone(),
            });
        }
        let notice = ports.hold_notice();
        prompt_and_read(&turn, &runtime, attached, (lineage, notice), sender)
    })
}
