#[cfg(test)]
use crate::domain::ids::{ChannelId, MessageId, UserId};
#[cfg(test)]
use crate::{domain::provider::ProviderKind, services::provider::CancelToken};
pub use adk_discord::services::discord::*;
#[cfg(test)]
use mailbox_ops::mailbox_snapshot;
#[cfg(all(test, unix))]
use queue_io::{schedule_deferred_idle_queue_kickoff, spawn_turn_completion_idle_queue_listener};
#[cfg(all(test, unix))]
use session_runtime::{
    RuntimeChannelBindingStatus, bootstrap_thread_session, provider_handles_channel,
    rebind_channel_session, resolve_runtime_channel_binding_status,
};
#[cfg(all(test, unix))]
use settings::check_auth;
#[cfg(all(test, unix))]
mod catch_up {
    pub(super) use super::test_fixtures::{catch_up_missed_messages, classification_order_tests};
}
#[cfg(test)]
use poise::serenity_prelude as serenity;
#[cfg(test)]
use queue_dispatch::persistence_context as queue_persistence_context;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::drive as owner_drive_for_test;
#[cfg(all(test, unix))]
pub(crate) use router::TurnKind;
#[cfg(test)]
pub(crate) use router::message_handler::execute_intake_turn_core;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
#[path = "."]
pub(crate) mod admin_host_guard {
    pub(crate) use adk_discord::services::discord::admin_host_guard::*;
    #[cfg(unix)]
    #[path = "admin_host_guard_tests.rs"]
    pub(crate) mod tests;
}

#[cfg(test)]
pub(crate) mod agent_handoff {
    use super::router::HeadlessTurnStartOutcome;
    use crate::domain::agent_handoff::AgentHandoffChannelKind;
    use crate::domain::provider::ProviderKind;
    pub(crate) use adk_discord::services::discord::agent_handoff::*;
    mod accepted_tests;
}

#[cfg(test)]
#[path = "."]
pub(crate) mod restart_report {
    pub(crate) use adk_discord::services::discord::restart_report::*;
    #[path = "restart_report_tests.rs"]
    mod tests;
}

#[cfg(test)]
#[path = "."]
pub(crate) mod decision_forums {
    use crate::config::decisions::DecisionsConfig;
    pub(crate) use adk_discord::services::discord::decision_forums::*;
    use poise::serenity_prelude as serenity;
    use sqlx::PgPool;
    #[path = "decision_forums_tests.rs"]
    mod tests;
}

#[cfg(test)]
pub(crate) mod decisions {
    use crate::db::decisions::requests;
    pub(crate) use adk_discord::services::discord::decisions::*;
    use sha2::{Digest, Sha256};
    #[path = "ask_tests.rs"]
    mod tests;
}

#[cfg(test)]
pub(crate) mod commands {
    pub(crate) use adk_discord::services::discord::commands::*;
    pub(crate) mod node {
        use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
        use crate::domain::provider::ProviderKind;
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        pub(crate) use adk_discord::services::discord::commands::node::*;
        use choice::*;
        use poise::serenity_prelude as serenity;
        use std::time::{Duration, Instant};
        use uuid::Uuid;
        mod home_pg_tests;
    }
    pub(crate) mod text_commands {
        pub(crate) use adk_discord::services::discord::commands::text_commands::*;
        #[path = "clear_refusal_reply_tests.rs"]
        mod clear_refusal_reply_tests;
    }
}

#[cfg(test)]
pub(crate) mod health {
    use crate::domain::ids::ChannelId;
    pub(crate) use adk_discord::services::discord::health::*;
    use std::sync::Arc;
    #[cfg(unix)]
    #[path = "registry/route.rs"]
    mod route;
    pub(crate) mod test_support {
        #[cfg(unix)]
        pub(crate) use crate::services::discord::router::message_handler::HeadlessHost;
        pub(crate) use adk_discord::services::discord::health::test_support::*;
    }
    #[cfg(unix)]
    pub(crate) mod snapshot {
        #[path = "."]
        pub(super) mod health_observation {
            #[path = "health_observation_pg_tests.rs"]
            pub(in crate::services::discord::health) mod pg_tests;
        }
    }
    #[cfg(unix)]
    mod recovery {
        mod self_watchdog {
            use adk_discord::services::discord::health::self_watchdog::policy;
            mod tests {
                mod health_response;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod router {
    pub(crate) use adk_discord::services::discord::router::*;
    #[cfg(unix)]
    mod intake_gate {
        use crate::services::discord::session_runtime;
        pub(super) use adk_discord::services::discord::router::intake_gate::{
            busy_inject, remote_agent,
        };
        mod decision_guard_tests;
    }
    pub(in crate::services::discord) mod message_handler {

