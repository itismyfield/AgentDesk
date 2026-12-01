# AgentDesk Architecture Guide

High-signal navigation guide for contributors. The generated inventories under `docs/generated/` and the `src/` snapshot below are the authoritative structure references. Regenerate them with `python3 scripts/generate_inventory_docs.py`.

## Repository Map

- `src/` — runtime code: CLI, HTTP server, Discord bot, orchestration, policy engine, persistence.
- `policies/` — JavaScript lifecycle hooks loaded by `src/engine`.
- `dashboard/` — React/Vite UI for the web dashboard.
- `docs/generated/module-inventory.md` — generated Rust module inventory (untracked; build it with the generator above).
- `docs/generated/route-inventory.md` — generated HTTP/WebSocket route inventory.
- `docs/generated/worker-inventory.md` — generated supervised worker inventory.

Install `sccache` with `brew install sccache` for local build caching. AgentDesk build helpers default to `SCCACHE_CACHE_SIZE=15G` and `SCCACHE_IDLE_TIMEOUT=0` while preserving nonempty overrides; see the [sccache setup guide](docs/ci/sccache-setup.md#22-shell-env-release-deploy-and-installer-source-builds) for activation rules, manual-wrapper behavior, and existing-daemon limits.

## Generated `src/` Tree

This block is generated from the filesystem and is checked in CI for drift.

<!-- BEGIN GENERATED: SRC TREE -->
```text
src/
├── cli/
│   ├── args/
│   │   └── command_args.rs
│   ├── client/
│   │   ├── runtime_config.rs
│   │   ├── snapshot_reader_tests.rs
│   │   └── transport.rs
│   ├── dcserver/
│   │   ├── startup.rs
│   │   └── startup_audit_tests.rs
│   ├── decision/
│   │   └── owner_cache.rs
│   ├── dev_instance/
│   │   └── tests.rs
│   ├── direct/
│   │   ├── auto_queue_add.rs
│   │   └── create_from_issue_pg_tests.rs
│   ├── doctor/
│   │   ├── health/
│   │   │   └── measurement.rs
│   │   ├── mailbox/
│   │   │   └── observation.rs
│   │   ├── orchestrator/
│   │   │   ├── api_exposure.rs
│   │   │   ├── config_dir_checks.rs
│   │   │   ├── configuration_audit.rs
│   │   │   ├── configuration_audit_tests.rs
│   │   │   ├── disk_usage.rs
│   │   │   ├── dispatch_outbox.rs
│   │   │   ├── dispatch_outbox_tests.rs
│   │   │   ├── fd_usage.rs
│   │   │   ├── health_snapshot.rs
│   │   │   ├── health_snapshot_tests.rs
│   │   │   ├── herdr_policy.rs
│   │   │   ├── herdr_policy_tests.rs
│   │   │   ├── managed_herdr_config.rs
│   │   │   ├── managed_herdr_config_tests.rs
│   │   │   ├── observation_checks.rs
│   │   │   ├── observation_tests.rs
│   │   │   ├── provider_credentials.rs
│   │   │   ├── repair_response.rs
│   │   │   ├── report_display.rs
│   │   │   ├── snapshot_reader_tests.rs
│   │   │   └── stale_mailbox_repair.rs
│   │   ├── startup/
│   │   │   └── herdr_checker_tests.rs
│   │   ├── contract.rs
│   │   ├── health.rs
│   │   ├── mailbox.rs
│   │   ├── orchestrator.rs
│   │   ├── provider_cli_name.rs
│   │   └── startup.rs
│   ├── provider_cli/
│   │   └── mod.rs
│   ├── args.rs
│   ├── build_info.rs
│   ├── channel_provider.rs
│   ├── client.rs
│   ├── dcserver.rs
│   ├── dcserver_decision_boot.rs
│   ├── dcserver_decision_boot_tests.rs
│   ├── dcserver_decision_stage_tests.rs
│   ├── dcserver_pg_bootstrap.rs
│   ├── dcserver_restart_marker.rs
│   ├── dcserver_restart_wait.rs
│   ├── decision.rs
│   ├── decision_tests.rs
│   ├── dev_instance.rs
│   ├── direct.rs
│   ├── discord.rs
│   ├── discord_channel_create.rs
│   ├── discord_thread_create.rs
│   ├── discord_thread_create_lock.rs
│   ├── doctor.rs
│   ├── herdr.rs
│   ├── herdr_probe.rs
│   ├── herdr_probe_tests.rs
│   ├── herdr_terminate_tests.rs
│   ├── herdr_tests.rs
│   ├── init.rs
│   ├── intake_outbox.rs
│   ├── json_output.rs
│   ├── mod.rs
│   ├── monitoring.rs
│   ├── o.rs
│   ├── query.rs
│   ├── removed_channel_home_tests.rs
│   ├── restart_terminal_proof.rs
│   ├── run.rs
│   ├── turn_lease.rs
│   └── utils.rs
├── compat/
│   ├── legacy_db_paths.rs
│   ├── legacy_tmp_paths.rs
│   └── mod.rs
├── config/
│   ├── config_path/
│   │   ├── selection.rs
│   │   └── tests.rs
│   ├── reload_classes/
│   │   ├── detect.rs
│   │   ├── table.rs
│   │   └── tests.rs
│   ├── runtime_root_guard/
│   │   ├── process_tests.rs
│   │   └── test_process.rs
│   ├── session_hosts/
│   │   ├── migration/
│   │   │   ├── consent_holds.rs
│   │   │   ├── consent_holds_tests.rs
│   │   │   └── consent_returns_tests.rs
│   │   ├── approval_store.rs
│   │   ├── boot_pg_tests.rs
│   │   ├── migration.rs
│   │   ├── migration_tests.rs
│   │   ├── projection.rs
│   │   ├── user_default.rs
│   │   ├── user_default_tests.rs
│   │   └── user_default_validator_tests.rs
│   ├── test_env/
│   │   └── teardown_probe.rs
│   ├── test_instance/
│   │   ├── agy_cell.rs
│   │   ├── agy_cell_tests.rs
│   │   ├── api_boundary_tests.rs
│   │   ├── bound_health_tests.rs
│   │   ├── environment.rs
│   │   ├── environment_tests.rs
│   │   ├── host_scope_tests.rs
│   │   ├── lifecycle.rs
│   │   ├── lifecycle_tests.rs
│   │   ├── login_test_support.rs
│   │   ├── run_identity_tests.rs
│   │   └── test_support.rs
│   ├── agent_channels.rs
│   ├── agent_memory.rs
│   ├── channel_alias.rs
│   ├── cluster_role.rs
│   ├── config_path.rs
│   ├── daemon_snapshot_pg_tests.rs
│   ├── decision_gate.rs
│   ├── decisions.rs
│   ├── disk_write.rs
│   ├── disk_write_snapshot_tests.rs
│   ├── late_live_reload_tests.rs
│   ├── peer_filter.rs
│   ├── poll_watcher_tests.rs
│   ├── readers_live_reload_tests.rs
│   ├── reload_classes.rs
│   ├── retired_providers.rs
│   ├── retired_relay_tests.rs
│   ├── runtime_profile.rs
│   ├── runtime_root_guard.rs
│   ├── runtime_root_tests.rs
│   ├── runtime_settings.rs
│   ├── runtime_validation.rs
│   ├── server_surface.rs
│   ├── session_hosts.rs
│   ├── session_hosts_tests.rs
│   ├── snapshot_reader_support.rs
│   ├── snapshot_reader_tests.rs
│   ├── test_env.rs
│   ├── test_instance.rs
│   ├── tool_activity_display.rs
│   ├── transcript_homes.rs
│   └── writer_channels_tests.rs
├── db/
│   ├── auto_queue/
│   │   ├── entries/
│   │   │   ├── dispatch_failure.rs
│   │   │   └── status_write.rs
│   │   ├── phase_gates/
│   │   │   ├── current_batch_phase_pg_tests.rs
│   │   │   ├── reconcile_phase_gate_pg_tests.rs
│   │   │   └── reconcile_write.rs
│   │   ├── run_owner_guard/
│   │   │   └── writes.rs
│   │   ├── claim.rs
│   │   ├── completion_write.rs
│   │   ├── consultation.rs
│   │   ├── entries.rs
│   │   ├── mod.rs
│   │   ├── phase_gate_verdict.rs
│   │   ├── phase_gates.rs
│   │   ├── queries.rs
│   │   ├── run_admission.rs
│   │   ├── run_admission_pg_tests.rs
│   │   ├── run_completion_barrier_tests.rs
│   │   ├── run_completion_contract_tests.rs
│   │   ├── run_completion_pg_tests.rs
│   │   ├── run_owner_guard.rs
│   │   ├── run_owner_guard_pg_tests.rs
│   │   ├── run_status.rs
│   │   ├── runs.rs
│   │   ├── slot_predicate.rs
│   │   ├── slots.rs
│   │   ├── test_support.rs
│   │   └── tests.rs
│   ├── automation_candidates/
│   │   └── verdict_tests.rs
│   ├── calendar_sync/
│   │   ├── execution.rs
│   │   ├── postgres_tests.rs
│   │   └── read.rs
│   ├── campaigns/
│   │   ├── issue_sync.rs
│   │   └── tests.rs
│   ├── channel_home_preferences/
│   │   └── pg_tests.rs
│   ├── decisions/
│   │   └── requests.rs
│   ├── dispatched_sessions/
│   │   ├── hosted_execution/
│   │   │   ├── http_force.rs
│   │   │   ├── legacy_return.rs
│   │   │   ├── legacy_return_tests.rs
│   │   │   └── test_support.rs
│   │   ├── provider_resume_fence/
│   │   │   └── tests.rs
│   │   ├── canonical_identity.rs
│   │   ├── canonical_identity_pg_tests.rs
│   │   ├── force_kill.rs
│   │   ├── hosted_execution.rs
│   │   ├── hosted_execution_tests.rs
│   │   ├── key_promotion.rs
│   │   ├── key_promotion_pg_tests.rs
│   │   ├── listing.rs
│   │   ├── provider_resume_fence.rs
│   │   ├── rebind_override.rs
│   │   ├── retired_status_fence.rs
│   │   ├── rotation_selector.rs
│   │   ├── tests.rs
│   │   └── thread_gc.rs
│   ├── dispatches/
│   │   ├── outbox/
│   │   │   ├── claim.rs
│   │   │   ├── delivery.rs
│   │   │   ├── diagnostics.rs
│   │   │   ├── followup.rs
│   │   │   ├── mod.rs
│   │   │   ├── model.rs
│   │   │   ├── notify.rs
│   │   │   └── retry.rs
│   │   ├── delivery_events.rs
│   │   ├── metadata.rs
│   │   └── mod.rs
│   ├── intake_outbox/
│   │   ├── consent_handoff.rs
│   │   ├── consent_handoff_tests.rs
│   │   ├── consent_projection.rs
│   │   ├── owner_fence_pg_tests.rs
│   │   ├── postgres_tests.rs
│   │   ├── pre_accept_sweep.rs
│   │   └── worker_status.rs
│   ├── intake_outbox_dispatch_stamp/
│   │   └── tests.rs
│   ├── kanban_cards/
│   │   ├── clock_columns.rs
│   │   ├── crud.rs
│   │   ├── labels.rs
│   │   ├── listing.rs
│   │   ├── metadata.rs
│   │   ├── mod.rs
│   │   ├── soft_delete.rs
│   │   └── transitions.rs
│   ├── message_outbox/
│   │   ├── census.rs
│   │   └── notice.rs
│   ├── o_channel_activation/
│   │   └── owner.rs
│   ├── o_piece_delivery/
│   │   └── input_notice_tests.rs
│   ├── postgres/
│   │   ├── tests/
│   │   │   └── mod.rs
│   │   ├── advisory_lock.rs
│   │   ├── advisory_lock_tests.rs
│   │   ├── agent_sync.rs
│   │   ├── backpressure.rs
│   │   ├── intake_timing_pg_tests.rs
│   │   ├── pool_return.rs
│   │   ├── pool_return_pg_tests.rs
│   │   ├── pooled_advisory_lock_pg_tests.rs
│   │   ├── shared_config.rs
│   │   └── test_db_reclaim.rs
│   ├── prompt_manifests/
│   │   ├── builder.rs
│   │   ├── mod.rs
│   │   ├── model.rs
│   │   ├── redaction.rs
│   │   ├── repository.rs
│   │   ├── retention.rs
│   │   ├── storage_stats.rs
│   │   └── tests.rs
│   ├── provider_session_prompts/
│   │   └── tests.rs
│   ├── relay_dead_letter/
│   │   └── migration_tests.rs
│   ├── replay_disposition/
│   │   ├── hold_notice/
│   │   │   └── outbox.rs
│   │   ├── write/
│   │   │   ├── hold_notice.rs
│   │   │   ├── settle.rs
│   │   │   └── start.rs
│   │   ├── hold_notice.rs
│   │   ├── hold_notice_tests.rs
│   │   ├── receipt.rs
│   │   ├── register_tests.rs
│   │   ├── write.rs
│   │   └── write_tests.rs
│   ├── replay_disposition_tests/
│   │   ├── compatibility_tests.rs
│   │   ├── concurrency_tests.rs
│   │   └── consumer_tests.rs
│   ├── scheduled_messages/
│   │   ├── agent.rs
│   │   ├── api_json.rs
│   │   ├── attachments.rs
│   │   ├── attachments_pg_tests.rs
│   │   ├── discord_mentions.rs
│   │   ├── external_delivery.rs
│   │   ├── image_lifecycle.rs
│   │   ├── image_lifecycle_tests.rs
│   │   ├── outbox.rs
│   │   ├── postgres_tests.rs
│   │   └── writes.rs
│   ├── server_campaigns/
│   │   ├── command_transaction.rs
│   │   ├── decision_gate_tests.rs
│   │   ├── evidence_store.rs
│   │   ├── evidence_store_tests.rs
│   │   ├── mod.rs
│   │   ├── read.rs
│   │   ├── recovery_tests.rs
│   │   ├── stage_store_tests.rs
│   │   ├── storage_tests.rs
│   │   ├── verification_store_tests.rs
│   │   └── write.rs
│   ├── session_observability/
│   │   └── background_ordering_pg_tests.rs
│   ├── test_support/
│   │   └── status_check.rs
│   ├── turns/
│   │   ├── receipt_tests.rs
│   │   └── timestamp_tests.rs
│   ├── adk_store_lib.rs
│   ├── agent_read.rs
│   ├── agents.rs
│   ├── automation_candidate_card_program.rs
│   ├── automation_candidates.rs
│   ├── calendar_sync.rs
│   ├── campaigns.rs
│   ├── cancel_tombstones.rs
│   ├── channel_custody_lock.rs
│   ├── channel_home_preferences.rs
│   ├── decision_forums.rs
│   ├── decisions.rs
│   ├── decisions_support_tests.rs
│   ├── discarded_tx_result_scan_tests.rs
│   ├── dispatch_semaphores.rs
│   ├── dispatch_test_db_tests.rs
│   ├── dispatched_sessions.rs
│   ├── fixture_target.rs
│   ├── idempotency.rs
│   ├── imsg_reply.rs
│   ├── imsg_reply_tests.rs
│   ├── intake_outbox.rs
│   ├── intake_outbox_delivery_proof.rs
│   ├── intake_outbox_dispatch_stamp.rs
│   ├── intake_outbox_dispatched_audit.rs
│   ├── intake_outbox_force_fail.rs
│   ├── intake_outbox_open_status.rs
│   ├── intake_outbox_status.rs
│   ├── kanban.rs
│   ├── message_outbox.rs
│   ├── mod.rs
│   ├── o_channel_activation.rs
│   ├── o_channel_activation_fence_tests.rs
│   ├── o_piece_attempts.rs
│   ├── o_piece_delivery.rs
│   ├── o_piece_ledger_tests.rs
│   ├── postgres.rs
│   ├── provider_session_prompts.rs
│   ├── relay_dead_letter.rs
│   ├── replay_disposition.rs
│   ├── replay_disposition_tests.rs
│   ├── scheduled_messages.rs
│   ├── session_agent_resolution.rs
│   ├── session_evidence.rs
│   ├── session_observability.rs
│   ├── session_status.rs
│   ├── session_transcripts.rs
│   ├── session_transcripts_retired_boundary_pg_tests.rs
│   ├── status_check_migration_tests.rs
│   ├── timestamps.rs
│   ├── transcript_rotation_requests.rs
│   └── turns.rs
├── dispatch/
│   ├── dispatch_status/
│   │   ├── auto_queue_terminal_sync_policy_tests/
│   │   │   └── migration_value_pg_tests.rs
│   │   ├── review_skip.rs
│   │   └── terminal_timestamp_tests.rs
│   ├── completion_hooks.rs
│   ├── dispatch_cancel.rs
│   ├── dispatch_channel.rs
│   ├── dispatch_context.rs
│   ├── dispatch_create.rs
│   ├── dispatch_query.rs
│   ├── dispatch_snapshot_tests.rs
│   ├── dispatch_status.rs
│   ├── fresh_worktree_pg_tests.rs
│   ├── mod.rs
│   ├── test_support.rs
│   └── types.rs
├── domain/
│   ├── atomic_write/
│   │   └── tests.rs
│   ├── campaign/
│   │   ├── candidate_seal.rs
│   │   ├── decision_item.rs
│   │   ├── definition.rs
│   │   ├── deployment.rs
│   │   ├── evidence.rs
│   │   ├── evidence_gate.rs
│   │   ├── execution_pin.rs
│   │   ├── landing.rs
│   │   ├── landing_tests.rs
│   │   ├── lifecycle.rs
│   │   ├── mod.rs
│   │   ├── model.rs
│   │   ├── pipeline.rs
│   │   ├── pipeline_fields.rs
│   │   ├── pipeline_rules.rs
│   │   ├── pipeline_template.rs
│   │   ├── pipeline_tests.rs
│   │   ├── pipeline_validate.rs
│   │   ├── profile.rs
│   │   ├── review_gate.rs
│   │   ├── verification_run.rs
│   │   ├── workflow_options.rs
│   │   └── workspace.rs
│   ├── human_input/
│   │   └── native_source.rs
│   ├── intake_consent/
│   │   └── decision.rs
│   ├── message_split/
│   │   ├── literal_code_block.rs
│   │   └── semantic_boundaries.rs
│   ├── outbound/
│   │   ├── outbox/
│   │   │   ├── identity.rs
│   │   │   └── source.rs
│   │   ├── alert_origin.rs
│   │   ├── ids.rs
│   │   ├── intent.rs
│   │   ├── key.rs
│   │   ├── outbox.rs
│   │   ├── policy.rs
│   │   ├── port.rs
│   │   └── result.rs
│   ├── provider/
│   │   ├── catalog/
│   │   │   └── rows.rs
│   │   ├── capabilities.rs
│   │   ├── catalog.rs
│   │   ├── execution.rs
│   │   ├── naming.rs
│   │   ├── public_catalog.rs
│   │   ├── tests.rs
│   │   └── value_methods.rs
│   ├── provider_auth_profile/
│   │   └── inputs.rs
│   ├── replay_evidence/
│   │   ├── recovery/
│   │   │   ├── root.rs
│   │   │   └── snapshot.rs
│   │   ├── live.rs
│   │   └── recovery.rs
│   ├── session_identity/
│   │   ├── managed.rs
│   │   └── naming.rs
│   ├── tool_summary/
│   │   └── code_mode.rs
│   ├── agent_handoff.rs
│   ├── atomic_write.rs
│   ├── auto_queue_log.rs
│   ├── automation_contract.rs
│   ├── bot_role.rs
│   ├── cluster_policy.rs
│   ├── conversation.rs
│   ├── dispatch_route.rs
│   ├── dispatch_summary.rs
│   ├── file_sync.rs
│   ├── fix_safety.rs
│   ├── host_observation.rs
│   ├── human_input.rs
│   ├── intake_consent.rs
│   ├── intake_identity.rs
│   ├── lifecycle.rs
│   ├── memory.rs
│   ├── message_split.rs
│   ├── mod.rs
│   ├── outbound.rs
│   ├── process_incarnation.rs
│   ├── provider.rs
│   ├── provider_auth_profile.rs
│   ├── replay_evidence.rs
│   ├── retry_wait.rs
│   ├── session_identity.rs
│   ├── tmux_cleanup.rs
│   ├── tool_summary.rs
│   └── tool_text.rs
├── engine/
│   ├── ops/
│   │   ├── db_ops/
│   │   │   ├── tests/
│   │   │   │   └── policy_sql_schema_tests.rs
│   │   │   ├── register.rs
│   │   │   └── work_deadline.rs
│   │   ├── exec_ops/
│   │   │   ├── circuit_evidence_tests.rs
│   │   │   ├── exec_allowlist_tests.rs
│   │   │   ├── inflight_remove_tests.rs
│   │   │   └── session_liveness_tests.rs
│   │   ├── http_ops/
│   │   │   └── loopback.rs
│   │   ├── read_bridge/
│   │   │   ├── contract_tests.rs
│   │   │   └── epoch_tests.rs
│   │   ├── timeouts_ops/
│   │   │   ├── host_repair.rs
│   │   │   ├── host_repair_tests.rs
│   │   │   └── key_promotion_tests.rs
│   │   ├── turn_ops/
│   │   │   ├── handoff_port.rs
│   │   │   └── test_support.rs
│   │   ├── agent_ops.rs
│   │   ├── auto_queue_ops.rs
│   │   ├── cards_ops.rs
│   │   ├── ci_recovery_ops.rs
│   │   ├── config_ops.rs
│   │   ├── db_ops.rs
│   │   ├── dispatch_ops.rs
│   │   ├── dm_reply_ops.rs
│   │   ├── escalation_ops.rs
│   │   ├── escalation_owner_tests.rs
│   │   ├── exec_ops.rs
│   │   ├── http_ops.rs
│   │   ├── kanban_ops.rs
│   │   ├── kv_ops.rs
│   │   ├── log_ops.rs
│   │   ├── message_ops.rs
│   │   ├── orphan_recovery_ops.rs
│   │   ├── phase_gate_ops.rs
│   │   ├── phase_gate_owner_tests.rs
│   │   ├── pipeline_ops.rs
│   │   ├── pr_tracking_ops.rs
│   │   ├── pr_tracking_owner_tests.rs
│   │   ├── queue_ops.rs
│   │   ├── read_bridge.rs
│   │   ├── review_automation_ops.rs
│   │   ├── review_ops.rs
│   │   ├── runtime_ops.rs
│   │   ├── timeouts_ops.rs
│   │   ├── turn_ops.rs
│   │   ├── unsent_notify_ops.rs
│   │   └── unsent_notify_tests.rs
│   ├── hooks.rs
│   ├── intent.rs
│   ├── loader.rs
│   ├── mod.rs
│   ├── ops.rs
│   ├── slow_hook_warn.rs
│   ├── sql_guard.rs
│   ├── transition.rs
│   └── transition_executor_pg.rs
├── github/
│   ├── sync/
│   │   ├── campaign_nodes.rs
│   │   ├── campaign_nodes_tests.rs
│   │   ├── card_state.rs
│   │   └── warning_tests.rs
│   ├── triage/
│   │   ├── metadata_pg_tests.rs
│   │   └── warning_tests.rs
│   ├── mod.rs
│   ├── sync.rs
│   ├── test_support.rs
│   ├── triage.rs
│   └── warn_dedupe.rs
├── kanban/
│   ├── audit.rs
│   ├── github_sync.rs
│   ├── github_sync_target.rs
│   ├── hooks.rs
│   ├── mod.rs
│   ├── review_tuning.rs
│   ├── state_machine.rs
│   ├── terminal_cleanup.rs
│   ├── transition_cleanup.rs
│   └── transition_core.rs
├── krx_claude_tests/
│   └── tui_session_launch_tests.rs
├── krx_config_tests/
│   ├── retired_providers_tests.rs
│   ├── runtime_validation_tests.rs
│   ├── settings_cli_tests.rs
│   └── skill_sync_shipped_tree_tests.rs
├── krx_services_tests/
│   └── legacy_body_census_entry_tests.rs
├── launch/
│   ├── ke_engine_tests.rs
│   ├── ke_turn_tests.rs
│   └── ke_turn_unix_tests.rs
├── logging/
│   ├── auto_queue.rs
│   ├── auto_queue_tests.rs
│   ├── intake_stage.rs
│   ├── intake_timing.rs
│   ├── intake_timing_tests.rs
│   └── pg_census.rs
├── reconcile/
│   └── boot_lease_tests.rs
├── runtime_layout/
│   ├── boot_id.rs
│   ├── config_merge.rs
│   ├── legacy_migration.rs
│   ├── mod.rs
│   ├── paths.rs
│   ├── skill_provider_sync_tests.rs
│   ├── skill_refresh.rs
│   ├── skill_sync.rs
│   ├── snapshot_reader_tests.rs
│   └── windows_links.rs
├── server/
│   ├── dashboard_auth/
│   │   └── tests.rs
│   ├── dto/
│   │   ├── agents.rs
│   │   ├── analytics.rs
│   │   ├── dispatches.rs
│   │   ├── kanban.rs
│   │   └── mod.rs
│   ├── maintenance/
│   │   ├── mod.rs
│   │   └── storage_jobs.rs
│   ├── outbox_actionable_delivery/
│   │   ├── routine_incident.rs
│   │   ├── routine_incident_pg_tests.rs
│   │   ├── routing_notice.rs
│   │   └── session_notice.rs
│   ├── outbox_worker/
│   │   ├── attachment_pg_tests.rs
│   │   ├── claim.rs
│   │   ├── guard_retry_pg_tests.rs
│   │   └── session_notice_pg_tests.rs
│   ├── rate_limit_sync/
│   │   └── backoff.rs
│   ├── routes/
│   │   ├── agents_crud/
│   │   │   └── agent_read.rs
│   │   ├── agents_turn_deliver/
│   │   │   ├── agy_input.rs
│   │   │   ├── agy_input_pg_tests.rs
│   │   │   ├── legacy_origin.rs
│   │   │   ├── legacy_origin_tests.rs
│   │   │   ├── origin_admission.rs
│   │   │   └── pg_tests.rs
│   │   ├── agents_turn_target/
│   │   │   └── thread.rs
│   │   ├── auth/
│   │   │   ├── tailnet_peer.rs
│   │   │   └── tailnet_peer_tests.rs
│   │   ├── campaigns/
│   │   │   └── tests/
│   │   │       └── patch_tests.rs
│   │   ├── dispatches/
│   │   │   ├── crud.rs
│   │   │   ├── discord_delivery.rs
│   │   │   ├── mod.rs
│   │   │   ├── outbox.rs
│   │   │   └── thread_reuse.rs
│   │   ├── docs/
│   │   │   ├── inventory/
│   │   │   │   └── endpoints_tests.rs
│   │   │   ├── group_response.rs
│   │   │   ├── guides.rs
│   │   │   ├── inventory.rs
│   │   │   ├── snapshot_tests.rs
│   │   │   └── taxonomy.rs
│   │   ├── domains/
│   │   │   ├── access.rs
│   │   │   ├── admin.rs
│   │   │   ├── agents.rs
│   │   │   ├── analytics.rs
│   │   │   ├── integrations.rs
│   │   │   ├── kanban.rs
│   │   │   ├── mod.rs
│   │   │   ├── onboarding.rs
│   │   │   ├── ops.rs
│   │   │   ├── reviews.rs
│   │   │   └── runtime.rs
│   │   ├── github/
│   │   │   ├── issue_duplicate.rs
│   │   │   └── issue_duplicate_tests.rs
│   │   ├── health_api/
│   │   │   ├── db_deadline_tests/
│   │   │   │   ├── amplification_records_tests/
│   │   │   │   │   └── raw_cases_tests.rs
│   │   │   │   ├── amplification_verdict_tests/
│   │   │   │   │   ├── cases_tests.rs
│   │   │   │   │   ├── claim_verdict_tests.rs
│   │   │   │   │   ├── policy_verdict_tests.rs
│   │   │   │   │   ├── s2_cases_tests.rs
│   │   │   │   │   └── s3_cases_tests.rs
│   │   │   │   ├── amplification_claim_tests.rs
│   │   │   │   ├── amplification_policy_tests.rs
│   │   │   │   ├── amplification_profile_tests.rs
│   │   │   │   ├── amplification_records_tests.rs
│   │   │   │   ├── amplification_verdict_tests.rs
│   │   │   │   └── resource_regression_tests.rs
│   │   │   ├── runtime_profile/
│   │   │   │   ├── managed_herdr.rs
│   │   │   │   └── managed_herdr_tests.rs
│   │   │   ├── tests/
│   │   │   │   └── mod.rs
│   │   │   ├── boot_incarnation_tests.rs
│   │   │   ├── db_collection.rs
│   │   │   ├── db_deadline_tests.rs
│   │   │   ├── host_guard_tests.rs
│   │   │   ├── kv_gate_tests.rs
│   │   │   ├── presence_unknown_tests.rs
│   │   │   ├── public_projection.rs
│   │   │   ├── response.rs
│   │   │   ├── runtime_profile.rs
│   │   │   ├── session_repair.rs
│   │   │   ├── test_instance_projection_tests.rs
│   │   │   ├── test_instance_response_tests.rs
│   │   │   ├── tui_output_readiness_tests.rs
│   │   │   ├── unread_tail_attribution_tests.rs
│   │   │   └── writer_readiness.rs
│   │   ├── kanban/
│   │   │   └── card_delete.rs
│   │   ├── prompt_audit/
│   │   │   ├── anchors.rs
│   │   │   ├── projection.rs
│   │   │   └── tests.rs
│   │   ├── receipt/
│   │   │   └── single_flight.rs
│   │   ├── review_verdict/
│   │   │   ├── decision_route.rs
│   │   │   ├── mod.rs
│   │   │   ├── tuning_aggregate.rs
│   │   │   └── verdict_route.rs
│   │   ├── routines/
│   │   │   ├── audit.rs
│   │   │   ├── execution_mode_http_tests.rs
│   │   │   ├── handlers.rs
│   │   │   ├── helpers.rs
│   │   │   ├── responses.rs
│   │   │   └── session_patch_tests.rs
│   │   ├── scheduled_messages/
│   │   │   ├── create.rs
│   │   │   ├── delivery_render.rs
│   │   │   ├── discord_mentions.rs
│   │   │   ├── image_activation_tests.rs
│   │   │   ├── image_input.rs
│   │   │   ├── image_json_error_tests.rs
│   │   │   ├── postgres_tests.rs
│   │   │   ├── provider_targets.rs
│   │   │   └── snapshot_capture.rs
│   │   ├── server_campaigns/
│   │   │   ├── dashboard_wait_tests.rs
│   │   │   ├── decision_tests.rs
│   │   │   ├── dto.rs
│   │   │   ├── http_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── pipeline.rs
│   │   │   ├── pipeline_http_tests.rs
│   │   │   └── protocol.rs
│   │   ├── tests/
│   │   │   ├── preflight_harness/
│   │   │   │   ├── types.rs
│   │   │   │   └── validation.rs
│   │   │   └── auto_queue_preflight_harness_tests.rs
│   │   ├── transcript_rotation/
│   │   │   └── rotation_tests.rs
│   │   ├── agent_input_tests.rs
│   │   ├── agents.rs
│   │   ├── agents_crud.rs
│   │   ├── agents_host_guard_tests.rs
│   │   ├── agents_input_result.rs
│   │   ├── agents_input_result_tests.rs
│   │   ├── agents_setup.rs
│   │   ├── agents_setup_validation_tests.rs
│   │   ├── agents_stop.rs
│   │   ├── agents_turn_deliver.rs
│   │   ├── agents_turn_target.rs
│   │   ├── analytics.rs
│   │   ├── api_transport_tests.rs
│   │   ├── auth.rs
│   │   ├── auto_queue.rs
│   │   ├── auto_queue_admission_pg_tests.rs
│   │   ├── auto_queue_lifecycle_pg_tests.rs
│   │   ├── automation_candidates.rs
│   │   ├── campaigns.rs
│   │   ├── claude_accounts_api.rs
│   │   ├── cluster.rs
│   │   ├── cron_api.rs
│   │   ├── decisions.rs
│   │   ├── decisions_tests.rs
│   │   ├── departments.rs
│   │   ├── discord.rs
│   │   ├── dispatched_sessions.rs
│   │   ├── dispatched_sessions_tests.rs
│   │   ├── dm_reply.rs
│   │   ├── docs.rs
│   │   ├── e2e_control.rs
│   │   ├── escalation.rs
│   │   ├── etag.rs
│   │   ├── execution_requirements.rs
│   │   ├── github.rs
│   │   ├── github_dashboard.rs
│   │   ├── health_api.rs
│   │   ├── herdr_legacy_tests.rs
│   │   ├── herdr_terminate.rs
│   │   ├── herdr_terminate_tests.rs
│   │   ├── home_metrics.rs
│   │   ├── hooks.rs
│   │   ├── imessage_input_notice.rs
│   │   ├── imessage_input_notice_display_tests.rs
│   │   ├── imessage_input_notice_tests.rs
│   │   ├── kakao_calendar.rs
│   │   ├── kanban.rs
│   │   ├── kanban_list_view_tests.rs
│   │   ├── kanban_repos.rs
│   │   ├── kanban_snapshot_tests.rs
│   │   ├── maintenance.rs
│   │   ├── memory_api.rs
│   │   ├── message_outbox.rs
│   │   ├── messages.rs
│   │   ├── mod.rs
│   │   ├── monitoring.rs
│   │   ├── onboarding.rs
│   │   ├── pipeline.rs
│   │   ├── pipeline_stage_save_tests.rs
│   │   ├── pr_summary.rs
│   │   ├── prompt_audit.rs
│   │   ├── prompt_manifest_retention.rs
│   │   ├── provider_auth_profiles.rs
│   │   ├── provider_auth_profiles_identity_tests.rs
│   │   ├── provider_cli_api.rs
│   │   ├── queue_api.rs
│   │   ├── queue_api_forwarding_tests.rs
│   │   ├── receipt.rs
│   │   ├── resume.rs
│   │   ├── reviews.rs
│   │   ├── routines.rs
│   │   ├── runtime_profile_tests.rs
│   │   ├── scheduled_messages.rs
│   │   ├── session_activity.rs
│   │   ├── session_evidence.rs
│   │   ├── session_evidence_tests.rs
│   │   ├── settings.rs
│   │   ├── skill_usage_analytics.rs
│   │   ├── skills_api.rs
│   │   ├── skills_manifest_audit.rs
│   │   ├── skills_manifest_audit_tests.rs
│   │   ├── stats.rs
│   │   ├── termination_events.rs
│   │   ├── transcript_rotation.rs
│   │   └── turn_lease.rs
│   ├── task_dispatch_claims/
│   │   ├── config_read.rs
│   │   └── config_read_tests.rs
│   ├── web_surface/
│   │   ├── browser_guard.rs
│   │   ├── browser_guard_tests.rs
│   │   ├── host_allowlist.rs
│   │   ├── peer_filter.rs
│   │   └── tests.rs
│   ├── worker_registry/
│   │   ├── outbox_slot_reset_pg_tests.rs
│   │   ├── registry.rs
│   │   └── status.rs
│   ├── bind_security_diagnostics.rs
│   ├── cron_catalog.rs
│   ├── dashboard_auth.rs
│   ├── dashboard_provision.rs
│   ├── database_fixture_invariant_tests.rs
│   ├── issue_specs.rs
│   ├── mod.rs
│   ├── multinode_regression.rs
│   ├── outbox_actionable_delivery.rs
│   ├── outbox_delivery_alert.rs
│   ├── outbox_worker.rs
│   ├── policy_tick_logging.rs
│   ├── rate_limit_profiles.rs
│   ├── rate_limit_sync.rs
│   ├── resource_locks.rs
│   ├── routine_script_audit.rs
│   ├── routine_services.rs
│   ├── startup_preflight.rs
│   ├── task_dispatch_claims.rs
│   ├── task_dispatch_claims_replay_tests.rs
│   ├── test_phase_runs.rs
│   ├── web_surface.rs
│   ├── worker_recovery.rs
│   ├── worker_registry.rs
│   └── ws.rs
├── services/
│   ├── agent_recovery/
│   │   ├── durable/
│   │   │   ├── operations.rs
│   │   │   ├── postgres_tests.rs
│   │   │   ├── provider_errors.rs
│   │   │   └── restore_window_tests.rs
│   │   ├── accounts.rs
│   │   ├── admission.rs
│   │   ├── checkpoint.rs
│   │   ├── context.rs
│   │   ├── detector.rs
│   │   ├── durable.rs
│   │   ├── handoff.rs
│   │   ├── lifecycle.rs
│   │   ├── mod.rs
│   │   ├── policy.rs
│   │   ├── restore.rs
│   │   ├── restore_window_tests.rs
│   │   ├── tests.rs
│   │   └── wakeup.rs
│   ├── agents/
│   │   ├── delegation.rs
│   │   ├── delegation_tests.rs
│   │   ├── input_result.rs
│   │   ├── input_result_tests.rs
│   │   ├── mod.rs
│   │   ├── query.rs
│   │   ├── serialization.rs
│   │   └── turn.rs
│   ├── agy_acp/
│   │   ├── actor.rs
│   │   ├── child.rs
│   │   ├── lifecycle_tests.rs
│   │   ├── mod.rs
│   │   ├── rpc.rs
│   │   ├── turn.rs
│   │   └── wire.rs
│   ├── analytics/
│   │   ├── api_usage.rs
│   │   ├── dispatch_metrics.rs
│   │   ├── dto.rs
│   │   ├── queue_metrics.rs
│   │   └── session_metrics.rs
│   ├── api_friction/
│   │   ├── core.rs
│   │   ├── issue_body.rs
│   │   ├── issues.rs
│   │   ├── markers.rs
│   │   ├── memory_sync.rs
│   │   ├── mod.rs
│   │   ├── patterns.rs
│   │   └── storage.rs
│   ├── auto_queue/
│   │   ├── cancel_run/
│   │   │   ├── malformed_context_pg_tests.rs
│   │   │   ├── remaining_live_census.rs
│   │   │   └── terminalize_tx.rs
│   │   ├── runtime/
│   │   │   ├── clear_slot_sessions_pg_tests.rs
│   │   │   ├── slot_reset_host_pg_tests.rs
│   │   │   ├── test_support.rs
│   │   │   ├── verified_clear_probe_tests.rs
│   │   │   └── verified_reset_pg_tests.rs
│   │   ├── transactions/
│   │   │   ├── completion.rs
│   │   │   ├── completion_tests.rs
│   │   │   ├── consultation.rs
│   │   │   ├── dispatch_failure.rs
│   │   │   ├── entries.rs
│   │   │   ├── phase_gates.rs
│   │   │   └── retry.rs
│   │   ├── activate_command.rs
│   │   ├── activate_preflight.rs
│   │   ├── activate_route.rs
│   │   ├── advisory_return_pg_tests.rs
│   │   ├── campaign_handoff.rs
│   │   ├── campaign_handoff_tests.rs
│   │   ├── cancel_run.rs
│   │   ├── cleanup_tasks.rs
│   │   ├── cleanup_tasks_ownership_pg_tests.rs
│   │   ├── cleanup_tasks_pg_tests.rs
│   │   ├── command.rs
│   │   ├── control_routes.rs
│   │   ├── dispatch_assignment_command.rs
│   │   ├── dispatch_command.rs
│   │   ├── dispatch_query.rs
│   │   ├── dispatched_entry_recovery_pg_tests.rs
│   │   ├── fsm.rs
│   │   ├── lifecycle_routes.rs
│   │   ├── order_routes.rs
│   │   ├── order_snapshot_tests.rs
│   │   ├── phase_gate.rs
│   │   ├── phase_gate_catalog.rs
│   │   ├── phase_gate_violations.rs
│   │   ├── phase_snapshot_tests.rs
│   │   ├── planning.rs
│   │   ├── query.rs
│   │   ├── route.rs
│   │   ├── route_generate.rs
│   │   ├── route_types.rs
│   │   ├── run_completion_activate_pg_tests.rs
│   │   ├── runtime.rs
│   │   ├── slot_routes.rs
│   │   ├── transactions.rs
│   │   ├── view.rs
│   │   └── view_admin_routes.rs
│   ├── automation_candidate_materializer/
│   │   ├── allowed_path_tests.rs
│   │   └── iteration_result_tests.rs
│   ├── calendar_sync/
│   │   ├── model.rs
│   │   ├── recovery.rs
│   │   └── worker.rs
│   ├── campaign_execution/
│   │   ├── adk_observe/
│   │   │   ├── ci.rs
│   │   │   └── ci_tests.rs
│   │   ├── commands/
│   │   │   └── transaction_tests.rs
│   │   ├── host_gate/
│   │   │   └── authority.rs
│   │   ├── view/
│   │   │   └── dashboard_wait.rs
│   │   ├── adk_adapter.rs
│   │   ├── adk_observe.rs
│   │   ├── adk_observe_tests.rs
│   │   ├── adk_profile.rs
│   │   ├── adk_profile_tests.rs
│   │   ├── adk_resources.rs
│   │   ├── adk_resources_tests.rs
│   │   ├── adk_workspace.rs
│   │   ├── adk_workspace_tests.rs
│   │   ├── candidate_seal.rs
│   │   ├── candidate_seal_tests.rs
│   │   ├── ci_exception.rs
│   │   ├── ci_exception_tests.rs
│   │   ├── commands.rs
│   │   ├── control.rs
│   │   ├── control_test_support.rs
│   │   ├── control_tests.rs
│   │   ├── decision_commands.rs
│   │   ├── decision_commands_tests.rs
│   │   ├── definition.rs
│   │   ├── definition_tests.rs
│   │   ├── deploy_executor.rs
│   │   ├── deploy_executor_tests.rs
│   │   ├── deploy_observe.rs
│   │   ├── deploy_observe_tests.rs
│   │   ├── deploy_policy.rs
│   │   ├── deploy_policy_tests.rs
│   │   ├── effect_envelope.rs
│   │   ├── evidence.rs
│   │   ├── evidence_gate.rs
│   │   ├── evidence_gate_test_support.rs
│   │   ├── evidence_gate_tests.rs
│   │   ├── evidence_tests.rs
│   │   ├── execution_pin.rs
│   │   ├── execution_pin_tests.rs
│   │   ├── failure_budget.rs
│   │   ├── failure_budget_tests.rs
│   │   ├── final_acceptance.rs
│   │   ├── final_acceptance_tests.rs
│   │   ├── host_gate.rs
│   │   ├── host_gate_tests.rs
│   │   ├── host_identity.rs
│   │   ├── host_journal.rs
│   │   ├── host_worker.rs
│   │   ├── host_worker_tests.rs
│   │   ├── landing_effects.rs
│   │   ├── landing_effects_tests.rs
│   │   ├── landing_merge.rs
│   │   ├── landing_merge_tests.rs
│   │   ├── landing_prepare.rs
│   │   ├── landing_prepare_tests.rs
│   │   ├── lifecycle.rs
│   │   ├── lifecycle_tests.rs
│   │   ├── main_integration.rs
│   │   ├── main_integration_tests.rs
│   │   ├── mod.rs
│   │   ├── model.rs
│   │   ├── model_tests.rs
│   │   ├── pipeline_editor.rs
│   │   ├── pipeline_rules.rs
│   │   ├── pipeline_rules_tests.rs
│   │   ├── profile.rs
│   │   ├── profile_tests.rs
│   │   ├── resource_admission.rs
│   │   ├── resource_admission_tests.rs
│   │   ├── review_dispatch.rs
│   │   ├── review_gate.rs
│   │   ├── review_gate_tests.rs
│   │   ├── review_wait.rs
│   │   ├── review_wait_tests.rs
│   │   ├── runtime_profile.rs
│   │   ├── runtime_profile_tests.rs
│   │   ├── scheduler.rs
│   │   ├── scheduler_tests.rs
│   │   ├── stage_fsm.rs
│   │   ├── stage_fsm_test_support.rs
│   │   ├── stage_fsm_tests.rs
│   │   ├── verification_commands.rs
│   │   ├── verification_driver.rs
│   │   ├── verification_driver_tests.rs
│   │   ├── verification_run.rs
│   │   ├── verification_run_test_support.rs
│   │   ├── verification_run_tests.rs
│   │   ├── verification_runner.rs
│   │   ├── verification_runner_tests.rs
│   │   ├── verification_spec.rs
│   │   ├── view.rs
│   │   └── view_tests.rs
│   ├── channel_roles/
│   │   ├── config_projection.rs
│   │   └── memory_policy.rs
│   ├── claude/
│   │   ├── first_input/
│   │   │   └── tests.rs
│   │   ├── herdr_turn/
│   │   │   ├── first_input/
│   │   │   │   ├── clear_held_tests.rs
│   │   │   │   ├── hold_tests.rs
│   │   │   │   ├── tests.rs
│   │   │   │   └── unproven_tests.rs
│   │   │   ├── boot_host_tests.rs
│   │   │   ├── coldstop_input_tests.rs
│   │   │   ├── composer.rs
│   │   │   ├── composer_tests.rs
│   │   │   ├── first_input.rs
│   │   │   ├── handoff.rs
│   │   │   ├── hold_record.rs
│   │   │   ├── hold_resolve.rs
│   │   │   ├── hold_resolve_tests.rs
│   │   │   ├── live_reader.rs
│   │   │   ├── never_attached.rs
│   │   │   ├── pending.rs
│   │   │   ├── provider_terminal_tests.rs
│   │   │   ├── retry_probe.rs
│   │   │   ├── start_offset.rs
│   │   │   ├── start_offset_tests.rs
│   │   │   └── terminal_replay.rs
│   │   ├── session_handoff/
│   │   │   └── pinned_tmux.rs
│   │   ├── tui_session_launch/
│   │   │   └── prepared.rs
│   │   ├── active_usage.rs
│   │   ├── backend_routing.rs
│   │   ├── c1_teardown_tests.rs
│   │   ├── capability_probe.rs
│   │   ├── first_input.rs
│   │   ├── fresh_notice.rs
│   │   ├── fresh_notice_tests.rs
│   │   ├── herdr_return.rs
│   │   ├── herdr_return_tests.rs
│   │   ├── herdr_turn.rs
│   │   ├── host_gate.rs
│   │   ├── host_gate_tests.rs
│   │   ├── process_session_launch.rs
│   │   ├── session_handoff.rs
│   │   ├── session_handoff_tests.rs
│   │   ├── stream_result.rs
│   │   ├── tui_session_launch.rs
│   │   └── tui_session_launch_geometry_tests.rs
│   ├── claude_compact_trigger/
│   │   └── turn_identity.rs
│   ├── claude_tui/
│   │   ├── activity/
│   │   │   ├── background/
│   │   │   │   └── child.rs
│   │   │   ├── background.rs
│   │   │   ├── events.rs
│   │   │   ├── hooks.rs
│   │   │   ├── mod.rs
│   │   │   ├── poll.rs
│   │   │   ├── processes.rs
│   │   │   ├── source.rs
│   │   │   ├── tools.rs
│   │   │   ├── transcript.rs
│   │   │   └── transcript_tests.rs
│   │   ├── busy_inject/
│   │   │   ├── screen/
│   │   │   │   └── paste_footer.rs
│   │   │   ├── epoch.rs
│   │   │   ├── ownership.rs
│   │   │   ├── receipt.rs
│   │   │   ├── receipt_interleave_tests.rs
│   │   │   ├── receipt_scope_tests.rs
│   │   │   ├── screen.rs
│   │   │   ├── screen_identity_tests.rs
│   │   │   ├── screen_tests.rs
│   │   │   ├── stash.rs
│   │   │   ├── stash_confirm_tests.rs
│   │   │   ├── stash_owner_tests.rs
│   │   │   ├── stash_tests.rs
│   │   │   └── submit.rs
│   │   ├── busy_inject_tests/
│   │   │   └── common_glyph_tests.rs
│   │   ├── hook_bundle/
│   │   │   ├── launch_settings.rs
│   │   │   ├── statusline.rs
│   │   │   └── statusline_tests.rs
│   │   ├── hook_relay/
│   │   │   ├── ordered_queue/
│   │   │   │   └── tests/
│   │   │   │       ├── session_start_retry_tests.rs
│   │   │   │       ├── too_early_tests.rs
│   │   │   │       └── tq_tests.rs
│   │   │   ├── ordered_queue.rs
│   │   │   ├── queue_retention.rs
│   │   │   ├── reaping_tests.rs
│   │   │   ├── recovery_pace.rs
│   │   │   ├── relay_probe_tests.rs
│   │   │   ├── response_window.rs
│   │   │   ├── too_early.rs
│   │   │   └── transport_retry.rs
│   │   ├── hook_server/
│   │   │   ├── observation_ingress/
│   │   │   │   └── resume_start.rs
│   │   │   ├── adoption_retry.rs
│   │   │   ├── codex_herdr_ingress_tests.rs
│   │   │   ├── codex_ingress_tests.rs
│   │   │   ├── hook_event.rs
│   │   │   ├── native_clear_fence_tests.rs
│   │   │   ├── o_restart_preservation_tests.rs
│   │   │   ├── observation_ingress.rs
│   │   │   ├── observation_ingress_tests.rs
│   │   │   ├── rehydration_ingress_tests.rs
│   │   │   ├── relay_receipts.rs
│   │   │   ├── resume_renumber_tests.rs
│   │   │   └── same_session_source_tests.rs
│   │   ├── host_input/
│   │   │   ├── busy/
│   │   │   │   ├── herdr/
│   │   │   │   │   └── observation.rs
│   │   │   │   ├── herdr.rs
│   │   │   │   ├── herdr_tests.rs
│   │   │   │   ├── idle_compaction_tests.rs
│   │   │   │   └── tmux.rs
│   │   │   ├── busy.rs
│   │   │   └── transport.rs
│   │   ├── hosting/
│   │   │   ├── followup_support.rs
│   │   │   ├── fresh_hold_tests.rs
│   │   │   ├── fresh_lifecycle.rs
│   │   │   ├── host_draft.rs
│   │   │   ├── host_draft_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── warm_followup.rs
│   │   │   └── warm_followup_owner_tests.rs
│   │   ├── input/
│   │   │   ├── draft_hold.rs
│   │   │   ├── draft_hold_session_tests.rs
│   │   │   ├── final_ready_tests.rs
│   │   │   ├── first_key_gate_tests.rs
│   │   │   ├── hold_lifecycle_tests.rs
│   │   │   ├── literal_chunks.rs
│   │   │   ├── preparation_hold.rs
│   │   │   ├── submission.rs
│   │   │   ├── submission_tests.rs
│   │   │   ├── timeout_draft_tests.rs
│   │   │   └── user_receipt.rs
│   │   ├── readiness/
│   │   │   ├── compact/
│   │   │   │   └── completion.rs
│   │   │   ├── restored_reply/
│   │   │   │   └── source.rs
│   │   │   ├── source/
│   │   │   │   └── clear.rs
│   │   │   ├── clear.rs
│   │   │   ├── clear_tests.rs
│   │   │   ├── closed_turn.rs
│   │   │   ├── compact.rs
│   │   │   ├── compact_tests.rs
│   │   │   ├── dialog.rs
│   │   │   ├── evidence.rs
│   │   │   ├── idle.rs
│   │   │   ├── idle_compaction_safety_tests.rs
│   │   │   ├── idle_compaction_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── readiness_tests.rs
│   │   │   ├── restart_tests.rs
│   │   │   ├── restored_reply.rs
│   │   │   ├── restored_reply_tests.rs
│   │   │   ├── resume_record.rs
│   │   │   ├── source.rs
│   │   │   ├── test_support.rs
│   │   │   ├── wait.rs
│   │   │   ├── wait_cause_tests.rs
│   │   │   └── watched.rs
│   │   ├── session/
│   │   │   ├── auto_compact_launch_tests.rs
│   │   │   ├── effort.rs
│   │   │   ├── effort_launch_tests.rs
│   │   │   └── fast_launch_tests.rs
│   │   ├── source_verify/
│   │   │   └── renumber.rs
│   │   ├── busy_inject.rs
│   │   ├── busy_inject_tests.rs
│   │   ├── composer_lock.rs
│   │   ├── guarded_outcome.rs
│   │   ├── hook_bundle.rs
│   │   ├── hook_output_guard.rs
│   │   ├── hook_output_guard_tests.rs
│   │   ├── hook_payload_fixture_tests.rs
│   │   ├── hook_registry.rs
│   │   ├── hook_relay.rs
│   │   ├── hook_server.rs
│   │   ├── hook_server_memento_tests.rs
│   │   ├── host_input.rs
│   │   ├── input.rs
│   │   ├── memento_feedback.rs
│   │   ├── memento_writer_hook.rs
│   │   ├── mod.rs
│   │   ├── owner_input.rs
│   │   ├── owner_input_tests.rs
│   │   ├── prompt_readiness.rs
│   │   ├── session.rs
│   │   ├── source_verify.rs
│   │   ├── startup_dialog.rs
│   │   ├── submission_fence.rs
│   │   ├── transcript_tail.rs
│   │   └── tui_relay.rs
│   ├── cluster/
│   │   ├── attachment_transfer/
│   │   │   ├── materialize.rs
│   │   │   ├── storage_tests.rs
│   │   │   ├── store.rs
│   │   │   ├── temporary.rs
│   │   │   ├── tests.rs
│   │   │   └── uploads.rs
│   │   ├── execution_capacity/
│   │   │   ├── store.rs
│   │   │   └── tests.rs
│   │   ├── execution_requirements/
│   │   │   └── tests.rs
│   │   ├── input_fallback/
│   │   │   ├── notice/
│   │   │   │   ├── pg_tests.rs
│   │   │   │   ├── tests.rs
│   │   │   │   └── transport_tests.rs
│   │   │   ├── notice.rs
│   │   │   └── tests.rs
│   │   ├── intake_router_hook/
│   │   │   ├── o_input/
│   │   │   │   ├── fallback_route.rs
│   │   │   │   └── fallback_route_tests.rs
│   │   │   ├── owner_record/
│   │   │   │   ├── cleanup/
│   │   │   │   │   └── tests/
│   │   │   │   │       └── mod.rs
│   │   │   │   ├── fallback/
│   │   │   │   │   └── notice.rs
│   │   │   │   ├── adoption.rs
│   │   │   │   ├── adoption_tests.rs
│   │   │   │   ├── cleanup.rs
│   │   │   │   ├── custody.rs
│   │   │   │   ├── event.rs
│   │   │   │   ├── event_tests.rs
│   │   │   │   ├── fallback.rs
│   │   │   │   ├── input_start.rs
│   │   │   │   ├── output.rs
│   │   │   │   ├── output_fixture_tests.rs
│   │   │   │   ├── output_tests.rs
│   │   │   │   ├── plan.rs
│   │   │   │   ├── snapshot.rs
│   │   │   │   └── snapshot_tests.rs
│   │   │   ├── admission_policy.rs
│   │   │   ├── admission_policy_pg_tests.rs
│   │   │   ├── agent_execution_node_tests.rs
│   │   │   ├── attachment_tests.rs
│   │   │   ├── capacity_tests.rs
│   │   │   ├── edge_case_tests.rs
│   │   │   ├── execution_requirement_tests.rs
│   │   │   ├── model.rs
│   │   │   ├── o_input.rs
│   │   │   ├── o_route_tests.rs
│   │   │   ├── owner_record.rs
│   │   │   ├── placement.rs
│   │   │   └── session_owner.rs
│   │   ├── intake_worker/
│   │   │   ├── consent_scope.rs
│   │   │   ├── consent_scope_tests.rs
│   │   │   ├── dispatch_stamp_tests.rs
│   │   │   ├── drain_tests.rs
│   │   │   ├── host.rs
│   │   │   ├── host_tests.rs
│   │   │   ├── o_input.rs
│   │   │   ├── o_route_tests.rs
│   │   │   ├── owner_fence_pg_tests.rs
│   │   │   ├── replay_hold_tests.rs
│   │   │   └── test_executor.rs
│   │   ├── machine_resources/
│   │   │   ├── gpu/
│   │   │   │   ├── macos.rs
│   │   │   │   └── other.rs
│   │   │   ├── command.rs
│   │   │   ├── gpu.rs
│   │   │   ├── memory.rs
│   │   │   ├── network.rs
│   │   │   ├── sampler.rs
│   │   │   ├── store.rs
│   │   │   └── tests.rs
│   │   ├── pre_accept_sweep/
│   │   │   └── tests.rs
│   │   ├── readiness/
│   │   │   └── tests.rs
│   │   ├── stream_relay/
│   │   │   ├── tests/
│   │   │   │   └── shutdown_tests.rs
│   │   │   ├── frame.rs
│   │   │   ├── frame_admission.rs
│   │   │   ├── identity.rs
│   │   │   ├── shutdown.rs
│   │   │   ├── source_read_proof.rs
│   │   │   ├── source_read_proof_tests.rs
│   │   │   └── terminal_resolution.rs
│   │   ├── agent_execution_node.rs
│   │   ├── attachment_transfer.rs
│   │   ├── capability_routing.rs
│   │   ├── dispatch_hooks.rs
│   │   ├── execution_capacity.rs
│   │   ├── execution_requirements.rs
│   │   ├── input_fallback.rs
│   │   ├── input_fallback_config.rs
│   │   ├── input_fallback_config_tests.rs
│   │   ├── intake_preflight.rs
│   │   ├── intake_router_hook.rs
│   │   ├── intake_routing.rs
│   │   ├── intake_routing_config.rs
│   │   ├── intake_routing_telemetry.rs
│   │   ├── intake_turn.rs
│   │   ├── intake_worker.rs
│   │   ├── intake_worker_capabilities.rs
│   │   ├── machine_resources.rs
│   │   ├── mod.rs
│   │   ├── node_registry.rs
│   │   ├── pre_accept_sweep.rs
│   │   ├── readiness.rs
│   │   ├── registry_adapter_sink.rs
│   │   ├── relay_producer_registry.rs
│   │   ├── session_directory.rs
│   │   ├── session_discovery.rs
│   │   ├── session_matcher.rs
│   │   ├── session_registry.rs
│   │   ├── session_routing.rs
│   │   ├── snapshot_tests.rs
│   │   ├── stream_relay.rs
│   │   └── watcher_supervisor.rs
│   ├── codex/
│   │   ├── actual_submit_tests/
│   │   │   └── source_io_tests.rs
│   │   ├── direct_reader/
│   │   │   └── reaping_tests.rs
│   │   ├── herdr_turn/
│   │   │   ├── first_input/
│   │   │   │   ├── pg_tests/
│   │   │   │   │   └── pending_lookup_tests.rs
│   │   │   │   ├── pending_lookup_probe_tests.rs
│   │   │   │   └── pg_tests.rs
│   │   │   ├── busy.rs
│   │   │   ├── busy_tests.rs
│   │   │   ├── composer_tests.rs
│   │   │   ├── effort_resume_tests.rs
│   │   │   ├── first_input.rs
│   │   │   ├── restart_intent.rs
│   │   │   └── restart_resume_tests.rs
│   │   ├── tui_session_launch/
│   │   │   ├── first_input/
│   │   │   │   ├── native_tests.rs
│   │   │   │   └── tests.rs
│   │   │   ├── launch_policy/
│   │   │   │   ├── fresh_tests.rs
│   │   │   │   ├── resume_tests.rs
│   │   │   │   └── symlink_home_tests.rs
│   │   │   ├── first_input.rs
│   │   │   ├── launch_policy.rs
│   │   │   └── project_trust.rs
│   │   ├── absence_launch.rs
│   │   ├── actual_submit_tests.rs
│   │   ├── c1_teardown_tests.rs
│   │   ├── command_streaming.rs
│   │   ├── direct_reader.rs
│   │   ├── effort.rs
│   │   ├── followup_reader.rs
│   │   ├── herdr_guard_tests.rs
│   │   ├── herdr_turn.rs
│   │   ├── launch_script.rs
│   │   ├── process_session_launch.rs
│   │   ├── startup_update_tests.rs
│   │   └── tui_session_launch.rs
│   ├── codex_tmux_wrapper/
│   │   ├── deferred_error.rs
│   │   ├── input.rs
│   │   └── reconnect_tests.rs
│   ├── codex_tui/
│   │   ├── busy_inject/
│   │   │   ├── draft_notice_tests.rs
│   │   │   ├── expanded_contract_tests.rs
│   │   │   ├── inject_tests.rs
│   │   │   ├── rollout.rs
│   │   │   ├── scan_tests.rs
│   │   │   └── screen.rs
│   │   ├── execution_end/
│   │   │   ├── attempt.rs
│   │   │   ├── attempt_tests.rs
│   │   │   ├── capture.rs
│   │   │   ├── confirm.rs
│   │   │   ├── identity.rs
│   │   │   ├── mod.rs
│   │   │   └── producer.rs
│   │   ├── input/
│   │   │   ├── tests/
│   │   │   │   └── startup_update_tests.rs
│   │   │   ├── composer_content.rs
│   │   │   ├── composer_lock.rs
│   │   │   ├── composer_status.rs
│   │   │   ├── composer_status_tier_tests.rs
│   │   │   ├── herdr_cancel.rs
│   │   │   ├── inline_banner.rs
│   │   │   └── submission.rs
│   │   ├── rollout_index/
│   │   │   └── summary_context.rs
│   │   ├── rollout_tail/
│   │   │   ├── parser/
│   │   │   │   ├── handoff_binding_tests.rs
│   │   │   │   ├── herdr_replay.rs
│   │   │   │   ├── herdr_terminal_tests.rs
│   │   │   │   └── managed_empty.rs
│   │   │   ├── child_binding_tests.rs
│   │   │   ├── discovery.rs
│   │   │   ├── following_source.rs
│   │   │   ├── following_source_tests.rs
│   │   │   ├── handoff.rs
│   │   │   ├── legacy_selection.rs
│   │   │   ├── options.rs
│   │   │   ├── parser.rs
│   │   │   ├── provenance.rs
│   │   │   ├── provenance_tests.rs
│   │   │   └── startup_dialog_tests.rs
│   │   ├── session/
│   │   │   ├── source_observation_tests/
│   │   │   │   └── codex_launch_cause.rs
│   │   │   ├── checkpoint.rs
│   │   │   ├── source_observation.rs
│   │   │   └── source_observation_tests.rs
│   │   ├── verified_tail/
│   │   │   └── diagnostic_tests.rs
│   │   ├── warm_followup/
│   │   │   ├── submit.rs
│   │   │   └── verified_warm_tests.rs
│   │   ├── busy_inject.rs
│   │   ├── canary.rs
│   │   ├── host_input.rs
│   │   ├── input.rs
│   │   ├── mod.rs
│   │   ├── readiness.rs
│   │   ├── readiness_tests.rs
│   │   ├── rollout_index.rs
│   │   ├── rollout_tail.rs
│   │   ├── session.rs
│   │   ├── startup_dialog.rs
│   │   ├── tail_launch.rs
│   │   ├── verified_hold.rs
│   │   ├── verified_tail.rs
│   │   └── warm_followup.rs
│   ├── dcserver_singleton/
│   │   ├── issuer_key.rs
│   │   └── tests.rs
│   ├── decision_gate/
│   │   ├── runtime/
│   │   │   ├── gemini.rs
│   │   │   ├── key.rs
│   │   │   ├── key_initial_env.rs
│   │   │   ├── key_tests.rs
│   │   │   ├── parser.rs
│   │   │   ├── request.rs
│   │   │   └── tests.rs
│   │   ├── mod.rs
│   │   ├── parser_tests.rs
│   │   ├── policy.rs
│   │   ├── runtime.rs
│   │   ├── tests.rs
│   │   └── types.rs
│   ├── discord/
│   │   ├── abandon_request_store/
│   │   │   └── probe_contract_tests.rs
│   │   ├── adk_session/
│   │   │   └── host_label_tests.rs
│   │   ├── agent_handoff/
│   │   │   ├── accepted_tests.rs
│   │   │   └── js_handoff.rs
│   │   ├── busy_followup_retry_store/
│   │   │   ├── bound_notice_scan.rs
│   │   │   ├── draft_release_watch.rs
│   │   │   ├── hold_release_tests.rs
│   │   │   ├── inflight_row.rs
│   │   │   ├── policy.rs
│   │   │   ├── policy_tests.rs
│   │   │   └── sweep_test_support.rs
│   │   ├── catch_up/
│   │   │   ├── frontier_sweep_tests/
│   │   │   │   ├── dispatch_retirement_tests.rs
│   │   │   │   └── scanner_progress_tests.rs
│   │   │   ├── absorbed_active_tests.rs
│   │   │   ├── api.rs
│   │   │   ├── checkpoint_retention.rs
│   │   │   ├── claim_cas_tests.rs
│   │   │   ├── classification.rs
│   │   │   ├── classification_order_tests.rs
│   │   │   ├── clock.rs
│   │   │   ├── consumed_commands.rs
│   │   │   ├── consumed_commands_tests.rs
│   │   │   ├── deps.rs
│   │   │   ├── duplicate_race_tests.rs
│   │   │   ├── frontier_evidence.rs
│   │   │   ├── frontier_sweep_tests.rs
│   │   │   ├── handled_command.rs
│   │   │   ├── handled_command_tests.rs
│   │   │   ├── held_range.rs
│   │   │   ├── i7441_tests.rs
│   │   │   ├── injected_catch_up_tests.rs
│   │   │   ├── merged_alias_tests.rs
│   │   │   ├── owner_pending_recovery_tests.rs
│   │   │   ├── phase1_sweep.rs
│   │   │   ├── phase2.rs
│   │   │   ├── phase2_age_tests.rs
│   │   │   ├── phase2_bot_boundary_tests.rs
│   │   │   ├── phase2_sweep.rs
│   │   │   ├── queue_notice_reuse_tests.rs
│   │   │   ├── retry_state.rs
│   │   │   ├── scan_progress.rs
│   │   │   ├── settled_frontier.rs
│   │   │   ├── settled_ledger_consult.rs
│   │   │   ├── slash_message_tests.rs
│   │   │   ├── tenure_gate.rs
│   │   │   └── too_old_drop_pg_tests.rs
│   │   ├── codex_absence/
│   │   │   ├── observation_tests.rs
│   │   │   ├── replacement.rs
│   │   │   ├── replacement_tests.rs
│   │   │   ├── row.rs
│   │   │   └── test_setup.rs
│   │   ├── commands/
│   │   │   ├── cancel_backstop_tests/
│   │   │   │   └── slash_clear.rs
│   │   │   ├── config/
│   │   │   │   ├── provider_settings/
│   │   │   │   │   └── revision_tests.rs
│   │   │   │   ├── allowall_tests.rs
│   │   │   │   ├── effort.rs
│   │   │   │   ├── effort_settings_tests.rs
│   │   │   │   ├── provider_settings.rs
│   │   │   │   ├── provider_settings_snapshot_tests.rs
│   │   │   │   └── provider_settings_thread_owner_tests.rs
│   │   │   ├── control/
│   │   │   │   ├── clear_teardown/
│   │   │   │   │   ├── codex_end_tests/
│   │   │   │   │   │   ├── capture_fold_tests.rs
│   │   │   │   │   │   ├── reader_retirement_tests.rs
│   │   │   │   │   │   └── successor_tests.rs
│   │   │   │   │   ├── execution_cleanup/
│   │   │   │   │   │   └── tests/
│   │   │   │   │   │       ├── herdr_postlude.rs
│   │   │   │   │   │       └── mod.rs
│   │   │   │   │   ├── clear_end_record.rs
│   │   │   │   │   ├── clear_end_record_tests.rs
│   │   │   │   │   ├── codex_end_record.rs
│   │   │   │   │   ├── codex_end_tests.rs
│   │   │   │   │   ├── execution_cleanup.rs
│   │   │   │   │   └── resume_fence.rs
│   │   │   │   ├── codex_clear_relaunch_tests/
│   │   │   │   │   ├── absent_launch_tests/
│   │   │   │   │   │   ├── auxiliary_tests/
│   │   │   │   │   │   │   ├── joint_metadata_tests.rs
│   │   │   │   │   │   │   ├── joint_owner_tests.rs
│   │   │   │   │   │   │   └── policy_tests.rs
│   │   │   │   │   │   ├── auxiliary_tests.rs
│   │   │   │   │   │   ├── custody_tests.rs
│   │   │   │   │   │   ├── late_tests.rs
│   │   │   │   │   │   ├── negative_tests.rs
│   │   │   │   │   │   └── source_boundary_tests.rs
│   │   │   │   │   └── absent_launch_tests.rs
│   │   │   │   ├── cancel_queued.rs
│   │   │   │   ├── clear_count_tests.rs
│   │   │   │   ├── clear_end_tests.rs
│   │   │   │   ├── clear_entry_tests.rs
│   │   │   │   ├── clear_persist_failure_tests.rs
│   │   │   │   ├── clear_report.rs
│   │   │   │   ├── clear_teardown.rs
│   │   │   │   ├── clear_wait_tests.rs
│   │   │   │   ├── codex_clear_relaunch_tests.rs
│   │   │   │   ├── codex_clear_retirement_tests.rs
│   │   │   │   ├── codex_verified_clear_tests.rs
│   │   │   │   ├── consent_clear_tests.rs
│   │   │   │   ├── herdr_recovery.rs
│   │   │   │   ├── herdr_recovery_tests.rs
│   │   │   │   ├── herdr_report_tests.rs
│   │   │   │   ├── managed_reset.rs
│   │   │   │   ├── model_catalog_observation_tests.rs
│   │   │   │   ├── native.rs
│   │   │   │   ├── provider_reset.rs
│   │   │   │   ├── relaunch.rs
│   │   │   │   ├── relaunch_confirm.rs
│   │   │   │   ├── relaunch_effort_recovery_tests.rs
│   │   │   │   ├── relaunch_effort_restart_tests.rs
│   │   │   │   ├── relaunch_effort_tests.rs
│   │   │   │   ├── relaunch_model_tests.rs
│   │   │   │   └── relaunch_tests.rs
│   │   │   ├── diagnostics/
│   │   │   │   ├── mod.rs
│   │   │   │   ├── recovery_command_tests.rs
│   │   │   │   ├── reports.rs
│   │   │   │   └── session_details.rs
│   │   │   ├── effort_restart/
│   │   │   │   ├── herdr.rs
│   │   │   │   ├── mod.rs
│   │   │   │   ├── notice.rs
│   │   │   │   ├── recovery.rs
│   │   │   │   ├── tmux.rs
│   │   │   │   └── witness.rs
│   │   │   ├── inspect/
│   │   │   │   ├── formatting.rs
│   │   │   │   ├── mod.rs
│   │   │   │   ├── model.rs
│   │   │   │   ├── query.rs
│   │   │   │   ├── render_context.rs
│   │   │   │   ├── render_last.rs
│   │   │   │   ├── render_prompt.rs
│   │   │   │   ├── render_recovery.rs
│   │   │   │   ├── render_session.rs
│   │   │   │   └── tests.rs
│   │   │   ├── node/
│   │   │   │   └── home_pg_tests.rs
│   │   │   ├── restart/
│   │   │   │   ├── herdr.rs
│   │   │   │   ├── host_hold_tests.rs
│   │   │   │   ├── seed_successor_tests.rs
│   │   │   │   └── seed_tests.rs
│   │   │   ├── session/
│   │   │   │   ├── autocomplete.rs
│   │   │   │   └── resume_key_tests.rs
│   │   │   ├── skill/
│   │   │   │   └── stop_response_tests.rs
│   │   │   ├── system_prompt/
│   │   │   │   ├── reconstruct.rs
│   │   │   │   └── tests.rs
│   │   │   ├── text_commands/
│   │   │   │   ├── clear_http_overlap_tests.rs
│   │   │   │   ├── clear_refusal_reply_tests.rs
│   │   │   │   └── native_stop.rs
│   │   │   ├── tui_passthrough/
│   │   │   │   ├── herdr_settings.rs
│   │   │   │   └── herdr_settings_tests.rs
│   │   │   ├── autocomplete.rs
│   │   │   ├── cancel_backstop_tests.rs
│   │   │   ├── command_policy.rs
│   │   │   ├── config.rs
│   │   │   ├── control.rs
│   │   │   ├── effort_capability.rs
│   │   │   ├── fast_mode.rs
│   │   │   ├── goals.rs
│   │   │   ├── help.rs
│   │   │   ├── help_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── model_picker.rs
│   │   │   ├── model_ui.rs
│   │   │   ├── node.rs
│   │   │   ├── node_snapshot_tests.rs
│   │   │   ├── receipt.rs
│   │   │   ├── restart.rs
│   │   │   ├── session.rs
│   │   │   ├── sidecar.rs
│   │   │   ├── skill.rs
│   │   │   ├── stop.rs
│   │   │   ├── system_prompt.rs
│   │   │   ├── text_commands.rs
│   │   │   ├── tmux_recreate.rs
│   │   │   ├── tool_call.rs
│   │   │   ├── tool_call_tests.rs
│   │   │   ├── tui_passthrough.rs
│   │   │   └── usage_footer.rs
│   │   ├── decisions/
│   │   │   ├── ask_tests.rs
│   │   │   ├── ingress.rs
│   │   │   ├── ingress_tests.rs
│   │   │   ├── mod.rs
│   │   │   └── requester.rs
│   │   ├── delivery_lease_cell/
│   │   │   ├── exact_lease/
│   │   │   │   └── tests.rs
│   │   │   ├── exact_lease_tests.rs
│   │   │   └── source_epoch_observer.rs
│   │   ├── destructive_cancel_gate/
│   │   │   ├── tests/
│   │   │   │   └── destructive_cancel_heartbeat_tests.rs
│   │   │   └── idle_tmux_readiness.rs
│   │   ├── execution_identity/
│   │   │   ├── herdr_agent_hint.rs
│   │   │   ├── herdr_agent_hint_tests.rs
│   │   │   ├── herdr_observation.rs
│   │   │   ├── herdr_observation_tests.rs
│   │   │   ├── herdr_report_order.rs
│   │   │   └── herdr_report_order_tests.rs
│   │   ├── fixtures/
│   │   │   └── herdr_termination_rig_socket.rs
│   │   ├── footer_view_reconciler/
│   │   │   ├── mod.rs
│   │   │   └── registry.rs
│   │   ├── formatting/
│   │   │   ├── delivery.rs
│   │   │   ├── footer_retirement_tests.rs
│   │   │   ├── long_send_rollback.rs
│   │   │   ├── replace_long_message.rs
│   │   │   ├── replace_long_message_tests.rs
│   │   │   ├── rollback_journal.rs
│   │   │   ├── status_panel_v2_formatter_tests.rs
│   │   │   ├── streaming_status.rs
│   │   │   └── tool_markdown.rs
│   │   ├── gateway/
│   │   │   ├── headless.rs
│   │   │   ├── headless_exact.rs
│   │   │   ├── intake_placeholder_retirement_tests.rs
│   │   │   └── outbound_messages.rs
│   │   ├── health/
│   │   │   ├── o_transition/
│   │   │   │   ├── automatic/
│   │   │   │   │   └── termination.rs
│   │   │   │   ├── automatic.rs
│   │   │   │   ├── automatic_idle.rs
│   │   │   │   ├── automatic_idle_tests.rs
│   │   │   │   ├── codex_census.rs
│   │   │   │   ├── codex_context.rs
│   │   │   │   ├── codex_context_tests.rs
│   │   │   │   └── codex_retention_e2e_tests.rs
│   │   │   ├── reachability/
│   │   │   │   ├── divergence/
│   │   │   │   │   └── tests/
│   │   │   │   │       └── log_flood_tests.rs
│   │   │   │   ├── composite.rs
│   │   │   │   ├── composite_tests.rs
│   │   │   │   ├── coverage.rs
│   │   │   │   ├── coverage_tests.rs
│   │   │   │   ├── discovery.rs
│   │   │   │   ├── divergence.rs
│   │   │   │   ├── external_verdict.rs
│   │   │   │   ├── ledger.rs
│   │   │   │   ├── ledger_tests.rs
│   │   │   │   ├── ledger_ttl.rs
│   │   │   │   ├── obligation.rs
│   │   │   │   ├── obligation_tests.rs
│   │   │   │   ├── observation.rs
│   │   │   │   ├── tail.rs
│   │   │   │   └── verdict.rs
│   │   │   ├── recovery/
│   │   │   │   ├── cases/
│   │   │   │   │   └── carried_ledger_tests.rs
│   │   │   │   ├── live_agent_recovery/
│   │   │   │   │   └── judged_finish_fence_tests.rs
│   │   │   │   ├── runtime_stop/
│   │   │   │   │   ├── agy_acp_stop_tests.rs
│   │   │   │   │   └── wake_tests.rs
│   │   │   │   ├── self_watchdog/
│   │   │   │   │   ├── policy/
│   │   │   │   │   │   └── tests/
│   │   │   │   │   │       └── mod.rs
│   │   │   │   │   ├── tests/
│   │   │   │   │   │   ├── health_response.rs
│   │   │   │   │   │   └── mod.rs
│   │   │   │   │   ├── driver.rs
│   │   │   │   │   └── policy.rs
│   │   │   │   ├── stop_judgement/
│   │   │   │   │   ├── judged_finish_tests.rs
│   │   │   │   │   └── turn_stop_port.rs
│   │   │   │   ├── watchdog_pass/
│   │   │   │   │   ├── o_stall_tests.rs
│   │   │   │   │   ├── terminal_receipt_tests.rs
│   │   │   │   │   └── tick_tests.rs
│   │   │   │   ├── carried_turn_close.rs
│   │   │   │   ├── carried_turn_close_tests.rs
│   │   │   │   ├── channel_runtime.rs
│   │   │   │   ├── inflight_repair.rs
│   │   │   │   ├── inflight_repair_tests.rs
│   │   │   │   ├── leak_recovery_ledger.rs
│   │   │   │   ├── legacy_send_tests.rs
│   │   │   │   ├── live_agent_recovery.rs
│   │   │   │   ├── retirement_await_tests.rs
│   │   │   │   ├── runtime_lookup.rs
│   │   │   │   ├── runtime_lookup_tests.rs
│   │   │   │   ├── runtime_stop.rs
│   │   │   │   ├── self_watchdog.rs
│   │   │   │   ├── stall_alert.rs
│   │   │   │   ├── stall_watchdog_task.rs
│   │   │   │   ├── stop_judgement.rs
│   │   │   │   ├── stop_result.rs
│   │   │   │   ├── tick_mailboxes.rs
│   │   │   │   ├── watchdog_decisions.rs
│   │   │   │   ├── watchdog_pass.rs
│   │   │   │   └── zombie_reclaim.rs
│   │   │   ├── relay_auto_heal/
│   │   │   │   ├── orphan_token_tests.rs
│   │   │   │   ├── producer_resume_pass.rs
│   │   │   │   ├── refusal_dispatch_tests.rs
│   │   │   │   └── retired_redrive_tests.rs
│   │   │   ├── snapshot/
│   │   │   │   ├── health_observation.rs
│   │   │   │   ├── health_observation_pg_tests.rs
│   │   │   │   ├── health_observation_tests.rs
│   │   │   │   └── relay_probe.rs
│   │   │   ├── stall_liveness/
│   │   │   │   └── redrive_grace.rs
│   │   │   ├── transcript_binding_stall/
│   │   │   │   ├── o_relay_stall_tests.rs
│   │   │   │   ├── o_verdict_tests.rs
│   │   │   │   ├── o_witness.rs
│   │   │   │   └── transition_log.rs
│   │   │   ├── turn_deliver/
│   │   │   │   ├── inject/
│   │   │   │   │   ├── first_input/
│   │   │   │   │   │   └── pg_tests.rs
│   │   │   │   │   ├── queued_provider/
│   │   │   │   │   │   └── history_pg_tests.rs
│   │   │   │   │   ├── catch_up_race.rs
│   │   │   │   │   ├── catch_up_race_tests.rs
│   │   │   │   │   ├── first_input.rs
│   │   │   │   │   ├── herdr.rs
│   │   │   │   │   ├── herdr_tests.rs
│   │   │   │   │   ├── names.rs
│   │   │   │   │   ├── queued_owner.rs
│   │   │   │   │   ├── queued_provider.rs
│   │   │   │   │   ├── queued_reconcile.rs
│   │   │   │   │   ├── queued_reconcile_tests.rs
│   │   │   │   │   ├── queued_support.rs
│   │   │   │   │   ├── test_hook.rs
│   │   │   │   │   └── turn_mode_reading_tests.rs
│   │   │   │   ├── decision_target.rs
│   │   │   │   ├── decision_target_tests.rs
│   │   │   │   ├── inject.rs
│   │   │   │   ├── inject_codex_tests.rs
│   │   │   │   ├── inject_codex_v2_tests.rs
│   │   │   │   ├── inject_tests.rs
│   │   │   │   ├── preflight.rs
│   │   │   │   ├── prepared.rs
│   │   │   │   └── start_outcome_tests.rs
│   │   │   ├── unbound_owners/
│   │   │   │   └── tests.rs
│   │   │   ├── watcher_respawn/
│   │   │   │   ├── absence_state.rs
│   │   │   │   ├── claude_original_tests.rs
│   │   │   │   ├── idle_relay_absence.rs
│   │   │   │   ├── live_bridge_guard.rs
│   │   │   │   └── live_bridge_guard_tests.rs
│   │   │   ├── boot_hold.rs
│   │   │   ├── channel_home_seed.rs
│   │   │   ├── consumer_ports.rs
│   │   │   ├── headless_turn.rs
│   │   │   ├── liveness_authority.rs
│   │   │   ├── mailbox.rs
│   │   │   ├── managed_reset_port.rs
│   │   │   ├── o_transition.rs
│   │   │   ├── presence_unknown.rs
│   │   │   ├── presence_unknown_tests.rs
│   │   │   ├── probe_runtime.rs
│   │   │   ├── provider_probe.rs
│   │   │   ├── reachability.rs
│   │   │   ├── rebind_request.rs
│   │   │   ├── recovery.rs
│   │   │   ├── redaction.rs
│   │   │   ├── registry_tests.rs
│   │   │   ├── relay_auto_heal.rs
│   │   │   ├── relay_dead_reattach.rs
│   │   │   ├── relay_progress.rs
│   │   │   ├── role_expected.rs
│   │   │   ├── routine_ports.rs
│   │   │   ├── routine_process.rs
│   │   │   ├── routine_reset.rs
│   │   │   ├── runtime_registry.rs
│   │   │   ├── runtime_resolve.rs
│   │   │   ├── session_enrichment.rs
│   │   │   ├── snapshot.rs
│   │   │   ├── stall_liveness.rs
│   │   │   ├── stall_verdict.rs
│   │   │   ├── tail_evidence.rs
│   │   │   ├── test_support.rs
│   │   │   ├── thread_turn.rs
│   │   │   ├── tmux_preflight.rs
│   │   │   ├── transcript_binding_stall.rs
│   │   │   ├── turn_deliver.rs
│   │   │   ├── unbound_owners.rs
│   │   │   ├── unpaired_active_token.rs
│   │   │   └── watcher_respawn.rs
│   │   ├── herdr_terminate/
│   │   │   ├── http_force_tests/
│   │   │   │   ├── restart_channel_tests.rs
│   │   │   │   └── restart_refusal_tests.rs
│   │   │   ├── root_replaced/
│   │   │   │   └── preclaim.rs
│   │   │   ├── http_force.rs
│   │   │   ├── http_force_e08_tests.rs
│   │   │   ├── http_force_forward_tests.rs
│   │   │   ├── http_force_hydrate_tests.rs
│   │   │   ├── http_force_identity_tests.rs
│   │   │   ├── http_force_purge_tests.rs
│   │   │   ├── http_force_retired_wake_tests.rs
│   │   │   ├── http_force_terminal_tests.rs
│   │   │   ├── http_force_tests.rs
│   │   │   ├── http_force_v2_tests.rs
│   │   │   ├── http_force_writer_tests.rs
│   │   │   ├── missing_marker_tests.rs
│   │   │   ├── missing_marker_turn_tests.rs
│   │   │   ├── never_started.rs
│   │   │   ├── never_started_tests.rs
│   │   │   ├── restart_recovery.rs
│   │   │   ├── restart_recovery_tests.rs
│   │   │   ├── retired_wake.rs
│   │   │   ├── root_replaced.rs
│   │   │   ├── root_replaced_hook_test_support.rs
│   │   │   ├── route_fixture_test_support.rs
│   │   │   └── terminate_hook_test_support.rs
│   │   ├── host_key_derivation/
│   │   │   ├── ke_session_tests.rs
│   │   │   └── ke_tests.rs
│   │   ├── host_liveness/
│   │   │   ├── krx_discord_dl_tests.rs
│   │   │   └── krx_discord_dl_unix_tests.rs
│   │   ├── host_teardown_gate/
│   │   │   └── test_support.rs
│   │   ├── idle_relay_drift/
│   │   │   └── host_guard_tests.rs
│   │   ├── inflight/
│   │   │   ├── clear_store/
│   │   │   │   ├── abandon.rs
│   │   │   │   ├── herdr_row_end.rs
│   │   │   │   ├── identity.rs
│   │   │   │   ├── mod.rs
│   │   │   │   ├── operator_disposition.rs
│   │   │   │   ├── reconcile_gate.rs
│   │   │   │   └── snapshot.rs
│   │   │   ├── host_recovery_guard/
│   │   │   │   └── log_state.rs
│   │   │   ├── managed_submission/
│   │   │   │   ├── evidence.rs
│   │   │   │   ├── outcome.rs
│   │   │   │   └── outcome_tests.rs
│   │   │   ├── model/
│   │   │   │   ├── circuit_evidence.rs
│   │   │   │   ├── identity.rs
│   │   │   │   ├── legacy_replay_coordinate.rs
│   │   │   │   ├── presence_identity.rs
│   │   │   │   ├── serde_adapters.rs
│   │   │   │   └── turn_kinds.rs
│   │   │   ├── native_stop_pin/
│   │   │   │   ├── busy_input_tests.rs
│   │   │   │   ├── historical_tests.rs
│   │   │   │   ├── retry_tests.rs
│   │   │   │   ├── serde_tests.rs
│   │   │   │   └── tests.rs
│   │   │   ├── o_seed_observation/
│   │   │   │   └── terminal_barrier_test.rs
│   │   │   ├── rebind_reap/
│   │   │   │   ├── host_guard_tests.rs
│   │   │   │   └── tests.rs
│   │   │   ├── removal/
│   │   │   │   ├── custody_notice/
│   │   │   │   │   ├── delivery.rs
│   │   │   │   │   └── retention.rs
│   │   │   │   ├── boot_custody.rs
│   │   │   │   ├── boot_custody_tests.rs
│   │   │   │   ├── boot_reaper.rs
│   │   │   │   ├── custody_notice.rs
│   │   │   │   ├── custody_notice_drain_tests.rs
│   │   │   │   ├── custody_notice_test_support.rs
│   │   │   │   ├── custody_notice_tests.rs
│   │   │   │   ├── input_fence_reaper_tests.rs
│   │   │   │   ├── native_custody_wait_tests.rs
│   │   │   │   ├── native_input_custody.rs
│   │   │   │   ├── native_input_tests.rs
│   │   │   │   ├── restart_marker_lifetime_tests.rs
│   │   │   │   ├── restore_failure.rs
│   │   │   │   ├── scoped_restore.rs
│   │   │   │   └── stale_read_test_support.rs
│   │   │   ├── save_store/
│   │   │   │   ├── delivery_rewind/
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── identity_gate/
│   │   │   │   │   ├── runtime_stamp/
│   │   │   │   │   │   ├── claude_terminal_tests/
│   │   │   │   │   │   │   └── o_stream_regression_tests.rs
│   │   │   │   │   │   ├── before_start_stop_admission.rs
│   │   │   │   │   │   ├── before_start_stop_admission_tests.rs
│   │   │   │   │   │   ├── captured_terminal_admission.rs
│   │   │   │   │   │   ├── claude_terminal_fixture_test_support.rs
│   │   │   │   │   │   ├── claude_terminal_tests.rs
│   │   │   │   │   │   ├── herdr_terminal_admission.rs
│   │   │   │   │   │   ├── herdr_terminal_admission_tests.rs
│   │   │   │   │   │   ├── herdr_terminal_restart_tests.rs
│   │   │   │   │   │   └── stamp_guard.rs
│   │   │   │   │   ├── bridge_entry.rs
│   │   │   │   │   ├── captured_nonce.rs
│   │   │   │   │   ├── completion_preserve.rs
│   │   │   │   │   ├── guarded_read.rs
│   │   │   │   │   ├── heartbeat.rs
│   │   │   │   │   ├── host_locator.rs
│   │   │   │   │   ├── nonce_collision_tests.rs
│   │   │   │   │   ├── runtime_stamp.rs
│   │   │   │   │   ├── stamp_merge.rs
│   │   │   │   │   └── stream_loop_patch.rs
│   │   │   │   ├── bridge_entry_guard_tests.rs
│   │   │   │   ├── coordinate_merge_tests.rs
│   │   │   │   ├── coordinate_replay.rs
│   │   │   │   ├── coordinate_replay_tests.rs
│   │   │   │   ├── create_monotonic_fixture_test_support.rs
│   │   │   │   ├── create_monotonic_observer.rs
│   │   │   │   ├── delivery_rewind.rs
│   │   │   │   ├── durable_writers_tests.rs
│   │   │   │   ├── identity_gate.rs
│   │   │   │   ├── outcome_decomposition_tests.rs
│   │   │   │   ├── post_loop_identity_guard_tests.rs
│   │   │   │   └── rebind_adoption.rs
│   │   │   ├── stall_recovery_tests/
│   │   │   │   ├── flake_isolation_4361.rs
│   │   │   │   └── flake_isolation_4422.rs
│   │   │   ├── store/
│   │   │   │   └── response_offset_observation.rs
│   │   │   ├── anchor_repost.rs
│   │   │   ├── budget.rs
│   │   │   ├── circuit_evidence_tests.rs
│   │   │   ├── circuit_removal.rs
│   │   │   ├── destructive_commit.rs
│   │   │   ├── episode_guard.rs
│   │   │   ├── finalizer_identity.rs
│   │   │   ├── herdr_turn_evidence.rs
│   │   │   ├── herdr_turn_evidence_test_support.rs
│   │   │   ├── herdr_turn_evidence_tests.rs
│   │   │   ├── host_locator.rs
│   │   │   ├── host_recovery_guard.rs
│   │   │   ├── host_recovery_guard_keyed_tests.rs
│   │   │   ├── host_recovery_guard_log_tests.rs
│   │   │   ├── invariant_test_capture.rs
│   │   │   ├── managed_submission.rs
│   │   │   ├── managed_submission_tests.rs
│   │   │   ├── model.rs
│   │   │   ├── native_stop_busy_tests.rs
│   │   │   ├── native_stop_pin.rs
│   │   │   ├── o_seed_observation.rs
│   │   │   ├── o_seed_observation_tests.rs
│   │   │   ├── orphan_relay_reclaim.rs
│   │   │   ├── ownership_ops.rs
│   │   │   ├── process_driver_start.rs
│   │   │   ├── read_only_owner_snapshot.rs
│   │   │   ├── rebind_reap.rs
│   │   │   ├── receipt_boundary_tests.rs
│   │   │   ├── relay_circuit_evidence.rs
│   │   │   ├── removal.rs
│   │   │   ├── replay_projection_tests.rs
│   │   │   ├── restart_mark.rs
│   │   │   ├── restart_mark_tests.rs
│   │   │   ├── row_removed.rs
│   │   │   ├── row_removed_tests.rs
│   │   │   ├── runtime_view.rs
│   │   │   ├── save_store.rs
│   │   │   ├── store.rs
│   │   │   ├── synthetic_carry_forward_fixture_test_support.rs
│   │   │   ├── synthetic_claim.rs
│   │   │   ├── terminal_delivery_evidence_loss.rs
│   │   │   ├── terminal_receipt_stamp.rs
│   │   │   ├── terminal_receipt_stamp_tests.rs
│   │   │   └── watcher_state.rs
│   │   ├── inject_disposition/
│   │   │   └── dispatched.rs
│   │   ├── krx_claude_tests/
│   │   │   ├── claude_readiness_tests.rs
│   │   │   ├── herdr_first_input_tests.rs
│   │   │   ├── herdr_handoff_tests.rs
│   │   │   └── pinned_tmux_tests.rs
│   │   ├── krx_config_tests/
│   │   │   ├── codex_submission_tests.rs
│   │   │   ├── codex_warm_followup_tests.rs
│   │   │   ├── compact_trigger_tests.rs
│   │   │   ├── observability_cancel_tests.rs
│   │   │   └── provider_cli_session_guard_tests.rs
│   │   ├── live_bridge/
│   │   │   ├── guard_tests.rs
│   │   │   └── log_flood_tests.rs
│   │   ├── mailbox_finish/
│   │   │   └── closed_actor_tests.rs
│   │   ├── mod_tests/
│   │   │   ├── followup_retry_requeue_tests.rs
│   │   │   ├── global_active_counter_tests.rs
│   │   │   ├── idle_cleanup_selector_tests.rs
│   │   │   ├── idle_queue_background_supersede_tests.rs
│   │   │   ├── last_message_checkpoint_tests.rs
│   │   │   ├── queue_exit_feedback_reconciler_tests.rs
│   │   │   └── queued_placeholder_cluster_characterization_tests.rs
│   │   ├── model_catalog/
│   │   │   ├── bounded_cache_file.rs
│   │   │   ├── claude.rs
│   │   │   └── effort.rs
│   │   ├── org_schema/
│   │   │   └── auth_selection_tests.rs
│   │   ├── org_writer/
│   │   │   ├── krx_discord_root_tests.rs
│   │   │   └── krx_discord_root_unix_tests.rs
│   │   ├── outbound/
│   │   │   ├── completed_turn_ledger/
│   │   │   │   ├── o_pending.rs
│   │   │   │   └── o_pending_tests.rs
│   │   │   ├── confirmation/
│   │   │   │   └── terminal_notice_tests.rs
│   │   │   ├── delivery_record/
│   │   │   │   ├── content.rs
│   │   │   │   ├── frontier.rs
│   │   │   │   ├── owner_context.rs
│   │   │   │   ├── parked_owner.rs
│   │   │   │   ├── rollout.rs
│   │   │   │   └── store.rs
│   │   │   ├── manual_delivery/
│   │   │   │   ├── compatibility_tests.rs
│   │   │   │   ├── discord_units_tests.rs
│   │   │   │   ├── headless_nonce.rs
│   │   │   │   ├── image_delivery.rs
│   │   │   │   ├── image_delivery_tests.rs
│   │   │   │   ├── production_nonce_tests.rs
│   │   │   │   ├── resolved.rs
│   │   │   │   └── routine_incident_nonce.rs
│   │   │   ├── o_writer_io/
│   │   │   │   ├── agy.rs
│   │   │   │   └── attachment.rs
│   │   │   ├── o_writer_legacy/
│   │   │   │   └── child_debt_tests.rs
│   │   │   ├── o_writer_repost_io_tests/
│   │   │   │   └── owner_tests.rs
│   │   │   ├── raw_output/
│   │   │   │   └── test_support.rs
│   │   │   ├── serenity_reference/
│   │   │   │   └── recovery_notice.rs
│   │   │   ├── test_support/
│   │   │   │   └── o_writer_repost_io.rs
│   │   │   ├── turn_output_controller/
│   │   │   │   ├── fresh_send.rs
│   │   │   │   ├── fresh_send_tests.rs
│   │   │   │   ├── raw_request_tests.rs
│   │   │   │   └── transport.rs
│   │   │   ├── body_census.rs
│   │   │   ├── bot_http.rs
│   │   │   ├── completed_turn_ledger.rs
│   │   │   ├── confirmation.rs
│   │   │   ├── decision.rs
│   │   │   ├── delivery.rs
│   │   │   ├── delivery_frontier_probe.rs
│   │   │   ├── delivery_record.rs
│   │   │   ├── image_format.rs
│   │   │   ├── image_format_tests.rs
│   │   │   ├── local_retry_io_tests.rs
│   │   │   ├── manual_delivery.rs
│   │   │   ├── message.rs
│   │   │   ├── mod.rs
│   │   │   ├── notification_policy.rs
│   │   │   ├── notification_policy_tests.rs
│   │   │   ├── o_delivery_evidence.rs
│   │   │   ├── o_delivery_evidence_tests.rs
│   │   │   ├── o_delivery_manifest.rs
│   │   │   ├── o_writer_io.rs
│   │   │   ├── o_writer_late_tmux_tests.rs
│   │   │   ├── o_writer_legacy.rs
│   │   │   ├── o_writer_repost_io.rs
│   │   │   ├── o_writer_repost_io_tests.rs
│   │   │   ├── outbound_delivery_port_tests.rs
│   │   │   ├── policy.rs
│   │   │   ├── raw_output.rs
│   │   │   ├── reaction_control.rs
│   │   │   ├── receipt_index.rs
│   │   │   ├── restart_report_types.rs
│   │   │   ├── result.rs
│   │   │   ├── send_api.rs
│   │   │   ├── send_gate.rs
│   │   │   ├── send_target.rs
│   │   │   ├── send_to_agent.rs
│   │   │   ├── serenity_reference.rs
│   │   │   ├── transport.rs
│   │   │   ├── transport_observation_tests.rs
│   │   │   └── turn_output_controller.rs
│   │   ├── placeholder_controller/
│   │   │   ├── queued_card_gate/
│   │   │   │   ├── tests.rs
│   │   │   │   └── unanswered_tests.rs
│   │   │   └── queued_card_gate.rs
│   │   ├── placeholder_live_events/
│   │   │   ├── status_panel/
│   │   │   │   ├── completed_kind.rs
│   │   │   │   └── derived_status.rs
│   │   │   ├── background_task_events.rs
│   │   │   ├── channel_visibility.rs
│   │   │   ├── clock_hook_test_support.rs
│   │   │   ├── common.rs
│   │   │   ├── completion_footer.rs
│   │   │   ├── context_panel.rs
│   │   │   ├── footer_activity.rs
│   │   │   ├── footer_activity_tests.rs
│   │   │   ├── freshness.rs
│   │   │   ├── mod.rs
│   │   │   ├── panel_cache_invalidation.rs
│   │   │   ├── probe_fixtures_tests.rs
│   │   │   ├── recent_events.rs
│   │   │   ├── session_banner_claim.rs
│   │   │   ├── session_panel.rs
│   │   │   ├── slot_rehydration.rs
│   │   │   ├── status_events.rs
│   │   │   ├── status_panel.rs
│   │   │   ├── subagent_panel.rs
│   │   │   ├── subagent_rollout.rs
│   │   │   ├── subagent_summary.rs
│   │   │   ├── task_panel.rs
│   │   │   ├── tests.rs
│   │   │   ├── tool_activity.rs
│   │   │   ├── tool_activity_accuracy_tests.rs
│   │   │   ├── tool_activity_tests.rs
│   │   │   ├── tool_summary.rs
│   │   │   ├── tool_summary_accuracy_tests.rs
│   │   │   ├── tool_summary_label_tests.rs
│   │   │   ├── tool_summary_tests.rs
│   │   │   ├── turn_anchor.rs
│   │   │   └── workflow_panel.rs
│   │   ├── placeholder_sweeper/
│   │   │   ├── abandon_guard.rs
│   │   │   ├── abandon_guard_mailbox_tests.rs
│   │   │   ├── panel_shape.rs
│   │   │   ├── rebind_resume_tests.rs
│   │   │   ├── retirement_tests.rs
│   │   │   └── tick.rs
│   │   ├── prompt_builder/
│   │   │   ├── audit/
│   │   │   │   └── mod.rs
│   │   │   ├── system_prompt_audit/
│   │   │   │   └── tests.rs
│   │   │   ├── channel_recent_context.rs
│   │   │   ├── dispatch_contract.rs
│   │   │   ├── dispatch_contract_tests.rs
│   │   │   ├── layer_rendering.rs
│   │   │   ├── manifest.rs
│   │   │   ├── memory_guidance.rs
│   │   │   ├── memory_scope_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── section_dedupe.rs
│   │   │   ├── session_anchors.rs
│   │   │   └── system_prompt_audit.rs
│   │   ├── queue_dispatch/
│   │   │   ├── busy_followup_retry.rs
│   │   │   ├── canary_workspace.rs
│   │   │   ├── canary_workspace_tests.rs
│   │   │   ├── cancel_backstop_race_support_tests.rs
│   │   │   ├── input_effect_tests.rs
│   │   │   ├── kickoff.rs
│   │   │   └── owner_race_hook_test_support.rs
│   │   ├── queue_io/
│   │   │   ├── decision_drain/
│   │   │   │   ├── queued.rs
│   │   │   │   └── queued_tests.rs
│   │   │   ├── input_owner/
│   │   │   │   ├── claude_handoff/
│   │   │   │   │   └── tests/
│   │   │   │   │       ├── actual_close_tests.rs
│   │   │   │   │       ├── custody_tests.rs
│   │   │   │   │       └── left_herdr_tests.rs
│   │   │   │   ├── drive/
│   │   │   │   │   └── hold_episode_tests.rs
│   │   │   │   ├── drive_tests/
│   │   │   │   │   ├── claimed_followers_tests.rs
│   │   │   │   │   └── retry_wait_tests.rs
│   │   │   │   ├── effect/
│   │   │   │   │   ├── claude.rs
│   │   │   │   │   ├── codex.rs
│   │   │   │   │   ├── codex_herdr_tests.rs
│   │   │   │   │   ├── herdr_fixture_tests.rs
│   │   │   │   │   ├── herdr_safety_tests.rs
│   │   │   │   │   └── herdr_tests.rs
│   │   │   │   ├── held_watch/
│   │   │   │   │   └── readiness.rs
│   │   │   │   ├── admission.rs
│   │   │   │   ├── admission_tests.rs
│   │   │   │   ├── claude_handoff.rs
│   │   │   │   ├── claude_handoff_hook_test_support.rs
│   │   │   │   ├── closed.rs
│   │   │   │   ├── closed_tests.rs
│   │   │   │   ├── cold.rs
│   │   │   │   ├── delay_notice.rs
│   │   │   │   ├── drive.rs
│   │   │   │   ├── drive_tests.rs
│   │   │   │   ├── effect.rs
│   │   │   │   ├── effect_tests.rs
│   │   │   │   ├── effort_close_tests.rs
│   │   │   │   ├── effort_continue.rs
│   │   │   │   ├── effort_continue_tests.rs
│   │   │   │   ├── held_watch.rs
│   │   │   │   ├── ingress.rs
│   │   │   │   ├── ingress_hook_test_support.rs
│   │   │   │   ├── ingress_tests.rs
│   │   │   │   ├── mod.rs
│   │   │   │   ├── native_intent_tests.rs
│   │   │   │   ├── native_receipt_tests.rs
│   │   │   │   ├── notice.rs
│   │   │   │   ├── notice_tests.rs
│   │   │   │   ├── origin.rs
│   │   │   │   ├── owed_drop_tests.rs
│   │   │   │   ├── pending_recovery.rs
│   │   │   │   ├── pump.rs
│   │   │   │   ├── pump_tests.rs
│   │   │   │   ├── recovery.rs
│   │   │   │   ├── restart_gate.rs
│   │   │   │   ├── restart_gate_tests.rs
│   │   │   │   ├── restart_seed.rs
│   │   │   │   ├── restart_seed_tests.rs
│   │   │   │   ├── routine.rs
│   │   │   │   ├── start.rs
│   │   │   │   ├── start_tests.rs
│   │   │   │   └── target.rs
│   │   │   ├── transport/
│   │   │   │   └── tests.rs
│   │   │   ├── auto_queue_eligibility.rs
│   │   │   ├── backstop.rs
│   │   │   ├── backstop_hook_test_support.rs
│   │   │   ├── cancel_backstop_tests.rs
│   │   │   ├── cancel_reclaim_support_test.rs
│   │   │   ├── decision_drain.rs
│   │   │   ├── decision_drain_tests.rs
│   │   │   ├── held_sources.rs
│   │   │   ├── human_input.rs
│   │   │   ├── idle_queue_backlog_tests.rs
│   │   │   ├── idle_queue_kick_hook_test_support.rs
│   │   │   ├── idle_queue_tests.rs
│   │   │   ├── ledger_settlement_tests.rs
│   │   │   ├── owned_backstop_tests.rs
│   │   │   ├── queued_head_auto_tests.rs
│   │   │   ├── queued_head_inject.rs
│   │   │   ├── queued_head_inject_hook_test_support.rs
│   │   │   ├── queued_head_inject_tests.rs
│   │   │   ├── queued_head_mend_tests.rs
│   │   │   ├── queued_head_owner_entry_tests.rs
│   │   │   ├── retained_notice.rs
│   │   │   ├── retained_notice_tests.rs
│   │   │   ├── transport.rs
│   │   │   ├── turn_admission.rs
│   │   │   ├── turn_admission_tests.rs
│   │   │   └── v2_cold_fixture_test_support.rs
│   │   ├── queue_reactions/
│   │   │   └── queue_status_presentation.rs
│   │   ├── recovery_engine/
│   │   │   ├── herdr_row_end/
│   │   │   │   ├── diagnostics.rs
│   │   │   │   ├── diagnostics_tests.rs
│   │   │   │   ├── outcome.rs
│   │   │   │   ├── owner.rs
│   │   │   │   └── placeholder.rs
│   │   │   ├── herdr_server_replaced/
│   │   │   │   └── test_support.rs
│   │   │   ├── legacy_restart_replay/
│   │   │   │   └── proof_tests.rs
│   │   │   ├── manual_rebind/
│   │   │   │   ├── adoption.rs
│   │   │   │   ├── adoption_notice_pg_tests.rs
│   │   │   │   ├── codex_tui_replay.rs
│   │   │   │   ├── coordinate_adoption.rs
│   │   │   │   ├── coordinate_adoption_tests.rs
│   │   │   │   ├── episode_handoff.rs
│   │   │   │   ├── herdr_withheld_tests.rs
│   │   │   │   ├── live_bridge_guard.rs
│   │   │   │   ├── live_bridge_guard_tests.rs
│   │   │   │   ├── mod.rs
│   │   │   │   ├── post_adoption_guard_tests.rs
│   │   │   │   ├── raw_cursor_keep.rs
│   │   │   │   ├── raw_cursor_keep_tests.rs
│   │   │   │   ├── test_barriers.rs
│   │   │   │   └── watcher_claim.rs
│   │   │   ├── producer_resume/
│   │   │   │   ├── custody.rs
│   │   │   │   ├── entry_tests.rs
│   │   │   │   ├── producer_resume_hook_test_support.rs
│   │   │   │   ├── proof.rs
│   │   │   │   ├── proof_tests.rs
│   │   │   │   ├── witness.rs
│   │   │   │   └── writer.rs
│   │   │   ├── rebind_runtime/
│   │   │   │   ├── codex_relay_generation.rs
│   │   │   │   ├── codex_relay_generation_tests.rs
│   │   │   │   ├── codex_spawn.rs
│   │   │   │   └── normalized_writer.rs
│   │   │   ├── restore_inflight/
│   │   │   │   ├── replay_hold_tests/
│   │   │   │   │   └── routine_presentation_tests.rs
│   │   │   │   ├── captured_answer_boot_tests.rs
│   │   │   │   ├── host_probe_tests.rs
│   │   │   │   ├── kickoff_host_guard_tests.rs
│   │   │   │   ├── kickoff_identity.rs
│   │   │   │   ├── kickoff_identity_tests.rs
│   │   │   │   ├── output_paths.rs
│   │   │   │   ├── ready_without_output_fixture_test_support.rs
│   │   │   │   ├── ready_without_output_tests.rs
│   │   │   │   ├── replay_decision.rs
│   │   │   │   ├── replay_hold.rs
│   │   │   │   ├── replay_hold_tests.rs
│   │   │   │   ├── routine_presentation.rs
│   │   │   │   └── scheduled_body_restore_tests.rs
│   │   │   ├── terminal_text_idempotency/
│   │   │   │   └── anchor_identity.rs
│   │   │   ├── analytics_transcript.rs
│   │   │   ├── completion_delivery.rs
│   │   │   ├── consent_endpoint.rs
│   │   │   ├── crash_resume_guard.rs
│   │   │   ├── footer_retirement_tests.rs
│   │   │   ├── herdr_admitted_restart.rs
│   │   │   ├── herdr_admitted_restart_tests.rs
│   │   │   ├── herdr_attach.rs
│   │   │   ├── herdr_before_start_restart.rs
│   │   │   ├── herdr_before_start_restart_tests.rs
│   │   │   ├── herdr_reader.rs
│   │   │   ├── herdr_reader_missing_tests.rs
│   │   │   ├── herdr_reader_tests.rs
│   │   │   ├── herdr_row_end.rs
│   │   │   ├── herdr_row_end_gate_tests.rs
│   │   │   ├── herdr_row_end_guard_tests.rs
│   │   │   ├── herdr_row_end_hook_test_support.rs
│   │   │   ├── herdr_row_end_live.rs
│   │   │   ├── herdr_row_end_rig_tests.rs
│   │   │   ├── herdr_row_end_settle_tests.rs
│   │   │   ├── herdr_row_end_tests.rs
│   │   │   ├── herdr_server_replaced.rs
│   │   │   ├── herdr_server_replaced_dequeue_tests.rs
│   │   │   ├── herdr_server_replaced_real_tests.rs
│   │   │   ├── herdr_server_replaced_tests.rs
│   │   │   ├── host_reconcile.rs
│   │   │   ├── host_reconcile_tests.rs
│   │   │   ├── idle_captured_response.rs
│   │   │   ├── jsonl_extract.rs
│   │   │   ├── legacy_restart_replay.rs
│   │   │   ├── legacy_restart_replay_tests.rs
│   │   │   ├── manual_rebind_output_path.rs
│   │   │   ├── manual_rebind_override.rs
│   │   │   ├── o_cut_recorder.rs
│   │   │   ├── o_recovery_cut_tests.rs
│   │   │   ├── o_settlement_tests.rs
│   │   │   ├── output_path_detect.rs
│   │   │   ├── phase_policy.rs
│   │   │   ├── producer_resume.rs
│   │   │   ├── rebind_runtime.rs
│   │   │   ├── recovery_completion_outcome_tests.rs
│   │   │   ├── relay_output_replacements.rs
│   │   │   ├── restore_inflight.rs
│   │   │   ├── restore_persist_outcome.rs
│   │   │   ├── routing_orphan.rs
│   │   │   ├── routing_orphan_tests.rs
│   │   │   ├── runtime.rs
│   │   │   ├── state_extractors.rs
│   │   │   ├── status_panel.rs
│   │   │   ├── status_panel_completion_producer.rs
│   │   │   ├── terminal_text_idempotency.rs
│   │   │   ├── terminal_watcher.rs
│   │   │   ├── tmux_probe.rs
│   │   │   ├── tmux_probe_reader_hook_test_support.rs
│   │   │   ├── turn_mode_restart_tests.rs
│   │   │   └── turn_summary_recovery_tests.rs
│   │   ├── recovery_paths/
│   │   │   ├── controller_cutover.rs
│   │   │   ├── mod.rs
│   │   │   ├── o_anchor_repost_tests.rs
│   │   │   ├── restart.rs
│   │   │   └── shared.rs
│   │   ├── relay_health/
│   │   │   ├── frontier.rs
│   │   │   ├── redrive.rs
│   │   │   └── retry_delay.rs
│   │   ├── relay_recovery/
│   │   │   ├── tests/
│   │   │   │   ├── circuit_breaker_apply.rs
│   │   │   │   ├── host_deferred.rs
│   │   │   │   ├── incarnation_follow_up.rs
│   │   │   │   ├── input_fence.rs
│   │   │   │   ├── orphan_token_finish.rs
│   │   │   │   ├── retirement.rs
│   │   │   │   └── unread_tail_seed.rs
│   │   │   ├── apply.rs
│   │   │   ├── decision.rs
│   │   │   ├── destructive_warrant.rs
│   │   │   ├── idle_tmux.rs
│   │   │   └── tests.rs
│   │   ├── relay_recovery_leaked_row_sweep/
│   │   │   └── resume_tests.rs
│   │   ├── replay_policy/
│   │   │   ├── live/
│   │   │   │   ├── issuer_key.rs
│   │   │   │   ├── observer_tests.rs
│   │   │   │   ├── seal.rs
│   │   │   │   ├── stderr.rs
│   │   │   │   └── tap.rs
│   │   │   ├── recovery/
│   │   │   │   └── issuer_key.rs
│   │   │   ├── activation.rs
│   │   │   ├── decision.rs
│   │   │   ├── live.rs
│   │   │   ├── live_tests.rs
│   │   │   ├── permit.rs
│   │   │   ├── permit_tests.rs
│   │   │   ├── policy_tests.rs
│   │   │   ├── recovery.rs
│   │   │   ├── recovery_tests.rs
│   │   │   └── row.rs
│   │   ├── restart_report/
│   │   │   ├── model/
│   │   │   │   ├── entry_tests.rs
│   │   │   │   └── tests.rs
│   │   │   ├── capacity_tests.rs
│   │   │   └── model_tests.rs
│   │   ├── router/
│   │   │   ├── herdr_consent/
│   │   │   │   ├── admission.rs
│   │   │   │   ├── admission_notice_tests.rs
│   │   │   │   ├── admission_refusal.rs
│   │   │   │   ├── admission_tests.rs
│   │   │   │   ├── admission_thread_tests.rs
│   │   │   │   ├── custody.rs
│   │   │   │   ├── custody_tests.rs
│   │   │   │   ├── return_input.rs
│   │   │   │   ├── return_input_tests.rs
│   │   │   │   ├── service_tests.rs
│   │   │   │   ├── startup.rs
│   │   │   │   ├── startup_tests.rs
│   │   │   │   ├── transport.rs
│   │   │   │   ├── transport_tests.rs
│   │   │   │   └── worker_handoff.rs
│   │   │   ├── intake_dispatch/
│   │   │   │   ├── queued/
│   │   │   │   │   ├── transition_busy_tests/
│   │   │   │   │   │   └── retry_tests.rs
│   │   │   │   │   ├── clear_discard_tests.rs
│   │   │   │   │   ├── decision_tests.rs
│   │   │   │   │   ├── race_loss.rs
│   │   │   │   │   └── transition_busy_tests.rs
│   │   │   │   ├── tests/
│   │   │   │   │   ├── owner_ingress_tests/
│   │   │   │   │   │   └── readiness_member_tests.rs
│   │   │   │   │   ├── admission_policy_reentry_tests.rs
│   │   │   │   │   ├── codex_turn_hold.rs
│   │   │   │   │   ├── fallback_queued_tests.rs
│   │   │   │   │   ├── final_guards.rs
│   │   │   │   │   ├── owner_ingress_tests.rs
│   │   │   │   │   └── replay_hold.rs
│   │   │   │   ├── attachment.rs
│   │   │   │   ├── boot_custody.rs
│   │   │   │   ├── home_order_tests.rs
│   │   │   │   ├── initial_fresh_tests.rs
│   │   │   │   ├── local_turn.rs
│   │   │   │   ├── notice.rs
│   │   │   │   ├── policy_channel.rs
│   │   │   │   ├── queued.rs
│   │   │   │   ├── replay_admission.rs
│   │   │   │   ├── replay_admission_tests.rs
│   │   │   │   ├── skill.rs
│   │   │   │   └── tests.rs
│   │   │   ├── intake_gate/
│   │   │   │   ├── busy_inject/
│   │   │   │   │   ├── payload_tests.rs
│   │   │   │   │   └── thread_host_tests.rs
│   │   │   │   ├── busy_duplicate_notice.rs
│   │   │   │   ├── busy_inject.rs
│   │   │   │   ├── busy_inject_test_support.rs
│   │   │   │   ├── busy_queue.rs
│   │   │   │   ├── component_events.rs
│   │   │   │   ├── decision_guard_tests.rs
│   │   │   │   ├── gate.rs
│   │   │   │   ├── live_entry_tests.rs
│   │   │   │   ├── queue_effects.rs
│   │   │   │   ├── reply_context.rs
│   │   │   │   ├── stale_turn.rs
│   │   │   │   ├── stale_turn_host_tests.rs
│   │   │   │   ├── stale_turn_witness_tests.rs
│   │   │   │   └── thread_guard_release.rs
│   │   │   ├── intake_queue_transaction/
│   │   │   │   └── queue_payload.rs
│   │   │   ├── message_handler/
│   │   │   │   ├── attachments/
│   │   │   │   │   └── busy_inject.rs
│   │   │   │   ├── headless_turn/
│   │   │   │   │   ├── process_mailbox/
│   │   │   │   │   │   ├── bridge_tests.rs
│   │   │   │   │   │   ├── routine_presentation_tests.rs
│   │   │   │   │   │   └── tests.rs
│   │   │   │   │   ├── replay_start_tests/
│   │   │   │   │   │   ├── routine_policy_tests.rs
│   │   │   │   │   │   └── routine_provider_model_tests.rs
│   │   │   │   │   ├── admission.rs
│   │   │   │   │   ├── entrypoints.rs
│   │   │   │   │   ├── foreign_row_refusal_tests.rs
│   │   │   │   │   ├── isolated_context.rs
│   │   │   │   │   ├── isolated_context_tests.rs
│   │   │   │   │   ├── isolated_context_thread_tests.rs
│   │   │   │   │   ├── process_mailbox.rs
│   │   │   │   │   ├── recovery_context_take_order_tests.rs
│   │   │   │   │   ├── replay_start.rs
│   │   │   │   │   ├── replay_start_origin_tests.rs
│   │   │   │   │   ├── replay_start_tests.rs
│   │   │   │   │   ├── routine_metadata.rs
│   │   │   │   │   └── unverified_thread_tests.rs
│   │   │   │   ├── input_payload/
│   │   │   │   │   ├── tests/
│   │   │   │   │   │   └── pg_tests.rs
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── intake_turn/
│   │   │   │   │   ├── owned_busy/
│   │   │   │   │   │   ├── dead_bound.rs
│   │   │   │   │   │   ├── dead_bound_tests.rs
│   │   │   │   │   │   └── missing_watch.rs
│   │   │   │   │   ├── race_loss/
│   │   │   │   │   │   ├── mailbox_reaction.rs
│   │   │   │   │   │   ├── mailbox_reaction_tests.rs
│   │   │   │   │   │   ├── queued_intake_cause.rs
│   │   │   │   │   │   └── requeue_tests.rs
│   │   │   │   │   ├── replay_start/
│   │   │   │   │   │   └── common.rs
│   │   │   │   │   ├── retry_prompt/
│   │   │   │   │   │   └── tests.rs
│   │   │   │   │   ├── session_preparation/
│   │   │   │   │   │   └── restore_tests.rs
│   │   │   │   │   ├── worker_entry/
│   │   │   │   │   │   ├── custody_pg_tests.rs
│   │   │   │   │   │   ├── dispatch_guard_pg_tests.rs
│   │   │   │   │   │   ├── goal_fresh_pg_tests.rs
│   │   │   │   │   │   └── preserve_cancel_tests.rs
│   │   │   │   │   ├── adk_thread.rs
│   │   │   │   │   ├── claim_bootstrap.rs
│   │   │   │   │   ├── context.rs
│   │   │   │   │   ├── dispatch_runtime.rs
│   │   │   │   │   ├── dispatch_runtime_tests.rs
│   │   │   │   │   ├── feature_settings.rs
│   │   │   │   │   ├── first_key_gate_paths_tests.rs
│   │   │   │   │   ├── host_refusal.rs
│   │   │   │   │   ├── inflight_create_log.rs
│   │   │   │   │   ├── intake_dispatch.rs
│   │   │   │   │   ├── owned_busy.rs
│   │   │   │   │   ├── owned_busy_missing_tests.rs
│   │   │   │   │   ├── placeholder_handoff.rs
│   │   │   │   │   ├── race_loss.rs
│   │   │   │   │   ├── replay_start.rs
│   │   │   │   │   ├── replay_start_tests.rs
│   │   │   │   │   ├── retry_prompt.rs
│   │   │   │   │   ├── route_claim_tests.rs
│   │   │   │   │   ├── route_queue_tests.rs
│   │   │   │   │   ├── runtime_transition.rs
│   │   │   │   │   ├── session_preparation.rs
│   │   │   │   │   ├── stale_dispatch_guard.rs
│   │   │   │   │   ├── start_placeholder.rs
│   │   │   │   │   ├── start_placeholder_tests.rs
│   │   │   │   │   ├── system_prompt_tests.rs
│   │   │   │   │   └── worker_entry.rs
│   │   │   │   ├── provider_dispatch/
│   │   │   │   │   ├── owner_input/
│   │   │   │   │   │   ├── native_input/
│   │   │   │   │   │   │   ├── tests/
│   │   │   │   │   │   │   │   └── activation_e2e_tests.rs
│   │   │   │   │   │   │   └── tests.rs
│   │   │   │   │   │   ├── busy_source.rs
│   │   │   │   │   │   ├── busy_turn.rs
│   │   │   │   │   │   ├── native_input.rs
│   │   │   │   │   │   ├── pending_attached.rs
│   │   │   │   │   │   └── preclaim_wait.rs
│   │   │   │   │   ├── owner_input_idle_tests/
│   │   │   │   │   │   ├── metadata_hold/
│   │   │   │   │   │   │   └── review_tests.rs
│   │   │   │   │   │   ├── metadata_hold.rs
│   │   │   │   │   │   └── restart_gate_tests.rs
│   │   │   │   │   ├── start_failure/
│   │   │   │   │   │   └── herdr_unsent_unwind.rs
│   │   │   │   │   ├── stream_json_turn/
│   │   │   │   │   │   └── admission_tests.rs
│   │   │   │   │   ├── handoff_retry_tests.rs
│   │   │   │   │   ├── owner_input.rs
│   │   │   │   │   ├── owner_input_bootstrap_tests.rs
│   │   │   │   │   ├── owner_input_busy_gate_tests.rs
│   │   │   │   │   ├── owner_input_busy_race_tests.rs
│   │   │   │   │   ├── owner_input_carried_restart_tests.rs
│   │   │   │   │   ├── owner_input_codex_native_tests.rs
│   │   │   │   │   ├── owner_input_codex_tests.rs
│   │   │   │   │   ├── owner_input_common_operation_tests.rs
│   │   │   │   │   ├── owner_input_effort_refused_tests.rs
│   │   │   │   │   ├── owner_input_herdr_attached_tests.rs
│   │   │   │   │   ├── owner_input_herdr_busy_operation_tests.rs
│   │   │   │   │   ├── owner_input_herdr_pending_tests.rs
│   │   │   │   │   ├── owner_input_herdr_seed_tests.rs
│   │   │   │   │   ├── owner_input_herdr_tests.rs
│   │   │   │   │   ├── owner_input_idle_tests.rs
│   │   │   │   │   ├── owner_input_local_control_tests.rs
│   │   │   │   │   ├── owner_input_native_read_tests.rs
│   │   │   │   │   ├── owner_input_not_sent_tests.rs
│   │   │   │   │   ├── owner_input_owned_stop_format_tests.rs
│   │   │   │   │   ├── owner_input_owned_stop_tests.rs
│   │   │   │   │   ├── owner_input_parent_tests.rs
│   │   │   │   │   ├── owner_input_person_origin_tests.rs
│   │   │   │   │   ├── owner_input_retained_marker_tests.rs
│   │   │   │   │   ├── owner_input_rollback_tests.rs
│   │   │   │   │   ├── owner_input_settled_front_tests.rs
│   │   │   │   │   ├── owner_input_single_marker_tests.rs
│   │   │   │   │   ├── owner_input_start_wait.rs
│   │   │   │   │   ├── owner_input_start_wait_tests.rs
│   │   │   │   │   ├── owner_input_stop_gate_tests.rs
│   │   │   │   │   ├── owner_input_tests.rs
│   │   │   │   │   ├── owner_input_turn_mode_tests.rs
│   │   │   │   │   ├── owner_provenance_tests.rs
│   │   │   │   │   ├── owner_start_failure_tests.rs
│   │   │   │   │   ├── producer_error_test_support.rs
│   │   │   │   │   ├── replay_scope.rs
│   │   │   │   │   ├── start_failure.rs
│   │   │   │   │   ├── start_failure_missing_tests.rs
│   │   │   │   │   ├── start_failure_seed_tests.rs
│   │   │   │   │   ├── start_failure_state_tests.rs
│   │   │   │   │   └── stream_json_turn.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_followup_tests/
│   │   │   │   │   └── clear_execute_tests.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_tests/
│   │   │   │   │   └── restart_resume_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_http_start_tests/
│   │   │   │   │   └── thread_ingress_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_tests/
│   │   │   │   │   ├── clear_execute_tests.rs
│   │   │   │   │   ├── closing_tests.rs
│   │   │   │   │   ├── retry_wait_tests.rs
│   │   │   │   │   └── seed_successor_tests.rs
│   │   │   │   ├── provider_isolation/
│   │   │   │   │   └── feature_settings.rs
│   │   │   │   ├── root_replaced_recovery_tests/
│   │   │   │   │   ├── clear_tests.rs
│   │   │   │   │   ├── handoff_launch_tests.rs
│   │   │   │   │   ├── legacy_clear_tests.rs
│   │   │   │   │   ├── policy_tests.rs
│   │   │   │   │   ├── preclaim_retry_wait_tests.rs
│   │   │   │   │   ├── preclaim_tests.rs
│   │   │   │   │   ├── recheck_tests.rs
│   │   │   │   │   └── wake_tests.rs
│   │   │   │   ├── tui_followup/
│   │   │   │   │   ├── busy_notice.rs
│   │   │   │   │   ├── busy_refusal_reply_tests.rs
│   │   │   │   │   ├── codex_observation.rs
│   │   │   │   │   └── nameless_gate.rs
│   │   │   │   ├── attachments.rs
│   │   │   │   ├── busy_retry.rs
│   │   │   │   ├── codex_resume_companion_queue_tests.rs
│   │   │   │   ├── control.rs
│   │   │   │   ├── foreign_row.rs
│   │   │   │   ├── goal_lifecycle.rs
│   │   │   │   ├── headless_turn.rs
│   │   │   │   ├── input_payload.rs
│   │   │   │   ├── intake_turn.rs
│   │   │   │   ├── latency_spans.rs
│   │   │   │   ├── owned_turn_start_fixture_tests.rs
│   │   │   │   ├── owned_turn_start_tests.rs
│   │   │   │   ├── pre_admission_control.rs
│   │   │   │   ├── provider_dispatch.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_activation_tests.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_followup_tests.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_http_cancel_tests.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_pending_tests.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_retired_tests.rs
│   │   │   │   ├── provider_dispatch_codex_herdr_tests.rs
│   │   │   │   ├── provider_dispatch_codex_live_end_tests.rs
│   │   │   │   ├── provider_dispatch_codex_t14_actual_tests.rs
│   │   │   │   ├── provider_dispatch_codex_t14_composed_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_busy_entry_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_busy_late_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_busy_running_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_clear_fence_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_dead_bound_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_exact_close_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_fresh_notice_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_http_start_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_internal_start_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_missing_input_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_missing_race_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_missing_success_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_native_work_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_reconnect_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_start_offset_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_tests.rs
│   │   │   │   ├── provider_dispatch_herdr_tmux_launch_tests.rs
│   │   │   │   ├── provider_dispatch_idle_compaction_tests.rs
│   │   │   │   ├── provider_dispatch_idle_stash_tests.rs
│   │   │   │   ├── provider_dispatch_live_end_tests.rs
│   │   │   │   ├── provider_dispatch_restart_reply_tests.rs
│   │   │   │   ├── provider_dispatch_restart_unrestorable_tests.rs
│   │   │   │   ├── provider_dispatch_submission_tests.rs
│   │   │   │   ├── provider_isolation.rs
│   │   │   │   ├── provider_isolation_host_tests.rs
│   │   │   │   ├── provider_isolation_seed_save_tests.rs
│   │   │   │   ├── root_replaced_recovery_tests.rs
│   │   │   │   ├── s1_entry_tests.rs
│   │   │   │   ├── session_key_promotion_pipe_tests.rs
│   │   │   │   ├── session_strategy_lifecycle_tests.rs
│   │   │   │   ├── tui_followup.rs
│   │   │   │   ├── turn_context.rs
│   │   │   │   ├── turn_lifecycle.rs
│   │   │   │   ├── turn_mark_admission_tests.rs
│   │   │   │   ├── unverified_thread_resume.rs
│   │   │   │   ├── unverified_thread_resume_tests.rs
│   │   │   │   ├── watchdog.rs
│   │   │   │   └── watchdog_host_tests.rs
│   │   │   ├── response_format/
│   │   │   │   ├── retry_prompt_context/
│   │   │   │   │   ├── store.rs
│   │   │   │   │   └── tests.rs
│   │   │   │   └── retry_prompt_context.rs
│   │   │   ├── authorization.rs
│   │   │   ├── dispatch_trigger.rs
│   │   │   ├── enqueue_loss.rs
│   │   │   ├── herdr_consent.rs
│   │   │   ├── intake_dispatch.rs
│   │   │   ├── intake_gate.rs
│   │   │   ├── intake_queue_transaction.rs
│   │   │   ├── message_handler.rs
│   │   │   ├── mod.rs
│   │   │   ├── ports.rs
│   │   │   ├── response_format.rs
│   │   │   ├── thread_binding.rs
│   │   │   ├── transition_wake.rs
│   │   │   └── turn_start.rs
│   │   ├── routine_presentation/
│   │   │   └── tests.rs
│   │   ├── runtime_bootstrap/
│   │   │   ├── gateway_runtime/
│   │   │   │   ├── slash_command_tests/
│   │   │   │   │   ├── cancel_queued_tests.rs
│   │   │   │   │   └── usage_footer_tests.rs
│   │   │   │   ├── command_guard.rs
│   │   │   │   └── slash_command_tests.rs
│   │   │   ├── intake_delivery_sweep/
│   │   │   │   └── tests.rs
│   │   │   ├── o_writer_host/
│   │   │   │   ├── fence_tests/
│   │   │   │   │   ├── b1b_fresh_launch_tests/
│   │   │   │   │   │   ├── ordinary_restart_tests/
│   │   │   │   │   │   │   ├── boot_gate_alarm_tests.rs
│   │   │   │   │   │   │   ├── fresh_process_tests.rs
│   │   │   │   │   │   │   └── fresh_scope_restart_tests.rs
│   │   │   │   │   │   ├── discord_mock_tests.rs
│   │   │   │   │   │   └── ordinary_restart_tests.rs
│   │   │   │   │   ├── b1b_fresh_launch_tests.rs
│   │   │   │   │   ├── b1b_joint_owner_tests.rs
│   │   │   │   │   ├── b1b_repeated_absence_tests.rs
│   │   │   │   │   ├── b1b_restart_phase_tests.rs
│   │   │   │   │   └── b1b_terminal_tests.rs
│   │   │   │   ├── tests/
│   │   │   │   │   ├── owner_execution/
│   │   │   │   │   │   ├── boot_input_gateway_tests.rs
│   │   │   │   │   │   ├── boot_input_more_tests.rs
│   │   │   │   │   │   ├── boot_input_owner_ready_tests.rs
│   │   │   │   │   │   ├── boot_input_payload_tests.rs
│   │   │   │   │   │   ├── boot_input_placement_tests.rs
│   │   │   │   │   │   ├── boot_input_race_tests.rs
│   │   │   │   │   │   ├── boot_input_tests.rs
│   │   │   │   │   │   ├── missing_halt_tests.rs
│   │   │   │   │   │   ├── park_missing_tests.rs
│   │   │   │   │   │   ├── park_reply_tests.rs
│   │   │   │   │   │   ├── refresh_tests.rs
│   │   │   │   │   │   ├── thread_child_retirement_tests.rs
│   │   │   │   │   │   ├── thread_child_tests.rs
│   │   │   │   │   │   └── unbound_gateway_tests.rs
│   │   │   │   │   └── owner_execution.rs
│   │   │   │   ├── owner_port.rs
│   │   │   │   └── thread_lookup_tests.rs
│   │   │   ├── owner_execution/
│   │   │   │   ├── tests/
│   │   │   │   │   └── mod.rs
│   │   │   │   └── child_view_tests.rs
│   │   │   ├── queued_placeholders/
│   │   │   │   ├── tests/
│   │   │   │   │   └── n3bc_tests.rs
│   │   │   │   ├── scoped_recovery_tests.rs
│   │   │   │   └── tests.rs
│   │   │   ├── queued_recovery/
│   │   │   │   └── agy_shadow.rs
│   │   │   ├── relay_dlq_redelivery/
│   │   │   │   └── tests.rs
│   │   │   ├── boot_sigterm.rs
│   │   │   ├── deferred_restart.rs
│   │   │   ├── framework_setup.rs
│   │   │   ├── gateway_handback_breaker.rs
│   │   │   ├── gateway_handback_breaker_tests.rs
│   │   │   ├── gateway_handback_integration_tests.rs
│   │   │   ├── gateway_handback_mock.rs
│   │   │   ├── gateway_lease.rs
│   │   │   ├── gateway_lease_expiry.rs
│   │   │   ├── gateway_lease_recovery.rs
│   │   │   ├── gateway_lease_recovery_tests.rs
│   │   │   ├── gateway_lease_tests.rs
│   │   │   ├── gateway_runtime.rs
│   │   │   ├── home_lifecycle_tests.rs
│   │   │   ├── intake.rs
│   │   │   ├── intake_delivery_reconciler.rs
│   │   │   ├── intake_delivery_sweep.rs
│   │   │   ├── native_input.rs
│   │   │   ├── native_input_tests.rs
│   │   │   ├── o_writer_host.rs
│   │   │   ├── o_writer_host_custody_tests.rs
│   │   │   ├── o_writer_host_takeover_tests.rs
│   │   │   ├── orphan_recovery.rs
│   │   │   ├── orphan_recovery_fence_tests.rs
│   │   │   ├── owner_cleanup.rs
│   │   │   ├── owner_execution.rs
│   │   │   ├── queued_placeholders.rs
│   │   │   ├── queued_recovery.rs
│   │   │   ├── queued_recovery_consent_tests.rs
│   │   │   ├── queued_recovery_draft_tests.rs
│   │   │   ├── queued_recovery_held.rs
│   │   │   ├── queued_recovery_held_tests.rs
│   │   │   ├── queued_recovery_s2a_tests.rs
│   │   │   ├── recovery_flush.rs
│   │   │   ├── relay_dlq_redelivery.rs
│   │   │   ├── restored_state.rs
│   │   │   ├── session_gc.rs
│   │   │   ├── shared_data.rs
│   │   │   ├── shutdown.rs
│   │   │   ├── shutdown_sigterm_tests.rs
│   │   │   ├── snapshot_reader_tests.rs
│   │   │   ├── spawns.rs
│   │   │   ├── spawns_tests.rs
│   │   │   └── startup_doctor.rs
│   │   ├── runtime_store/
│   │   │   ├── checkpoint_lock.rs
│   │   │   ├── completed_turn_ledger_model.rs
│   │   │   ├── durable_ancestors.rs
│   │   │   ├── durable_ancestors_tests.rs
│   │   │   ├── durable_publish.rs
│   │   │   ├── durable_publish_tests.rs
│   │   │   ├── durable_stores_tests.rs
│   │   │   ├── record_lock.rs
│   │   │   └── usage_footer.rs
│   │   ├── session_canonical_identity/
│   │   │   ├── krx_services_dl_tests/
│   │   │   │   ├── intake_worker_executor_tests.rs
│   │   │   │   └── message_outbox_source_contract_tests.rs
│   │   │   └── krx_services_dl_tests.rs
│   │   ├── session_notice/
│   │   │   ├── injected_prompt_policy.rs
│   │   │   ├── input_notice.rs
│   │   │   ├── input_notice_memo.rs
│   │   │   └── observed_prompt_decision.rs
│   │   ├── session_relay_sink/
│   │   │   ├── fixtures/
│   │   │   │   └── o_writer.rs
│   │   │   ├── journal/
│   │   │   │   └── pg_store.rs
│   │   │   ├── tests/
│   │   │   │   ├── first_admission_tests.rs
│   │   │   │   ├── idle_replace_tests.rs
│   │   │   │   └── stream_frame_fixtures.rs
│   │   │   ├── turn_parser/
│   │   │   │   ├── read_source_marks.rs
│   │   │   │   ├── read_source_tests.rs
│   │   │   │   └── resend_dedupe_tests.rs
│   │   │   ├── delivery_commit.rs
│   │   │   ├── delivery_frontier.rs
│   │   │   ├── delivery_orchestration_tests.rs
│   │   │   ├── delivery_outcome_classify.rs
│   │   │   ├── idle_jsonl.rs
│   │   │   ├── journal.rs
│   │   │   ├── o_adoption_e2e_tests.rs
│   │   │   ├── o_delivery_e2e_tests.rs
│   │   │   ├── orphan_reclaim.rs
│   │   │   ├── relay_format.rs
│   │   │   ├── routing.rs
│   │   │   ├── short_controller.rs
│   │   │   ├── supervision.rs
│   │   │   ├── task_notification_context.rs
│   │   │   ├── terminal_handoff.rs
│   │   │   ├── tests.rs
│   │   │   └── turn_parser.rs
│   │   ├── session_runtime/
│   │   │   ├── channel_routing.rs
│   │   │   ├── live_state.rs
│   │   │   ├── restore_cwd.rs
│   │   │   ├── restore_cwd_locator_tests.rs
│   │   │   └── worktree.rs
│   │   ├── session_transition/
│   │   │   ├── host_tests.rs
│   │   │   └── registry_tests.rs
│   │   ├── settings/
│   │   │   ├── content.rs
│   │   │   ├── content_snapshot_tests.rs
│   │   │   ├── memory.rs
│   │   │   ├── read.rs
│   │   │   ├── validation.rs
│   │   │   └── write.rs
│   │   ├── shared_data/
│   │   │   └── test_fixture.rs
│   │   ├── shared_state/
│   │   │   ├── catch_up_retry.rs
│   │   │   ├── g7_host.rs
│   │   │   ├── g7_host_tests.rs
│   │   │   └── health_ports.rs
│   │   ├── stall_recovery/
│   │   │   ├── ke_queue_tests.rs
│   │   │   └── ke_queue_unix_tests.rs
│   │   ├── standby_relay/
│   │   │   ├── scheduled_settle.rs
│   │   │   └── scheduled_settle_tests.rs
│   │   ├── startup_reclaim/
│   │   │   └── intake_placeholder_retirement_tests.rs
│   │   ├── task_notification_delivery/
│   │   │   ├── inline_contract_tests/
│   │   │   │   ├── replacement_receipt_tests.rs
│   │   │   │   └── retention_tests.rs
│   │   │   ├── store/
│   │   │   │   ├── card_claim.rs
│   │   │   │   ├── inline_claim.rs
│   │   │   │   ├── memory_claim.rs
│   │   │   │   ├── metadata_retirement_authority_tests.rs
│   │   │   │   ├── missing_card_replacement.rs
│   │   │   │   ├── monitor.rs
│   │   │   │   ├── monitor_memory.rs
│   │   │   │   ├── response_chunks.rs
│   │   │   │   ├── response_fence.rs
│   │   │   │   ├── response_identity.rs
│   │   │   │   ├── retention.rs
│   │   │   │   ├── retired_metadata.rs
│   │   │   │   └── terminal_footer.rs
│   │   │   ├── background_child_completion.rs
│   │   │   ├── card_post.rs
│   │   │   ├── card_render.rs
│   │   │   ├── card_render_tests.rs
│   │   │   ├── claim_at_post_tests.rs
│   │   │   ├── footer_only_marker.rs
│   │   │   ├── footer_retirement_tests.rs
│   │   │   ├── footer_surface_tests.rs
│   │   │   ├── gateway.rs
│   │   │   ├── inline_contract_tests.rs
│   │   │   ├── inline_delivery.rs
│   │   │   ├── metadata_retirement_pg_tests.rs
│   │   │   ├── metadata_retirement_replay_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── response_chunks.rs
│   │   │   ├── retired_metadata.rs
│   │   │   ├── send_stage_tests.rs
│   │   │   ├── store.rs
│   │   │   ├── terminal_identity.rs
│   │   │   └── tests.rs
│   │   ├── task_supervisor/
│   │   │   ├── watcher_completion.rs
│   │   │   ├── watcher_completion_tests.rs
│   │   │   └── watcher_spawn_observation_tests.rs
│   │   ├── terminal_delivery_custody/
│   │   │   ├── pg_tests.rs
│   │   │   └── tests.rs
│   │   ├── test_fixtures/
│   │   │   └── discord_http.rs
│   │   ├── tmux/
│   │   │   ├── monitor_auto_turn_inflight.rs
│   │   │   ├── monitor_auto_turn_inflight_tests.rs
│   │   │   ├── n1a_monitor_tests.rs
│   │   │   ├── relay_decisions.rs
│   │   │   ├── task_notification_kind_restart_roundtrip_tests.rs
│   │   │   └── turn_lifecycle.rs
│   │   ├── tmux_output_stream/
│   │   │   ├── tests/
│   │   │   │   ├── compact_summary_tests.rs
│   │   │   │   └── section_replay_tests.rs
│   │   │   ├── native_codex.rs
│   │   │   └── provider_output_guard_tests.rs
│   │   ├── tmux_placeholder_suppression/
│   │   │   ├── evidence.rs
│   │   │   ├── mod.rs
│   │   │   ├── ops.rs
│   │   │   └── unicode_units_tests.rs
│   │   ├── tmux_reaper/
│   │   │   ├── retirement_await_tests/
│   │   │   │   └── host_gate_pg_tests.rs
│   │   │   ├── finalize.rs
│   │   │   ├── host_guard.rs
│   │   │   ├── host_guard_tests.rs
│   │   │   ├── retirement_await_tests.rs
│   │   │   └── stale_busy_identity.rs
│   │   ├── tmux_restart_handoff_mailbox_tests/
│   │   │   └── fresh_start_failure_tests.rs
│   │   ├── tmux_session_files/
│   │   │   └── orphan_sweep_tests.rs
│   │   ├── tmux_watcher/
│   │   │   ├── cancel_handoff/
│   │   │   │   ├── completion.rs
│   │   │   │   ├── completion_actor_capture_tests.rs
│   │   │   │   └── interrupted_adoption_tests.rs
│   │   │   ├── jsonl_rotation/
│   │   │   │   ├── backstop.rs
│   │   │   │   ├── backstop_tests.rs
│   │   │   │   └── idle_gate.rs
│   │   │   ├── loop_poll_prologue/
│   │   │   │   ├── post_terminal_disposal_tests/
│   │   │   │   │   └── compact_summary_tests.rs
│   │   │   │   ├── post_terminal_disposal_tests.rs
│   │   │   │   ├── types.rs
│   │   │   │   └── watcher_resume.rs
│   │   │   ├── pre_emit_guard/
│   │   │   │   └── replay.rs
│   │   │   ├── streaming_status_tick/
│   │   │   │   ├── committed_progress_test_support.rs
│   │   │   │   ├── committed_progress_tests.rs
│   │   │   │   ├── existing_panel_update.rs
│   │   │   │   ├── first_admission_tests.rs
│   │   │   │   ├── footer_retirement_raw_tests.rs
│   │   │   │   ├── legacy_state.rs
│   │   │   │   ├── native_collector_tests.rs
│   │   │   │   └── types.rs
│   │   │   ├── supervisor_relay/
│   │   │   │   └── supervisor_frame_source.rs
│   │   │   ├── terminal_commit_epilogue/
│   │   │   │   ├── continuation_marker_test_support.rs
│   │   │   │   ├── continuation_marker_tests.rs
│   │   │   │   └── synthetic_mailbox_release_tests.rs
│   │   │   ├── turn_identity/
│   │   │   │   └── soft_terminal_authority.rs
│   │   │   ├── turn_stream_collector/
│   │   │   │   ├── chunk_forward.rs
│   │   │   │   ├── entry.rs
│   │   │   │   ├── idle_read.rs
│   │   │   │   ├── observations_tests.rs
│   │   │   │   ├── state.rs
│   │   │   │   ├── stream_chunk.rs
│   │   │   │   └── stream_seed.rs
│   │   │   ├── adopted_run_first_output_tests.rs
│   │   │   ├── body_footer_rollover_tests.rs
│   │   │   ├── cancel_handoff.rs
│   │   │   ├── codex_replacement_tests.rs
│   │   │   ├── commit_decisions.rs
│   │   │   ├── committed_placeholder_cleanup.rs
│   │   │   ├── completion_gate.rs
│   │   │   ├── completion_gate_tests.rs
│   │   │   ├── completion_producer.rs
│   │   │   ├── controller_heartbeat.rs
│   │   │   ├── discrete_trigger_marker.rs
│   │   │   ├── entry.rs
│   │   │   ├── finalize_queue_tests.rs
│   │   │   ├── fixture_test_support.rs
│   │   │   ├── footer_retirement_tests.rs
│   │   │   ├── herdr_entry_host_tests.rs
│   │   │   ├── host_gate.rs
│   │   │   ├── jsonl_rotation.rs
│   │   │   ├── judged_stop_harness_tests.rs
│   │   │   ├── legacy_state.rs
│   │   │   ├── liveness.rs
│   │   │   ├── loop_poll_prologue.rs
│   │   │   ├── lost_body_record_pg_tests.rs
│   │   │   ├── n1a_turn_mode_tests.rs
│   │   │   ├── no_result_exits.rs
│   │   │   ├── o_capsule_origin_tests.rs
│   │   │   ├── o_delegated_arm.rs
│   │   │   ├── o_delegated_watcher_tests.rs
│   │   │   ├── o_evidence_tests.rs
│   │   │   ├── o_seed_install_tests.rs
│   │   │   ├── o_tail_owned_close_tests.rs
│   │   │   ├── orphan_status_panel_cleanup.rs
│   │   │   ├── orphan_terminal_frame.rs
│   │   │   ├── owed_range_baseline_tests.rs
│   │   │   ├── panel_decisions.rs
│   │   │   ├── panel_decisions_tests.rs
│   │   │   ├── path_b_record.rs
│   │   │   ├── path_b_record_tests.rs
│   │   │   ├── placeholder_reclaim.rs
│   │   │   ├── post_stream_exit.rs
│   │   │   ├── post_stream_exit_host_tests.rs
│   │   │   ├── pre_emit_guard.rs
│   │   │   ├── pre_emit_guard_scheduled_tests.rs
│   │   │   ├── prompt_observe.rs
│   │   │   ├── provider_output_guard.rs
│   │   │   ├── provider_session_persistence.rs
│   │   │   ├── provider_session_persistence_tests.rs
│   │   │   ├── read_source_switch_tests.rs
│   │   │   ├── receipt_watcher_harness_tests.rs
│   │   │   ├── rowless_delivery_authority.rs
│   │   │   ├── scheduled_watcher_harness_tests.rs
│   │   │   ├── session_bound_ack.rs
│   │   │   ├── session_bound_ack_tests.rs
│   │   │   ├── single_message_footer.rs
│   │   │   ├── single_message_footer_tests.rs
│   │   │   ├── stall_exit.rs
│   │   │   ├── streaming_baseline_tests.rs
│   │   │   ├── streaming_harness_tests.rs
│   │   │   ├── streaming_session_banner.rs
│   │   │   ├── streaming_status_tick.rs
│   │   │   ├── supervisor_relay.rs
│   │   │   ├── supervisor_relay_tests.rs
│   │   │   ├── task_response_authority.rs
│   │   │   ├── task_response_authority_tests.rs
│   │   │   ├── terminal_abort_exits.rs
│   │   │   ├── terminal_commit_epilogue.rs
│   │   │   ├── terminal_delivery_types.rs
│   │   │   ├── terminal_direct_fallback.rs
│   │   │   ├── terminal_direct_fallback_edit.rs
│   │   │   ├── terminal_direct_fallback_send_tests.rs
│   │   │   ├── terminal_direct_fallback_tests.rs
│   │   │   ├── terminal_long_chunks.rs
│   │   │   ├── terminal_preflight.rs
│   │   │   ├── terminal_readiness.rs
│   │   │   ├── terminal_readiness_tests.rs
│   │   │   ├── terminal_relay_plan.rs
│   │   │   ├── terminal_relay_plan_tests.rs
│   │   │   ├── terminal_send.rs
│   │   │   ├── terminal_token_update.rs
│   │   │   ├── tests.rs
│   │   │   ├── turn_identity.rs
│   │   │   ├── turn_identity_tests.rs
│   │   │   ├── turn_stream_collector.rs
│   │   │   ├── two_message_panel.rs
│   │   │   ├── two_message_panel_tests.rs
│   │   │   ├── utf8_chunk_decoder.rs
│   │   │   └── utf8_chunk_decoder_tests.rs
│   │   ├── tmux_watcher_registry/
│   │   │   ├── owner_observation/
│   │   │   │   └── tests.rs
│   │   │   ├── fences.rs
│   │   │   ├── idle_tail_state.rs
│   │   │   ├── owner_observation.rs
│   │   │   └── session_binding.rs
│   │   ├── tui_direct_abort_marker/
│   │   │   ├── deferred_claim.rs
│   │   │   ├── drain.rs
│   │   │   ├── mod.rs
│   │   │   ├── retirement_census_tests.rs
│   │   │   ├── store.rs
│   │   │   ├── sweep.rs
│   │   │   ├── tombstone.rs
│   │   │   └── warning_tests.rs
│   │   ├── tui_direct_pending_start/
│   │   │   ├── state/
│   │   │   │   ├── clear_waiting/
│   │   │   │   │   └── clear_waiting_tests.rs
│   │   │   │   └── clear_waiting.rs
│   │   │   ├── tests/
│   │   │   │   ├── headless_row_tests.rs
│   │   │   │   ├── restarted_herdr_sweep_tests.rs
│   │   │   │   └── retire_tests.rs
│   │   │   ├── turn_retirement/
│   │   │   │   ├── claude/
│   │   │   │   │   └── test_support.rs
│   │   │   │   ├── claude.rs
│   │   │   │   ├── claude_tests.rs
│   │   │   │   ├── codex.rs
│   │   │   │   └── codex_tests.rs
│   │   │   ├── foreign_recovery.rs
│   │   │   ├── restore_gate.rs
│   │   │   ├── retirement_recheck_tests.rs
│   │   │   ├── state.rs
│   │   │   ├── tests.rs
│   │   │   ├── turn_retirement.rs
│   │   │   ├── turn_retirement_tests.rs
│   │   │   └── watcher_cancel.rs
│   │   ├── tui_prompt_relay/
│   │   │   ├── rehydration/
│   │   │   │   ├── child_binding_tests.rs
│   │   │   │   ├── codex_marker.rs
│   │   │   │   ├── discovery_pass_tests.rs
│   │   │   │   └── idempotency_tests.rs
│   │   │   ├── relay_e2e/
│   │   │   │   ├── cancel_backstop_e2e_tests/
│   │   │   │   │   └── autoheal_tests.rs
│   │   │   │   ├── herdr_terminate_o_e2e_tests/
│   │   │   │   │   ├── late_clear_tests.rs
│   │   │   │   │   └── record_boundary_tests.rs
│   │   │   │   ├── prompt_identity_e2e_tests/
│   │   │   │   │   ├── herdr_direct_actual_client_tests.rs
│   │   │   │   │   └── herdr_direct_roundtrip_tests.rs
│   │   │   │   ├── agent_text_command_e2e_tests.rs
│   │   │   │   ├── busy_inject_e2e_tests.rs
│   │   │   │   ├── busy_inject_thread_e2e_tests.rs
│   │   │   │   ├── busy_inject_turn_mode_e2e_tests.rs
│   │   │   │   ├── cancel_backstop_e2e_tests.rs
│   │   │   │   ├── catch_up_pagination_e2e_tests.rs
│   │   │   │   ├── claude_idle_o_host_fixture_tests.rs
│   │   │   │   ├── claude_idle_o_late_hook_tests.rs
│   │   │   │   ├── claude_idle_o_transition_tests.rs
│   │   │   │   ├── codex_o_handoff_replay_tests.rs
│   │   │   │   ├── cold_start_incident_e2e_tests.rs
│   │   │   │   ├── consumed_command_guard_e2e_tests.rs
│   │   │   │   ├── discord_mock.rs
│   │   │   │   ├── duplicate_intake_e2e_tests.rs
│   │   │   │   ├── herdr_stop_activation_e2e_tests.rs
│   │   │   │   ├── herdr_stop_activation_http_e2e_tests.rs
│   │   │   │   ├── herdr_terminate_e2e_tests.rs
│   │   │   │   ├── herdr_terminate_o_activation_tests.rs
│   │   │   │   ├── herdr_terminate_o_e2e_tests.rs
│   │   │   │   ├── herdr_terminate_o_output_tests.rs
│   │   │   │   ├── herdr_terminate_o_real_tests.rs
│   │   │   │   ├── herdr_terminate_route_e2e_tests.rs
│   │   │   │   ├── idle_inject_echo_e2e_tests.rs
│   │   │   │   ├── idle_phase_split_tests.rs
│   │   │   │   ├── n1a_turn_mode_tests.rs
│   │   │   │   ├── pending_admission_e2e_tests.rs
│   │   │   │   ├── prompt_identity_e2e_tests.rs
│   │   │   │   ├── queue_recovery_e2e_tests.rs
│   │   │   │   ├── reconcile_stale_turn_e2e_tests.rs
│   │   │   │   ├── registered_bootstrap_e2e_tests.rs
│   │   │   │   ├── relay_e2e_tests.rs
│   │   │   │   ├── replay_defer_intake_e2e_tests.rs
│   │   │   │   ├── stale_resume_retry_e2e_tests.rs
│   │   │   │   ├── stop_command_catch_up_e2e_tests.rs
│   │   │   │   └── thread_guard_host_e2e_tests.rs
│   │   │   ├── relay_ownership/
│   │   │   │   └── hosted_source_tests.rs
│   │   │   ├── session_rotation_settle/
│   │   │   │   ├── selector.rs
│   │   │   │   └── selector_tests.rs
│   │   │   ├── synthetic_start/
│   │   │   │   ├── bridge_handoff/
│   │   │   │   │   ├── reown/
│   │   │   │   │   │   └── reown_tests.rs
│   │   │   │   │   └── reown_tests.rs
│   │   │   │   ├── claim/
│   │   │   │   │   ├── admitted/
│   │   │   │   │   │   └── transition_tests.rs
│   │   │   │   │   └── admitted.rs
│   │   │   │   ├── non_bridge_claim/
│   │   │   │   │   └── strict_yield_tests.rs
│   │   │   │   ├── admission_fence.rs
│   │   │   │   ├── bridge_handoff.rs
│   │   │   │   ├── claim.rs
│   │   │   │   ├── claim_entry_tests.rs
│   │   │   │   ├── intake_placeholder_retirement_tests.rs
│   │   │   │   ├── non_bridge_claim_tests.rs
│   │   │   │   ├── ownership.rs
│   │   │   │   ├── pending_claim.rs
│   │   │   │   └── stale_reclaim.rs
│   │   │   ├── tests/
│   │   │   │   ├── codex_direct_owner_tests/
│   │   │   │   │   ├── boundary_tests/
│   │   │   │   │   │   ├── completion_wait_tests.rs
│   │   │   │   │   │   ├── handoff_tests.rs
│   │   │   │   │   │   ├── loss_tests.rs
│   │   │   │   │   │   └── native_turn_tests.rs
│   │   │   │   │   ├── boundary_tests.rs
│   │   │   │   │   └── runtime_switch_tests.rs
│   │   │   │   ├── synthetic_bridge_handoff_pg_tests/
│   │   │   │   │   ├── herdr_synthetic_identity_pg_tests/
│   │   │   │   │   │   ├── final_recheck_tests.rs
│   │   │   │   │   │   └── hosted_classification_tests.rs
│   │   │   │   │   └── herdr_synthetic_identity_pg_tests.rs
│   │   │   │   ├── absent_tmux_host_tests.rs
│   │   │   │   ├── background_child_close_pg_tests.rs
│   │   │   │   ├── codex_direct_owner_tests.rs
│   │   │   │   ├── compact_summary_tests.rs
│   │   │   │   ├── fenced_admission_tests.rs
│   │   │   │   ├── herdr_synthetic_claim_window_tests.rs
│   │   │   │   ├── herdr_synthetic_transition_tests.rs
│   │   │   │   ├── native_pin_retry_tests.rs
│   │   │   │   ├── o_tool_first_panel_tests.rs
│   │   │   │   ├── pending_start_worker_claim_tests.rs
│   │   │   │   ├── retired_pending_start_claim_tests.rs
│   │   │   │   ├── scenario_census_e2e.rs
│   │   │   │   ├── synthetic_bridge_handoff_pg_tests.rs
│   │   │   │   └── synthetic_terminal_ordering_tests.rs
│   │   │   ├── bridge_completion.rs
│   │   │   ├── bridge_gateway.rs
│   │   │   ├── claude_idle_bridge.rs
│   │   │   ├── claude_idle_runtime.rs
│   │   │   ├── claude_idle_tail.rs
│   │   │   ├── claude_idle_tail_host_tests.rs
│   │   │   ├── claude_source.rs
│   │   │   ├── claude_source_idle_tests.rs
│   │   │   ├── claude_source_tests.rs
│   │   │   ├── codex_idle_rollout.rs
│   │   │   ├── headless.rs
│   │   │   ├── headless_tests.rs
│   │   │   ├── herdr_cold_first_turn_tests.rs
│   │   │   ├── herdr_source.rs
│   │   │   ├── herdr_source_tests.rs
│   │   │   ├── hook_observer.rs
│   │   │   ├── idle_offset_resolution.rs
│   │   │   ├── idle_transcript_scan.rs
│   │   │   ├── launch_script.rs
│   │   │   ├── local_model_queue_wake_e2e_tests.rs
│   │   │   ├── rehydration.rs
│   │   │   ├── rehydration_pending_tests.rs
│   │   │   ├── relay_ownership.rs
│   │   │   ├── restore_after_rehydration_tests.rs
│   │   │   ├── scheduled_prompt.rs
│   │   │   ├── scheduled_prompt_tests.rs
│   │   │   ├── session_rotation_settle.rs
│   │   │   ├── slash_command_output.rs
│   │   │   ├── slash_command_output_tests.rs
│   │   │   ├── source_tick.rs
│   │   │   ├── synthetic_orphan_reclaim.rs
│   │   │   ├── synthetic_start.rs
│   │   │   ├── synthetic_start_wiring.rs
│   │   │   ├── synthetic_start_wiring_codex_tests.rs
│   │   │   ├── task_notification_prompt.rs
│   │   │   ├── tests.rs
│   │   │   └── writer_notice_owner_tests.rs
│   │   ├── tui_task_card/
│   │   │   ├── completion_card.rs
│   │   │   └── completion_card_tests.rs
│   │   ├── turn_bridge/
│   │   │   ├── bridge_entry_persist/
│   │   │   │   ├── tests/
│   │   │   │   │   └── turn_mode_entry_tests.rs
│   │   │   │   └── identity_and_owner.rs
│   │   │   ├── completion_guard/
│   │   │   │   ├── completion_context.rs
│   │   │   │   ├── completion_postgres.rs
│   │   │   │   ├── completion_postgres_snapshot_tests.rs
│   │   │   │   ├── completion_postgres_terminal_sync_tests.rs
│   │   │   │   ├── replay_hold_tests.rs
│   │   │   │   ├── runtime_database_test_support.rs
│   │   │   │   └── span_tests.rs
│   │   │   ├── completion_postlude/
│   │   │   │   ├── prelude_lifecycle/
│   │   │   │   │   ├── receipt_fallback_tests.rs
│   │   │   │   │   ├── settlement_pg_tests.rs
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── channel_episode_scope.rs
│   │   │   │   ├── channel_writeback.rs
│   │   │   │   ├── contracts.rs
│   │   │   │   ├── legacy_summary.rs
│   │   │   │   ├── legacy_summary_tests.rs
│   │   │   │   ├── prelude_lifecycle.rs
│   │   │   │   └── scheduled_completion_tests.rs
│   │   │   ├── entry_abort_cold_error_tests/
│   │   │   │   └── provider_failure_tests.rs
│   │   │   ├── finalize_epilogue/
│   │   │   │   └── r1_transition_busy_tests.rs
│   │   │   ├── followup_requeue/
│   │   │   │   ├── attempt.rs
│   │   │   │   ├── draft_kickoff_tests.rs
│   │   │   │   ├── draft_release.rs
│   │   │   │   └── preparation_notice.rs
│   │   │   ├── headless_delivery/
│   │   │   │   ├── durable_outbox.rs
│   │   │   │   ├── intake_outbox_argument.rs
│   │   │   │   ├── observation_tests.rs
│   │   │   │   ├── outcome.rs
│   │   │   │   └── production_seam_tests.rs
│   │   │   ├── recovery_text/
│   │   │   │   └── replay.rs
│   │   │   ├── retry_state/
│   │   │   │   ├── delivery_rewind.rs
│   │   │   │   └── replay.rs
│   │   │   ├── runtime_handoff_loop/
│   │   │   │   ├── codex_replacement_fixture_test_support.rs
│   │   │   │   ├── codex_replacement_tests.rs
│   │   │   │   ├── gateway_ready_hook_test_support.rs
│   │   │   │   ├── guarded_save.rs
│   │   │   │   ├── handoff_fixture_test_support.rs
│   │   │   │   ├── herdr_owner_tests.rs
│   │   │   │   ├── read_error_fallback_test_support.rs
│   │   │   │   ├── tests.rs
│   │   │   │   └── watcher_handoff.rs
│   │   │   ├── status_panel/
│   │   │   │   ├── provider_failure.rs
│   │   │   │   ├── purge.rs
│   │   │   │   └── singleton.rs
│   │   │   ├── stream_loop/
│   │   │   │   ├── content_arms/
│   │   │   │   │   ├── provider_error_presentation.rs
│   │   │   │   │   ├── tui_error_classification.rs
│   │   │   │   │   └── types.rs
│   │   │   │   ├── tool_arms/
│   │   │   │   │   ├── authority.rs
│   │   │   │   │   ├── authority_tests.rs
│   │   │   │   │   ├── session_activity.rs
│   │   │   │   │   ├── task_notification.rs
│   │   │   │   │   └── types.rs
│   │   │   │   ├── content_arms.rs
│   │   │   │   ├── exit_reconcile.rs
│   │   │   │   ├── expected_identity.rs
│   │   │   │   ├── expected_identity_tests.rs
│   │   │   │   ├── message_conversion.rs
│   │   │   │   ├── provider_recovery.rs
│   │   │   │   ├── rewind_owner_tests.rs
│   │   │   │   ├── tool_arms.rs
│   │   │   │   └── types.rs
│   │   │   ├── stream_tick/
│   │   │   │   ├── reclaim/
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── body_footer_rollover_tests.rs
│   │   │   │   ├── footer_retirement_raw_history_tests.rs
│   │   │   │   ├── guarded_persist.rs
│   │   │   │   ├── guarded_persist_tests.rs
│   │   │   │   ├── lock_liveness_tests.rs
│   │   │   │   ├── o_adoption_tests.rs
│   │   │   │   ├── o_panel.rs
│   │   │   │   ├── o_tool_activity_tests.rs
│   │   │   │   ├── output.rs
│   │   │   │   ├── provider_output_guard_test_support.rs
│   │   │   │   ├── reclaim.rs
│   │   │   │   ├── rollover_guard.rs
│   │   │   │   ├── routine_stream_tests.rs
│   │   │   │   └── runtime.rs
│   │   │   ├── terminal_controller_cutover/
│   │   │   │   └── o_body.rs
│   │   │   ├── terminal_outcome_delivery/
│   │   │   │   ├── delivery_epilogue_tests/
│   │   │   │   │   ├── recovery_retry_guard_tests/
│   │   │   │   │   │   ├── replay_turn_tests.rs
│   │   │   │   │   │   └── turn_mode_retry_tests.rs
│   │   │   │   │   ├── rowless_receipt_tests/
│   │   │   │   │   │   ├── background_child_ordering_tests.rs
│   │   │   │   │   │   ├── o_after_done_chain_tests.rs
│   │   │   │   │   │   ├── o_stream_regression_tests.rs
│   │   │   │   │   │   ├── pg_tests.rs
│   │   │   │   │   │   └── preloop_cleanup_tests.rs
│   │   │   │   │   ├── codex_empty_tests.rs
│   │   │   │   │   ├── o_done_reaction_tests.rs
│   │   │   │   │   ├── preparation_hold_tests.rs
│   │   │   │   │   ├── provider_failure_tests.rs
│   │   │   │   │   ├── recovery_retry_guard_tests.rs
│   │   │   │   │   ├── rest_delivery_tests.rs
│   │   │   │   │   ├── routine_presentation_tests.rs
│   │   │   │   │   ├── rowless_receipt_tests.rs
│   │   │   │   │   ├── settled_delivery_tests.rs
│   │   │   │   │   └── turn_mode_anchor_tests.rs
│   │   │   │   ├── empty_response_recovery/
│   │   │   │   │   ├── guidance.rs
│   │   │   │   │   ├── handler.rs
│   │   │   │   │   └── output_growth_test_support.rs
│   │   │   │   ├── busy_followup_retry.rs
│   │   │   │   ├── cancel_prompt_replace.rs
│   │   │   │   ├── cancelled_body_retirement_tests.rs
│   │   │   │   ├── completion_proof.rs
│   │   │   │   ├── contracts.rs
│   │   │   │   ├── delivery_epilogue.rs
│   │   │   │   ├── delivery_epilogue_test_support.rs
│   │   │   │   ├── delivery_epilogue_tests.rs
│   │   │   │   ├── empty_response_recovery.rs
│   │   │   │   ├── foreign_o_settlement_tests.rs
│   │   │   │   ├── foreign_terminal_handoff.rs
│   │   │   │   ├── prompt_too_long_guidance.rs
│   │   │   │   ├── queue_retry_silence.rs
│   │   │   │   ├── recovery_retry.rs
│   │   │   │   ├── recovery_retry_guard_test_support.rs
│   │   │   │   ├── rowless_receipt.rs
│   │   │   │   └── rowless_receipt_test_support.rs
│   │   │   ├── tmux_runtime/
│   │   │   │   ├── claude_stop_delivery.rs
│   │   │   │   ├── claude_stop_identity.rs
│   │   │   │   ├── claude_stop_pane.rs
│   │   │   │   ├── claude_stop_pane_tests.rs
│   │   │   │   ├── codex_stop_delivery.rs
│   │   │   │   ├── codex_stop_delivery_cut_tests.rs
│   │   │   │   ├── codex_stop_delivery_hook_test_support.rs
│   │   │   │   ├── codex_stop_delivery_test_support.rs
│   │   │   │   ├── codex_stop_delivery_tests.rs
│   │   │   │   ├── codex_stop_idle_evidence.rs
│   │   │   │   ├── codex_stop_idle_evidence_tests.rs
│   │   │   │   ├── herdr_http_cancel_tests.rs
│   │   │   │   ├── herdr_stop_pane_tests.rs
│   │   │   │   ├── interrupt_policy.rs
│   │   │   │   ├── judged_stop.rs
│   │   │   │   ├── judged_stop_test_support.rs
│   │   │   │   ├── judged_stop_tests.rs
│   │   │   │   ├── native_stop.rs
│   │   │   │   ├── native_stop_contract_tests.rs
│   │   │   │   ├── native_stop_gate_tests.rs
│   │   │   │   ├── native_stop_identity_tests.rs
│   │   │   │   ├── native_stop_ownership_tests.rs
│   │   │   │   ├── native_stop_probe_test_support.rs
│   │   │   │   ├── owned_input_stop.rs
│   │   │   │   ├── pid_exit.rs
│   │   │   │   ├── process_backend_cancel.rs
│   │   │   │   ├── process_force_kill_tests.rs
│   │   │   │   ├── process_table.rs
│   │   │   │   ├── session_stop.rs
│   │   │   │   ├── session_stop_hook_test_support.rs
│   │   │   │   ├── session_stop_tests.rs
│   │   │   │   ├── stop_host.rs
│   │   │   │   ├── stop_host_fixture_test_support.rs
│   │   │   │   └── stop_host_tests.rs
│   │   │   ├── activity_heartbeat.rs
│   │   │   ├── before_start_stop.rs
│   │   │   ├── before_start_stop_clear_order_tests.rs
│   │   │   ├── before_start_stop_disk_gate_tests.rs
│   │   │   ├── before_start_stop_hook_test_support.rs
│   │   │   ├── before_start_stop_o_reply_tests.rs
│   │   │   ├── before_start_stop_policy_tests.rs
│   │   │   ├── before_start_stop_protected_tests.rs
│   │   │   ├── before_start_stop_reconcile_tests.rs
│   │   │   ├── before_start_stop_retry_tests.rs
│   │   │   ├── before_start_stop_tail_tests.rs
│   │   │   ├── before_start_stop_tests.rs
│   │   │   ├── body_mutation_telemetry.rs
│   │   │   ├── body_mutation_telemetry_tests.rs
│   │   │   ├── bridge_entry_persist.rs
│   │   │   ├── bridge_latency_spans.rs
│   │   │   ├── cancel_backstop_test_support.rs
│   │   │   ├── cancel_finalize_policy.rs
│   │   │   ├── chunk_compose.rs
│   │   │   ├── chunk_compose_tests.rs
│   │   │   ├── completion_guard.rs
│   │   │   ├── completion_postlude.rs
│   │   │   ├── context.rs
│   │   │   ├── context_window.rs
│   │   │   ├── current_message_anchor.rs
│   │   │   ├── early_tui_completion.rs
│   │   │   ├── entry_abort_cold_error_tests.rs
│   │   │   ├── entry_abort_fixture_test_support.rs
│   │   │   ├── entry_abort_mailbox_tests.rs
│   │   │   ├── finalize_epilogue.rs
│   │   │   ├── followup_requeue.rs
│   │   │   ├── footer_retirement_tests.rs
│   │   │   ├── guards.rs
│   │   │   ├── headless_delivery.rs
│   │   │   ├── memory_lifecycle.rs
│   │   │   ├── mod.rs
│   │   │   ├── native_input.rs
│   │   │   ├── output_lifecycle.rs
│   │   │   ├── panel_lifecycle.rs
│   │   │   ├── panel_mode_hook_test_support.rs
│   │   │   ├── post_loop_finalize.rs
│   │   │   ├── recall_feedback.rs
│   │   │   ├── recovery_text.rs
│   │   │   ├── recovery_text_snapshot_tests.rs
│   │   │   ├── replay_policy.rs
│   │   │   ├── response_delivery.rs
│   │   │   ├── resume_pin_hook_test_support.rs
│   │   │   ├── resume_pin_tests.rs
│   │   │   ├── retry_prompt_store.rs
│   │   │   ├── retry_state.rs
│   │   │   ├── runtime_handoff_loop.rs
│   │   │   ├── session_row_writer.rs
│   │   │   ├── single_message_footer.rs
│   │   │   ├── skill_usage.rs
│   │   │   ├── stale_resume.rs
│   │   │   ├── status_panel.rs
│   │   │   ├── status_panel_tests.rs
│   │   │   ├── stream_loop.rs
│   │   │   ├── stream_receiver.rs
│   │   │   ├── stream_tick.rs
│   │   │   ├── stream_trace_test_support.rs
│   │   │   ├── streaming_edit_text.rs
│   │   │   ├── task_notification_lifecycle.rs
│   │   │   ├── terminal_controller_cutover.rs
│   │   │   ├── terminal_delivery.rs
│   │   │   ├── terminal_outcome_delivery.rs
│   │   │   ├── terminal_receipt_tests.rs
│   │   │   ├── thinking.rs
│   │   │   ├── tmux_runtime.rs
│   │   │   ├── tmux_runtime_tests.rs
│   │   │   ├── turn_analytics.rs
│   │   │   ├── two_message_panel.rs
│   │   │   ├── watcher_handoff.rs
│   │   │   └── watcher_orphan_cleanup.rs
│   │   ├── turn_finalizer/
│   │   │   ├── cleanup/
│   │   │   │   ├── already_finalized.rs
│   │   │   │   └── terminal_release.rs
│   │   │   ├── episode/
│   │   │   │   ├── claim_rejection.rs
│   │   │   │   ├── row_retirement.rs
│   │   │   │   ├── row_retirement_admission_tests.rs
│   │   │   │   └── row_retirement_tests.rs
│   │   │   ├── finalize/
│   │   │   │   └── tests/
│   │   │   │       └── residue_tests.rs
│   │   │   ├── actor_state.rs
│   │   │   ├── cleanup.rs
│   │   │   ├── completion_admission.rs
│   │   │   ├── completion_admission_actor.rs
│   │   │   ├── completion_admission_codex_tests.rs
│   │   │   ├── completion_signal.rs
│   │   │   ├── delivery_lease.rs
│   │   │   ├── episode.rs
│   │   │   ├── finalize.rs
│   │   │   ├── finalize_context.rs
│   │   │   ├── guarded_finish_residue.rs
│   │   │   ├── native_abstain.rs
│   │   │   ├── native_binding.rs
│   │   │   ├── native_binding_hook_test_support.rs
│   │   │   ├── native_binding_tests.rs
│   │   │   ├── native_completion.rs
│   │   │   ├── native_completion_hook_test_support.rs
│   │   │   ├── native_completion_tests.rs
│   │   │   ├── native_completion_work_tests.rs
│   │   │   ├── native_input_tests.rs
│   │   │   ├── native_key_tests.rs
│   │   │   ├── native_memo_port_tests.rs
│   │   │   ├── native_policy.rs
│   │   │   ├── native_prepare.rs
│   │   │   ├── native_read_hook_test_support.rs
│   │   │   ├── native_receipt_tests.rs
│   │   │   ├── native_restore.rs
│   │   │   ├── native_restore_gc_tests.rs
│   │   │   ├── native_supply.rs
│   │   │   ├── native_terminal.rs
│   │   │   ├── native_terminal_tests.rs
│   │   │   ├── operator_release.rs
│   │   │   ├── policy_commit.rs
│   │   │   ├── reconcile.rs
│   │   │   ├── terminal_handler.rs
│   │   │   ├── test_support.rs
│   │   │   └── watcher_backstop.rs
│   │   ├── turn_lease/
│   │   │   └── registry.rs
│   │   ├── turn_presence/
│   │   │   ├── activity/
│   │   │   │   ├── unbound/
│   │   │   │   │   ├── binding_metadata.rs
│   │   │   │   │   ├── binding_metadata_tests.rs
│   │   │   │   │   ├── canonical_target.rs
│   │   │   │   │   ├── clear_owner_race_tests.rs
│   │   │   │   │   ├── collection_publication_tests.rs
│   │   │   │   │   ├── completed_scheduled.rs
│   │   │   │   │   ├── cross_runtime_owner_e2e_tests.rs
│   │   │   │   │   ├── cross_runtime_owners.rs
│   │   │   │   │   ├── cross_runtime_owners_tests.rs
│   │   │   │   │   ├── dormancy_hook_test_support.rs
│   │   │   │   │   ├── dormancy_tests.rs
│   │   │   │   │   ├── effect_read_defer_tests.rs
│   │   │   │   │   ├── herdr_bound.rs
│   │   │   │   │   ├── herdr_bound_tests.rs
│   │   │   │   │   ├── herdr_chain_tests.rs
│   │   │   │   │   ├── herdr_unsent_retire_tests.rs
│   │   │   │   │   ├── hold_leaf.rs
│   │   │   │   │   ├── hold_leaf_log_tests.rs
│   │   │   │   │   ├── inflight_bound.rs
│   │   │   │   │   ├── inflight_bound_tests.rs
│   │   │   │   │   ├── inflight_diagnostics.rs
│   │   │   │   │   ├── inflight_identity.rs
│   │   │   │   │   ├── inflight_identity_tests.rs
│   │   │   │   │   ├── legacy_divergence.rs
│   │   │   │   │   ├── legacy_divergence_entry_tests.rs
│   │   │   │   │   ├── legacy_divergence_tests.rs
│   │   │   │   │   ├── live.rs
│   │   │   │   │   ├── live_fixture_test_support.rs
│   │   │   │   │   ├── live_owner_nonce_tests.rs
│   │   │   │   │   ├── live_owner_tests.rs
│   │   │   │   │   ├── live_ownership.rs
│   │   │   │   │   ├── live_publication.rs
│   │   │   │   │   ├── live_review_tests.rs
│   │   │   │   │   ├── live_snapshot_hook_test_support.rs
│   │   │   │   │   ├── live_snapshot_tests.rs
│   │   │   │   │   ├── live_tests.rs
│   │   │   │   │   ├── midread_owner_tests.rs
│   │   │   │   │   ├── newlive_ownership_file_tests.rs
│   │   │   │   │   ├── publication_hook_test_support.rs
│   │   │   │   │   ├── receipt_tests.rs
│   │   │   │   │   ├── retired_codex_runtime_marker_tests.rs
│   │   │   │   │   ├── retired_unplaced_tests.rs
│   │   │   │   │   ├── routine_owner.rs
│   │   │   │   │   ├── routine_owner_tests.rs
│   │   │   │   │   ├── routine_registered_receipt_tests.rs
│   │   │   │   │   ├── session_hosts_reload_tests.rs
│   │   │   │   │   ├── stale_binding_tests.rs
│   │   │   │   │   ├── superseded_measurement_tests.rs
│   │   │   │   │   ├── unit_tests.rs
│   │   │   │   │   └── watcher_runtime_tests.rs
│   │   │   │   ├── claude_activity.rs
│   │   │   │   ├── claude_activity_b1_tests.rs
│   │   │   │   ├── claude_activity_leaf_tests.rs
│   │   │   │   ├── claude_activity_p2_tests.rs
│   │   │   │   ├── claude_activity_tests.rs
│   │   │   │   ├── closed_boundary.rs
│   │   │   │   ├── effect_reads.rs
│   │   │   │   ├── effect_reads_tests.rs
│   │   │   │   ├── effort_restart.rs
│   │   │   │   ├── effort_restart_baseline_tests.rs
│   │   │   │   ├── effort_restart_tests.rs
│   │   │   │   ├── native_input.rs
│   │   │   │   ├── notice_identity.rs
│   │   │   │   ├── tail.rs
│   │   │   │   ├── tail_switch_tests.rs
│   │   │   │   ├── tail_switch_unbound_tests.rs
│   │   │   │   ├── tail_tests.rs
│   │   │   │   └── unbound.rs
│   │   │   ├── activity_tests/
│   │   │   │   ├── effect_tests.rs
│   │   │   │   ├── large_tests.rs
│   │   │   │   ├── local_control_tests.rs
│   │   │   │   └── native_input_tests.rs
│   │   │   ├── activity.rs
│   │   │   ├── activity_fixture_test_support.rs
│   │   │   ├── activity_notice_tests.rs
│   │   │   ├── activity_observation_hook_test_support.rs
│   │   │   ├── activity_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── operator_notice.rs
│   │   │   ├── operator_notice_tests.rs
│   │   │   ├── supervisor.rs
│   │   │   ├── supervisor_deadline_tests.rs
│   │   │   ├── supervisor_fixture_test_support.rs
│   │   │   ├── supervisor_injected_tests.rs
│   │   │   ├── supervisor_notice_tests.rs
│   │   │   ├── supervisor_reader_notice_tests.rs
│   │   │   ├── supervisor_tests.rs
│   │   │   ├── supervisor_worker_tests.rs
│   │   │   ├── typing_indicator.rs
│   │   │   ├── unknown_notice.rs
│   │   │   ├── unknown_notice_settle_test_support.rs
│   │   │   ├── unknown_notice_store.rs
│   │   │   └── unknown_notice_tests.rs
│   │   ├── turn_view_reconciler/
│   │   │   ├── orphan_sweep/
│   │   │   │   └── intake.rs
│   │   │   ├── anchor_completion.rs
│   │   │   ├── api.rs
│   │   │   ├── apply.rs
│   │   │   ├── injected.rs
│   │   │   ├── orphan_sweep.rs
│   │   │   ├── previous_v3_reader_tests.rs
│   │   │   ├── queue_repair.rs
│   │   │   ├── reaction_hook_test_support.rs
│   │   │   ├── reaction_set.rs
│   │   │   ├── resolution.rs
│   │   │   ├── store.rs
│   │   │   └── tests.rs
│   │   ├── watchers/
│   │   │   ├── lifecycle/
│   │   │   │   ├── activity.rs
│   │   │   │   ├── claims.rs
│   │   │   │   ├── claims_host_tests.rs
│   │   │   │   ├── claude_restore.rs
│   │   │   │   ├── liveness.rs
│   │   │   │   ├── liveness_tests.rs
│   │   │   │   ├── n3bc_restore_tests.rs
│   │   │   │   ├── n4d2_boundary_tests.rs
│   │   │   │   ├── output_policy.rs
│   │   │   │   ├── ready_failure.rs
│   │   │   │   ├── ready_failure_pg_tests.rs
│   │   │   │   ├── recovery_markers.rs
│   │   │   │   ├── restore.rs
│   │   │   │   ├── restore_core.rs
│   │   │   │   ├── restore_hook_test_support.rs
│   │   │   │   ├── restore_legacy_tests.rs
│   │   │   │   ├── restore_mapping.rs
│   │   │   │   ├── restore_retry.rs
│   │   │   │   ├── restore_support.rs
│   │   │   │   ├── restore_tests.rs
│   │   │   │   ├── resume_companion_restore_tests.rs
│   │   │   │   ├── tests.rs
│   │   │   │   ├── watch_host.rs
│   │   │   │   ├── watch_host_tests.rs
│   │   │   │   ├── watcher_install_fixture_tests.rs
│   │   │   │   └── watcher_install_process_test_support.rs
│   │   │   ├── codex_tui_restore.rs
│   │   │   ├── dispatched_origin_ghost.rs
│   │   │   ├── dispatched_origin_ghost_tests.rs
│   │   │   ├── lifecycle.rs
│   │   │   └── lifecycle_decision.rs
│   │   ├── zombie_foreground_release/
│   │   │   ├── cancel_backstop_test_support.rs
│   │   │   └── cancel_backstop_tests.rs
│   │   ├── abandon_request_store.rs
│   │   ├── adk_session.rs
│   │   ├── adk_session_selector.rs
│   │   ├── admin_host_guard.rs
│   │   ├── admin_host_guard_tests.rs
│   │   ├── admin_host_guard_verified_reset_tests.rs
│   │   ├── agent_handoff.rs
│   │   ├── agentdesk_config.rs
│   │   ├── agentdesk_config_snapshot_tests.rs
│   │   ├── agentdesk_memory_tests.rs
│   │   ├── answer_flush_barrier.rs
│   │   ├── bot_runtime.rs
│   │   ├── bot_settings_state.rs
│   │   ├── busy_followup_retry_store.rs
│   │   ├── catch_up.rs
│   │   ├── codex_absence.rs
│   │   ├── compact_turn_authority.rs
│   │   ├── completion_footer_metadata.rs
│   │   ├── decision_forums.rs
│   │   ├── decision_forums_tests.rs
│   │   ├── delegation_card.rs
│   │   ├── delete_ownership.rs
│   │   ├── delivery_lease_cell.rs
│   │   ├── delivery_lease_key.rs
│   │   ├── destructive_cancel_capture.rs
│   │   ├── destructive_cancel_gate.rs
│   │   ├── discord_io.rs
│   │   ├── dispatch_policy.rs
│   │   ├── dl_herdr_terminate_test_host.rs
│   │   ├── dl_herdr_terminate_unix_test_host.rs
│   │   ├── dl_misc_test_host.rs
│   │   ├── dl_misc_unix_test_host.rs
│   │   ├── dl_recovery_engine_test_host.rs
│   │   ├── dl_recovery_engine_unix_test_host.rs
│   │   ├── dl_tmux_watcher_test_host.rs
│   │   ├── dl_tmux_watcher_unix_test_host.rs
│   │   ├── dl_turn_bridge_test_host.rs
│   │   ├── dl_turn_bridge_unix_test_host.rs
│   │   ├── dl_turn_finalizer_test_host.rs
│   │   ├── dl_turn_finalizer_unix_test_host.rs
│   │   ├── dl_turn_presence_test_host.rs
│   │   ├── dl_turn_presence_unix_test_host.rs
│   │   ├── e2e_control.rs
│   │   ├── execution_identity.rs
│   │   ├── footer_retirement.rs
│   │   ├── footer_retirement_boot_tests.rs
│   │   ├── formatting.rs
│   │   ├── gateway.rs
│   │   ├── gateway_lease_diagnostics.rs
│   │   ├── gateway_lease_diagnostics_tests.rs
│   │   ├── gateway_queue_owner.rs
│   │   ├── gateway_tenure.rs
│   │   ├── health.rs
│   │   ├── herdr_owner_port.rs
│   │   ├── herdr_terminate.rs
│   │   ├── herdr_terminate_exit_tests.rs
│   │   ├── herdr_terminate_route_tests.rs
│   │   ├── herdr_terminate_tests.rs
│   │   ├── herdr_termination_rig_test_support.rs
│   │   ├── host_defer_gate.rs
│   │   ├── host_defer_gate_fixture_test_support.rs
│   │   ├── host_defer_gate_tests.rs
│   │   ├── host_key_derivation.rs
│   │   ├── host_key_derivation_test_support.rs
│   │   ├── host_key_derivation_tests.rs
│   │   ├── host_liveness.rs
│   │   ├── host_teardown_fixture_test_host.rs
│   │   ├── host_teardown_gate.rs
│   │   ├── http.rs
│   │   ├── id_bridge.rs
│   │   ├── idle_detector.rs
│   │   ├── idle_relay_drift.rs
│   │   ├── inflight.rs
│   │   ├── inflight_heartbeat_sweeper.rs
│   │   ├── inject_disposition.rs
│   │   ├── inject_disposition_test_support.rs
│   │   ├── inject_disposition_tests.rs
│   │   ├── internal_api.rs
│   │   ├── jsonl_watcher.rs
│   │   ├── krx_claude_tests.rs
│   │   ├── krx_claude_unix_tests.rs
│   │   ├── krx_config_tests.rs
│   │   ├── krx_session_host_test_host.rs
│   │   ├── krx_tui_o_test_host.rs
│   │   ├── live_bridge.rs
│   │   ├── mailbox_finish.rs
│   │   ├── mailbox_ops.rs
│   │   ├── mailbox_probe.rs
│   │   ├── mailbox_stop.rs
│   │   ├── mcp_credential_watcher.rs
│   │   ├── metrics.rs
│   │   ├── mod.rs
│   │   ├── model_catalog.rs
│   │   ├── model_picker_interaction.rs
│   │   ├── monitoring_status.rs
│   │   ├── monitoring_status_inline_tests.rs
│   │   ├── org_schema.rs
│   │   ├── org_writer.rs
│   │   ├── placeholder_cleanup.rs
│   │   ├── placeholder_controller.rs
│   │   ├── placeholder_sweeper.rs
│   │   ├── queue_dispatch.rs
│   │   ├── queue_exit.rs
│   │   ├── queue_io.rs
│   │   ├── queue_marker.rs
│   │   ├── queue_overflow_dlq.rs
│   │   ├── queue_reactions.rs
│   │   ├── queued_placeholders_store.rs
│   │   ├── reaction_cleanup.rs
│   │   ├── reaction_lifecycle.rs
│   │   ├── readopted_mailbox_ledger.rs
│   │   ├── receipt_settle.rs
│   │   ├── receipt_settle_boot_tests.rs
│   │   ├── receipt_settle_tests.rs
│   │   ├── recovery_engine.rs
│   │   ├── recovery_known_ids.rs
│   │   ├── relay_coord.rs
│   │   ├── relay_coord_tests.rs
│   │   ├── relay_health.rs
│   │   ├── relay_owner_observability.rs
│   │   ├── relay_recovery.rs
│   │   ├── relay_recovery_auto_heal_apply.rs
│   │   ├── relay_recovery_auto_heal_attempts.rs
│   │   ├── relay_recovery_auto_heal_confirm.rs
│   │   ├── relay_recovery_circuit_alert_producer.rs
│   │   ├── relay_recovery_circuit_breaker.rs
│   │   ├── relay_recovery_circuit_evidence_tests.rs
│   │   ├── relay_recovery_completion_footer.rs
│   │   ├── relay_recovery_leaked_row_sweep.rs
│   │   ├── relay_recovery_reattach_apply.rs
│   │   ├── replace_outcome_policy.rs
│   │   ├── replay_policy.rs
│   │   ├── response_sanitizer.rs
│   │   ├── restart_mode.rs
│   │   ├── restart_report.rs
│   │   ├── router_ports.rs
│   │   ├── routine_presentation.rs
│   │   ├── runtime_bootstrap.rs
│   │   ├── runtime_store.rs
│   │   ├── runtime_store_atomic_write_tests.rs
│   │   ├── runtime_store_checkpoint_lock_tests.rs
│   │   ├── scheduled_turn.rs
│   │   ├── scheduled_turn_restart_tests.rs
│   │   ├── scheduled_turn_tests.rs
│   │   ├── semantic_boundaries.rs
│   │   ├── session_banner.rs
│   │   ├── session_canonical_identity.rs
│   │   ├── session_identity.rs
│   │   ├── session_idle_cleanup.rs
│   │   ├── session_idle_cleanup_tests.rs
│   │   ├── session_locator.rs
│   │   ├── session_locator_fixture_test_support.rs
│   │   ├── session_locator_pg_tests.rs
│   │   ├── session_notice.rs
│   │   ├── session_notice_delivery.rs
│   │   ├── session_relay_sink.rs
│   │   ├── session_runtime.rs
│   │   ├── session_status_hook.rs
│   │   ├── session_transition.rs
│   │   ├── session_transition_tests.rs
│   │   ├── settings.rs
│   │   ├── shared_data.rs
│   │   ├── shared_memory.rs
│   │   ├── shared_state.rs
│   │   ├── shared_state_rest_hook_test_support.rs
│   │   ├── sidecar_interaction.rs
│   │   ├── single_message_panel.rs
│   │   ├── single_message_panel_tests.rs
│   │   ├── skills_scan.rs
│   │   ├── stall_recovery.rs
│   │   ├── standby_relay.rs
│   │   ├── startup_reclaim.rs
│   │   ├── status_panel_orphan_store.rs
│   │   ├── status_panel_orphan_store_tests.rs
│   │   ├── status_panel_singleton_store.rs
│   │   ├── status_panel_transition_v2.rs
│   │   ├── streaming_finalizer.rs
│   │   ├── subagent_notification_card.rs
│   │   ├── synthetic_headless_message_id.rs
│   │   ├── task_supervisor.rs
│   │   ├── terminal_coordinate.rs
│   │   ├── terminal_delivery_custody.rs
│   │   ├── test_fixtures.rs
│   │   ├── tmux.rs
│   │   ├── tmux_error_detect.rs
│   │   ├── tmux_kill_policy.rs
│   │   ├── tmux_lifecycle.rs
│   │   ├── tmux_output_stream.rs
│   │   ├── tmux_overload_retry.rs
│   │   ├── tmux_reaper.rs
│   │   ├── tmux_reattach_offsets.rs
│   │   ├── tmux_restart_handoff.rs
│   │   ├── tmux_restart_handoff_mailbox_tests.rs
│   │   ├── tmux_restart_handoff_retirement_await_tests.rs
│   │   ├── tmux_session_files.rs
│   │   ├── tmux_watcher.rs
│   │   ├── tmux_watcher_registry.rs
│   │   ├── tmux_watcher_registry_restore_tests.rs
│   │   ├── tui_direct_pending_start.rs
│   │   ├── tui_prompt_relay.rs
│   │   ├── tui_task_card.rs
│   │   ├── turn_completion_events.rs
│   │   ├── turn_end_summary.rs
│   │   ├── turn_end_summary_tests.rs
│   │   ├── turn_end_wip_warning.rs
│   │   ├── turn_finalizer.rs
│   │   ├── turn_lease.rs
│   │   ├── turn_lease_observation_tests.rs
│   │   ├── turn_lease_tests.rs
│   │   ├── turn_teardown_clearance.rs
│   │   ├── turn_teardown_clearance_tests.rs
│   │   ├── turn_view_reconciler.rs
│   │   ├── watcher_summary_authority_tests.rs
│   │   └── zombie_foreground_release.rs
│   ├── discord_config_audit/
│   │   ├── bot_settings.rs
│   │   ├── db_agents.rs
│   │   └── legacy_bot.rs
│   ├── dispatch_gate/
│   │   ├── auth_profiles/
│   │   │   └── selection_tests.rs
│   │   └── auth_profiles.rs
│   ├── dispatched_sessions/
│   │   ├── force_kill/
│   │   │   └── retry_wake_tests.rs
│   │   ├── herdr_kill/
│   │   │   └── effects.rs
│   │   ├── hosted_cleanup/
│   │   │   ├── thread_gc/
│   │   │   │   └── tests_pg.rs
│   │   │   └── thread_gc.rs
│   │   ├── canonical_identity.rs
│   │   ├── current_key.rs
│   │   ├── force_kill.rs
│   │   ├── herdr_kill.rs
│   │   ├── herdr_probe_tests.rs
│   │   ├── hook.rs
│   │   ├── hosted_cleanup.rs
│   │   ├── idle_candidates.rs
│   │   ├── listing.rs
│   │   ├── listing_tests.rs
│   │   ├── output.rs
│   │   ├── raw_alias_pg_tests.rs
│   │   ├── resume_fence_api_tests.rs
│   │   └── tmux_cleanup.rs
│   ├── dispatches/
│   │   ├── discord_delivery/
│   │   │   ├── guard.rs
│   │   │   ├── mod.rs
│   │   │   ├── orchestration.rs
│   │   │   ├── owner_snapshot_tests.rs
│   │   │   ├── owner_tests.rs
│   │   │   ├── thread_reuse.rs
│   │   │   └── transport.rs
│   │   ├── wait_queue/
│   │   │   └── test_support.rs
│   │   ├── cluster_hooks.rs
│   │   ├── command_bot_launch.rs
│   │   ├── dtos.rs
│   │   ├── http_outbound.rs
│   │   ├── mod.rs
│   │   ├── notify_recovery.rs
│   │   ├── outbox_claiming.rs
│   │   ├── outbox_pressure.rs
│   │   ├── outbox_pressure_tests.rs
│   │   ├── outbox_queue.rs
│   │   ├── outbox_queue_replay_tests.rs
│   │   ├── outbox_route.rs
│   │   ├── result_header.rs
│   │   ├── routing_constraint.rs
│   │   ├── thread_archive_defer.rs
│   │   ├── thread_reuse.rs
│   │   └── wait_queue.rs
│   ├── engine_runtime/
│   │   ├── health_port/
│   │   │   ├── headless_turn.rs
│   │   │   ├── owner_input.rs
│   │   │   ├── queue_cancel.rs
│   │   │   ├── registry.rs
│   │   │   ├── resume_runtime.rs
│   │   │   ├── routine_process.rs
│   │   │   ├── slot_reset.rs
│   │   │   ├── stale_sweep.rs
│   │   │   └── turn_stop.rs
│   │   ├── relay_state/
│   │   │   └── coord.rs
│   │   ├── health_port.rs
│   │   ├── legacy_state.rs
│   │   ├── mod.rs
│   │   ├── relay_state.rs
│   │   └── session.rs
│   ├── git/
│   │   ├── branch_resolver.rs
│   │   ├── commit_resolver.rs
│   │   ├── mod.rs
│   │   ├── remote.rs
│   │   ├── repo_resolver.rs
│   │   ├── repo_resolver_snapshot_tests.rs
│   │   ├── runner.rs
│   │   ├── test_origin_fixture.rs
│   │   └── worktree_resolver.rs
│   ├── hang_forensics/
│   │   └── tests/
│   │       └── mod.rs
│   ├── health_diagnostics/
│   │   ├── pg_wire_proxy_tests.rs
│   │   ├── request_batch.rs
│   │   ├── request_batch_pg_tests.rs
│   │   ├── request_batch_tests.rs
│   │   └── session_state.rs
│   ├── herdr_launch/
│   │   ├── clear_epoch/
│   │   │   ├── launch_pg_tests.rs
│   │   │   ├── projection_tests.rs
│   │   │   ├── test_support.rs
│   │   │   └── tests.rs
│   │   ├── retired_hold/
│   │   │   └── tests.rs
│   │   ├── runtime_marker/
│   │   │   └── tests.rs
│   │   ├── clear_epoch.rs
│   │   ├── codex_resume.rs
│   │   ├── owner_port.rs
│   │   ├── policy.rs
│   │   ├── policy_tests.rs
│   │   ├── prepared.rs
│   │   ├── restart_resume_pg_tests.rs
│   │   ├── retire.rs
│   │   ├── retired_hold.rs
│   │   ├── runtime_marker.rs
│   │   ├── unplaced.rs
│   │   └── unplaced_tests.rs
│   ├── herdr_launch_tests/
│   │   ├── retired_hold_tests.rs
│   │   └── runtime_marker_launch_tests.rs
│   ├── imsg_reply/
│   │   ├── admission.rs
│   │   ├── agy_input.rs
│   │   ├── contract.rs
│   │   ├── episode.rs
│   │   └── mod.rs
│   ├── kakao/
│   │   ├── account.rs
│   │   ├── calendar.rs
│   │   ├── test_support.rs
│   │   ├── token_store.rs
│   │   └── transport_tests.rs
│   ├── kanban_cards/
│   │   └── entry_transactions.rs
│   ├── krx_config_tests/
│   │   ├── logging_filter_tests.rs
│   │   └── tmux_readiness_tests.rs
│   ├── krx_db_b_tests/
│   │   ├── auto_queue_dispatch_failure_tests.rs
│   │   ├── auto_queue_entries_tests.rs
│   │   ├── auto_queue_phase_gate_verdict_tests.rs
│   │   └── session_transcripts_clear_fence_tests.rs
│   ├── krx_db_tests/
│   │   ├── dispatched_sessions_authority_tests.rs
│   │   └── dispatches_outbox_delivery_tests.rs
│   ├── legacy_body_census/
│   │   ├── cache.rs
│   │   ├── collector.rs
│   │   ├── entry_tests.rs
│   │   ├── evaluation.rs
│   │   ├── evidence.rs
│   │   ├── history.rs
│   │   ├── manifest.rs
│   │   ├── mod.rs
│   │   ├── request_context.rs
│   │   ├── review_tests.rs
│   │   ├── transport.rs
│   │   ├── window.rs
│   │   ├── window_tests.rs
│   │   └── writer.rs
│   ├── maintenance/
│   │   ├── jobs/
│   │   │   ├── db_retention/
│   │   │   │   ├── image_retention.rs
│   │   │   │   ├── queue_and_dispatch.rs
│   │   │   │   ├── record_caps.rs
│   │   │   │   └── record_caps_reader_pg_tests.rs
│   │   │   ├── tmp_pipeline_sweep/
│   │   │   │   ├── cgb2.rs
│   │   │   │   └── runtime_results.rs
│   │   │   ├── db_retention.rs
│   │   │   ├── hang_dump_cleanup.rs
│   │   │   ├── memento_consolidation.rs
│   │   │   ├── mod.rs
│   │   │   ├── target_sweep.rs
│   │   │   ├── tmp_pipeline_sweep.rs
│   │   │   └── worktree_orphan_sweep.rs
│   │   ├── mod.rs
│   │   └── runtime_retention.rs
│   ├── manual_steer/
│   │   ├── action_handle.rs
│   │   ├── admission_intent.rs
│   │   ├── fixed_str.rs
│   │   ├── handle_value.rs
│   │   ├── operation.rs
│   │   └── record.rs
│   ├── mcp_config/
│   │   ├── antigravity.rs
│   │   └── antigravity_tests.rs
│   ├── memory/
│   │   ├── memento_anchor/
│   │   │   └── audit.rs
│   │   ├── local.rs
│   │   ├── memento.rs
│   │   ├── memento_anchor.rs
│   │   ├── memento_endpoint.rs
│   │   ├── memento_instance_tests.rs
│   │   ├── memento_scope.rs
│   │   ├── memento_scope_tests.rs
│   │   ├── memento_throttle.rs
│   │   ├── memento_transport.rs
│   │   ├── memento_writer_guard.rs
│   │   ├── memento_writer_tests.rs
│   │   ├── mod.rs
│   │   └── runtime_state.rs
│   ├── message_outbox/
│   │   ├── attachments.rs
│   │   ├── body_census.rs
│   │   ├── body_census_tests.rs
│   │   ├── diagnostics.rs
│   │   ├── identity.rs
│   │   ├── identity_tests.rs
│   │   ├── mentions.rs
│   │   ├── plain.rs
│   │   ├── plain_tests.rs
│   │   ├── routine_incident.rs
│   │   ├── session_notice.rs
│   │   └── source_registry.rs
│   ├── observability/
│   │   ├── emit/
│   │   │   └── test_support.rs
│   │   ├── events/
│   │   │   ├── capture_stress_tests.rs
│   │   │   ├── capture_tests.rs
│   │   │   ├── overflow_tests.rs
│   │   │   └── test_capture.rs
│   │   ├── emit.rs
│   │   ├── env_runtime_lock_tests.rs
│   │   ├── events.rs
│   │   ├── helpers.rs
│   │   ├── metrics.rs
│   │   ├── mod.rs
│   │   ├── pg_io.rs
│   │   ├── recovery_audit.rs
│   │   ├── relay_signal_alert.rs
│   │   ├── retention.rs
│   │   ├── session_inventory.rs
│   │   ├── test_support.rs
│   │   ├── turn_lifecycle.rs
│   │   ├── watcher_latency.rs
│   │   └── worker.rs
│   ├── onboarding/
│   │   ├── canonical_status_tests/
│   │   │   └── migration_value_pg_tests.rs
│   │   ├── channel.rs
│   │   ├── mod.rs
│   │   └── provider.rs
│   ├── opencode/
│   │   ├── server_launch.rs
│   │   └── streaming_entry.rs
│   ├── org_catalog/
│   │   ├── auth_projection.rs
│   │   └── document.rs
│   ├── pipeline_routes/
│   │   ├── stage_validation.rs
│   │   └── stage_validation_tests.rs
│   ├── platform/
│   │   ├── binary_resolver/
│   │   │   ├── grok.rs
│   │   │   ├── resolution.rs
│   │   │   ├── runtime_path.rs
│   │   │   └── windows_codex.rs
│   │   ├── session_host_label/
│   │   │   ├── production_probe_tests.rs
│   │   │   └── tests.rs
│   │   ├── tmux/
│   │   │   ├── instance_scope/
│   │   │   │   └── host_command_tests.rs
│   │   │   ├── liveness/
│   │   │   │   └── tests.rs
│   │   │   ├── session_inventory/
│   │   │   │   ├── real_tests.rs
│   │   │   │   ├── test_support.rs
│   │   │   │   └── unit_tests.rs
│   │   │   ├── availability.rs
│   │   │   ├── health_probe.rs
│   │   │   ├── instance_scope.rs
│   │   │   ├── liveness.rs
│   │   │   ├── session_identity.rs
│   │   │   ├── session_identity_tests.rs
│   │   │   └── session_inventory.rs
│   │   ├── binary_resolver.rs
│   │   ├── dump_tool.rs
│   │   ├── mod.rs
│   │   ├── network.rs
│   │   ├── session_host_label.rs
│   │   ├── shell.rs
│   │   ├── tmux.rs
│   │   └── windows_job.rs
│   ├── process/
│   │   ├── reaping/
│   │   │   └── tests.rs
│   │   ├── stream_child/
│   │   │   ├── stream_queue/
│   │   │   │   ├── test_delay.rs
│   │   │   │   └── tests.rs
│   │   │   ├── stream_queue.rs
│   │   │   └── test_fixture.rs
│   │   ├── reaping.rs
│   │   └── stream_child.rs
│   ├── provider/
│   │   ├── cancel_token_cleanup/
│   │   │   ├── authority.rs
│   │   │   ├── executor.rs
│   │   │   └── target.rs
│   │   ├── native_stop/
│   │   │   └── persistence_tests.rs
│   │   ├── session_prompt/
│   │   │   └── tests.rs
│   │   ├── cancel_token_claude_interrupt.rs
│   │   ├── cancel_token_cleanup.rs
│   │   ├── cancel_token_codex_owed.rs
│   │   ├── cancel_watchdog.rs
│   │   ├── channel_rules.rs
│   │   ├── claude_interrupt_tests.rs
│   │   ├── herdr_before_start.rs
│   │   ├── native_stop.rs
│   │   ├── output_reader.rs
│   │   ├── provider_conformance_invariant_tests.rs
│   │   ├── read_fault.rs
│   │   ├── reaping_tests.rs
│   │   ├── registry.rs
│   │   ├── restart_report_env.rs
│   │   ├── runtime.rs
│   │   ├── session_probe.rs
│   │   ├── session_prompt.rs
│   │   └── session_source.rs
│   ├── provider_auth_profile/
│   │   ├── fallback/
│   │   │   └── tests.rs
│   │   ├── repository/
│   │   │   ├── document.rs
│   │   │   └── tests.rs
│   │   ├── direct_spawn_tests.rs
│   │   ├── fallback.rs
│   │   ├── instance_env_tests.rs
│   │   ├── queries.rs
│   │   └── repository.rs
│   ├── provider_cli/
│   │   ├── canary.rs
│   │   ├── context.rs
│   │   ├── diagnostics.rs
│   │   ├── io.rs
│   │   ├── mod.rs
│   │   ├── orchestration.rs
│   │   ├── orchestration_snapshot_tests.rs
│   │   ├── paths.rs
│   │   ├── registry.rs
│   │   ├── retention.rs
│   │   ├── session_guard.rs
│   │   ├── smoke.rs
│   │   ├── snapshot.rs
│   │   └── upgrade.rs
│   ├── provider_teardown/
│   │   └── test_support.rs
│   ├── queue/
│   │   ├── cancel_effects.rs
│   │   ├── cancel_effects_v2_tests.rs
│   │   ├── force_purge_tests.rs
│   │   ├── herdr_stop.rs
│   │   └── http_force.rs
│   ├── qwen/
│   │   ├── followup_reader.rs
│   │   ├── fresh_session.rs
│   │   └── session_lifecycle.rs
│   ├── recovery_defer/
│   │   ├── cursor.rs
│   │   └── tests.rs
│   ├── replay_evidence/
│   │   ├── live_issuer.rs
│   │   ├── recovery_issuer.rs
│   │   └── root_issuer.rs
│   ├── review_decision/
│   │   ├── accept.rs
│   │   ├── adapters.rs
│   │   ├── dismiss_finalize.rs
│   │   ├── dispute.rs
│   │   ├── pending.rs
│   │   ├── repo_card.rs
│   │   ├── repo_dispatch.rs
│   │   ├── review_state_repo.rs
│   │   ├── tuning_aggregate.rs
│   │   └── worktree_stale.rs
│   ├── routines/
│   │   ├── agent_executor/
│   │   │   ├── owned_session/
│   │   │   │   └── tests.rs
│   │   │   ├── execution.rs
│   │   │   ├── execution_pg_tests.rs
│   │   │   ├── launch.rs
│   │   │   ├── owned_session.rs
│   │   │   ├── owner_custody_tests.rs
│   │   │   ├── owner_hook_tests.rs
│   │   │   ├── owner_input.rs
│   │   │   ├── owner_input_tests.rs
│   │   │   ├── owner_launch_tests.rs
│   │   │   ├── owner_review_tests.rs
│   │   │   ├── provider_choice_tests.rs
│   │   │   ├── reliability.rs
│   │   │   ├── reliability_probe_pg_tests.rs
│   │   │   ├── run_policy.rs
│   │   │   ├── settlement.rs
│   │   │   ├── start_deferral.rs
│   │   │   ├── surface.rs
│   │   │   └── test_support.rs
│   │   ├── discord_log/
│   │   │   ├── census.rs
│   │   │   ├── failure_alert.rs
│   │   │   └── presentation.rs
│   │   ├── execution_mode/
│   │   │   └── provider_choice.rs
│   │   ├── loader/
│   │   │   ├── tests/
│   │   │   │   └── mod.rs
│   │   │   └── discovery.rs
│   │   ├── reliability_pg_tests/
│   │   │   └── run_diagnostics_tests.rs
│   │   ├── run_diagnostics/
│   │   │   └── formatting.rs
│   │   ├── session_control/
│   │   │   ├── persistent_target.rs
│   │   │   ├── provider_choice_tests.rs
│   │   │   └── test_support.rs
│   │   ├── store/
│   │   │   ├── agent_start.rs
│   │   │   ├── execution_modes.rs
│   │   │   ├── failure_escalation.rs
│   │   │   ├── recovery.rs
│   │   │   ├── session_interrupt.rs
│   │   │   └── thread_choices.rs
│   │   ├── action.rs
│   │   ├── agent_executor.rs
│   │   ├── discord_log.rs
│   │   ├── discord_port.rs
│   │   ├── execution_mode.rs
│   │   ├── execution_mode_pg_tests.rs
│   │   ├── failure_escalation_pg_tests.rs
│   │   ├── fresh_session_reaper.rs
│   │   ├── legacy_body_census.rs
│   │   ├── legacy_body_census_tests.rs
│   │   ├── loader.rs
│   │   ├── migrated.rs
│   │   ├── mod.rs
│   │   ├── provider_choice.rs
│   │   ├── reliability_pg_tests.rs
│   │   ├── run_diagnostics.rs
│   │   ├── runtime.rs
│   │   ├── runtime_config.rs
│   │   ├── script_refs.rs
│   │   ├── session_control.rs
│   │   └── store.rs
│   ├── running_binary/
│   │   └── windows_image.rs
│   ├── scheduled_messages/
│   │   ├── context_snapshot.rs
│   │   ├── evidence.rs
│   │   ├── external_delivery.rs
│   │   ├── owner_input.rs
│   │   ├── owner_input_tests.rs
│   │   ├── postgres_tests.rs
│   │   ├── provider_targets.rs
│   │   ├── push_handoff.rs
│   │   ├── start_target_hook_tests.rs
│   │   ├── timing.rs
│   │   ├── turn_completion.rs
│   │   └── turn_completion_tests.rs
│   ├── session_backend/
│   │   ├── auth_profiles.rs
│   │   ├── output.rs
│   │   ├── stream_line.rs
│   │   └── terminal_usage.rs
│   ├── session_forwarding/
│   │   ├── probe/
│   │   │   ├── build_witness.rs
│   │   │   ├── fixture_tests.rs
│   │   │   └── tests.rs
│   │   ├── trusted_target/
│   │   │   └── loopback_seam_tests.rs
│   │   ├── cancel_lookup.rs
│   │   ├── probe.rs
│   │   └── trusted_target.rs
│   ├── session_host/
│   │   ├── herdr/
│   │   │   ├── autostart/
│   │   │   │   ├── candidate.rs
│   │   │   │   ├── candidate_tests.rs
│   │   │   │   ├── presence.rs
│   │   │   │   ├── presence_tests.rs
│   │   │   │   ├── record.rs
│   │   │   │   ├── selector.rs
│   │   │   │   ├── selector_tests.rs
│   │   │   │   ├── spawn.rs
│   │   │   │   ├── spawn_real_tests.rs
│   │   │   │   └── spawn_tests.rs
│   │   │   ├── managed_config/
│   │   │   │   ├── maintenance.rs
│   │   │   │   ├── maintenance_tests.rs
│   │   │   │   ├── path.rs
│   │   │   │   └── publication.rs
│   │   │   ├── policy/
│   │   │   │   ├── consent/
│   │   │   │   │   ├── apply_owner.rs
│   │   │   │   │   ├── apply_owner_tests.rs
│   │   │   │   │   ├── boot_recovery.rs
│   │   │   │   │   ├── card.rs
│   │   │   │   │   ├── card_tests.rs
│   │   │   │   │   ├── engine.rs
│   │   │   │   │   ├── engine_tests.rs
│   │   │   │   │   ├── preview.rs
│   │   │   │   │   ├── preview_test_support.rs
│   │   │   │   │   ├── preview_tests.rs
│   │   │   │   │   ├── return_tests.rs
│   │   │   │   │   ├── settlement.rs
│   │   │   │   │   ├── settlement_tests.rs
│   │   │   │   │   ├── workflow.rs
│   │   │   │   │   └── workflow_tests.rs
│   │   │   │   ├── apply.rs
│   │   │   │   ├── apply_fs.rs
│   │   │   │   ├── apply_tests.rs
│   │   │   │   ├── boot_grants.rs
│   │   │   │   ├── boot_grants_tests.rs
│   │   │   │   ├── cache.rs
│   │   │   │   ├── checker.rs
│   │   │   │   ├── checker_tests.rs
│   │   │   │   ├── consent.rs
│   │   │   │   ├── consent_tests.rs
│   │   │   │   ├── diagnostics.rs
│   │   │   │   ├── diagnostics_tests.rs
│   │   │   │   ├── durable.rs
│   │   │   │   ├── durable_tests.rs
│   │   │   │   ├── editor.rs
│   │   │   │   ├── editor_tests.rs
│   │   │   │   ├── file.rs
│   │   │   │   ├── file_tests.rs
│   │   │   │   ├── grant_store.rs
│   │   │   │   ├── grant_store_tests.rs
│   │   │   │   ├── loaded_image.rs
│   │   │   │   ├── loaded_image_tests.rs
│   │   │   │   ├── mod.rs
│   │   │   │   ├── peer.rs
│   │   │   │   ├── peer_current_image_tests.rs
│   │   │   │   ├── peer_tests.rs
│   │   │   │   ├── permit.rs
│   │   │   │   ├── proof_tests.rs
│   │   │   │   ├── types.rs
│   │   │   │   ├── witness_codec.rs
│   │   │   │   ├── writer_compat.rs
│   │   │   │   └── writer_compat_tests.rs
│   │   │   ├── autostart.rs
│   │   │   ├── autostart_real_tests.rs
│   │   │   ├── autostart_tests.rs
│   │   │   ├── contract.rs
│   │   │   ├── launch_host.rs
│   │   │   ├── launch_host_real_tests.rs
│   │   │   ├── launch_host_restore_evidence_tests.rs
│   │   │   ├── launch_host_support.rs
│   │   │   ├── launch_host_t19_real_tests.rs
│   │   │   ├── launch_host_tests.rs
│   │   │   ├── launch_policy_tests.rs
│   │   │   ├── managed_config.rs
│   │   │   ├── managed_config_real_tests.rs
│   │   │   ├── managed_config_tests.rs
│   │   │   ├── model.rs
│   │   │   ├── observe.rs
│   │   │   ├── pane_probe.rs
│   │   │   ├── pane_probe_support.rs
│   │   │   ├── pane_probe_tests.rs
│   │   │   ├── provenance.rs
│   │   │   ├── provenance_tests.rs
│   │   │   ├── transport.rs
│   │   │   ├── transport_tests.rs
│   │   │   ├── unplaced_rig_tests.rs
│   │   │   └── wire.rs
│   │   ├── herdr_gate/
│   │   │   ├── closing.rs
│   │   │   ├── enter_readmit_tests.rs
│   │   │   ├── legacy_return.rs
│   │   │   ├── legacy_return_tests.rs
│   │   │   ├── missing_marker_rig_tests.rs
│   │   │   ├── notice_fence_tests.rs
│   │   │   ├── policy_tests.rs
│   │   │   ├── root_replaced.rs
│   │   │   └── root_replaced_tests.rs
│   │   ├── tmux_host/
│   │   │   ├── fifo.rs
│   │   │   └── input.rs
│   │   ├── consumer_guard.rs
│   │   ├── create.rs
│   │   ├── herdr_gate.rs
│   │   ├── herdr_gate_tests.rs
│   │   ├── herdr_host.rs
│   │   ├── herdr_host_tests.rs
│   │   ├── herdr_registry.rs
│   │   ├── herdr_registry_census_tests.rs
│   │   ├── herdr_socket_rig_tests.rs
│   │   ├── herdr_t14_client_tests.rs
│   │   ├── herdr_terminate_real_tests.rs
│   │   ├── host_decision.rs
│   │   ├── host_decision_tests.rs
│   │   ├── idle_cleanup.rs
│   │   ├── legacy_collapse.rs
│   │   ├── model.rs
│   │   ├── operation_policy.rs
│   │   ├── process_host.rs
│   │   ├── recover.rs
│   │   ├── resolve.rs
│   │   ├── session_record.rs
│   │   ├── submit.rs
│   │   ├── surface_policy.rs
│   │   ├── termination.rs
│   │   ├── test_support.rs
│   │   ├── thread_host.rs
│   │   ├── thread_host_tests.rs
│   │   ├── tmux_host.rs
│   │   └── traits.rs
│   ├── session_resume/
│   │   ├── catalog/
│   │   │   └── tests.rs
│   │   ├── background.rs
│   │   ├── background_tests.rs
│   │   ├── catalog.rs
│   │   ├── errors.rs
│   │   └── host_rebind_tests.rs
│   ├── settings/
│   │   ├── resolve/
│   │   │   └── tests.rs
│   │   ├── catalog.rs
│   │   ├── catalog_tests.rs
│   │   ├── resolve.rs
│   │   ├── runtime_config_put.rs
│   │   ├── startup.rs
│   │   └── startup_tests.rs
│   ├── slo/
│   │   └── mod.rs
│   ├── stale_turn_reconciler/
│   │   ├── inflight_episode.rs
│   │   ├── owner_boundary_tests.rs
│   │   ├── policy_maintenance.rs
│   │   ├── root_lookup_tests.rs
│   │   └── test_barriers.rs
│   ├── stream_json_cli/
│   │   ├── codec/
│   │   │   └── agy_capture.rs
│   │   ├── dialects/
│   │   │   ├── agy.rs
│   │   │   ├── grok.rs
│   │   │   └── mod.rs
│   │   ├── runner/
│   │   │   ├── agy_recording.rs
│   │   │   └── agy_recording_tests.rs
│   │   ├── codec.rs
│   │   ├── mod.rs
│   │   ├── policy.rs
│   │   ├── request.rs
│   │   ├── runner.rs
│   │   └── session.rs
│   ├── termination_audit/
│   │   ├── host_terminate/
│   │   │   ├── herdr_terminate/
│   │   │   │   └── contract.rs
│   │   │   └── contract.rs
│   │   └── host_terminate.rs
│   ├── tmux_common/
│   │   ├── claude_footer.rs
│   │   ├── host_marker.rs
│   │   ├── runtime_activity.rs
│   │   ├── runtime_hint_fence.rs
│   │   ├── session_markers.rs
│   │   ├── spawn_markers.rs
│   │   └── unified_thread.rs
│   ├── tmux_turn_liveness/
│   │   ├── claude_idle.rs
│   │   ├── cleanup_host.rs
│   │   └── tests_pg.rs
│   ├── transcript_rotation/
│   │   ├── eligibility.rs
│   │   ├── mod.rs
│   │   ├── rotation_tests.rs
│   │   └── schedules.rs
│   ├── tui_input/
│   │   ├── actor/
│   │   │   ├── gate/
│   │   │   │   └── own_draft_tests.rs
│   │   │   ├── pane/
│   │   │   │   └── submit_tests.rs
│   │   │   ├── gate.rs
│   │   │   └── pane.rs
│   │   ├── human_frame/
│   │   │   ├── history/
│   │   │   │   ├── notice_owner/
│   │   │   │   │   ├── census/
│   │   │   │   │   │   └── census_tests.rs
│   │   │   │   │   ├── context_observation/
│   │   │   │   │   │   └── tests.rs
│   │   │   │   │   ├── generation/
│   │   │   │   │   │   └── tests.rs
│   │   │   │   │   ├── absorption.rs
│   │   │   │   │   ├── census.rs
│   │   │   │   │   ├── context_observation.rs
│   │   │   │   │   └── generation.rs
│   │   │   │   ├── v2/
│   │   │   │   │   ├── carried.rs
│   │   │   │   │   ├── carried_tests.rs
│   │   │   │   │   ├── collision.rs
│   │   │   │   │   ├── keyless.rs
│   │   │   │   │   ├── keyless_platform_tests.rs
│   │   │   │   │   ├── keyless_tests.rs
│   │   │   │   │   ├── migration.rs
│   │   │   │   │   ├── native.rs
│   │   │   │   │   ├── native_barrier.rs
│   │   │   │   │   ├── native_binding.rs
│   │   │   │   │   ├── native_control.rs
│   │   │   │   │   ├── native_receipt.rs
│   │   │   │   │   ├── native_support.rs
│   │   │   │   │   ├── native_tests.rs
│   │   │   │   │   ├── read_stamp.rs
│   │   │   │   │   ├── read_stamp_tests.rs
│   │   │   │   │   └── s4_tests.rs
│   │   │   │   ├── append.rs
│   │   │   │   ├── append_tests.rs
│   │   │   │   ├── checked_tests.rs
│   │   │   │   ├── compat.rs
│   │   │   │   ├── compat_tests.rs
│   │   │   │   ├── input_notice_memo_tests.rs
│   │   │   │   ├── native_row.rs
│   │   │   │   ├── notice_owner.rs
│   │   │   │   ├── rollback_reader_tests.rs
│   │   │   │   ├── screen.rs
│   │   │   │   ├── screen_tests.rs
│   │   │   │   ├── stamped.rs
│   │   │   │   ├── v2.rs
│   │   │   │   ├── v2_compaction_tests.rs
│   │   │   │   └── v2_tests.rs
│   │   │   └── history.rs
│   │   ├── submission_tmux/
│   │   │   ├── guarded/
│   │   │   │   ├── protocol_tests.rs
│   │   │   │   └── transport_tests.rs
│   │   │   └── guarded.rs
│   │   ├── actor.rs
│   │   ├── ansi.rs
│   │   ├── ansi_tests.rs
│   │   ├── bounded_tmux.rs
│   │   ├── bounded_tmux_tests.rs
│   │   ├── human_frame.rs
│   │   ├── human_frame_tests.rs
│   │   ├── input_key.rs
│   │   ├── input_key_tests.rs
│   │   ├── mod.rs
│   │   ├── submission.rs
│   │   ├── submission_tmux.rs
│   │   ├── target_epoch.rs
│   │   ├── writer_lease.rs
│   │   └── writer_lease_tests.rs
│   ├── tui_o/
│   │   ├── alarm/
│   │   │   └── sink.rs
│   │   ├── channel_policy/
│   │   │   ├── adoption/
│   │   │   │   ├── body_check.rs
│   │   │   │   ├── child_run.rs
│   │   │   │   ├── child_run_tests.rs
│   │   │   │   ├── first_turn.rs
│   │   │   │   ├── first_turn_tests.rs
│   │   │   │   └── send_stage.rs
│   │   │   ├── children/
│   │   │   │   ├── lifecycle.rs
│   │   │   │   └── tests.rs
│   │   │   ├── adoption.rs
│   │   │   ├── agy.rs
│   │   │   ├── children.rs
│   │   │   ├── late_reservation_tests.rs
│   │   │   └── tests.rs
│   │   ├── cutover/
│   │   │   ├── channel_gate/
│   │   │   │   ├── cleanup_reach.rs
│   │   │   │   └── tests.rs
│   │   │   ├── intake_route/
│   │   │   │   └── input.rs
│   │   │   ├── channel_gate.rs
│   │   │   ├── channel_lookup_tests.rs
│   │   │   ├── child_funnel_tests.rs
│   │   │   ├── claude_thread.rs
│   │   │   ├── intake_route.rs
│   │   │   └── thread_child_record_tests.rs
│   │   ├── ownership/
│   │   │   ├── execution/
│   │   │   │   └── tests/
│   │   │   │       └── mod.rs
│   │   │   └── execution.rs
│   │   ├── repost/
│   │   │   ├── admission/
│   │   │   │   └── test_support.rs
│   │   │   ├── admission.rs
│   │   │   ├── admission_tests.rs
│   │   │   ├── allowlist_host_tests.rs
│   │   │   ├── allowlist_runner_tests.rs
│   │   │   ├── backlog_tests.rs
│   │   │   ├── dispatch.rs
│   │   │   ├── evidence.rs
│   │   │   ├── identity.rs
│   │   │   ├── matcher.rs
│   │   │   ├── mod.rs
│   │   │   ├── pg_statements_tests.rs
│   │   │   ├── probe.rs
│   │   │   ├── probe_test_support.rs
│   │   │   ├── probe_tests.rs
│   │   │   ├── projection.rs
│   │   │   ├── projection_tests.rs
│   │   │   ├── provenance.rs
│   │   │   ├── rollback_rehearsal_tests.rs
│   │   │   ├── runner.rs
│   │   │   ├── runner_activation_tests.rs
│   │   │   ├── runner_tests.rs
│   │   │   ├── runtime_host_activation_tests.rs
│   │   │   ├── send.rs
│   │   │   └── writer_activation_tests.rs
│   │   ├── shadow/
│   │   │   ├── capture/
│   │   │   │   ├── observation/
│   │   │   │   │   └── observation_tests.rs
│   │   │   │   └── observation.rs
│   │   │   ├── binding_reader.rs
│   │   │   ├── capture.rs
│   │   │   ├── identity.rs
│   │   │   ├── mod.rs
│   │   │   ├── recap.rs
│   │   │   ├── seal.rs
│   │   │   ├── tap.rs
│   │   │   └── unit_plan.rs
│   │   ├── store/
│   │   │   ├── agy_spool/
│   │   │   │   └── replay.rs
│   │   │   ├── codex_provenance/
│   │   │   │   ├── mutation.rs
│   │   │   │   ├── p5a2_projection_tests.rs
│   │   │   │   ├── projection.rs
│   │   │   │   ├── submit_floor.rs
│   │   │   │   └── submit_floor_tests.rs
│   │   │   ├── delivery_evidence/
│   │   │   │   ├── tests/
│   │   │   │   │   └── streaming_tests.rs
│   │   │   │   ├── streaming.rs
│   │   │   │   └── tests.rs
│   │   │   ├── input_notice_floor/
│   │   │   │   └── tests.rs
│   │   │   ├── ledger/
│   │   │   │   ├── input_notices/
│   │   │   │   │   ├── settlement.rs
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── input_notices.rs
│   │   │   │   ├── reply_to.rs
│   │   │   │   ├── test_access.rs
│   │   │   │   ├── tool_images.rs
│   │   │   │   └── tool_images_tests.rs
│   │   │   ├── spool/
│   │   │   │   ├── retention.rs
│   │   │   │   └── transition.rs
│   │   │   ├── thread_children/
│   │   │   │   ├── child_store.rs
│   │   │   │   ├── lifecycle.rs
│   │   │   │   └── retirement_tests.rs
│   │   │   ├── agy_delivery.rs
│   │   │   ├── agy_spool.rs
│   │   │   ├── anchor_bindings.rs
│   │   │   ├── cleanup_witness.rs
│   │   │   ├── clear_end.rs
│   │   │   ├── clear_end_tests.rs
│   │   │   ├── codex_end.rs
│   │   │   ├── codex_end_tests.rs
│   │   │   ├── codex_provenance.rs
│   │   │   ├── codex_provenance_tests.rs
│   │   │   ├── delivery_evidence.rs
│   │   │   ├── durable.rs
│   │   │   ├── input_notice_floor.rs
│   │   │   ├── input_notice_store_tests.rs
│   │   │   ├── ledger.rs
│   │   │   ├── ledger_lock_tests.rs
│   │   │   ├── local_retry_ledger_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── operator_resume_ledger_tests.rs
│   │   │   ├── restart_end.rs
│   │   │   ├── restart_end_tests.rs
│   │   │   ├── restart_notice.rs
│   │   │   ├── rotation.rs
│   │   │   ├── rotation_tests.rs
│   │   │   ├── source_refresh.rs
│   │   │   ├── spool.rs
│   │   │   ├── spool_transition_tests.rs
│   │   │   ├── test_support.rs
│   │   │   ├── thread_children.rs
│   │   │   ├── thread_children_tests.rs
│   │   │   ├── tool_card_switch.rs
│   │   │   ├── tool_card_switch_recovery_tests.rs
│   │   │   ├── tool_card_switch_tests.rs
│   │   │   └── wake.rs
│   │   ├── writer/
│   │   │   ├── actor/
│   │   │   │   ├── automatic.rs
│   │   │   │   ├── automatic_age.rs
│   │   │   │   ├── automatic_age_tests.rs
│   │   │   │   ├── codex_age.rs
│   │   │   │   ├── codex_age_tests.rs
│   │   │   │   ├── codex_history.rs
│   │   │   │   ├── codex_history_tests.rs
│   │   │   │   ├── codex_retention.rs
│   │   │   │   ├── codex_retention_tests.rs
│   │   │   │   ├── codex_submission.rs
│   │   │   │   ├── fresh_resume.rs
│   │   │   │   ├── idle.rs
│   │   │   │   ├── native_input.rs
│   │   │   │   ├── notice_absorbed_tests.rs
│   │   │   │   ├── notice_activation_tests.rs
│   │   │   │   ├── notice_cache_tests.rs
│   │   │   │   ├── notice_context_tests.rs
│   │   │   │   ├── notice_missing_tests.rs
│   │   │   │   ├── notice_owner_absorbed_tests.rs
│   │   │   │   ├── notice_owner_command_order_tests.rs
│   │   │   │   ├── notice_owner_command_tests.rs
│   │   │   │   ├── notice_owner_tests.rs
│   │   │   │   ├── notice_resume_tests.rs
│   │   │   │   ├── notice_settlement.rs
│   │   │   │   ├── notice_settlement_tests.rs
│   │   │   │   ├── notice_work.rs
│   │   │   │   ├── notice_work_tests.rs
│   │   │   │   ├── publishing.rs
│   │   │   │   ├── scoped_submission_tests.rs
│   │   │   │   ├── scoped_transition_support.rs
│   │   │   │   ├── scoped_transition_tests.rs
│   │   │   │   ├── test_access.rs
│   │   │   │   ├── transition.rs
│   │   │   │   └── transition_snapshot.rs
│   │   │   ├── adoption/
│   │   │   │   └── child_debt.rs
│   │   │   ├── agy_delivery/
│   │   │   │   ├── agy_delivery_tests.rs
│   │   │   │   ├── mod.rs
│   │   │   │   └── plan.rs
│   │   │   ├── binding/
│   │   │   │   └── terminal_tests.rs
│   │   │   ├── codex_adoption/
│   │   │   │   ├── coord.rs
│   │   │   │   ├── fold.rs
│   │   │   │   ├── judge.rs
│   │   │   │   ├── judge_tests.rs
│   │   │   │   ├── plan.rs
│   │   │   │   ├── plan_tests.rs
│   │   │   │   ├── probe.rs
│   │   │   │   ├── probe_tests.rs
│   │   │   │   └── scan.rs
│   │   │   ├── deliver/
│   │   │   │   ├── prepared.rs
│   │   │   │   ├── test_access.rs
│   │   │   │   └── usage_footer.rs
│   │   │   ├── fresh_resume_tests/
│   │   │   │   └── authority_contention_tests.rs
│   │   │   ├── host/
│   │   │   │   ├── agy_host/
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── activation_io.rs
│   │   │   │   ├── agy_host.rs
│   │   │   │   ├── child_retirement.rs
│   │   │   │   ├── first_init.rs
│   │   │   │   ├── fresh_input.rs
│   │   │   │   ├── fresh_input_tests.rs
│   │   │   │   ├── managed_start.rs
│   │   │   │   ├── missing.rs
│   │   │   │   ├── recover.rs
│   │   │   │   └── transition.rs
│   │   │   ├── input_facts/
│   │   │   │   ├── native/
│   │   │   │   │   ├── projection/
│   │   │   │   │   │   ├── membership.rs
│   │   │   │   │   │   └── notice_absorption.rs
│   │   │   │   │   ├── tests/
│   │   │   │   │   │   └── terminal_tests.rs
│   │   │   │   │   ├── receipt.rs
│   │   │   │   │   ├── terminal.rs
│   │   │   │   │   ├── test_support.rs
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── native.rs
│   │   │   │   ├── observation_tests.rs
│   │   │   │   ├── queued.rs
│   │   │   │   ├── reactions.rs
│   │   │   │   ├── receipt_tests.rs
│   │   │   │   ├── resume_tests.rs
│   │   │   │   └── tests.rs
│   │   │   ├── input_notices/
│   │   │   │   ├── absorption.rs
│   │   │   │   ├── admission.rs
│   │   │   │   ├── admission_tests.rs
│   │   │   │   ├── evidence.rs
│   │   │   │   ├── evidence_tests.rs
│   │   │   │   ├── history_tests.rs
│   │   │   │   ├── migration.rs
│   │   │   │   ├── migration_tests.rs
│   │   │   │   ├── retry.rs
│   │   │   │   └── tests.rs
│   │   │   ├── late_adopt/
│   │   │   │   ├── claude/
│   │   │   │   │   ├── prefix.rs
│   │   │   │   │   └── prefix_tests.rs
│   │   │   │   ├── codex/
│   │   │   │   │   ├── buffered_tests.rs
│   │   │   │   │   ├── prefix.rs
│   │   │   │   │   └── prefix_tests.rs
│   │   │   │   ├── child_run.rs
│   │   │   │   ├── claude.rs
│   │   │   │   └── codex.rs
│   │   │   ├── local_retry/
│   │   │   │   └── notice_selection.rs
│   │   │   ├── owed/
│   │   │   │   └── test_support.rs
│   │   │   ├── rotation/
│   │   │   │   ├── owe/
│   │   │   │   │   ├── observe_memo.rs
│   │   │   │   │   └── observe_memo_tests.rs
│   │   │   │   ├── archive_eof.rs
│   │   │   │   ├── archive_eof_tests.rs
│   │   │   │   ├── claude_boundary.rs
│   │   │   │   ├── clear_end.rs
│   │   │   │   ├── codex_end.rs
│   │   │   │   ├── codex_fresh.rs
│   │   │   │   ├── current.rs
│   │   │   │   ├── current_repair_tests.rs
│   │   │   │   ├── current_tests.rs
│   │   │   │   ├── idle_reader.rs
│   │   │   │   ├── owe.rs
│   │   │   │   ├── provenance.rs
│   │   │   │   ├── reader_count.rs
│   │   │   │   ├── readers.rs
│   │   │   │   ├── retained_capture.rs
│   │   │   │   ├── scoped.rs
│   │   │   │   ├── scoped_tests.rs
│   │   │   │   ├── source_refresh.rs
│   │   │   │   ├── transition.rs
│   │   │   │   └── transition_tests.rs
│   │   │   ├── test_support/
│   │   │   │   ├── codex_ready.rs
│   │   │   │   └── transition.rs
│   │   │   ├── tool_images/
│   │   │   │   ├── kind_tests.rs
│   │   │   │   ├── turns.rs
│   │   │   │   └── turns_tests.rs
│   │   │   ├── transition_scope/
│   │   │   │   └── codex.rs
│   │   │   ├── activation.rs
│   │   │   ├── actor.rs
│   │   │   ├── actor_tests.rs
│   │   │   ├── adoption.rs
│   │   │   ├── adoption_past_stall_tests.rs
│   │   │   ├── adoption_terminal_tests.rs
│   │   │   ├── adoption_tests.rs
│   │   │   ├── always_on_repost_tests.rs
│   │   │   ├── archive_boot_compat_tests.rs
│   │   │   ├── archive_boot_tests.rs
│   │   │   ├── archived_host_tests.rs
│   │   │   ├── archived_source_tests.rs
│   │   │   ├── async_question_tests.rs
│   │   │   ├── binding.rs
│   │   │   ├── bo_post_tests.rs
│   │   │   ├── boot.rs
│   │   │   ├── boundary_pending_health_tests.rs
│   │   │   ├── canary_policy_tests.rs
│   │   │   ├── clear_end_empty_session_tests.rs
│   │   │   ├── clear_end_proof_tests.rs
│   │   │   ├── clear_launch_tests.rs
│   │   │   ├── codex_adoption.rs
│   │   │   ├── codex_end_proof_tests.rs
│   │   │   ├── codex_fresh_boundary_tests.rs
│   │   │   ├── codex_launch_cause_tests.rs
│   │   │   ├── codex_snapshot.rs
│   │   │   ├── confirm.rs
│   │   │   ├── current_host_tests.rs
│   │   │   ├── deferred.rs
│   │   │   ├── deferred_fixture_test_support.rs
│   │   │   ├── deferred_pg_tests.rs
│   │   │   ├── deferred_tests.rs
│   │   │   ├── deliver.rs
│   │   │   ├── drain_projection_tests.rs
│   │   │   ├── executed_resume_tests.rs
│   │   │   ├── fork_lineage.rs
│   │   │   ├── fork_lineage_tests.rs
│   │   │   ├── fork_mask_tests.rs
│   │   │   ├── fork_tests.rs
│   │   │   ├── fresh_deriver_compat_tests.rs
│   │   │   ├── fresh_gc_waiting_tests.rs
│   │   │   ├── fresh_obligation_tests.rs
│   │   │   ├── fresh_resume_tests.rs
│   │   │   ├── fresh_scope_negative_tests.rs
│   │   │   ├── herdr_resume_tests.rs
│   │   │   ├── historical_hops.rs
│   │   │   ├── host.rs
│   │   │   ├── host_bo_provider_tests.rs
│   │   │   ├── host_claude_takeover_tests.rs
│   │   │   ├── host_codex_first_proof_tests.rs
│   │   │   ├── host_codex_takeover_tests.rs
│   │   │   ├── host_codex_turn_mark_tests.rs
│   │   │   ├── host_first_init_tests.rs
│   │   │   ├── host_fixture_test_support.rs
│   │   │   ├── host_io_tests.rs
│   │   │   ├── host_managed_tests.rs
│   │   │   ├── host_renumber_tests.rs
│   │   │   ├── host_tests.rs
│   │   │   ├── input_facts.rs
│   │   │   ├── input_notice_actor_tests.rs
│   │   │   ├── input_notice_source_tests.rs
│   │   │   ├── input_notice_transport_tests.rs
│   │   │   ├── input_notices.rs
│   │   │   ├── late_adopt.rs
│   │   │   ├── late_adopt_binding_tests.rs
│   │   │   ├── late_adopt_child_boundary_tests.rs
│   │   │   ├── late_adopt_childheld_tests.rs
│   │   │   ├── late_adopt_cleanup_tests.rs
│   │   │   ├── late_adopt_host_tests.rs
│   │   │   ├── late_pin_tests.rs
│   │   │   ├── legacy_hop_retry_tests.rs
│   │   │   ├── local_retry.rs
│   │   │   ├── local_retry_actor_tests.rs
│   │   │   ├── local_retry_host_tests.rs
│   │   │   ├── local_retry_repost_tests.rs
│   │   │   ├── local_retry_tests.rs
│   │   │   ├── mod.rs
│   │   │   ├── native_memo_actor_tests.rs
│   │   │   ├── notice_retry_tests.rs
│   │   │   ├── operator_resume_actor_tests.rs
│   │   │   ├── operator_resume_delivery_tests.rs
│   │   │   ├── operator_resume_source_tests.rs
│   │   │   ├── operator_resume_tests.rs
│   │   │   ├── owed.rs
│   │   │   ├── owed_tests.rs
│   │   │   ├── p5a2_actor_tests.rs
│   │   │   ├── park_alias_tests.rs
│   │   │   ├── park_unsealed_actor_tests.rs
│   │   │   ├── past_bind.rs
│   │   │   ├── pieces.rs
│   │   │   ├── progress.rs
│   │   │   ├── progress_drain_actor_tests.rs
│   │   │   ├── progress_drain_verified_tests.rs
│   │   │   ├── reader_owner_tests.rs
│   │   │   ├── readers_host_tests.rs
│   │   │   ├── recap_tests.rs
│   │   │   ├── reclaim_tests.rs
│   │   │   ├── recovery_tests.rs
│   │   │   ├── renumber_tests.rs
│   │   │   ├── renumbered.rs
│   │   │   ├── repair_io_tests.rs
│   │   │   ├── replay.rs
│   │   │   ├── replay_metadata_tests.rs
│   │   │   ├── reply_anchor.rs
│   │   │   ├── reply_anchor_tests.rs
│   │   │   ├── reply_repost_tests.rs
│   │   │   ├── repost_turn_tests.rs
│   │   │   ├── restart_end.rs
│   │   │   ├── restart_end_repair_tests.rs
│   │   │   ├── restart_end_tests.rs
│   │   │   ├── restart_notice.rs
│   │   │   ├── restart_notice_actor_tests.rs
│   │   │   ├── restart_notice_tests.rs
│   │   │   ├── restart_replay_host_tests.rs
│   │   │   ├── resume.rs
│   │   │   ├── resume_tests.rs
│   │   │   ├── resume_time_tests.rs
│   │   │   ├── retire_tests.rs
│   │   │   ├── rotation.rs
│   │   │   ├── rotation_tests.rs
│   │   │   ├── rotation_unsettled_resume_tests.rs
│   │   │   ├── rotation_unsettled_tests.rs
│   │   │   ├── round_trip.rs
│   │   │   ├── s2a_actor_tests.rs
│   │   │   ├── scoped_repost_tests.rs
│   │   │   ├── source_identity_tests.rs
│   │   │   ├── source_read_support.rs
│   │   │   ├── source_read_tests.rs
│   │   │   ├── stall_handoff_tests.rs
│   │   │   ├── stall_tests.rs
│   │   │   ├── suspension.rs
│   │   │   ├── switch.rs
│   │   │   ├── switch_tests.rs
│   │   │   ├── test_support.rs
│   │   │   ├── thread_child_dormant_tests.rs
│   │   │   ├── thread_child_host_tests.rs
│   │   │   ├── tool_card_accuracy_tests.rs
│   │   │   ├── tool_card_actor_replay_tests.rs
│   │   │   ├── tool_card_actor_tests.rs
│   │   │   ├── tool_card_codex_result_tests.rs
│   │   │   ├── tool_card_codex_tests.rs
│   │   │   ├── tool_card_fork_tests.rs
│   │   │   ├── tool_card_known_tests.rs
│   │   │   ├── tool_card_provenance_tests.rs
│   │   │   ├── tool_card_replay_tests.rs
│   │   │   ├── tool_card_tests.rs
│   │   │   ├── tool_cards.rs
│   │   │   ├── tool_images.rs
│   │   │   ├── tool_images_tests.rs
│   │   │   ├── tool_result_repost_tests.rs
│   │   │   ├── tool_result_tests.rs
│   │   │   ├── tool_results.rs
│   │   │   ├── transition_actor_ba_backlog_tests.rs
│   │   │   ├── transition_actor_ba_tests.rs
│   │   │   ├── transition_actor_bo_tests.rs
│   │   │   ├── transition_actor_tests.rs
│   │   │   ├── transition_apply_tests.rs
│   │   │   ├── transition_automatic_tests.rs
│   │   │   ├── transition_cleanup.rs
│   │   │   ├── transition_cleanup_tests.rs
│   │   │   ├── transition_execution_tests.rs
│   │   │   ├── transition_host_tests.rs
│   │   │   ├── transition_observe.rs
│   │   │   ├── transition_observe_tests.rs
│   │   │   ├── transition_port.rs
│   │   │   ├── transition_route_tests.rs
│   │   │   ├── transition_scope.rs
│   │   │   ├── transition_scope_tests.rs
│   │   │   ├── turn_summary.rs
│   │   │   ├── turn_summary_actor_tests.rs
│   │   │   ├── turn_summary_boundary_tests.rs
│   │   │   ├── turn_summary_codex_verified_tests.rs
│   │   │   ├── turn_summary_replay_tests.rs
│   │   │   ├── turn_summary_tests.rs
│   │   │   ├── unpinned_past_tests.rs
│   │   │   ├── verified_delivery_tests.rs
│   │   │   └── writer_tests.rs
│   │   ├── alarm.rs
│   │   ├── channel_policy.rs
│   │   ├── cutover.rs
│   │   ├── exact_episode.rs
│   │   ├── exact_episode_tests.rs
│   │   ├── exact_pg.rs
│   │   ├── exact_pg_tests.rs
│   │   ├── exact_submission.rs
│   │   ├── exact_submission_tests.rs
│   │   ├── gates_m1.rs
│   │   ├── gates_m1_spool_tests.rs
│   │   ├── gates_m1_support.rs
│   │   ├── ownership.rs
│   │   ├── topology.rs
│   │   └── turn_mode.rs
│   ├── tui_prompt_dedupe/
│   │   ├── binding_context/
│   │   │   ├── herdr_resume.rs
│   │   │   ├── inventory.rs
│   │   │   ├── inventory_tests.rs
│   │   │   ├── registration.rs
│   │   │   └── test_support.rs
│   │   ├── binding_events/
│   │   │   ├── codex/
│   │   │   │   ├── commit/
│   │   │   │   │   └── resume_companions.rs
│   │   │   │   ├── commit.rs
│   │   │   │   ├── observation.rs
│   │   │   │   ├── observation_tests.rs
│   │   │   │   ├── settled.rs
│   │   │   │   └── terminal.rs
│   │   │   ├── admission_tests.rs
│   │   │   ├── cache_tests.rs
│   │   │   ├── claude_fold.rs
│   │   │   ├── codex.rs
│   │   │   ├── codex_claim_tests.rs
│   │   │   ├── herdr_resume.rs
│   │   │   ├── lane_tests.rs
│   │   │   ├── log_record.rs
│   │   │   └── read_cache.rs
│   │   ├── hosted_source/
│   │   │   ├── observation.rs
│   │   │   └── source_tests.rs
│   │   ├── runtime_binding/
│   │   │   ├── claude_source/
│   │   │   │   ├── refresh_check.rs
│   │   │   │   └── refresh_check_test_support.rs
│   │   │   ├── codex_hook/
│   │   │   │   ├── herdr_resume_cause_tests.rs
│   │   │   │   └── herdr_resume_tests.rs
│   │   │   ├── codex_policy/
│   │   │   │   ├── absent_open.rs
│   │   │   │   ├── absent_open_tests.rs
│   │   │   │   ├── clear_relaunch.rs
│   │   │   │   ├── disposition_cache.rs
│   │   │   │   ├── disposition_cache_tests.rs
│   │   │   │   ├── fresh_admission.rs
│   │   │   │   ├── herdr_bootstrap.rs
│   │   │   │   ├── hold_detail.rs
│   │   │   │   ├── observation_tests.rs
│   │   │   │   └── provenance_tests.rs
│   │   │   ├── codex_verified/
│   │   │   │   ├── provenance/
│   │   │   │   │   ├── admission.rs
│   │   │   │   │   ├── admission_tests.rs
│   │   │   │   │   ├── decisions.rs
│   │   │   │   │   ├── dormant.rs
│   │   │   │   │   ├── dormant_construction.rs
│   │   │   │   │   ├── dormant_tests.rs
│   │   │   │   │   ├── live_grant.rs
│   │   │   │   │   ├── live_grant_tests.rs
│   │   │   │   │   ├── permission.rs
│   │   │   │   │   └── permission_tests.rs
│   │   │   │   ├── observation.rs
│   │   │   │   └── provenance.rs
│   │   │   ├── pane_registration/
│   │   │   │   └── codex_launch_cause.rs
│   │   │   ├── adopt_skip.rs
│   │   │   ├── binding_access.rs
│   │   │   ├── binding_access_tests.rs
│   │   │   ├── claude_source.rs
│   │   │   ├── codex_cursor.rs
│   │   │   ├── codex_hook.rs
│   │   │   ├── codex_legacy_lock_tests.rs
│   │   │   ├── codex_policy.rs
│   │   │   ├── codex_verified.rs
│   │   │   ├── codex_verified_executed_resume_tests.rs
│   │   │   ├── codex_verified_hold_detail_tests.rs
│   │   │   ├── codex_verified_resume_companion_tests.rs
│   │   │   ├── codex_verified_tests.rs
│   │   │   └── pane_registration.rs
│   │   ├── binding_context.rs
│   │   ├── binding_context_snapshot_tests.rs
│   │   ├── binding_events.rs
│   │   ├── claude_row_claim_tests.rs
│   │   ├── extract.rs
│   │   ├── handed_identity_tests.rs
│   │   ├── handoff.rs
│   │   ├── handoff_test_support.rs
│   │   ├── handoff_tests.rs
│   │   ├── hosted_source.rs
│   │   ├── injected_steer.rs
│   │   ├── injected_steer_tests.rs
│   │   ├── observation.rs
│   │   ├── observer_publication.rs
│   │   ├── pending.rs
│   │   ├── pending_history_tests.rs
│   │   ├── pending_renumber_tests.rs
│   │   ├── pending_tests.rs
│   │   ├── prompt_identity.rs
│   │   ├── prompt_identity_tests.rs
│   │   ├── runtime_binding.rs
│   │   ├── session_rotation.rs
│   │   ├── shadow_peek.rs
│   │   ├── state.rs
│   │   ├── synthetic_prompt.rs
│   │   ├── terminal_custody.rs
│   │   └── tests.rs
│   ├── tui_turn_state/
│   │   ├── claude_meta.rs
│   │   ├── claude_meta_tests.rs
│   │   ├── completion_scan.rs
│   │   ├── idle_compaction_tests.rs
│   │   └── tool_open.rs
│   ├── turn_lifecycle/
│   │   ├── host_guard_tests.rs
│   │   ├── queue_truth_tests.rs
│   │   └── stop_result.rs
│   ├── turn_orchestrator/
│   │   ├── checked_purge/
│   │   │   └── stage_tests.rs
│   │   ├── clear_fence/
│   │   │   └── clear_fence_tests.rs
│   │   ├── dispatch_reservation/
│   │   │   ├── tests/
│   │   │   │   ├── hydrate_corrupt_queue_tests.rs
│   │   │   │   ├── restart_drain_tests.rs
│   │   │   │   └── restored_merge_tests.rs
│   │   │   ├── held_settle.rs
│   │   │   └── restore_snapshot.rs
│   │   ├── mailbox_unreachable_tests/
│   │   │   └── health_barrier_tests.rs
│   │   ├── pending_queue_persistence/
│   │   │   ├── queued_recovery.rs
│   │   │   ├── queued_recovery_tests.rs
│   │   │   └── snapshot_io.rs
│   │   ├── policy_close/
│   │   │   └── test_hooks.rs
│   │   ├── queued_head/
│   │   │   ├── v2/
│   │   │   │   ├── owner_tests/
│   │   │   │   │   ├── fixtures/
│   │   │   │   │   │   └── previous_v2_reader.rs
│   │   │   │   │   ├── conservation_tests.rs
│   │   │   │   │   ├── epoch_tests.rs
│   │   │   │   │   └── pg_tests.rs
│   │   │   │   ├── source_admission/
│   │   │   │   │   ├── tests/
│   │   │   │   │   │   └── pg_tests.rs
│   │   │   │   │   ├── context_tests.rs
│   │   │   │   │   ├── front_tests.rs
│   │   │   │   │   ├── restart_seed.rs
│   │   │   │   │   ├── restart_seed_tests.rs
│   │   │   │   │   └── tests.rs
│   │   │   │   ├── actor.rs
│   │   │   │   ├── attempt.rs
│   │   │   │   ├── claude_handoff.rs
│   │   │   │   ├── clear.rs
│   │   │   │   ├── cold_source.rs
│   │   │   │   ├── commit.rs
│   │   │   │   ├── control.rs
│   │   │   │   ├── control_tests.rs
│   │   │   │   ├── decision.rs
│   │   │   │   ├── effort_continue.rs
│   │   │   │   ├── hold_notice.rs
│   │   │   │   ├── migration.rs
│   │   │   │   ├── migration_tests.rs
│   │   │   │   ├── origin.rs
│   │   │   │   ├── origin_tests.rs
│   │   │   │   ├── owner_tests.rs
│   │   │   │   ├── projection.rs
│   │   │   │   ├── projection_tests.rs
│   │   │   │   ├── readiness_hold.rs
│   │   │   │   ├── readiness_hold_tests.rs
│   │   │   │   ├── refused.rs
│   │   │   │   ├── requeue_tests.rs
│   │   │   │   ├── retained.rs
│   │   │   │   ├── retry_wait.rs
│   │   │   │   ├── retry_wait_test_support.rs
│   │   │   │   ├── retry_wait_tests.rs
│   │   │   │   ├── rotation.rs
│   │   │   │   ├── routine_settlement.rs
│   │   │   │   ├── source_admission.rs
│   │   │   │   ├── sources.rs
│   │   │   │   ├── start_failure.rs
│   │   │   │   ├── start_failure_tests.rs
│   │   │   │   ├── unit_tests.rs
│   │   │   │   └── unkeyed.rs
│   │   │   ├── v2_types/
│   │   │   │   ├── cold_source.rs
│   │   │   │   ├── effort_restart.rs
│   │   │   │   ├── retry_wait.rs
│   │   │   │   └── rotation.rs
│   │   │   ├── compat.rs
│   │   │   ├── compat_tests.rs
│   │   │   ├── mend.rs
│   │   │   ├── mend_tests.rs
│   │   │   ├── prefix.rs
│   │   │   ├── root_test_support.rs
│   │   │   ├── snapshot.rs
│   │   │   ├── v2.rs
│   │   │   └── v2_types.rs
│   │   ├── registry_purge/
│   │   │   ├── closed_gate_tests.rs
│   │   │   ├── current_entry_tests.rs
│   │   │   └── idle_verdict.rs
│   │   ├── active_source_dedup.rs
│   │   ├── actor_lifetime.rs
│   │   ├── captured_ready_delivery.rs
│   │   ├── checked_purge.rs
│   │   ├── claim_observation.rs
│   │   ├── clear_channel.rs
│   │   ├── clear_fence.rs
│   │   ├── clear_trust_tests.rs
│   │   ├── closed_verdict.rs
│   │   ├── dispatch_cleanup.rs
│   │   ├── dispatch_reservation.rs
│   │   ├── episode_identity.rs
│   │   ├── front_requeue.rs
│   │   ├── headless_start.rs
│   │   ├── herdr_user_stop.rs
│   │   ├── http_terminate.rs
│   │   ├── inbound_order.rs
│   │   ├── inbound_order_restore_tests.rs
│   │   ├── incarnation.rs
│   │   ├── injected_inputs.rs
│   │   ├── injected_inputs_tests.rs
│   │   ├── intervention.rs
│   │   ├── lease_release.rs
│   │   ├── mailbox_observation.rs
│   │   ├── mailbox_unreachable_tests.rs
│   │   ├── overflow.rs
│   │   ├── overflow_s2b_tests.rs
│   │   ├── pending_queue_persistence.rs
│   │   ├── policy_close.rs
│   │   ├── policy_tail.rs
│   │   ├── queue_cancellation.rs
│   │   ├── queue_enqueue.rs
│   │   ├── queued_head.rs
│   │   ├── queued_head_prefix_tests.rs
│   │   ├── queued_head_s2a_tests.rs
│   │   ├── queued_head_tests.rs
│   │   ├── recovery_kickoff.rs
│   │   ├── recovery_kickoff_tests.rs
│   │   ├── registry_purge.rs
│   │   ├── remint_fence.rs
│   │   ├── reply_results.rs
│   │   ├── restart_operation.rs
│   │   ├── restart_operation_tests.rs
│   │   ├── retired_exclusion.rs
│   │   ├── retry_prompt_codec.rs
│   │   ├── source_generation.rs
│   │   ├── source_generation_origin_tests.rs
│   │   ├── test_support_tests.rs
│   │   ├── turn_finished_signal.rs
│   │   ├── witnessed_release.rs
│   │   └── witnessed_release_tests.rs
│   ├── turn_summary_line/
│   │   ├── quota/
│   │   │   ├── statusline.rs
│   │   │   └── statusline_tests.rs
│   │   ├── quota.rs
│   │   └── quota_tests.rs
│   ├── agent_channels.rs
│   ├── agent_channels_reload_pg_tests.rs
│   ├── agent_identity.rs
│   ├── agent_protocol.rs
│   ├── analytics.rs
│   ├── auto_queue.rs
│   ├── automation_candidate_contract.rs
│   ├── automation_candidate_materializer.rs
│   ├── calendar_sync.rs
│   ├── channel_roles.rs
│   ├── claude.rs
│   ├── claude_command.rs
│   ├── claude_compact_context.rs
│   ├── claude_compact_trigger.rs
│   ├── codex.rs
│   ├── codex_tmux_wrapper.rs
│   ├── cswap.rs
│   ├── dcserver_singleton.rs
│   ├── discord_config_audit.rs
│   ├── discord_dm_reply_store.rs
│   ├── disk_monitor.rs
│   ├── dispatch_gate.rs
│   ├── dispatch_watchdog.rs
│   ├── dispatched_sessions.rs
│   ├── dispatches_followup.rs
│   ├── escalation_cooldown.rs
│   ├── explicit_auth_route.rs
│   ├── github_issue_creation.rs
│   ├── hang_forensics.rs
│   ├── health_diagnostics.rs
│   ├── herdr_admission.rs
│   ├── herdr_admission_tests.rs
│   ├── herdr_launch.rs
│   ├── herdr_launch_tests.rs
│   ├── issue_announcements.rs
│   ├── kakao.rs
│   ├── kakao_message.rs
│   ├── kanban.rs
│   ├── kanban_cards.rs
│   ├── kanban_cards_snapshot_tests.rs
│   ├── krx_claude_tests.rs
│   ├── krx_config_tests.rs
│   ├── krx_db_b_tests.rs
│   ├── krx_db_tests.rs
│   ├── krx_db_unix_tests.rs
│   ├── manual_steer.rs
│   ├── mcp_config.rs
│   ├── mcp_config_atomic_write_tests.rs
│   ├── mcp_config_retirement_tests.rs
│   ├── mcp_config_snapshot_tests.rs
│   ├── message_outbox.rs
│   ├── message_outbox_circuit_authority.rs
│   ├── message_outbox_circuit_authority_tests.rs
│   ├── message_outbox_recovery.rs
│   ├── message_outbox_recovery_support.rs
│   ├── message_outbox_recovery_tests.rs
│   ├── mod.rs
│   ├── monitoring_store.rs
│   ├── opencode.rs
│   ├── operator_connectors.rs
│   ├── org_catalog.rs
│   ├── pane_readiness.rs
│   ├── pipeline_override.rs
│   ├── pipeline_routes.rs
│   ├── pr_summary.rs
│   ├── process.rs
│   ├── process_boot.rs
│   ├── provider.rs
│   ├── provider_auth.rs
│   ├── provider_auth_profile.rs
│   ├── provider_error_transcript.rs
│   ├── provider_exec.rs
│   ├── provider_hosting.rs
│   ├── provider_output_guard.rs
│   ├── provider_output_guard_tests.rs
│   ├── provider_poll_output_file_tests.rs
│   ├── provider_runtime.rs
│   ├── provider_teardown.rs
│   ├── provider_teardown_tests.rs
│   ├── queue.rs
│   ├── qwen.rs
│   ├── qwen_tmux_wrapper.rs
│   ├── recovery_defer.rs
│   ├── release_source.rs
│   ├── remote_stub.rs
│   ├── resident_loops.rs
│   ├── retrospectives.rs
│   ├── review_decision.rs
│   ├── running_binary.rs
│   ├── scheduled_messages.rs
│   ├── scheduling.rs
│   ├── session_activity.rs
│   ├── session_activity_heartbeat_tests.rs
│   ├── session_backend.rs
│   ├── session_evidence.rs
│   ├── session_forwarding.rs
│   ├── session_host.rs
│   ├── session_identity_metadata.rs
│   ├── session_resume.rs
│   ├── session_selector_validity.rs
│   ├── settings.rs
│   ├── stale_turn_reconciler.rs
│   ├── task_completion_v1.rs
│   ├── terminal_status_formatting.rs
│   ├── termination_audit.rs
│   ├── tmux_common.rs
│   ├── tmux_diagnostics.rs
│   ├── tmux_turn_liveness.rs
│   ├── tmux_wrapper.rs
│   ├── tool_output_guard.rs
│   ├── tui_prompt_control.rs
│   ├── tui_prompt_dedupe.rs
│   ├── tui_turn_state.rs
│   ├── turn_cancel_finalizer.rs
│   ├── turn_cancel_queue_guard.rs
│   ├── turn_host.rs
│   ├── turn_host_tests.rs
│   ├── turn_lifecycle.rs
│   ├── turn_orchestrator.rs
│   ├── turn_summary_line.rs
│   └── turn_summary_line_tests.rs
├── supervisor/
│   ├── orphan_recovery/
│   │   ├── boot.rs
│   │   ├── mod.rs
│   │   └── policy.rs
│   ├── decision_log_pg_tests.rs
│   └── mod.rs
├── test_support/
│   ├── serial_runtime.rs
│   └── wait.rs
├── ui/
│   ├── ai_screen.rs
│   └── mod.rs
├── utils/
│   ├── secret_file/
│   │   ├── fresh_tests.rs
│   │   └── private_directory.rs
│   ├── api.rs
│   ├── async_bridge.rs
│   ├── auth.rs
│   ├── bridge_deadline.rs
│   ├── dag.rs
│   ├── discord.rs
│   ├── env_flag.rs
│   ├── format.rs
│   ├── github_links.rs
│   ├── home_path.rs
│   ├── input_validation.rs
│   ├── loopback_url.rs
│   ├── mod.rs
│   ├── observed_task.rs
│   ├── parsed_bytes.rs
│   ├── redact.rs
│   ├── retention_days.rs
│   ├── secret_file.rs
│   └── wip_detect.rs
├── adk_base_lib.rs
├── adk_discord_lib.rs
├── adk_engine_lib.rs
├── adk_runtime_lib.rs
├── adk_test_support_lib.rs
├── api_caller_observability.rs
├── app_state.rs
├── bootstrap.rs
├── config.rs
├── config_live_reload.rs
├── credential.rs
├── error.rs
├── eventbus.rs
├── high_risk_recovery.rs
├── intake_consent_authority.rs
├── ke_assembly_test_host.rs
├── ke_auto_queue_test_host.rs
├── ke_auto_queue_unix_test_host.rs
├── ke_engine_test_host.rs
├── ke_engine_test_support.rs
├── ke_engine_unix_test_host.rs
├── ke_routines_tests.rs
├── ke_services_test_host.rs
├── ke_services_unix_test_host.rs
├── krx_claude_tests.rs
├── krx_config_tests.rs
├── krx_config_unix_tests.rs
├── krx_db_b_tests.rs
├── krx_db_tests.rs
├── krx_services_tests.rs
├── krx_session_host_tests.rs
├── krx_tui_o_tests.rs
├── krx_tui_o_unix_tests.rs
├── launch.rs
├── lib.rs
├── logging.rs
├── main.rs
├── manual_intervention.rs
├── phase_gate.rs
├── pipeline.rs
├── queue_contract.rs
├── receipt.rs
├── reconcile.rs
├── test_env_panic_probe.rs
└── test_support.rs
```
<!-- END GENERATED: SRC TREE -->

## High-Signal Module Map

### Top-Level Rust Modules

This table is generated from the current `src/` root and fails CI when a new top-level module or directory lacks a description.

<!-- BEGIN GENERATED: TOP LEVEL MODULE MAP -->
> Generated by `python3 scripts/generate_inventory_docs.py`. Update `TOP_LEVEL_MODULE_PURPOSES` when `src/` top-level entries change.

| Path | Purpose |
| --- | --- |
| `src/cli/` | Operator-facing CLI commands, direct API shims, migrations, and Discord send helpers. |
| `src/compat/` | Centralised home for compatibility/legacy/fallback shims (#1076). Each public item carries a `REMOVE_WHEN` comment so retirement is grep-driven. |
| `src/config/` | Config newtypes extracted from the `config.rs` facade, including the provider-keyed `AgentChannels` map. |
| `src/db/` | PostgreSQL access layer, migration helpers, and schema authority. |
| `src/dispatch/` | Dispatch context construction, review metadata, and worktree targeting. |
| `src/domain/` | Shared pure values and static contracts. |
| `src/engine/` | QuickJS policy runtime, hook wiring, transition logic, and Rust-JS bridge ops. |
| `src/github/` | GitHub sync, issue triage, and Definition-of-Done mirroring. |
| `src/kanban/` | High-level kanban orchestration, state machine facade, and shared test support. |
| `src/krx_claude_tests/` | Test files moved out of KRX claude modules because they call root-crate items. |
| `src/krx_config_tests/` | Test functions moved out of KRX config/services inline test modules because they call root-crate items. |
| `src/krx_services_tests/` | Test functions moved out of KRX services test files because they call root-crate items. |
| `src/launch/` | Test-only hosts that declare KE tests calling root-crate items, so they leave the KE crate. |
| `src/logging/` | Shared tracing adapters and tests for structured correlation fields. |
| `src/reconcile/` | Reconcile tests moved out of the inline module because they call root-crate items. |
| `src/runtime_layout/` | Managed runtime layout, memory-path migration, shared prompt sync, and skill deployment. |
| `src/server/` | Axum server boot, routes, workers, background loops, and WebSocket broadcast. |
| `src/services/` | Core runtime services: provider runners, Discord bot, queueing, memory, and platform helpers. |
| `src/supervisor/` | Runtime supervisor signals and recovery decisions for orphaned or stalled work. |
| `src/test_support/` | Test runtime that holds fixture serialization for the whole async body. |
| `src/ui/` | Compatibility shims for persisted UI/session types used by the Discord runtime. |
| `src/utils/` | Shared formatting and Unicode-safe string utilities. |
| `src/adk_base_lib.rs` | Library root of the `adk-base` workspace crate; builds the seed `domain` value contracts and `utils` pure helpers in place, which the parent re-exports under their old paths. |
| `src/adk_discord_lib.rs` | Library root of the `adk-discord` workspace crate; Discord delivery and session relay modules move here from the root library (#7353). |
| `src/adk_engine_lib.rs` | Library root of the `adk-engine` workspace crate; builds the engine modules (policy engine, dispatch, kanban, auto-queue, turn orchestration, services) in place, which the parent re-exports under their old paths. |
| `src/adk_runtime_lib.rs` | Library root of the `adk-runtime` workspace crate; builds the runtime modules (config, db, logging, the provider/TUI/session services) in place, which the parent re-exports under their old paths. |
| `src/adk_test_support_lib.rs` | Library root of the `adk-test-support` workspace crate; builds the `test_support` capped waits, serialized runtimes, lock holder records and source lexer in place for dev-dependencies only, which the parent re-exports under `#[cfg(test)]`. |
| `src/api_caller_observability.rs` | Request-principal classification and uniform log-only API caller attribution records for identity-consuming mutation paths. |
| `src/app_state.rs` | Shared HTTP route-handler state (`AppState`); lives at crate root below server+services so service-layer handlers reference it without a service→server backflow. |
| `src/bootstrap.rs` | Builds config, database, policy engine, and shared app state before launch. |
| `src/config.rs` | `agentdesk.yaml` parsing, configuration defaults, and shared test env helpers. |
| `src/config_live_reload.rs` | Hot-reloads `agentdesk.yaml` without a restart: a debounced `notify` watcher pre-validates edits and atomically swaps a process-global config snapshot, keeping the running config on failure and reporting restart-required infra changes. |
| `src/credential.rs` | Reads runtime credential files such as Discord bot tokens from the AgentDesk root. |
| `src/error.rs` | Shared HTTP and policy error type with typed codes and JSON response helpers. |
| `src/eventbus.rs` | In-process broadcast event bus (history/replay/batching) shared by the WS server layer and background services without a service→server backflow. |
| `src/high_risk_recovery.rs` | PG-only high-risk recovery tests for boot reconciliation and review refire paths. |
| `src/intake_consent_authority.rs` | Owns the opaque before-effects consent proof and mounts the service issuer gated by worker-private scope keys. |
| `src/ke_assembly_test_host.rs` | Mounts KE assembly tests that use the root Discord registry and runtime fixtures. |
| `src/ke_auto_queue_test_host.rs` | Test-only host for KE auto-queue, dispatch, and database tests that use root-crate items. |
| `src/ke_auto_queue_unix_test_host.rs` | Unix test host for KE auto-queue and database tests that use root-crate items. |
| `src/ke_engine_test_host.rs` | Test-only host for KE policy engine tests that use root-crate items. |
| `src/ke_engine_test_support.rs` | Supplies the root test policy engine constructor with the Discord slot-row guard. |
| `src/ke_engine_unix_test_host.rs` | Unix test host for KE policy engine tests gated on `cfg(all(test, unix))`. |
| `src/ke_routines_tests.rs` | Test-only host that declares KE routine and scheduled-message tests calling root-crate items. |
| `src/ke_services_test_host.rs` | Mounts KE service tests that use root and Discord fixtures. |
| `src/ke_services_unix_test_host.rs` | Mounts KE service tests under `cfg(all(test, unix))`. |
| `src/krx_claude_tests.rs` | Shares the Claude Herdr first-input fixtures with KE, ROOT, and Discord tests. |
| `src/krx_config_tests.rs` | Test-only host that declares KRX config/services tests calling root-crate items, so they leave the KRX crate. |
| `src/krx_config_unix_tests.rs` | Test-only host for KRX config tests (config_live_reload, test_instance) declared under cfg(all(test, unix)) that call root-crate items. |
| `src/krx_db_b_tests.rs` | Test-only host that declares the second slice of KRX db tests calling root-crate items. |
| `src/krx_db_tests.rs` | Test-only host that declares KRX db tests calling root-crate items, so they leave the KRX crate. |
| `src/krx_services_tests.rs` | Test-only host that declares KRX services tests (cluster) calling root-crate items, so they leave the KRX crate. |
| `src/krx_session_host_tests.rs` | Test-only host that declares KRX session_host tests calling root-crate items, so they leave the KRX crate. |
| `src/krx_tui_o_tests.rs` | Test-only host that declares KRX tui_o tests calling root-crate items, so they leave the KRX crate. |
| `src/krx_tui_o_unix_tests.rs` | Test-only host for KRX tui_o tests originally gated on `cfg(all(test, unix))` that call root-crate items. |
| `src/launch.rs` | Starts the Tokio runtime and hands off to server boot. |
| `src/lib.rs` | Library crate boundary that exposes the server/CLI modules for the slim binary entry point and tests. |
| `src/logging.rs` | Tracing span helpers that stamp dispatch, card, agent, and hook context onto logs. |
| `src/main.rs` | Binary entry point. Dispatches CLI commands or boots the server runtime. |
| `src/manual_intervention.rs` | Manual intervention parsing and helpers shared by Discord reply/requeue flows. |
| `src/phase_gate.rs` | Immutable typed phase-gate declarations and snapshot compatibility checks shared by HTTP, policy dispatch, and durable reducers. |
| `src/pipeline.rs` | Pipeline stage loading, resolution, and transition helpers. |
| `src/queue_contract.rs` | Queue field compatibility contracts shared by planner prompts, API documentation, and runtime-facing consumers. |
| `src/receipt.rs` | Receipt parsing and workspace attribution helpers. |
| `src/reconcile.rs` | Boot-time reconciliation for persisted state and dispatch-runtime drift. |
| `src/test_env_panic_probe.rs` | Isolated test-fixture panic and environment restoration probes. |
| `src/test_support.rs` | Test-only Rust source lexer that strips comments and masks literals for `include_str!` guards. |
<!-- END GENERATED: TOP LEVEL MODULE MAP -->

### Discord Runtime

| Path | Purpose |
| --- | --- |
| `src/services/discord/mod.rs` | Shared bot state, boot wiring, cross-module exports. |
| `src/services/discord/router/` | Message intake, thread binding, dispatch guard, control intent parsing. |
| `src/services/discord/turn_bridge/` | Turn execution lifecycle, completion guard, retry handling, memory capture. |
| `src/services/discord/session_runtime.rs` | Session bootstrap, path/worktree resolution, per-channel session state. |
| `src/services/discord/tmux.rs` / `tmux_reaper.rs` | tmux watcher lifecycle, stale session cleanup, reaping. |
| `src/services/discord/recovery_engine.rs` | Restart-time inflight turn recovery. |
| `src/services/discord/placeholder_controller/queued_card_gate.rs` | #5035: sole enforcement point for destroying a channel's queued `📬` card. Evaluates contract G (G1 ∧ G2) under the channel persist lock over the whole mailbox queue and hands out a `QueuedCardTeardown` token no other module can construct. |
| `src/services/discord/gateway.rs` / `discord_io.rs` / `queue_io.rs` | Discord gateway bridge and outbound/inbound message plumbing. |
| `src/services/discord/commands/` | Slash command handlers for session, config, diagnostics, models, receipts, skills. |
| `src/services/discord/agentdesk_config.rs` | YAML/DB/legacy config source-of-truth handling. |
| `src/services/discord/prompt_builder/` / `shared_memory.rs` | Turn prompt assembly and org/shared memory context. |

### Provider and Execution Services

| Path | Purpose |
| --- | --- |
| `src/services/claude.rs`, `codex.rs`, `gemini.rs`, `qwen.rs` | Provider-specific session execution and stream handling. |
| `src/services/provider.rs` / `provider_exec.rs` / `provider_runtime.rs` | Provider abstraction, dispatch, runtime metadata. |
| `src/services/session_backend.rs` | Child-process session backend for non-tmux execution paths. |
| `src/services/tmux_wrapper.rs`, `codex_tmux_wrapper.rs`, `qwen_tmux_wrapper.rs` | Provider wrappers used inside tmux-managed sessions. |
| `src/services/process.rs` / `platform/` | Process-tree control, shell helpers, binary resolution, tmux/platform utilities. |
| `src/services/queue.rs` / `turn_orchestrator.rs` / `turn_lifecycle.rs` | Per-channel queueing, cancellation, active turn bookkeeping. |

### Server and API

| Path | Purpose |
| --- | --- |
| `src/server/mod.rs` | Axum boot, router assembly, background/tick startup. |
| `src/server/routes/mod.rs` | API route registration under `/api`. |
| `src/server/routes/dispatches/` | Dispatch CRUD, Discord delivery, outbox, thread reuse. |
| `src/server/routes/review_verdict/` | Review verdict and decision routes plus review-state storage helpers. |
| `src/server/ws.rs` | Top-level WebSocket endpoint and broadcast plumbing. |
| `src/server/worker_registry.rs` | Supervised worker specs; mirrored to `docs/generated/worker-inventory.md`. |

## Generated Inventories

- `docs/generated/module-inventory.md` is the fastest way to answer “which module owns this code?” It is untracked; generate it locally first (see `docs/generated/README.md`).
- `docs/generated/route-inventory.md` is the authoritative endpoint-to-handler map. Prefer it over manually maintained tables.
- `docs/generated/worker-inventory.md` shows every supervised worker, its start stage, restart policy, and owner.
- `python3 scripts/generate_inventory_docs.py --check` is the CI drift gate for these inventories, the generated `src/` snapshot above, and the top-level module coverage table.

## Troubleshooting: Where to Look

### Discord turn did not start

1. `src/services/discord/router/message_handler.rs` — intake, session/worktree selection, dispatch context hints.
2. `src/services/discord/turn_bridge/mod.rs` — turn spawn, stream loop, completion path.
3. Provider file: `src/services/claude.rs`, `codex.rs`, `gemini.rs`, or `qwen.rs`.

### Session died or output stopped

1. `src/services/discord/tmux.rs` — watcher, session kill, resume, orphan handling.
2. `src/services/discord/turn_bridge/tmux_runtime.rs` — active token and watcher handoff helpers.
3. `src/services/tmux_diagnostics.rs` / `src/services/process.rs` — exit diagnostics and process-tree cleanup.
4. `src/services/discord/recovery_engine.rs` — restart-time restoration.

### Worktree or cwd is wrong

1. `src/services/discord/session_runtime.rs` — session path/worktree creation.
2. `src/dispatch/mod.rs` — card-scoped worktree resolution and dispatch context injection.
3. `src/cli/client.rs` — completion payload fallback for `completed_worktree_path`.

### Kanban or review state is wrong

1. `src/kanban/` — high-level card orchestration (`transition_core.rs`, `transition_cleanup.rs`, `hooks.rs`).
2. `src/engine/transition.rs` — canonical state transitions.
3. `src/engine/ops/kanban_ops.rs` — review-state sync bridge and SQL-side helpers.
4. `src/server/routes/review_verdict/` — review verdict/decision HTTP surface.

### API endpoint is missing or behaving unexpectedly

1. `src/server/routes/mod.rs` — confirm registration.
2. Relevant handler file under `src/server/routes/`.
3. `docs/generated/route-inventory.md` — confirm method/path/handler mapping.
4. `src/server/ws.rs` — for the top-level `/ws` endpoint.

### Startup failed

1. `src/bootstrap.rs` — config/db/runtime assembly.
2. `src/config.rs` — config load/defaults.
3. `src/db/mod.rs` and `src/db/postgres.rs` (`POSTGRES_MIGRATOR`, which embeds `migrations/postgres/`) — DB open/migrations.
4. `src/launch.rs`, `src/server/mod.rs` (`run`) — runtime and HTTP boot.

## Policy and Runtime Flow

- Policy definitions live in `policies/*.js`.
- Hook contracts live in `src/engine/hooks.rs`.
- Policy loading and execution live in `src/engine/loader.rs` and `src/engine/mod.rs`.
- Rust bridge functions live in `src/engine/ops.rs` plus `src/engine/ops/*.rs`.
- Tick orchestration lives in `src/server/mod.rs` (`policy_tick_loop`) and the supervised workers in `src/server/worker_registry.rs`.

## Session Execution Paths

### tmux-backed providers

1. Message intake: `src/services/discord/router/message_handler.rs`
2. Turn spawn: `src/services/discord/turn_bridge/mod.rs`
3. Provider execution: provider module + `*_tmux_wrapper.rs`
4. Watch/recovery: `src/services/discord/tmux.rs` and `src/services/discord/recovery_engine.rs`

### Child-process backend

1. Message intake: `src/services/discord/router/message_handler.rs`
2. Session spawn: `src/services/session_backend.rs`
3. Cleanup: `src/services/process.rs`

### Verified Codex fresh placement (B1b)

N4 stamp 뒤 N3 잔여는 배달하지 않는다. 같은 actor는 Hold와 경보로, 재시작은 경보와 함께 진행으로 끝난다. 원본은 보존된다.

Fresh placement and source consumption use separate gates. A proven fresh root may suspend denied historical cursors; their bytes and cursor metadata remain intact. Tool card rows and eligible unfinished summaries hold in-place rescope, while a cross-nonce bootstrap emits a preservation warning and continues without replaying denied sources.

### Session runtime state (issue #892)

Tmux-backed sessions keep four kinds of runtime state alongside each pane:
the provider jsonl stream (`.jsonl`), the input FIFO (`.input`), the launch
script (`.sh`), and an owner marker (`.owner`). These files live in a
**persistent** per-runtime directory rather than `/tmp/` so that a dcserver
restart does not render a still-alive tmux pane "unusable":

- **Persistent path:** `runtime_root()/runtime/sessions/` (mode `0o700`),
  resolved via `tmux_common::session_temp_path(session_name, ext)`. The
  directory is created at dcserver startup in `src/cli/dcserver.rs` and
  lazily re-created inside `agentdesk_temp_dir()` for early callers.
- **Legacy `/tmp/` fallback:** wrappers spawned before this migration
  still hold open fds on `/tmp/agentdesk-*` files. Readers go through
  `tmux_common::resolve_session_temp_path` which prefers the new path
  and falls back to the legacy `/tmp` location so `session_usable`
  checks (`claude::execute_streaming_local_tmux`,
  `codex::execute_streaming_local_tmux`,
  `qwen::execute_streaming_local_tmux`) keep re-attaching to live panes.
  Legacy files are **never** swept at startup — pre-migration wrappers
  may still be writing into them.
- **Size cap policy:** 20 MB rolling head-truncate, **only on the relay jsonl
  AgentDesk owns**. The watcher loop
  (`tmux_watcher/loop_poll_prologue.rs`) periodically — every
  `ROTATION_CHECK_EVERY` = 120 loop ticks, ~30s at the 250 ms base cadence —
  reaches `jsonl_rotation::rotate_owned_jsonl`, which calls
  `truncate_jsonl_head_safe(path, 20 MB, 15 MB)` to keep only the last ~15 MB
  worth of complete lines; a partial leading line is dropped so stream-json
  parsers never observe half-records. That rotation is gated on
  `tmux_common::classify_watcher_jsonl_owner` and rewrites only an `Owned`
  verdict's own resolved path — this session's `session_temp_path` /
  `legacy_tmp_session_path` jsonl. A TUI-direct watcher points at the provider's
  rollout transcript under the Claude/Codex home instead; that, and every other
  file AgentDesk does not own (operator override paths included), is refused,
  reported as "nothing rewritten", and left byte-for-byte (#5452).
- **Cleanup triggers:**
  - Recreate path inside each provider module calls
    `cleanup_session_temp_files(session_name)` before building a fresh
    session; it hits both persistent and legacy locations.
  - `turn_lifecycle::stop_turn_with_policy` calls
    `cleanup_session_temp_files` after a successful forced kill
    (force_kill_turn, `/clear`, etc).
  - `discord::tmux_reaper::reap_orphan_tmux_files` uses the same helper.
  - Startup orphan sweep: `discord::tmux::sweep_orphan_session_files`
    removes files in the persistent sessions dir whose stem has no
    matching live tmux session and whose oldest mtime is older than
    10 minutes. Deliberately skips `/tmp/` to avoid stomping on
    pre-migration wrappers.
- **Key helpers:** `src/services/tmux_common.rs`
  (`session_temp_path`, `legacy_tmp_session_path`,
  `resolve_session_temp_path`, `cleanup_session_temp_files`,
  `truncate_jsonl_head_safe`, `ensure_sessions_dir_on_startup`,
  `persistent_sessions_dir`).

## Data Model Anchors

- `migrations/postgres/` is the authoritative schema; `src/db/postgres.rs` (`POSTGRES_MIGRATOR`) applies it.
- Most operational state hangs off `agents`, `kanban_cards`, `task_dispatches`, `sessions`, `auto_queue_runs`, `auto_queue_entries`, `github_repos`, and `kv_meta`.
- If a doc or handler disagrees with the schema, trust `migrations/postgres/` and update the doc.
