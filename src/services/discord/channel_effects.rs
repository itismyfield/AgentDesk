use super::inflight::InflightTurnState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelEffects {
    Allowed,
    Suppressed,
}

impl ChannelEffects {
    pub(in crate::services::discord) fn suppressed(self) -> bool {
        self == Self::Suppressed
    }
}

pub(super) fn for_rows(rows: &[Option<&InflightTurnState>]) -> ChannelEffects {
    if rows
        .iter()
        .flatten()
        .any(|state| state.routine_presentation.isolated_run())
    {
        ChannelEffects::Suppressed
    } else {
        ChannelEffects::Allowed
    }
}

pub(super) fn channel_session_seed(state: &InflightTurnState) -> Option<String> {
    if for_rows(&[Some(state)]).suppressed() {
        return None;
    }
    state.session_id.clone()
}

#[cfg(test)]
#[path = "channel_effects_tests.rs"]
mod tests;