        #[cfg(all(test, unix))]
        use super::super::*;
        #[cfg(all(test, unix))]
        use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
        pub(crate) use adk_discord::services::discord::router::message_handler::*;
        #[cfg(unix)]
        use adk_discord::services::discord::router::{
            HeadlessTurnReservation, message_handler::test_support::owner_input::OwnerTurn,
        };
        #[cfg(all(test, unix))]
        pub(crate) use headless_turn::replay_start_tests::Host as HeadlessHost;
        #[cfg(all(test, unix))]
        mod headless_turn {
            use super::test_support::{
                Selection, owner_start_pane, start_owner_headless,
                start_reserved_headless_turn_admitted,
            };
            use super::*;
            use crate::services::discord::adk_session::build_namespaced_session_key;
            pub(super) mod replay_start_tests;
        }
        #[cfg(all(test, unix))]
        #[path = "intake_turn"]
        mod agy_recorded {
            use super::recorded_admission::ReadyChannel;
            use super::test_support::replay_start::{OwnedEnd, SetupError, settle_owner_setup};
            use super::test_support::{
                Candidate, Handoff, Input, RestartHold, Start, candidate, recorded_failure,
            };
            use super::*;
            use crate::services::agy_acp::ToolPolicy;
            use crate::services::cluster::intake_router_hook::owner_record::output::{self, Scope};
            use crate::services::cluster::intake_turn::IntakeExecution;
            use crate::services::discord::agy_delivery::{
                Effect, Placement, ProduceFailure, Projection, TranscriptSource, TurnLease,
                idle_scan_complete, projection::AgyProjection, recovery_ports::ChannelLeases,
                unfinished,
            };
            use crate::services::discord::shared_state::ReplayIo;
            use crate::services::provider_cli::ProviderExecutionContext;
            use crate::services::tui_o::{
                cutover,
                ownership::OwnershipGate,
                store::{agy_delivery::TurnKey, agy_spool::AgyTarget},
            };
            use crate::services::turn_host::TurnHost;
            use std::{num::NonZeroU64, path::PathBuf};
            #[path = "agy_recorded_tests.rs"]
            mod tests;
        }
        #[cfg(all(test, unix))]
        mod provider_dispatch {
            #[path = "."]
            mod owner_input {
                pub(super) use super::super::test_support::owner_input::start_granted_front;
                use super::super::test_support::owner_input::{
                    drive, install_root_recovery_launch, recover,
                };
                #[path = "."]
                mod tests {
                    use super::super::super::OwnerTurn;
                    use crate::services::discord::queue_io::input_owner::{
                        admission::{AdmissionTicket, admit},
                        drive::claim_turn,
                        refusal::{Cause, Failure, Refusal},
                    };
                    use crate::services::turn_orchestrator::ChannelMailboxHandle;
                    #[path = "owner_input_settled_front_tests.rs"]
                    mod settled_front;
                }
            }
            #[path = "."]
            mod start_failure {
                use super::super::OwnerTurn;
                use super::super::test_support::start_failure::{
                    Failure, Kind, MissingRecovery, confirmed_front,
                };
                use crate::domain::provider::ProviderKind;
                use crate::services::discord::queue_io::input_owner::{
                    held_watch, origin::InputOrigin,
                };
                use crate::services::turn_host::HostedRefusal;
                use crate::services::turn_orchestrator::{PendingQueueItem, RetryWaitCause};
                use std::sync::Arc;
                #[path = "start_failure_missing_tests.rs"]
                mod missing_tests;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod runtime_bootstrap {
    use super::*;
    pub(crate) use adk_discord::services::discord::runtime_bootstrap::*;
    #[path = "."]
    mod spawns {
        use super::commit_latch::{committed_nonce, latch_commit};
        use super::deferred_restart::*;
        use super::*;
        use adk_discord::services::discord::runtime_bootstrap::spawns::*;
        #[path = "spawns_tests.rs"]
        mod tests;
    }
    mod o_writer_host {
        use super::*;
        use crate::services::discord::outbound::o_writer_io::GatewayPort;
        use crate::services::tui_o::alarm::AlarmRouter;
        use crate::services::tui_o::ownership::execution::OwnerPermit;
        use crate::services::tui_o::shadow::ShadowProvider;
        use crate::services::tui_o::shadow::tap::TuiOConfig;
        use crate::services::tui_o::writer::activation::ActivationFacts;
        use crate::services::tui_o::writer::host::{self, HostIo};
        use adk_discord::services::discord::runtime_bootstrap::o_writer_host::*;
        #[path = "tests/owner_execution.rs"]
        mod owner_execution_tests;
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tui_prompt_relay {
    pub(crate) mod relay_e2e {
        use crate::domain::ids::ChannelId;
        use crate::domain::provider::ProviderKind;
        pub(crate) use adk_discord::services::discord::tui_prompt_relay::relay_e2e::*;
        #[path = "stale_resume_retry_e2e_tests.rs"]
        mod stale_resume_retry_e2e;
    }
    mod session_rotation_settle {
        use crate::domain::ids::ChannelId;
        use crate::domain::provider::ProviderKind;
        use crate::services::discord::SharedData;
        use crate::services::discord::recovery_engine::rotation_selector::follow_hosted_rotation_selector;
        use std::sync::Arc;
        mod selector_tests;
    }
}
#[cfg(test)]
#[path = "."]
mod dl_session_termination_test_host {
    #[cfg(unix)]
    #[path = "session_termination/http_force_tests.rs"]
    mod http_force_tests;

