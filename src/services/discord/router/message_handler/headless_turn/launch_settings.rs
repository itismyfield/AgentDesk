use super::*;

pub(super) fn headless_tmux_session_name(
    provider: &ProviderKind,
    channel: Option<&str>,
) -> Option<String> {
    if !provider.supports_tui_hosting() {
        return None;
    }
    channel.map(|name| provider.build_tmux_session_name(name))
}
