use super::*;
use crate::services::claude_tui::owner_input::Lineage;
use crate::services::hosted_launch::{ChildLaunchPlan, check_child};

pub(crate) type Child = (ChildLaunchPlan, Option<(u64, u64)>);

impl HostedTurn<'_> {
    pub(crate) fn launch_child(
        &self,
        plan: Option<ChildLaunchPlan>,
    ) -> Result<Option<Child>, String> {
        let parent = crate::services::session_host::thread_host::hosted_parent;
        match plan {
            Some(plan) => Ok(Some((plan, self.child_original()?))),
            None if parent(self.channel_id, "claude")?.is_some() => {
                Err("child launch requires parent authority".into())
            }
            None => Ok(None),
        }
    }
}

pub(crate) fn execute_on<T: Seat>(
    turn: HostedTurn<'_>,
    child: Option<ChildLaunchPlan>,
    ports: &dyn HostedTurnPorts,
    sender: Sender<StreamMessage>,
    settle: impl FnOnce(bool),
    source: impl FnOnce(
        &HostedTurn<'_>,
        &Handle,
        Option<ChildLaunchPlan>,
    ) -> Result<(Attached<T>, Lineage), String>,
) -> Result<(), String> {
    crate::config::test_instance::environment::claude_launch_admission()?;
    let runtime = Handle::try_current().map_err(|error| format!("hosted turn: {error}"))?;
    check_child(
        child.as_ref(),
        &turn.owner,
        &turn.endpoint,
        turn.row,
        "child execution predecessor changed",
    )?;
    before_start::observed_execution(
        ProviderKind::Claude,
        &turn.owner,
        turn.cancel.as_deref(),
        crate::services::claude_tui::input::PROMPT_READY_CANCELLED_ERROR,
        || {
            if matches!(turn.row, Some(HostedRecord::Unknown(_))) {
                return Err("hosted turn: unreadable hosted record".into());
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
            if turn.prompt.is_empty() {
                return Ok(());
            }
            prompt_and_read(&turn, &runtime, attached, lineage, sender, ports)
        },
        settle,
    )
}
