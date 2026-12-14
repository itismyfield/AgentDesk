//! `adk-upper-relay`: relay lib tests mounted in place under their root module paths,
//! so a moved test keeps its name and only its binary ID changes.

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

        mod router {
            #[cfg(unix)]
            mod herdr_consent {
                #[path = "."]
                mod startup {
                    #[path = "startup_tests.rs"]
                    mod tests;
                }
            }

            mod intake_dispatch {
                mod queued {
                    #[path = "../../../../../../crates/adk-upper-relay/src/tests/router_cases/queue_lineage.rs"]
                    mod tests;
                }

                mod replay_admission_tests;
            }

            mod intake_gate {
                mod busy_duplicate_notice {
                    mod tests;
                }

                mod busy_inject {
                    mod tests;
                }

                mod gate {
                    mod tests;
                }

                #[path = "../../../../../crates/adk-upper-relay/src/tests/router_cases/queue_effects.rs"]
                mod queue_effects;

                mod reply_context {
                    mod tests;
                }
            }

            #[path = "../../../../crates/adk-upper-relay/src/tests/router_cases/message_handler.rs"]
            mod message_handler;

            mod response_format {
                #[path = "../../../../../crates/adk-upper-relay/src/tests/router_cases/race_requeue.rs"]
                mod tests;

                mod retry_prompt_context {
                    mod tests;
                }
            }
        }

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

#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
