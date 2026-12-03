//! `adk-upper-relay`: relay lib tests kept at their root module paths so their names stay stable.
//! The re-exports name the subcrate items the root re-exported.

#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]

#[cfg(test)]
mod services {
    #[cfg(unix)]
    pub(crate) use adk_runtime::services::provider;
    pub(crate) use adk_runtime::services::{agent_protocol, session_backend};

    pub(crate) mod discord {
        #[cfg(unix)]
        pub(crate) use adk_discord::services::discord::tmux;

        mod tui_prompt_relay {
            mod tests {
                mod scenario_census_e2e;
            }
        }
    }
}

#[cfg(test)]
mod runtime_layout {
    pub(crate) use adk_runtime::runtime_layout::REPO_ROOT;
}

// Marks this binary's test process before libtest starts threads, as the root does for its own.
#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
