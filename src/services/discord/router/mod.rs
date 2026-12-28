use adk_discord::services::discord::router::enqueue_loss;
mod intake_dispatch {
    pub(crate) use adk_discord::services::discord::router::intake_dispatch::*;
    pub(super) mod boot_custody {
        pub(in crate::services::discord::router) use adk_discord::services::discord::router::intake_dispatch::boot_custody::RECHECK;
        #[cfg(all(test, unix))]
        mod retry {
            mod tests;
        }
    }
    #[cfg(test)]
    use crate::services::cluster::intake_router_hook::TransientIntake;
    #[cfg(test)]
    mod tests;
    #[cfg(all(test, unix))]
    mod queued {
        use super::start_owner_front;
        use crate::services::discord::Intervention;
        use crate::services::provider::ProviderKind;
        mod decision_tests;
        pub(in crate::services::discord::router) mod transition_busy_tests;
    }
}
mod intake_gate;
use adk_discord::services::discord::router::intake_queue_transaction;
#[cfg(unix)]
pub(super) use intake_gate::busy_inject::acp_steer::offer_seat;
pub(in crate::services::discord) mod message_handler {
    #[cfg(all(test, unix))]
    use self::test_support as intake_turn;
    #[cfg(all(test, unix))]
    use super::super::*;
    #[cfg(all(test, unix))]
    use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
    pub(crate) use adk_discord::services::discord::router::message_handler::*;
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
        use super::test_support::replay_start::{
            OwnedEnd, OwnedInput, SetupError, settle_owner_setup,
        };
        use super::test_support::{
            Candidate, Handoff, Input, RestartHold, Start, candidate, recorded_failure,
        };
        use super::*;
        use crate::services::agy_acp::ToolPolicy;
        use crate::services::cluster::intake_router_hook::owner_record::output::{self, Scope};
        use crate::services::cluster::intake_turn::IntakeExecution;
        use crate::services::discord::agy_delivery::{
            Effect, Placement, ProduceFailure, Projection, TranscriptSource, TurnLease,
            idle_scan_complete,
            projection::AgyProjection,
            recovery_ports::{ChannelLeases, ReplayIo},
            unfinished,
        };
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
            pub(super) use super::super::test_support::owner_input::start_idle;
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
            use crate::services::discord::queue_io::input_owner::{
                held_watch, origin::InputOrigin,
            };
            use crate::services::provider::ProviderKind;
            use crate::services::turn_host::HostedRefusal;
            use crate::services::turn_orchestrator::{PendingQueueItem, RetryWaitCause};
            use std::sync::Arc;
            #[path = "start_failure_missing_tests.rs"]
            mod missing_tests;
        }
        #[path = "../provider_dispatch_hosted_reconnect_tests.rs"]
        mod reconnect_tests;
    }
    #[cfg(all(test, unix))]
    #[path = "."]
    mod provider_isolation {
        use super::*;
        use adk_discord::services::discord::router::message_handler::provider_isolation::*;
        #[path = "provider_isolation_host_tests.rs"]
        mod host_tests;
    }
    #[cfg(all(test, unix))]
    #[path = "."]
    mod unverified_thread_resume {
        use adk_discord::services::discord::router::message_handler::unverified_thread_resume::{
            REASON, Selected, apply,
        };
        #[path = "unverified_thread_resume_tests.rs"]
        pub(super) mod tests;
    }
    #[cfg(test)]
    mod session_strategy_lifecycle_tests;
}
mod ports;
#[cfg(test)]
pub(super) mod test_fixture;
#[cfg(unix)]
pub(super) use message_handler::agy_recorded_input_readiness;
pub(in crate::services::discord) use message_handler::input_payload;
mod transition_wake;
use adk_discord::services::discord::router::turn_start;

#[cfg(all(test, unix))]
pub(in crate::services::discord) use super::queue_io::input_owner::ingress::TRANSIENT_HELD;
#[cfg(test)]
pub(crate) use crate::services::cluster::intake_turn::IntakeExecution;
pub(crate) use crate::services::cluster::intake_turn::TurnKind;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_dispatch::abort_transient_watch_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use intake_dispatch::boot_probe;
use intake_dispatch::prepare_admitted_live_attachments;
pub(super) use intake_dispatch::prepare_catch_up_uploads;
#[cfg(test)]
pub(in crate::services::discord) use intake_dispatch::replay_admission;
#[cfg(test)]
pub(crate) use intake_dispatch::start_owner_front;
pub(crate) use intake_dispatch::{
    IntakeOrigin, IntakeSubmission, SourceDisposition, admit_text_intake,
    dispatch_live_text_intake, dispatch_skill_intake, finish_nonlocal_attachment_admission,
    resolve_attachment_admission,
};
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::busy_inject::test_support as busy_inject_support;
pub(super) use intake_gate::{
    TurnBotIds, TurnMessageRejection, build_reply_context, forwarded_message, handle_command_panel,
    handle_event, is_forwarded, should_skip_for_missing_required_mention, thread_starter,
    turn_message_rejection,
};
#[cfg(test)]
pub(super) use message_handler::IntakeDeps;
#[cfg(any(test, feature = "test-support"))]
pub(super) use message_handler::set_hosted_tui_promote_busy_for_tests;
pub(crate) use message_handler::{IntakeRequest, execute_intake_turn_core};
pub(super) use message_handler::{
    hosted_tui_promote_readiness_blocked, start_headless_turn,
    start_reserved_headless_turn_with_owner,
};
pub(in crate::services::discord) use ports::ROUTER_PORTS;
pub(in crate::services::discord) use transition_wake::SessionTransitionCompletion;
pub(in crate::services::discord) use transition_wake::wake_installed_owner;
#[cfg(test)]
pub(super) use turn_start::claim_reserved_headless_turn;
pub(super) use turn_start::reserve_headless_turn;
pub(crate) use turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};
