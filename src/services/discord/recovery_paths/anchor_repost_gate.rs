use super::restart::AnchorRepostOutcome;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::tui_o::cutover::IdentityError;

pub(super) fn skip_outcome(
    state: &InflightTurnState,
    destination: u64,
    ownership: Result<bool, IdentityError>,
) -> Option<AnchorRepostOutcome> {
    let saved_tui_destination = destination == state.channel_id
        && !state.runtime_kind_unknown_on_disk
        && matches!(
            state.runtime_kind,
            Some(RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui)
        );
    match ownership {
        Ok(owned) if owned || saved_tui_destination => Some(AnchorRepostOutcome::NotReposted),
        Ok(_) => None,
        Err(_) => Some(AnchorRepostOutcome::RefusedPreserveRow),
    }
}
