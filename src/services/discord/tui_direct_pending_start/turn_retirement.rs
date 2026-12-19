use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::channel_policy::{Adoption::Committed, Candidate};
use crate::services::tui_o::shadow::tap::TuiOConfig;
use crate::services::tui_o::turn_mode::TurnConfig;

pub fn confirm_turn_channels(
    config: Option<&TurnConfig>,
    owned: impl FnOnce() -> Vec<u64>,
) -> Vec<u64> {
    crate::services::tui_o::turn_mode::confirm_selected(
        config,
        owned,
        crate::services::tui_o::cutover::writer_policy_channel,
    )
}

pub fn confirm_at_boot(provider: &ProviderKind, config: Option<&TuiOConfig>) -> Vec<u64> {
    confirm_turn_channels(config.map(|c| &c.turn), || {
        let kind = match provider {
            ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
            ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
            _ => return Vec::new(),
        };
        let committed = |c: &Option<Candidate>| c.as_ref().is_some_and(|c| c.peek() == Committed);
        crate::services::tui_o::cutover::boot_ownership()
            .into_iter()
            .filter(|(_, k, candidate)| *k == Some(kind) && committed(candidate))
            .map(|(channel, _, _)| channel)
            .collect()
    })
}
