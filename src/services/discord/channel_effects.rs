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
mod tests {
    use super::*;
    use crate::services::provider::ProviderKind;

    #[test]
    fn per_run_isolation_survives_restore_and_suppresses_shared_channel_writes() {
        let channel_id = 3;
        let state = InflightTurnState::new(
            ProviderKind::Claude,
            channel_id,
            None,
            7,
            channel_id + 1,
            channel_id + 2,
            "routine prompt".to_string(),
            Some("routine-session".to_string()),
            None,
            None,
            None,
            0,
        );
        assert_eq!(for_rows(&[Some(&state)]), ChannelEffects::Allowed);
        assert_eq!(
            channel_session_seed(&state).as_deref(),
            Some("routine-session")
        );
        let mut run = state.clone();
        run.routine_presentation = state.routine_presentation.clone().isolate_run();
        let stored = serde_json::to_value(run).unwrap();
        let isolated: InflightTurnState = serde_json::from_value(stored).unwrap();
        assert_eq!(
            for_rows(&[Some(&state), Some(&isolated)]),
            ChannelEffects::Suppressed
        );
        assert_eq!(channel_session_seed(&isolated), None);
    }
}
