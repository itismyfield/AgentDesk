use super::*;
use crate::services::herdr_launch::ChildLaunchPlan;
use crate::services::session_host::thread_host;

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
        thread_host::record_judged(turn.channel_id, None);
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
            _ => (
                handoff::launch_planned(&turn, &runtime, ports, child)?,
                Lineage::Created,
            ),
        };
        if attached.bound {
            runtime.block_on(bind_once_logged(&turn, &attached.nonce));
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

pub(super) fn seed_child(turn: &HerdrTurn<'_>, nonce: &str) {
    if let Ok(context) = execution_context("claude", nonce)
        && context.channel_id == Some(turn.channel_id)
        && context.tmux_session == turn.owner.logical_key
        && let Some(parent) = context.claude_thread_writer_parent()
        && matches!(thread_host::parent_policy(turn.channel_id),
            thread_host::PolicyHost::Herdr { via_parent: Some(current), .. } if current == parent)
        && let Some(route) = thread_host::reattach_route(turn.channel_id)
        && route.endpoint.execution_node == turn.endpoint.execution_node
        && route.endpoint.key == turn.endpoint.config_key
        && route.endpoint.socket_path == Path::new(&turn.endpoint.socket_addr)
        && route.endpoint.herdr_session == turn.endpoint.herdr_session
    {
        thread_host::record_reconnected(turn.channel_id, route);
    }
}
