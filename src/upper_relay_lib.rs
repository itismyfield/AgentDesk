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
                    #[path = "merge_retry_lineage_tests.rs"]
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

                mod queue_effects {
                    mod channel_queued_placeholder_pure_tests;
                    mod merged_placeholder_reuse_pure_tests;
                    mod schedule_post_enqueue_idle_drain_tests;
                }

                mod reply_context {
                    mod tests;
                }
            }

            mod message_handler {
                mod attachments {
                    #[path = "attachment_url_tests.rs"]
                    mod attachment_tests;
                }

                #[path = "session_strategy_pure_tests.rs"]
                mod session_strategy_lifecycle_tests;

                mod headless_turn {
                    mod fresh_routine_tests;
                }

                mod intake_turn {
                    mod placeholder_handoff {
                        #[path = "notice_binding_tests.rs"]
                        mod tests;
                    }
                }

                mod pre_admission_control {
                    #[path = "route_tests.rs"]
                    mod pre_admission_control_tests;
                }

                mod provider_isolation {
                    mod thread_role_inheritance_tests;
                }

                mod provider_dispatch {
                    #[cfg(unix)]
                    mod owner_input {
                        #[path = "../../intake_turn/owned_busy"]
                        mod owned_busy {
                            #[path = "."]
                            mod dead_bound {
                                #[path = "dead_bound_tests.rs"]
                                mod tests;
                            }
                        }
                    }
                }
            }

            mod response_format {
                #[path = "race_requeue_tests.rs"]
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
