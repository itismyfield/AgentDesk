use crate::services::tui_o::writer::PostOutcome;

#[cfg(unix)]
pub(in crate::services::discord) mod activation;
pub(in crate::services::discord) mod owner;
#[cfg(unix)]
pub(in crate::services::discord) mod recover;
#[cfg(unix)]
pub(in crate::services::discord) mod settle;
#[cfg(unix)]
pub(in crate::services::discord) mod store;

pub(super) fn wake_on_post(channel: u64, outcome: PostOutcome) -> PostOutcome {
    #[cfg(unix)]
    if false && matches!(outcome, PostOutcome::Created(_)) {
        activation::wake(channel);
    }
    #[cfg(not(unix))]
    let _ = channel;
    outcome
}

#[cfg(all(test, unix))]
#[path = "native_reaction_tests.rs"]
mod tests;
