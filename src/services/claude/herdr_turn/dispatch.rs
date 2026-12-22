use super::pending::pending_source;
use super::*;
use crate::services::herdr_launch::{ChildLaunchPlan, check_child};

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
    check_child(
        child.as_ref(),
        &turn.owner,
        &turn.endpoint,
        turn.row,
        turn.force_fresh,
        "child execution predecessor changed",
    )?;
    let _launching = clear_epoch::Launching::enter(&turn.owner)?;
    before_start::prepare_interrupt(
        ProviderKind::Claude,
        &turn.owner,
        turn.cancel.as_deref(),
        crate::services::claude_tui::input::PROMPT_READY_CANCELLED_ERROR,
    )?;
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
        prompt_and_read(&turn, &runtime, attached, (lineage, notice), sender, ports)
    })
}
