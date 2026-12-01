pub(crate) use agentdesk::upper_host_test_support::discord::*;
pub(crate) use adk_base::domain::provider::ProviderKind;
pub(crate) use adk_discord::services::discord::bot_runtime::Data;
pub(crate) use adk_discord::services::discord::bot_runtime::IdleQueueKickoffChannelOutcome;
pub(crate) use adk_discord::services::discord::bot_runtime::SESSION_MAX_IDLE;
pub(crate) use adk_discord::services::discord::bot_runtime::clear_inflight_state_for_channel;
pub(crate) use adk_discord::services::discord::bot_runtime::has_fresh_inflight_for_channel;
pub(crate) use adk_discord::services::discord::bot_runtime::increment_global_active;
pub(crate) use adk_discord::services::discord::bot_runtime::mark_reconcile_complete;
pub(crate) use adk_discord::services::discord::bot_runtime::mark_reconcile_complete as mark_reconcile_complete_for_test;
pub(crate) use adk_discord::services::discord::bot_runtime::saturating_decrement_global_active;
pub(crate) use adk_discord::services::discord::compact_turn_authority::ManagedCompactTurnIdentity;
pub(crate) use adk_discord::services::discord::discord_io::check_auth;
pub(crate) use adk_discord::services::discord::herdr_owner_port::HERDR_OWNER_PORT;
pub(crate) use adk_discord::services::discord::inflight::InflightTurnState;
pub(crate) use adk_discord::services::discord::inflight::clear_inflight_state;
pub(crate) use adk_discord::services::discord::inflight::install_engine_probes;
pub(crate) use adk_discord::services::discord::inflight::read_only_owner_snapshot::save_actual_episode_for_tests;
pub(crate) use adk_discord::services::discord::mailbox_finish::mailbox_clear_channel;
pub(crate) use adk_discord::services::discord::mailbox_finish::mailbox_finish_turn;
pub(crate) use adk_discord::services::discord::mailbox_ops::idle_queue_snapshot_has_kickable_backlog;
pub(crate) use adk_discord::services::discord::mailbox_ops::idle_queue_take_next_soft_if_ready;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_abandon_pending_dispatch;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_enqueue_intervention;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_hydrate_pending_queue_from_disk;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_merge_restored_dispatch_marker;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_merge_restored_queue_items;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_snapshot;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_try_start_turn;
pub(crate) use adk_discord::services::discord::mailbox_ops::mailbox_try_start_turn_kinded;
pub(crate) use adk_discord::services::discord::mailbox_stop::mailbox_cancel_active_turn;
pub(crate) use adk_discord::services::discord::queue_dispatch::kickoff::kickoff_idle_queue_channel;
pub(crate) use adk_discord::services::discord::queue_dispatch::kickoff::kickoff_idle_queues;
pub(crate) use adk_discord::services::discord::queue_dispatch::mailbox_abandon_unclaimed_dispatch_after_success;
pub(crate) use adk_discord::services::discord::queue_dispatch::mailbox_requeue_intervention_front;
pub(crate) use adk_discord::services::discord::queue_dispatch::mailbox_take_next_automatic_intervention;
pub(crate) use adk_discord::services::discord::queue_dispatch::mailbox_take_next_soft_intervention;
pub(crate) use adk_discord::services::discord::queue_dispatch::persistence_context as queue_persistence_context;
pub(crate) use adk_discord::services::discord::queue_exit::QueueExitVisibleCard;
pub(crate) use adk_discord::services::discord::queue_exit::apply_queue_exit_feedback;
pub(crate) use adk_discord::services::discord::queue_exit::drain_pending_queue_exit_placeholder_clears_with;
pub(crate) use adk_discord::services::discord::queue_exit::queue_exit_drain_queued_placeholders;
pub(crate) use adk_discord::services::discord::queue_io::input_ingress::Hold as OwnerHoldForTest;
pub(crate) use adk_discord::services::discord::queue_io::input_owner::drive as owner_drive_for_test;
pub(crate) use adk_discord::services::discord::queue_io::input_owner::effect as owner_effect_for_test;
pub(crate) use adk_discord::services::discord::queue_io::input_owner::held_watch as owner_held_watch_for_test;
pub(crate) use adk_discord::services::discord::queue_io::input_owner::recovery as owner_recovery_for_test;
pub(crate) use adk_discord::services::discord::queue_io::schedule_deferred_idle_queue_kickoff_immediate;
pub(crate) use adk_discord::services::discord::recovery_engine::rebind_runtime::test_support::codex_rebind_spawn_for_tests;
pub(crate) use adk_discord::services::discord::recovery_engine::restore_persist_outcome::test_support::codex_restart_output_for_tests;
pub(crate) use adk_discord::services::discord::relay_coord::TmuxRelayCoord;
pub(crate) use adk_discord::services::discord::session_runtime::provider_handles_channel;
pub(crate) use adk_discord::services::discord::session_runtime::resume_launch_state_for_tests;
pub(crate) use adk_discord::services::discord::settings::load_discord_bot_launch_configs;
pub(crate) use adk_discord::services::discord::shared_data::SharedData;
pub(crate) use adk_discord::services::discord::task_supervisor;
pub(crate) use adk_discord::services::discord::test_fixtures::claim_cross_channel_tmux_watcher_for_high_risk_test;
pub(crate) use adk_discord::services::discord::test_fixtures::input_mailbox_for_test;
pub(crate) use adk_discord::services::discord::test_fixtures::ready_gateway_for_test;
pub(crate) use adk_discord::services::discord::test_fixtures::register_resume_watcher_for_tests;
pub(crate) use adk_discord::services::discord::test_fixtures::resume_owner_channel_for_tests;
pub(crate) use adk_discord::services::discord::tmux::tmux_output_stream::native_codex::test_support::codex_native_read_for_tests;
pub(crate) use adk_discord::services::discord::tmux::tmux_output_stream::native_codex::test_support::codex_source_witness_present_for_tests;
pub(crate) use adk_discord::services::discord::tmux::watcher_lifecycle::codex_restore::commit_codex_watcher_restore_for_tests;
pub(crate) use adk_discord::services::discord::tmux::watcher_lifecycle::codex_restore::commit_codex_watcher_restore_to_empty_registry_for_tests;
pub(crate) use adk_engine::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg;
pub(crate) use adk_engine::services::engine_runtime::relay_state::lease::DeliveryLeaseCell;
pub(crate) use adk_engine::services::engine_runtime::relay_state::lease::DeliveryLeaseKey;
pub(crate) use adk_engine::services::engine_runtime::relay_state::lease::LeaseHolder;
pub(crate) use adk_engine::services::engine_runtime::relay_state::registry::TmuxWatcherHandle;
pub(crate) use adk_engine::services::engine_runtime::relay_state::registry::tmux_watcher_now_ms;
pub(crate) use adk_engine::services::engine_runtime::session::EngineSession as DiscordSession;
pub(crate) use adk_engine::services::turn_orchestrator::Intervention;
pub(crate) use adk_engine::services::turn_orchestrator::InterventionMode;
pub(crate) use adk_runtime::services::agent_protocol::StreamMessage;
pub(crate) use adk_runtime::services::cluster::intake_turn::TurnKind;
pub(crate) use serenity::all::ChannelId;
pub(crate) use serenity::all::MessageId;
pub(crate) use serenity::all::UserId;
pub(crate) use std::sync::Arc;

