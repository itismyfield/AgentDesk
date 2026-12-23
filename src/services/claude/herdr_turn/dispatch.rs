use super::pending::pending_source;
use super::*;
use crate::services::claude_tui::owner_input::Lineage;
use crate::services::herdr_launch::{ChildLaunchPlan, check_child};

/// A child launch plan and the original input it may launch for.
pub(crate) type Child = (ChildLaunchPlan, Option<(u64, u64)>);

impl HerdrTurn<'_> {
    /// The child a launch of this turn starts; a thread without a plan launches nothing.
    pub(crate) fn launch_child(
        &self,
        plan: Option<ChildLaunchPlan>,
    ) -> Result<Option<Child>, String> {
        use crate::services::session_host::thread_host::herdr_parent;
        match plan {
            Some(plan) => Ok(Some((plan, self.child_original()?))),
            None if herdr_parent(self.channel_id)?.is_some() => {
                Err("child launch requires parent authority".into())
            }
            None => Ok(None),
        }
    }
}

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
    execute_on(turn, child, ports, sender, |turn, runtime, child| {
        Ok(match turn.row {
            Some(HostedRecord::Known(record)) if record.state == HostedState::Bound => {
                legacy_not_held(&record.execution_nonce)?;
                let attached: Attached = bound_source(turn, ports, record)?;
                (attached, Lineage::Existing)
            }
            Some(HostedRecord::Known(record)) if record.state == HostedState::Pending => {
                legacy_not_held(&record.execution_nonce)?;
                first_input::pending_handover(record, |record| {
                    pending_source(turn, runtime, ports, record)
                })?
            }
            _ => (
                handoff::launch_planned(turn, runtime, ports, turn.launch_child(child)?)?,
                Lineage::Created,
            ),
        })
    })
}

/// One turn on the execution `source` finds or starts on its host.
pub(crate) fn execute_on<T: Seat>(
    turn: HerdrTurn<'_>,
    child: Option<ChildLaunchPlan>,
    ports: &dyn HerdrTurnPorts,
    sender: Sender<StreamMessage>,
    source: impl FnOnce(
        &HerdrTurn<'_>,
        &Handle,
        Option<ChildLaunchPlan>,
    ) -> Result<(Attached<T>, Lineage), String>,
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
        if matches!(turn.row, Some(HostedRecord::Unknown(_))) {
            return Err("herdr turn: unreadable hosted record".into());
        }
        let (attached, lineage) = source(&turn, &runtime, child)?;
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
