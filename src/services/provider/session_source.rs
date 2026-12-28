use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
use crate::domain::session_identity::naming::recorded_provider;

pub fn session_provider(
    stored: Option<&str>,
    session_key: Option<&str>,
    tmux_name: &str,
) -> Option<ProviderKind> {
    recorded_provider(stored, session_key).or_else(|| tmux_session_provider(tmux_name))
}

pub fn tmux_session_provider(tmux_name: &str) -> Option<ProviderKind> {
    parse_provider_and_channel_from_tmux_name(tmux_name).map(|(provider, _)| provider)
}
