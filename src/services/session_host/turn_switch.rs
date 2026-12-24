use crate::services::provider::ProviderKind;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FORCED_CODEX_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a configured channel's turn of `provider` runs on Herdr; any other provider never does.
pub fn herdr_turn_switched_on_for(provider: &ProviderKind) -> bool {
    match provider {
        ProviderKind::Claude => herdr_turn_switched_on(),
        ProviderKind::Codex => {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(forced) = FORCED_CODEX_SWITCH.with(std::cell::Cell::get) {
                return forced;
            }
            cfg!(unix)
                && crate::config_live_reload::current()
                    .and_then(|config| config.runtime.herdr_codex_turn_enabled)
                    .unwrap_or(false)
        }
        _ => false,
    }
}

/// Whether a configured channel's Claude turn runs on Herdr; unset or false keeps it refused.
pub fn herdr_turn_switched_on() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED_SWITCH.with(std::cell::Cell::get) {
        return forced;
    }
    cfg!(unix)
        && crate::config_live_reload::current()
            .and_then(|config| config.runtime.herdr_turn_enabled)
            .unwrap_or(false)
}

/// Stands in for the live switch on this thread until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct ForcedSwitch(Option<bool>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_switch_for_test(on: Option<bool>) -> ForcedSwitch {
    ForcedSwitch(FORCED_SWITCH.with(|cell| cell.replace(on)))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedSwitch {
    fn drop(&mut self) {
        FORCED_SWITCH.with(|cell| cell.set(self.0));
    }
}

/// Stands in for the live Codex switch on this thread until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct ForcedCodexSwitch(Option<bool>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_codex_switch_for_test(on: Option<bool>) -> ForcedCodexSwitch {
    ForcedCodexSwitch(FORCED_CODEX_SWITCH.with(|cell| cell.replace(on)))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedCodexSwitch {
    fn drop(&mut self) {
        FORCED_CODEX_SWITCH.with(|cell| cell.set(self.0));
    }
}
