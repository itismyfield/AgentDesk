# #8464 nextest 상위 50개 검증표

## 측정 기준

| 실행 | 검증 SHA | 워커 | 시험 수 |
| --- | --- | ---: | ---: |
| 이전 PR CI, 12-02 21:10 KST [46878485932](https://github.com/itismyfield/AgentDesk/actions/runs/46878485932) | `2a67c43c0a05` | 6 | 19,827 |
| PR CI, 12-05 05:09 KST [47415627336](https://github.com/itismyfield/AgentDesk/actions/runs/47415627336) | `f607d47434db` | 12 | 12,792 |
| CI Main, 12-05 05:04 KST [47414828357](https://github.com/itismyfield/AgentDesk/actions/runs/47414828357) | `5fa04ff1dd88` | 6 | 12,790 |

PR CI와 CI Main은 집계 시점의 최신 성공 실행이다. 기준 SHA `bf68b6195f91`의 CI Main은 워커가 실행 중이어서 직전 성공 실행을 사용했다. [기준 SHA의 실행 47423277969](https://github.com/itismyfield/AgentDesk/actions/runs/47423277969)

각 실행의 `nextest-worker-*-attempt-1` 아티팩트에서 통합 `junit.xml`의 `testcase/@time`을 초 단위로 읽었다. ID는 `(testsuite/@name, testcase/@name)`이다. 최근 두 실행의 합집합 12,792개에서 시험별 두 관측 중 큰 값으로 내림차순 정렬했다. 동률이면 ID 순이다. 상위 50개는 두 실행에 모두 있고 두 실행의 실패와 재시도는 각각 0건이다. 이전 PR 열에는 기존 기준 실행에서 같은 ID의 마지막 시도 시간을 넣었다. `—`는 해당 ID의 관측값이 없음을 뜻한다. [이슈의 기존 검증 기록](https://github.com/itismyfield/AgentDesk/issues/8464#issuecomment-7392684191)

최근 PR CI의 최장 `Run planned tests` 단계는 14분 22초로 목표 20분 이내다. 6개 워커로 실행한 CI Main에서는 같은 단계의 최장이 27분 01초였다. [PR 워커 3](https://github.com/itismyfield/AgentDesk/actions/runs/47415627336/job/145344436543) · [Main 워커 1](https://github.com/itismyfield/AgentDesk/actions/runs/47414828357/job/145359914672)

## 조치 판정

- **그대로** 6개. 기존 실행 방식을 유지한다. 9번은 활성 슬롯 한계 전후의 회수와 오래된 입력 인식을 한 경로에서 검증하므로 반복 수를 유지한다.
- **분리** 3개. 1번은 소스 전수 스캔을 기존 정적 검사로 옮길 후속 후보다. 7번과 21번은 실제 HTTP 요청·응답과 전달 단언을 유지하면서 재시도 대기와 타임아웃을 픽스처에서 제어할 후속 후보다.
- **serial** 41개. 기존 `shared-fixture`를 유지한다. 이 그룹은 워커당 동시 실행이 1개다. 15번은 같은 그룹에서 PR 46.208초, Main 0.992초로 편차가 컸다. [nextest 설정](../../.config/nextest.toml)

CI 그룹은 두 최근 실행과 기준 SHA가 공유하는 `profile.ci` 필터를 적용한 결과다. `기본`은 `shared-fixture` 밖을 뜻한다. 이 기록 변경에서 시험과 단언의 추가·삭제는 각각 0건이다.

| 순위 | 바이너리 ID | nextest 시험 이름 | 이전 PR (초) | PR CI (초) | CI Main (초) | CI 그룹 | 조치 |
| ---: | --- | --- | ---: | ---: | ---: | --- | --- |
| 1 | `adk-discord` | `services::discord::tmux::watcher_lifecycle::n4d2_boundary_tests::n4d2_dormant_census_counts_actual_production_callers` | 95.691 | 67.912 | 103.319 | 기본 | 분리 |
| 2 | `agentdesk` | `services::discord::runtime_bootstrap::gateway_handback_integration_tests::empty_handbacks_survive_restart_then_suppression_keeps_serving_and_self_fences_pg` | 86.218 | 86.237 | 86.286 | shared-fixture | serial |
| 3 | `agentdesk` | `services::discord::dl_turn_bridge_unix_test_host::judged_stop_tests::native_contract::preserve_stop_failed_command_notice_once_and_reader_continues` | 68.489 | 68.534 | 68.243 | shared-fixture | serial |
| 4 | `agentdesk` | `services::discord::tui_prompt_relay::relay_e2e::herdr_terminate_e2e::m2_1621_real_intake_through_termination_to_one_herdr_start_pg` | 67.353 | 66.563 | 66.490 | shared-fixture | serial |
| 5 | `adk-discord` | `services::discord::tmux::tmux_watcher::o_evidence_tests::i7441b_actual_o_terminal_denials_and_true_orphans_pg` | 60.589 | 61.259 | 61.260 | shared-fixture | serial |
| 6 | `agentdesk` | `services::discord::health::o_transition::codex_context::tests::retention_e2e::pg_codex_native_configured_herdr_sweep_retires_aged_backlog` | 60.465 | 60.485 | 60.281 | shared-fixture | serial |
| 7 | `adk-discord` | `services::discord::krx_tui_o_test_host::repost_io::local_retry_io_tests::local_retry_http_uses_the_ledger_payload_and_spends_only_one_additional_post` | 60.185 | 60.318 | 60.409 | shared-fixture | 분리 |
| 8 | `agentdesk` | `services::discord::commands::control::codex_clear_relaunch_tests::canary_clear_reopens_launch_without_releasing_old_source_pg` | 7.329 | 51.639 | 58.160 | shared-fixture | serial |
| 9 | `adk-runtime` | `services::tui_input::human_frame::history::v2::tests::history_v2_five_thousand_registrations_return_slots_and_keep_old_recognition` | 39.406 | 49.873 | 56.342 | shared-fixture | 그대로 |
| 10 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::idle::a_pane_under_another_account_is_replaced_before_any_front_is_written` | 55.222 | 55.251 | 55.162 | shared-fixture | serial |
| 11 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::idle::an_idle_pane_takes_each_queued_front_once_through_its_own_observer` | 55.010 | 55.017 | 55.179 | shared-fixture | serial |
| 12 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::idle::an_unobserved_busy_arrival_waits_and_starts_once_after_the_turn_boundary` | 55.082 | 55.051 | 55.040 | shared-fixture | serial |
| 13 | `agentdesk` | `services::discord::dl_tmux_watcher_test_host::o_capsule_origin_tests::evidence_ack::i7441c_missing_mismatched_foreign_or_unreadable_evidence_records_pg` | 53.224 | 53.208 | 53.591 | 기본 | 그대로 |
| 14 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::effort_refused_tests::a_refused_effort_continuation_loses_every_body_copy_across_restart_pg` | 49.262 | 48.977 | 49.226 | shared-fixture | serial |
| 15 | `agentdesk` | `services::discord::dl_turn_presence_test_host::owner_tests::cross_runtime_owner_e2e_tests::clear_owner_race_tests::a2_conflicting_foreign_runtime_owners_hold_canary_dequeue_pg` | 1.525 | 46.208 | 0.992 | shared-fixture | serial |
| 16 | `agentdesk` | `services::discord::tui_prompt_relay::session_rotation_settle::selector_tests::a_watcherless_herdr_pane_follows_on_its_own_bot_runtime_pg` | 46.244 | 45.940 | 46.022 | shared-fixture | serial |
| 17 | `adk-discord` | `services::discord::tmux::tmux_watcher::o_evidence_tests::i7441r1_duration_missing_late_body_remains_recorded_pg` | 43.265 | 43.422 | 45.660 | shared-fixture | serial |
| 18 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::person_origin::imessage_joins_a_native_busy_pane_without_a_mailbox_turn_pg` | 42.089 | 41.913 | 41.973 | shared-fixture | serial |
| 19 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::idle::metadata_hold::review_tests::readiness_review_modal_preserves_the_original_pg` | 41.677 | 41.857 | 41.854 | shared-fixture | serial |
| 20 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::a_start_waiting_across_a_restart_runs_once_after_the_carried_row_closes_pg` | 40.379 | 40.648 | 40.438 | shared-fixture | serial |
| 21 | `adk-discord` | `services::discord::krx_tui_o_test_host::repost_io::settle_over_http::a_lost_post_is_absent_only_when_a_real_read_proves_history_readable` | 40.193 | 40.256 | 40.241 | shared-fixture | 분리 |
| 22 | `agentdesk` | `services::discord::dl_recovery_engine_unix_test_host::herdr_terminal_restart_tests::a_restart_settles_admitted_kinds_and_leaves_other_turns_as_before_pg` | 36.991 | 39.775 | 38.140 | shared-fixture | serial |
| 23 | `agentdesk` | `services::discord::runtime_bootstrap::o_writer_host::fence_tests::b1b_fresh_launch_tests::ordinary_restart_tests::fresh_process_tests::scoped_fresh_process_not_found_rehydrates_and_retries_once_pg` | 39.161 | 37.525 | 37.739 | shared-fixture | serial |
| 24 | `agentdesk` | `services::discord::dl_turn_bridge_unix_test_host::judged_stop_tests::a_preserve_stop_keeps_a_turn_on_another_host_before_any_write` | 37.290 | 37.056 | 37.294 | shared-fixture | serial |
| 25 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::i8457r_marked_row_is_settled_by_the_waiting_start_pg` | 34.806 | 35.227 | 35.956 | shared-fixture | serial |
| 26 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::an_idle_late_read_is_registered_without_reading_the_pane_again_pg` | 34.964 | 35.082 | 35.743 | shared-fixture | serial |
| 27 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::a_start_held_late_by_a_native_turn_runs_once_after_it_ends_pg` | 35.282 | 35.137 | 35.518 | shared-fixture | serial |
| 28 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::a_start_naming_no_pane_waits_on_the_pane_discord_names_pg` | 35.028 | 35.233 | 35.251 | shared-fixture | serial |
| 29 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::a_start_waits_unclaimed_while_its_pane_reads_unknown_pg` | 35.360 | 34.887 | 35.221 | shared-fixture | serial |
| 30 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::a_start_behind_a_restarted_herdr_row_is_delivered_once_it_settles_pg` | 35.789 | 35.210 | 35.184 | shared-fixture | serial |
| 31 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::a_start_behind_an_unsettled_boot_input_is_delivered_once_it_settles_pg` | 34.960 | 34.646 | 35.168 | shared-fixture | serial |
| 32 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::native_read::a_start_whose_pane_name_lookup_failed_waits_unclaimed_until_named_pg` | 37.060 | 34.971 | 34.505 | shared-fixture | serial |
| 33 | `adk-discord` | `services::discord::krx_tui_o_test_host::repost_turn::always_on::always_on_first_post_confirmed_never_reposts_pg` | 31.042 | 34.830 | 32.037 | shared-fixture | serial |
| 34 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::a_turn_start_waits_out_a_native_busy_turn_then_runs_as_its_own_pg` | 34.810 | 34.746 | 34.590 | shared-fixture | serial |
| 35 | `adk-discord` | `services::discord::outbound::completed_turn_ledger::o_pending::tests::v10_at_key_cap_settles_with_local_and_runner_receipts_pg` | — | 33.975 | 34.105 | shared-fixture | serial |
| 36 | `agentdesk` | `services::discord::dl_turn_presence_test_host::owner_tests::cross_runtime_owner_e2e_tests::clear_owner_race_tests::midread_owner_tests::a2_s1_no_core_stale_canonical_periodic_phase_drains_fifo_pg` | 33.582 | 33.896 | 33.996 | shared-fixture | serial |
| 37 | `agentdesk` | `services::discord::dl_turn_presence_test_host::owner_tests::cross_runtime_owner_e2e_tests::clear_owner_race_tests::midread_owner_tests::a2_s1_no_core_stale_canonical_private_fixture_supervisor_drains_fifo_pg` | 33.865 | 33.667 | 33.871 | shared-fixture | serial |
| 38 | `agentdesk` | `services::discord::dl_recovery_engine_unix_test_host::replay_hold_tests::i7441b_restore_marker_three_completion_paths_then_aged_scan_pg` | 32.087 | 30.827 | 33.859 | shared-fixture | serial |
| 39 | `agentdesk` | `bootstrap::tests::boot_entries_select_approved_hosts_pg` | 27.330 | 27.690 | 33.229 | 기본 | 그대로 |
| 40 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::herdr_tests::reconnect::root_replaced_recovery_tests::clear_tests::rr_public_clear_then_next_input_attaches_past_a_vanished_pane_child_pg` | 32.230 | 31.953 | 32.758 | shared-fixture | serial |
| 41 | `agentdesk` | `services::discord::health::turn_deliver::inject_codex_tests::expanded_contract_counts_every_scan_through_the_real_owner_pg` | 18.380 | 26.786 | 32.507 | 기본 | 그대로 |
| 42 | `adk-discord` | `services::discord::krx_tui_o_test_host::repost_turn::activation::repost_failed_dispatch_outcomes_warn_pg` | — | 31.661 | 32.447 | shared-fixture | serial |
| 43 | `agentdesk` | `services::discord::health::turn_deliver::inject_tests::an_earlier_drain_containing_the_frame_is_not_its_receipt_pg` | 31.651 | 32.424 | 31.912 | 기본 | 그대로 |
| 44 | `agentdesk` | `services::discord::dl_tmux_watcher_test_host::o_capsule_origin_tests::evidence_ack::i7441b_claude_soft_frameaccepted_ack_and_o_lookup_share_deadline_pg` | 32.144 | 31.216 | 32.239 | 기본 | 그대로 |
| 45 | `agentdesk` | `services::discord::commands::control::codex_clear_relaunch_tests::absent_launch_tests::absent_pin_restored_head_reaches_fresh_provider_pg` | 3.571 | 32.175 | 29.831 | shared-fixture | serial |
| 46 | `adk-discord` | `services::discord::krx_tui_o_test_host::repost_turn::always_on::always_on_missing_post_reposts_once_at_confirmation_boundary_pg` | 30.803 | 31.837 | 32.107 | shared-fixture | serial |
| 47 | `agentdesk` | `services::discord::router::message_handler::provider_dispatch::herdr_tests::reconnect::root_replaced_recovery_tests::rr_01_restart_retires_the_proven_old_execution_and_fresh_turn_binds_n2_once_pg` | 32.130 | 31.919 | 31.733 | shared-fixture | serial |
| 48 | `adk-discord` | `services::discord::krx_tui_o_test_host::repost_turn::always_on::always_on_restart_requires_fresh_confirmation_before_one_repost_pg` | 30.917 | 31.872 | 31.902 | shared-fixture | serial |
| 49 | `agentdesk` | `services::discord::runtime_bootstrap::o_writer_host::fence_tests::b1b_fresh_launch_tests::ordinary_restart_tests::fresh_process_tests::ordinary_fresh_process_not_found_rehydrates_and_retries_once_pg` | 31.847 | 31.829 | 31.725 | shared-fixture | serial |
| 50 | `agentdesk` | `services::discord::runtime_bootstrap::gateway_handback_integration_tests::cancelled_deferred_restart_produces_zero_empty_handbacks_pg` | 30.850 | 31.137 | 30.900 | shared-fixture | serial |