    #[cfg(unix)]
    #[path = "session_termination_route_tests.rs"]
    mod route_tests;
}
#[cfg(all(test, unix))]
#[path = "."]
mod dl_turn_finalizer_unix_test_host {
    #[path = "queue_io/cancel_backstop_tests.rs"]
    mod cancel_backstop_tests;

    #[path = "queue_io/input_owner/ingress_tests.rs"]
    pub(super) mod ingress_tests;

    #[path = "turn_finalizer/native_root_tests.rs"]
    pub(super) mod native_root_tests;
}
#[cfg(all(test, unix))]
#[path = "."]
mod dl_turn_bridge_test_host {
    #[path = "turn_stop/codex_stop_delivery_tests.rs"]
    mod codex_stop_delivery_tests;
}

#[cfg(all(test, unix))]
mod dl_turn_bridge_unix_test_host {
    mod judged_stop_tests {
        use crate::domain::ids::ChannelId;
        use crate::domain::provider::ProviderKind;
        use crate::services::discord::turn_stop::stop_host::tests::run;
        use crate::services::discord::turn_stop::{CommandStop, begin_user_stop};

        #[test]
        fn stop_empty_and_unreachable_mailboxes_never_borrow_named_authority() {
            run(async {
                let shared = crate::services::discord::make_shared_data_for_tests();
                let channel = ChannelId::new(6_325_443);
                let provider = ProviderKind::Claude;
                let _confirmed =
                    crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
                let _ = shared.mailbox(channel);
                assert!(matches!(
                    begin_user_stop(&shared, &provider, channel, "!stop").await,
                    CommandStop::NoActiveTurn
                ));
                shared.mailboxes.remove_fixture_for_test(channel);
                shared.mailboxes.insert_unreachable_for_test(channel);
                assert!(matches!(
                    begin_user_stop(&shared, &provider, channel, "!stop").await,
                    CommandStop::HostRefused
                ));
            });
        }
    }
}

#[cfg(test)]
#[path = "../dispatched_sessions/listing_tests.rs"]
mod dispatched_sessions_listing;