#[cfg(test)]
pub(crate) use adk_discord::services::discord::abandon_request_store;
pub(crate) use adk_discord::services::discord::adk_session;
pub(crate) use adk_discord::services::discord::agentdesk_config;
pub(crate) use adk_discord::services::discord::answer_flush_barrier;
#[cfg(unix)]
pub(crate) use adk_discord::services::discord::herdr_terminate;
pub(crate) use adk_discord::services::discord::session_locator;
pub(crate) use adk_engine::services::discord::busy_followup_retry_store;
pub(crate) use adk_runtime::services::discord::codex_absence;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::compact_turn_authority;
pub(crate) use adk_discord::services::discord::delete_ownership;
pub(crate) use adk_discord::services::discord::delivery_lease_cell;
pub(crate) use adk_discord::services::discord::destructive_cancel_gate;
pub(crate) use adk_discord::services::discord::discord_io;
pub(crate) use adk_discord::services::discord::dispatch_policy;
pub(crate) use adk_discord::services::discord::footer_retirement;
pub(crate) use adk_discord::services::discord::footer_view_reconciler;
pub(crate) use adk_discord::services::discord::formatting;
pub(crate) use adk_discord::services::discord::gateway;
pub(crate) use adk_discord::services::discord::gateway_tenure;
pub(crate) use adk_discord::services::discord::host_defer_gate;
pub(crate) use adk_discord::services::discord::host_key_derivation;
pub(crate) use adk_discord::services::discord::host_liveness;
pub(crate) use adk_discord::services::discord::host_teardown_gate;
pub(crate) use adk_discord::services::discord::http;
pub(crate) use adk_discord::services::discord::idle_relay_drift;
pub(crate) use adk_discord::services::discord::inflight;
pub(crate) use adk_discord::services::discord::mailbox_finish;
pub(crate) use adk_discord::services::discord::mailbox_probe;
pub(crate) use adk_engine::services::discord::inject_disposition;
pub(crate) use adk_engine::services::discord::internal_api;
pub(crate) use adk_runtime::services::discord::org_schema;
pub(crate) use adk_discord::services::discord::outbound;
pub(crate) use adk_discord::services::discord::placeholder_cleanup;
pub(crate) use adk_discord::services::discord::placeholder_controller;
pub(crate) use adk_discord::services::discord::placeholder_live_events;
pub(crate) use adk_discord::services::discord::placeholder_sweeper;
pub(crate) use adk_discord::services::discord::prompt_builder;
pub(crate) use adk_discord::services::discord::queue_dispatch;
pub(crate) use adk_discord::services::discord::queue_io;
pub(crate) use adk_discord::services::discord::queue_marker;
pub(crate) use adk_discord::services::discord::queue_reactions;
pub(crate) use adk_discord::services::discord::queued_placeholders_store;
pub(crate) use adk_discord::services::discord::reaction_lifecycle;
pub(crate) use adk_discord::services::discord::readopted_mailbox_ledger;
pub(crate) use adk_discord::services::discord::relay_coord;
pub(crate) use adk_discord::services::discord::relay_health;
pub(crate) use adk_engine::services::discord::recovery_known_ids;
pub(crate) use adk_discord::services::discord::replace_outcome_policy;
pub(crate) use adk_runtime::services::discord::response_sanitizer;
pub(crate) use adk_discord::services::discord::session_banner;
#[cfg(all(test, unix))]
pub(crate) use adk_discord::services::discord::standby_relay;
pub(crate) use adk_discord::services::discord::recovery_engine;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::recovery_paths;
pub(crate) use adk_discord::services::discord::scheduled_turn;
pub(crate) use adk_discord::services::discord::receipt_settle;
pub(crate) use adk_discord::services::discord::skills_scan;
pub(crate) use adk_discord::services::discord::turn_presence;
pub(crate) use adk_runtime::services::discord::runtime_store;
pub(crate) use adk_discord::services::discord::session_idle_cleanup;
pub(crate) use adk_discord::services::discord::session_runtime;
pub(crate) use adk_discord::services::discord::session_status_hook;
pub(crate) use adk_discord::services::discord::settings;
pub(crate) use adk_runtime::services::discord::session_transition;
pub(crate) use adk_discord::services::discord::shared_state;
pub(crate) use adk_discord::services::discord::single_message_panel;
pub(crate) use adk_discord::services::discord::status_panel_orphan_store;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::status_panel_singleton_store;
pub(crate) use adk_runtime::services::discord::session_notice;
pub(crate) use adk_discord::services::discord::task_notification_delivery;
pub(crate) use adk_engine::services::discord::synthetic_headless_message_id;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::test_fixtures;
#[cfg(unix)]
pub(crate) use adk_discord::services::discord::tmux;
pub(crate) use adk_discord::services::discord::turn_completion_events;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::turn_end_summary;
pub(crate) use adk_discord::services::discord::live_bridge;
#[cfg(unix)]
pub(crate) use adk_discord::services::discord::tmux_lifecycle;
#[cfg(all(test, unix))]
pub(crate) use adk_discord::services::discord::tmux_restart_handoff;
pub(crate) use adk_discord::services::discord::tmux_watcher_registry;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::krx_session_host_test_host;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::krx_tui_o_test_host;
#[cfg(any(unix, test))]
pub(crate) use adk_discord::services::discord::herdr_owner_port;
pub(crate) use adk_discord::services::discord::terminal_delivery_custody;
pub(crate) use adk_discord::services::discord::tui_direct_abort_marker;
pub(crate) use adk_discord::services::discord::tui_direct_pending_start;
pub(crate) use adk_discord::services::discord::turn_bridge;
pub(crate) use adk_discord::services::discord::turn_finalizer;
pub(crate) use adk_runtime::services::discord::replay_policy;
pub(crate) use adk_discord::services::discord::turn_view_reconciler;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::watcher_lifecycle_decision;
pub(crate) use adk_discord::services::discord::zombie_foreground_release;
pub(crate) use adk_discord::services::discord::bot_runtime;
pub(crate) use adk_discord::services::discord::bot_settings_state;
pub(crate) use adk_discord::services::discord::shared_data;
pub(crate) use adk_discord::services::discord::mailbox_ops;
pub(crate) use adk_discord::services::discord::mailbox_stop;
pub(crate) use adk_discord::services::discord::queue_exit;
pub(crate) use adk_discord::services::discord::routine_presentation;

