//! Final driver selection separates non-TUI starts from the existing TUI input owner.
use crate::services::provider::ProviderKind;
use crate::services::provider_hosting::{self, ProviderSessionDriver};

pub(in crate::services::discord::router::message_handler) struct Scope {
    pub driver: ProviderSessionDriver,
    pub runtime: &'static str,
}

pub(in crate::services::discord::router::message_handler) fn selected(
    provider: &ProviderKind,
    channel: u64,
    tmux: Option<&str>,
) -> Scope {
    #[cfg(unix)]
    let capable = tmux.is_some() && crate::services::claude::is_tmux_available();
    #[cfg(not(unix))]
    let capable = false;
    let driver = provider_hosting::resolve_provider_session_selection_with_channel(
        provider,
        capable,
        Some(channel),
    )
    .driver;
    // The execution stub owns a direct effect; native runtime capability still uses the real path.
    #[cfg(any(test, feature = "test-support"))]
    if driver == ProviderSessionDriver::LegacyPrompt
        && super::INPUT_EFFECT_PROBE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|probe| probe.channel == channel)
    {
        return Scope {
            driver,
            runtime: "owned_direct",
        };
    }
    let runtime = if tmux.is_none() {
        "owned_direct"
    } else if driver == ProviderSessionDriver::TuiHosting {
        "tui"
    } else if provider.uses_managed_tmux_backend() {
        "retired"
    } else {
        "process_backend"
    };
    Scope { driver, runtime }
}
