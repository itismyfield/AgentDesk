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
    logical: Option<&str>,
) -> Scope {
    use crate::services::turn_host::ExecutionMode;
    let interactive =
        ExecutionMode::for_request(provider, channel, logical) == ExecutionMode::Interactive;
    let driver = provider_hosting::resolve_provider_session_selection_with_channel(
        provider,
        interactive,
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
    let runtime = match (interactive, logical) {
        (true, _) => "tui",
        (false, Some(_)) => "process_backend",
        (false, None) => "owned_direct",
    };
    Scope { driver, runtime }
}