#[cfg(test)]
#[path = "../../../src/services/discord/dl_herdr_terminate_test_host.rs"]
mod dl_herdr_terminate_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_herdr_terminate_unix_test_host.rs"]
mod dl_herdr_terminate_unix_test_host;
#[cfg(test)]
#[path = "../../../src/services/discord/dl_misc_test_host.rs"]
mod dl_misc_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_misc_unix_test_host.rs"]
mod dl_misc_unix_test_host;
#[cfg(test)]
#[path = "../../../src/services/discord/dl_recovery_engine_test_host.rs"]
mod dl_recovery_engine_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_recovery_engine_unix_test_host.rs"]
mod dl_recovery_engine_unix_test_host;
#[cfg(test)]
#[path = "../../../src/services/discord/dl_tmux_watcher_test_host.rs"]
mod dl_tmux_watcher_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_tmux_watcher_unix_test_host.rs"]
mod dl_tmux_watcher_unix_test_host;
#[cfg(test)]
#[path = "../../../src/services/discord/dl_turn_bridge_test_host.rs"]
mod dl_turn_bridge_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_turn_bridge_unix_test_host.rs"]
mod dl_turn_bridge_unix_test_host;
#[cfg(test)]
#[path = "../../../src/services/discord/dl_turn_finalizer_test_host.rs"]
mod dl_turn_finalizer_tests;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_turn_finalizer_unix_test_host.rs"]
mod dl_turn_finalizer_unix_test_host;
#[cfg(test)]
#[path = "../../../src/services/discord/dl_turn_presence_test_host.rs"]
mod dl_turn_presence_test_host;
#[cfg(all(test, unix))]
#[path = "../../../src/services/discord/dl_turn_presence_unix_test_host.rs"]
mod dl_turn_presence_unix_test_host;

#[path = "../../../src/services/discord/host_teardown_fixture_test_host.rs"]
pub(crate) mod host_teardown_fixture_test_host;

#[cfg(unix)]
#[path = "../../../src/services/discord/session_locator_fixture_test_support.rs"]
pub(crate) mod session_locator_fixture_test_support;
