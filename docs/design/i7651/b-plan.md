# #7651 B 설계

<!-- doc-path-refs: removed src/services/discord/outbound/completed_turn_ledger/o_pending.rs -->
<!-- doc-path-refs: removed herdr_row_end.rs src/services/discord/health/recovery/carried_turn_close.rs src/services/discord/health/recovery/inflight_repair.rs -->
<!-- doc-path-refs: removed src/services/discord/health/recovery/stall_watchdog_task.rs src/services/discord/health/recovery/watchdog_pass.rs src/services/discord/health/relay_auto_heal.rs -->
<!-- doc-path-refs: removed src/services/discord/health/relay_auto_heal/producer_resume_pass.rs src/services/discord/health/watcher_respawn.rs -->
<!-- doc-path-refs: removed src/services/discord/health/watcher_respawn/live_bridge_guard.rs src/services/discord/recovery_engine/completion_delivery.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/completion_delivery/commit.rs src/services/discord/recovery_engine/herdr_admitted_restart.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs src/services/discord/recovery_engine/herdr_row_end/outcome.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end/owner.rs src/services/discord/recovery_engine/idle_captured_response.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/mod.rs src/services/discord/recovery_engine/producer_resume.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restart_notice.rs src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/downtime.rs src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/output_paths.rs src/services/discord/recovery_engine/restore_inflight/replay_decision.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/replay_hold.rs src/services/discord/recovery_engine/routing_orphan.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/terminal_text_idempotency.rs src/services/discord/recovery_engine/terminal_watcher.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/unadopted_answer.rs src/services/discord/recovery_paths/anchor_repost_gate.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_paths/controller_cutover.rs src/services/discord/recovery_paths/restart.rs src/services/discord/recovery_paths/shared.rs -->
<!-- doc-path-refs: removed src/services/discord/router/intake_gate/stale_turn.rs src/services/discord/turn_presence/activity/unbound/inflight_bound.rs -->
<!-- doc-path-refs: removed src/services/discord/relay_recovery.rs src/services/discord/relay_recovery/apply.rs src/services/discord/relay_recovery/decision.rs src/services/discord/relay_recovery/idle_tmux.rs src/services/discord/relay_recovery_auto_heal_apply.rs src/services/discord/relay_recovery_leaked_row_sweep.rs src/services/discord/relay_recovery_reattach_apply.rs -->
<!-- doc-path-refs: removed src/services/discord/footer_view_reconciler/mod.rs src/services/discord/inflight.rs src/services/discord/inflight/circuit_removal.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/clear_store/snapshot.rs src/services/discord/inflight/model/state_ops.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/relay_circuit_evidence.rs src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs -->
<!-- doc-path-refs: removed src/services/discord/outbound/turn_output_controller.rs src/services/discord/recovery_engine/jsonl_extract.rs -->
<!-- doc-path-refs: removed src/services/discord/session_relay_sink.rs src/services/discord/session_relay_sink/short_controller.rs -->
<!-- doc-path-refs: removed src/services/discord/session_relay_sink/task_notification_context.rs src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/completion_postlude.rs src/services/discord/turn_bridge/finalize_epilogue.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/headless_delivery.rs src/services/discord/turn_bridge/headless_delivery/intake_outbox_argument.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/post_loop_finalize.rs src/services/discord/turn_bridge/runtime_handoff_loop.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/runtime_handoff_loop/guarded_save.rs src/services/discord/turn_bridge/stream_loop.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_loop/types.rs src/services/discord/turn_bridge/stream_tick/output.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_controller_cutover.rs src/services/discord/turn_bridge/terminal_delivery.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery.rs src/services/discord/turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery/completion_proof.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs -->

기준은 main `92970bd7920f1052133f028684d839760da2f4d5`와 11-21 06:57 판정이다. Claude·Codex TUI의 구경로 게시, watcher 복구, inflight legacy 재생을 제거한다. sweep·정산·wake와 source discovery는 기존 위치 그대로 사용한다. 사용자에게 필요한 추가 동작은 재시작으로 끊긴 턴의 채널 안내 한 번과 대기 원본의 인계다. R1~R7을 착지 조건에 넣지 않는다. **구경로와의 동등성 증명은 DoD가 아니다.**

메인 확인 운영 로그에서 11-20 19:36 Claude 0행, 23:31 Claude 0행·Codex 1행을 읽었다. Codex 행은 `kept a held Herdr turn`으로 남았다. 21:30에는 agy `relay_recovery provider=antigravity`가 관측됐다. 배포는 보통 진행 중인 턴이 끝날 창을 기다린다. WSL에서 운영 로그를 직접 읽을 수 없어 메인 확인값을 인용했다. SSH로 재조회하지 않았다. 행 수는 빈도 근거이며 삭제 안전성은 아래 코드와 시험이 판단한다.

## 전수표

프로덕션 진입점 기준이다. main census의 lexical scan은 send site 275곳·108파일과 cutover gate 66곳·45파일을 확인했다. 이 수치에는 공용 transport·비본문도 들어가며 전수표 행 수와는 기준이 다르다. 같은 행의 여러 좌표는 하나의 호출 경계에 속하는 생산자와 sink다. 파일에 세 분기가 섞이면 각 도달 분기를 따로 센다. 본문 생산자는 [`check_tui_o_writer_census` L255–374](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/scripts/check_tui_o_writer_census.py#L255-L374)의 W 분류와 `BodySite`, 복구는 부팅·수동·주기·입력·handoff의 호출부와 re-export를 역추적했다. 표의 `지움`은 전용 코드 또는 Claude/Codex 분기이며, 공용 함수와 agy 호출이 있는 파일은 부분 삭제다. 아직 복구되지 않은 source와 소유권 `Unknown`에 구경로 쓰기 권한을 주지 않는다. 삭제를 적용할 코호트는 기존 O store로 재부팅이 되고 새 세션은 현행 fresh activation으로 시작함을 먼저 확인한다. Warm 최초 인수가 Legacy cursor를 기다리는 조건은 `src/services/tui_o/writer/host/first_init.rs:66–85`에 있다. 현행 TUI 경계로 아직 전환되지 않은 코호트는 먼저 기존 절차로 전환하며 R1 인수 동작으로 보완하지 않는다. 실행 허가의 기준은 routing과 지원되는 TUI 대상이며 provider 문자열만으로 headless를 자르지 않는다.

| 행 | 판정 | main 코드 좌표 | 삭제·유지 범위 |
|---|---|---|---|
| D01 | 지움 | `src/services/discord/tui_prompt_relay/claude_idle_runtime.rs:27–37,67–109`, `src/services/discord/tui_prompt_relay/source_tick.rs` | Claude idle tick의 legacy 본문 후보·본문 릴레이. source phase는 S01. |
| D02 | 지움 | `src/services/discord/tui_prompt_relay/codex_idle_rollout.rs`, `src/services/discord/tui_prompt_relay/source_tick.rs` | Codex idle rollout의 legacy 답변 replay/tail 및 본문 후보. 바인딩·회전은 S01. |
| D03 | 지움 | [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs#L1956-L1979), [T3 이전 terminal send](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_send.rs#L228-L252), `terminal_direct_fallback (T3 이전),645`, [T3 이전 terminal direct fallback edit](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_direct_fallback_edit.rs#L45-L83) | W01 terminal short·direct·edit 본문과 새 메시지 fallback. |
| D04 | 지움 | `terminal_long_chunks (T3 이전),477–511`, [T3 이전 task response authority](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/task_response_authority.rs#L414-L434) | W01 long-chunk 및 task-response 본문 백업. |
| D05 | 지움 | [T3 이전 streaming status tick](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/streaming_status_tick.rs), [T3 이전 provider output guard](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/provider_output_guard.rs#L97-L118) | W02/W03 rollover 본문과 provider snapshot 본문. |
| D06 | 지움 | `src/services/discord/footer_view_reconciler/mod.rs:357–366,434–445,479–489` | 기존 답변을 재전송하는 W04 body refresh/fallback만. 카드·상태 유지. |
| D07 | 지움 | `src/services/discord/turn_bridge/stream_tick/output.rs:71–99,299–322,341`, [`stream_tick::rollover_guard` L24–82](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/turn_bridge/stream_tick/rollover_guard.rs#L24-L82), `src/services/discord/turn_bridge/stream_loop/types.rs:85–121` | W14 및 W10e의 TUI preview·rollover·direct body 쓰기. |
| D08 | 지움 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:441,649,779–805,909–925`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:274–290,414–438,558`, `src/services/discord/turn_bridge/terminal_delivery.rs:163–182`, `src/services/discord/tui_prompt_relay/bridge_gateway.rs:3` (removed) | W10 short/controller/long/new-chunks의 TUI 본문만. O 결과·queue/dispatch completion 유지. |
| D09 | 지움 | `src/services/discord/turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs:238–269,353–378`, `src/services/discord/turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs:575–614` | W11/W13 TUI partial·foreign fallback 본문. 취소·목적지 판정과 비본문 유지. |
| D10 | 지움 | `src/services/discord/session_relay_sink.rs:619–710`, [`session_relay_sink::journal` L14–48](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/session_relay_sink/journal.rs#L14-L48), `src/services/discord/session_relay_sink/short_controller.rs:84–111`, `src/services/discord/session_relay_sink/task_notification_context.rs:343–370,474–498`, `src/services/discord/task_notification_delivery/response_chunks.rs` | W20/W21의 TUI 본문 생성·수정·task fallback만. 범위/영수증 소비, 비TUI delivery 유지. |
| D11 | 지움 | `src/services/discord/tui_prompt_relay/source_tick.rs`의 `codex_source_phase`, [T3 이전 restore retry](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore_retry.rs)의 `after_rehydration` (삭제됨) | Codex 재수화 뒤 legacy watcher retry와 완료 표식을 삭제했다. 확인된 소스는 기존 입력 큐를 깨운다. `restore.rs` (삭제됨)의 부팅 `restore_tmux_watchers`와 그 안의 `DeadSessionCleanup` 호출을 유지한다. |
| D12 | 지움 | `src/services/discord/router/message_handler/intake_turn.rs`, `watchdog (T3 이전),204–241,300–407` | ingress·paused watcher 복구 중 본문 릴레이 생성만. 인계/정지/held wake 유지. |
| D13 | 지움 | `src/services/discord/turn_bridge/runtime_handoff_loop.rs`의 `handle_runtime_handoff_loop_message` | 라이브 handoff에서 legacy 출력 watcher 재생성만. standby와 공유 사용자 세션 인계는 S16. |
| D14 | 지움 | [watchdog_pass.rs · L705-L708](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/recovery/watchdog_pass.rs#L705-L708), `src/services/discord/health/watcher_respawn.rs:233–292,306–397,484–557,710–819`, `src/services/discord/health/watcher_respawn/live_bridge_guard.rs` | 부재 탐지·force-clean 후 legacy watcher 재부착 분기. O 입력 회수/clear를 동반하는 경로는 S08. |
| D15 | 지움 | [구 relay_dead_reattach · L119-L165](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/relay_dead_reattach.rs#L119-L165), `src/services/discord/relay_recovery/decision.rs`의 `plan_relay_recovery` 내 `TmuxAliveRelayDead` 분기, `src/services/discord/relay_recovery/apply.rs:183–245`, `src/services/discord/relay_recovery_reattach_apply.rs:9`, `src/services/discord/recovery_engine/manual_rebind/mod.rs:913` | 자동/수동 `ReattachWatcher`의 legacy watcher 생성만. 동일 라우트의 dry-run·pin/queue 수리는 S10/S12. |
| D16 | 지움 | `src/services/discord/recovery_engine/restore_inflight.rs:257–423,790–900,1050–1079,1310–1351,1566–1605` | 부팅 시 wrapper/tail 본문 재생, legacy branch의 watcher 기동·fallback. terminal/custody 분기는 S14. |
| D17 | 지움 | `src/services/discord/recovery_engine/restore_inflight.rs:1774–1825,1959–2089`, `src/services/discord/recovery_paths/restart.rs:598–610,666`, `src/services/discord/recovery_engine/restore_inflight/output_paths.rs:31` | delivered anchor legacy repost 및 live pane의 legacy 재부착. 출력 경로 탐색의 공용 소비자는 그대로 사용한다. |
| D18 | 지움 | `src/services/discord/recovery_engine/restore_inflight.rs`의 `restore_inflight_states` 내 `spawn_turn_bridge` 호출과 `RestoredOutput::stream`, `read_holding_terminal`, `src/services/discord/recovery_engine/legacy_restart_replay.rs` (removed), `src/services/discord/recovery_engine/tmux_probe.rs` (removed) | 구형 reader→`spawn_turn_bridge`→generic auto-retry의 TUI legacy 재생, 이를 위한 분기/호출. #8295 소유 replay 판단/PG 관측은 S15. |
| D19 | 지움 | `src/services/discord/recovery_engine/completion_delivery.rs:301–341,441–530`, `src/services/discord/recovery_engine/terminal_text_idempotency.rs:530–663`, `src/services/discord/recovery_paths/controller_cutover.rs:198–209` | W30/W31/W32 legacy 본문 replacement, dedupe 호출, long fallback. O 증거·비본문 호출은 S13. |
| D20 | 지움 | `src/services/discord/health/recovery.rs:425–453,615–675`, `src/services/discord/recovery_engine/idle_captured_response.rs:36–109,349–385` | W33 stale-leak·idle captured response의 legacy 본문 send만. detection·terminal receipt·row clean은 S10/S13. |
| D21 | 지움 | [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L282), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L576) | Claude·Codex의 W34 partial 추출·게시. agy의 W34 본문은 A06, 비본문 표식은 S16. |
| D22 | 지움 | `src/services/discord/health/relay_auto_heal/producer_resume_pass.rs:34–48,46–82`, `src/services/discord/health/relay_auto_heal.rs:366–480,565–708` | 읽지 못한 Claude/Codex TUI 본문을 위해 watcher를 다시 붙이는 probe 재부착 분기만. `LegacyTmuxWrapper` 턴의 재부착과 기존 watcher nudge는 남긴다. 호출 loop의 sweep와 정산은 S02/S09. |
| S01 | 남겨 둠(tui_o 공용) | `src/services/discord/tui_prompt_relay.rs:274–287`, `src/services/discord/tui_prompt_relay/source_tick.rs:27–49,57–103,120–184`, `src/services/discord/tui_prompt_relay/claude_idle_runtime.rs:8–50` | source discovery, native binding, rotation과 Claude/Codex `row_end_pass`의 cadence. body 루프를 지워도 tick을 지우지 않는다. |
| S02 | 남겨 둠(tui_o 공용) | `src/services/discord/runtime_bootstrap/framework_setup.rs:166`, `src/services/discord/health/recovery/stall_watchdog_task.rs:3–23`, [watchdog_pass.rs · L188-L206](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/recovery/watchdog_pass.rs#L188-L206), [watchdog_pass.rs · L707-L709](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/recovery/watchdog_pass.rs#L707-L709), [producer_resume_pass.rs · L4-L84](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/relay_auto_heal/producer_resume_pass.rs#L4-L84) | watchdog 실행과 `sweep_leaked_inflight_rows` 도달, #7676 C2의 현행 주기·순서. |
| S03 | 남겨 둠(tui_o 공용) | `src/services/discord/relay_recovery.rs:72–73`, `src/services/discord/relay_recovery_leaked_row_sweep.rs:7–86`, `src/services/discord/inflight.rs:380–413` | 동일 파일·이름·provider 스캔·row capture 및 토큰 없는 회수 뒤 wake. |
| S04 | 남겨 둠(tui_o 공용) | `foreign_recovery (T3 이전),396–513`, [T3 이전 synthetic orphan reclaim](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_prompt_relay/synthetic_orphan_reclaim.rs#L63-L117) | FOREIGN 정산의 Complete/Cancel·episode/death/identity fence 및 전담 종료 요청. |
| S05 | 남겨 둠(tui_o 공용) | `src/services/discord/queue_io/input_owner/closed.rs:11–34`, `src/services/discord/queue_io/backstop.rs`, `src/services/discord/queue_io/input_owner/drive.rs:88–128`, `src/services/discord/turn_finalizer/episode.rs`의 옛 `claim_episode` | 해당 종료의 단 한 번 wake 책임, 토큰 해제 완료 이벤트, V2 재평가 및 single-flight. |
| S06 | 남겨 둠(tui_o 공용) | `src/services/discord/recovery_engine/herdr_row_end.rs:34–72,112–139,153–175,214–282`, `src/services/discord/recovery_engine/herdr_row_end/owner.rs:28–74,104–140`, `src/services/discord/queue_dispatch.rs:218–243` (삭제됨, #9307), `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:797–806` | 재시작 Herdr row의 전담 정산, 기존 identity/epoch guard, 기존 dequeue gate. 공유 기능의 소스·이름을 옮기지 않는다. |
| S07 | 남겨 둠(tui_o 공용) | `src/services/discord/health/recovery/carried_turn_close.rs:38–58,225–289,307–357` | O 전용 native end+O 전달 증거로 이월 행 정산, 수신 불명 시 기존 hold. |
| S08 | 남겨 둠(tui_o 공용) | `src/services/discord/health/watcher_respawn.rs:428–481,834–872`, `src/services/discord/health/watcher_respawn/live_bridge_guard.rs:29`, [inflight_repair.rs · L73-L112](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/recovery/inflight_repair.rs#L73-L112), [inflight_repair.rs · L118-L149](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/recovery/inflight_repair.rs#L118-L149) | 책임이 없어진 bridge/token/relay owner 회수와 입력 진척. watcher 재생성만 D14. |
| S09 | 남겨 둠(tui_o 공용) | `src/services/discord/health/relay_auto_heal.rs:339–364,762–783`, `src/services/discord/relay_recovery/apply.rs:119–177,246–334` | exact orphan-token finish, 큐 drain 및 공용 회수 verdict. |
| S10 | 남겨 둠(tui_o 공용) | `src/services/discord/relay_recovery.rs:249–326,330–356,422`, `src/services/discord/relay_recovery/idle_tmux.rs:1`, [T3 이전 destructive cancel gate](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/destructive_cancel_gate.rs#L369), `src/services/discord/router/intake_gate/stale_turn.rs:41–50`, `src/server/routes/health_api/session_repair.rs:97–103`, `src/server/mod.rs:516` | 수리/관측, Axis-B 및 idle/tail 증거를 쓰는 기존 안전 가드. |
| S11 | 남겨 둠(tui_o 공용) | `src/services/discord/inflight.rs:626`, `src/services/discord/inflight/circuit_removal.rs:27–35`, `src/services/discord/inflight/relay_circuit_evidence.rs`, `src/services/discord/relay_recovery_auto_heal_apply.rs:68,235` | durable circuit evidence/기존 증거 소비. legacy-only branch가 사라져도 공용 ledger/경계는 소비자가 있는 동안 유지. |
| S12 | 남겨 둠(tui_o 공용) | `src/server/routes/domains/runtime.rs:112–113`, [health_api.rs · L913-L964](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/server/routes/health_api.rs#L913-L964), [health_api.rs · L1081-L1111](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/server/routes/health_api.rs#L1081-L1111), [channel_runtime.rs · L369](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/recovery/channel_runtime.rs#L369), `src/services/discord/health.rs` | 수동 API의 shared verdict/행 정산·기존 권한. 지운 legacy watcher 액션을 apply로 성공 처리하지 않는다. |
| S13 | 남겨 둠(tui_o 공용) | `src/services/discord/recovery_engine/completion_delivery.rs:112–171,265–298,409–438,593–628`, `src/services/discord/outbound/completed_turn_ledger/o_pending.rs:148`, `src/services/discord/recovery_engine/idle_captured_response.rs:236–347` | exact delivery 증거/receipt/placeholder 비본문, O가 소유한 분기의 completion. 얇은 발송 포트도 공용. |
| S14 | 남겨 둠(tui_o 공용) | `src/services/discord/recovery_engine/restore_inflight.rs:67–117,133–152,210–255`, `src/services/discord/receipt_settle.rs`, `src/services/discord/recovery_engine/herdr_admitted_restart.rs:137` | 부팅 receipt/보류/전담 종료와 stop pin. 정상 scope와 구형/unknown 행 가드 유지. 기존 복구 결함 보완은 #8295. |
| S15 | 남겨 둠(tui_o 공용) | `src/services/discord/recovery_engine/restore_inflight.rs:155–165`, `src/services/discord/recovery_engine/restore_inflight/replay_hold.rs:149`, `src/services/discord/recovery_engine/restore_inflight/replay_decision.rs:1`, `src/services/discord/health/relay_auto_heal/producer_resume_pass.rs:14–18,63–67`, `src/services/discord/recovery_engine/producer_resume.rs:117,185–199,222–253` | 현행 replay hold/PG 판단, pending receipt의 producer resume 가드. #8295에서 다룰 경계를 여기에 옮기거나 확장하지 않는다. |
| S16 | 남겨 둠(tui_o 공용) | `src/services/discord/standby_relay.rs` (삭제됨)의 `run_standby_relay`, `tmux_restart_handoff (T3 이전),485`, `src/services/discord/restart_report.rs:169–189,450–465` | 혼합 standby/handoff 수명·명시적 `/restart` 완료 보고·기존 소유 가드. standby 복구 재설계는 #8295. |
| S17 | 남겨 둠(tui_o 공용) | `src/services/discord/runtime_bootstrap/recovery_flush.rs:40–53,74–79,89–122,135–141`, `src/services/discord/runtime_bootstrap/queued_recovery.rs:26–52,65–71,155–210,218–273` | catch-up, snapshot/dispatch marker/consent, 조건부 merge retry와 대기열 kickoff. |
| S18 | 남겨 둠(tui_o 공용) | `src/services/discord/runtime_bootstrap/shutdown.rs:114–181`, `src/services/discord/runtime_bootstrap/gateway_lease.rs:627–664`, `src/services/discord/runtime_bootstrap.rs:35–42` | 기존 배수·저장 순서와 gateway fence. hot swap, process generation 및 재조정 완료 경계. |
| S19 | 남겨 둠(tui_o 공용) | `src/services/turn_orchestrator/pending_queue_persistence/queued_recovery.rs:91`, `src/services/turn_orchestrator/queued_head/v2/actor.rs:18`, `src/services/discord/queue_io/input_owner/recovery.rs:8–42`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:756–781` | V2 파일 재채택, known-unsent만 requeue, durable receipt 및 held front 보존. |
| S20 | 남겨 둠(tui_o 공용) | `src/services/discord/runtime_bootstrap.rs`, `src/services/discord/runtime_bootstrap/o_writer_host.rs`의 `spawn`·`spawn_execution`·`resume_gateway`, `src/services/tui_o/writer/host/managed_start.rs`의 `start_managed` | O host·readiness 유지. `LegacyView` 채택 조회는 #8705 L1①c에서 삭제. 기존 writer의 정합성과 R1의 새 동작은 별개다. |
| S21 | 남겨 둠(tui_o 공용) | `src/services/discord/turn_bridge/headless_delivery.rs:185,319,508,596`, `src/services/discord/turn_bridge/headless_delivery/intake_outbox_argument.rs:3`, `src/services/discord/outbound/manual_delivery/resolved.rs:146–182`, [`message_outbox::body_census` L7–34](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/message_outbox/body_census.rs#L7-L34) | 검증된 headless/수동/outbox 전달 및 입력 provenance. 경계가 섞인 호출에서 TUI body만 제거한다. |
| S22 | 남겨 둠(tui_o 공용) | `src/services/discord/outbound/o_writer_io.rs:23–39,110,197`, `src/services/discord/outbound/turn_output_controller.rs:662,692,773`, `src/services/discord/outbound/transport.rs:22–42`, `src/services/discord/gateway.rs` | Discord transport·shared lease·편집/nonce. 몸통을 없앤 뒤에도 O와 비본문이 쓰는 포트. |
| S23 | 남겨 둠(tui_o 공용) | `no_result_exits (T3 이전),706–715`, [T3 이전 pre emit guard](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/pre_emit_guard.rs#L352), [당시 placeholder_controller.rs](https://github.com/itismyfield/AgentDesk/blob/a979f177ca8af1d7b64758bc7f3839b6be7dec03/src/services/discord/placeholder_controller.rs) (#9307에서 삭제), `src/services/discord/footer_view_reconciler/mod.rs:89,131,137,479` | no-result, placeholder와 footer의 비본문 상태 갱신. |
| S24 | 남겨 둠(tui_o 공용) | `src/services/discord/turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs:10,119,271–315,396–459`, `src/services/discord/router/message_handler/headless_turn.rs`, `src/server/worker_registry/registry.rs:394` | durable terminal custody, headless watcher 소비자와 session relay supervisor. legacy TUI 본문 효과만 D09/D10/D12에서 차단한다. |
| A01 | 남겨 둠(agy, #8274 뒤 지움) | `src/services/provider/registry.rs` (`resolve_kind_runtime_path`), `src/services/discord/turn_bridge/stream_tick/output.rs:299–322`, `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:649,779–805` | agy에서 도달하는 legacy live/terminal 전용 분기. provider 자체와 headless는 유지. |
| A02 | 남겨 둠(agy, #8274 뒤 지움) | [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs#L1956-L1979), [T3 이전 streaming status tick](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/streaming_status_tick.rs), `terminal_direct_fallback (T3 이전),645`, `src/services/discord/session_relay_sink.rs:619–710` | agy watcher·sink 및 그 본문 helper의 마지막 agy 호출. |
| A03 | 남겨 둠(agy, #8274 뒤 지움) | `src/services/discord/runtime_bootstrap/recovery_flush.rs:55–82`, [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs)의 `restore_tmux_watchers`, `src/services/discord/health/watcher_respawn.rs:484–557` | agy 부팅 watcher restore, force-clean 뒤 재부착. |
| A04 | 남겨 둠(agy, #8274 뒤 지움) | [구 relay_dead_reattach · L119-L165](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/relay_dead_reattach.rs#L119-L165), `src/services/discord/relay_recovery/apply.rs:183–245`, `src/services/discord/relay_recovery_reattach_apply.rs:9`, `src/services/discord/recovery_engine/manual_rebind/mod.rs:913` | agy 전용 `ReattachWatcher` 적용과 legacy watcher spawn. |
| A05 | 남겨 둠(agy, #8274 뒤 지움) | `src/services/discord/runtime_bootstrap/queued_recovery.rs`의 `restore_queued_work`, `src/services/discord/recovery_engine/restore_inflight.rs:305–423,1774–1825,1959–2089,2385–2420` | agy 기존 restart replay/watcher/reader. 공용 restore entry는 유지하며 agy legacy arm만 나중에 삭제한다. |
| A06 | 남겨 둠(agy, #8274 뒤 지움) | `src/services/discord/recovery_engine/completion_delivery.rs:301–341,441–530`, `src/services/discord/recovery_paths/restart.rs:598–610,666`, `src/services/discord/health/recovery.rs` (T3 이전 615–675행), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L306-L330) | agy legacy body·repost·stale-leak·partial 전달의 마지막 호출. |

`#7753 C2`의 실제 sweep 시험, O 소유 재시작 Herdr의 실제 정산/다음 입력 시험 등 앞 레그의 Rust 4건이 이 분류를 지지한다. 회수만 없앤 모델의 영구 정지는 sweep 제거 방지 대조군이다. 후속 정리 후보는 `relay_recovery` 아래 shared sweep의 모듈 이름과 배치 하나이며 이번에는 변경하지 않는다.

## 재시작·부팅

| 시점 | main 코드 좌표 | 삭제 뒤의 담당 경로 |
|---|---|---|
| dcserver 시작 | `handle_dcserver` (`src/cli/dcserver.rs`), `src/server/mod.rs:354`, `src/services/discord/runtime_bootstrap.rs:165,340–343,414`, `src/services/discord/runtime_bootstrap/gateway_runtime.rs:64` | worker와 gateway의 기존 부팅 경계를 유지한다. gateway writer는 기존 채널 권한으로 발송하고, worker는 로컬 입력·행 복구를 계속한다. |
| 배수와 재시작 경계 | `src/services/discord/runtime_bootstrap/shutdown.rs:114–181`, `src/services/discord/runtime_bootstrap/gateway_lease.rs:627–664`, `src/services/discord/runtime_store.rs:512–516` | 배수의 전·후 snapshot과 세대 fence를 유지한다. O의 현재 turn identity와 세대를 내구화해 끊긴 턴의 근거를 남긴다. |
| 채널 재부착 | `src/services/discord/runtime_bootstrap/recovery_flush.rs:70–82`, `src/services/discord/tui_prompt_relay/source_tick.rs:27–49,51–99,115–185`, `src/services/tui_o/writer/host.rs:609`, `src/services/tui_o/writer/actor.rs:378–400` | native source discovery·binding/rotation 및 기존 O writer 부팅으로 받는다. legacy watcher 등록은 삭제 대상이다. 소스가 Unknown이면 기존 hold/재관측으로 간다. |
| 진행 중 턴 판정 | `src/services/tui_o/shadow/seal.rs:89–128`, `src/services/tui_o/writer/input_facts.rs:486–492`, `src/services/discord/recovery_engine/restore_inflight.rs:103–117,210–225`, `src/services/discord/runtime_bootstrap/queued_recovery.rs`의 `restore_queued_work` | O의 source/turn 증거에서 직전 세대의 Open을 채택한다. 정확한 과거 inflight 표식은 기존 durable 증거 보조로 읽는다. legacy 본문/offset으로 재생을 시작하지 않는다. |
| 대기 원본 복원 | `src/services/discord/runtime_bootstrap/recovery_flush.rs:40–53,95–101,119–141`, `src/services/discord/runtime_bootstrap/queued_recovery.rs:47–52,65–71,155–177,218–273`, `src/services/discord/queue_io/input_owner/recovery.rs:8–42` | catch-up/queue snapshot/dispatch marker의 기존 merge, V2 adopt 및 receipt 복원 순서를 유지한다. 부팅 작업이 실패한 채널은 기존 held retry가 소유한다. |
| 첫 dequeue | `src/services/discord/runtime_bootstrap/o_writer_host.rs:399–408`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:770–781`, `src/services/discord/queue_dispatch.rs:218–243` (삭제됨, #9307), `src/services/discord/relay_recovery_leaked_row_sweep.rs:61–67` | boot reconcile·writer ready와 공용 정산 wake가 같은 V2 drive를 깨운다. 살아 있는 이전 턴/행은 기존 가드에서 보류하며 sweep이 종료를 처리한다. |

## 공백 채우기

### 끊김 안내 1회

1. **직전 세대의 근거.** O가 이미 관측하는 Open/Closed 경계에 최소 식별 정보를 남긴다. `(provider, Discord channel, source incarnation, native turn id 또는 exact episode nonce, born generation)`을 사용한다. 흡수 입력/재부착/부팅 횟수는 새 episode를 만들지 않는다. shutdown capture와 부팅 read-only census가 이미 종결을 증명한 행을 제외한다. 부팅에서는 `queued_recovery.rs:197`의 구세대 무효화 전에 정확한 이전 행의 키를 확보한다. 자체 증거를 가진 native turn은 O durable spool/ledger를 이어받아 boot replay가 새 세대 기록을 섞기 전에 판정한다. 계획 재시작에서는 배수 경계 전에 닫힌 턴을 제외하며, 사고 재시작에서는 직전 세대의 내구화된 마지막 상태를 기준으로 한다. 이전 O 기록이 없는 구형 행은 `provider/channel·session/source·turn identity·generation`이 일치할 때만 읽기 호환한다. 오래되었거나 `started_at`만 있는 행, forward schema, tokenless synthetic rebind, ownership Unknown 단독으로 끊김을 합성하지 않는다. 경계 뒤 provider가 끝날 수 있으므로 안내는 AgentDesk의 출력이 재시작으로 끊겼다는 사실만 알린다.
2. **발송 책임.** 새 작은 O writer child의 채널별 restart notice 작업 한 곳만 `재시작으로 턴이 끊겼습니다.`를 발송한다. boot, reconnect, watchdog은 필요한 경우 동일 키 intent를 제공한다. `src/services/discord/recovery_engine/herdr_row_end/outcome.rs:53–60`의 이미 O가 처리한 terminal은 그대로 silent다. 기존 공유 경로가 *같은 O episode의 재시작 끊김 안내*를 직접 게시할 경우에만 새 단일 intent/확인 포트를 호출한다. `herdr_row_end`, sweep, foreign 정산, receipt, 행 clear와 wake의 위치·순서는 유지한다. 다른 사유의 종료·취소, `/restart` 명령 완료 보고, agy는 각자의 기존 경계를 사용한다. 동일 episode를 알아보는 기존 report/anchor가 이미 같은 안내를 게시했다는 정확한 채널·작성자·내용 증거는 같은 intent의 완료로 읽는다. 정산만으로 안내가 발송됐다고 기록하지 않는다.
3. **중복 근거.** `src/services/tui_o/store/ledger.rs:655–669`의 동기 append와 `src/services/tui_o/writer/deliver.rs:595–641,831–906`의 채널 송신 lease, `Prepared`/`Posted` 확인을 재사용한다. 동일 lease 아래 `Attempted` 증거를 내구화한 뒤 처음 POST를 poll한다. 그 증거가 없는 `Prepared`와 보낸 뒤 답이 없는 `Attempted`는 재부팅 시 구분한다. 내구 키와 발송 의도를 원문 없이 보존하며 재기동/경합은 같은 intent를 읽는다. 기존 exact placeholder가 살아 있고 그 turn 소유임을 증명하면 같은 Discord message id의 고정 문구 편집을 재시도한다. 다른 카드나 이미 다른 턴이 사용하는 카드는 건드리지 않는다. fallback이 필요한 경우 동일 intent에 단일 작성자·메시지 표식을 먼저 저장하고, 기존 O POST 확인 루프에서 (a) 기존 생성의 ACK 또는 bot/채널/고유 표식이 일치하는 원격 기록은 `Posted`, (b) 발송이 어긋나지 않았다는 확정적인 미수락은 동일 intent의 재시도, (c) timeout, 빈 history, 권한 손실, 늦은 응답·상충은 `Uncertain`으로 보존한다. 재부팅 후 `Prepared`를 새 송신 허가로 쓰지 않는다. `src/services/tui_o/writer/confirm.rs:24–32,116–156`의 `NotFound`는 독자적으로 두 번째 CREATE의 권한이 아니다. TTL·본문 일치·process-local 캐시를 정확히 1회의 근거로 쓰지 않는다. ACK 뒤 crash에도 원격 효과가 남으므로 먼저 같은 메시지를 확인한다. 확정적 원격 증거가 영구히 사라지면 중복을 막기 위해 intent를 미정으로 보존한다. 이 경우 안내의 최종 전달은 보장할 수 없으며, 대기 원본의 재개는 별도 기존 이벤트에 따른다. 실제 transport 시험에서 미수락/늦은 성공을 구분하는 근거를 검증한 뒤 삭제를 허용한다.

### 대기 입력 유실 0

- 기존 `처음 수락 → V2 원본 fsync → claim/attempt → receipt → settle` 계약을 유지한다. `src/services/turn_orchestrator/queued_head/v2/actor.rs:18`의 실제 파일 재채택을 사용한다. V2의 native/Discord id·원문·순서·reply/첨부 참조를 보존한다. 부팅에서 동일 Discord id를 본 복구 snapshot, dispatch marker, catch-up은 새 원본을 만들지 않는다. 구형 snapshot의 merge 저장이 실패할 때 input과 marker의 custody는 `queued_recovery.rs:155–177,238–265`의 기존 held retry가 유지한다. 복원 단계에서 파싱할 수 없는 레코드를 빈 큐로 쓰지 않는다.
- `src/services/discord/queue_io/input_owner/recovery.rs:8–42`의 known-unsent만 같은 원본으로 다시 대기시킨다. 이미 제출/확인 중인 attempt는 기존 history/receipt로 정산하거나 미정으로 보존한다. ACK가 없다는 이유로 재전송하지 않는다. 공용 sweep과 Herdr row-end의 기존 identity guard가 old row를 닫고, token release 또는 `closed`가 큐를 다시 평가한다. 완료 후 recheck와 writer-ready가 기존 drive로 합류한다. 새 재시도 타이머와 임의의 행 삭제·provider 종료를 만들지 않는다.
- notice 확인이 늦어도 일반 V2 인계가 post 결과를 기다릴 새 barrier를 만들지 않는다. main에서 이미 receipt/terminal 증거를 요구하는 공유 정산 경로의 권한은 그대로 적용한다. 경쟁 중인 successor의 행·token·원본을 건드리지 않는다. 공정한 writer/queue 동작과 기존 host idle/회수 증거가 생긴 뒤 다음 입력이 결국 시작한다. 예를 들어 기존 same-session 미검증 이월 행(#7828)은 `src/services/discord/health/recovery/carried_turn_close.rs:236–240`에서 계속 보류된다. 이 경우를 위해 새 강제 해제 권한을 도입하지 않는다.

## agy

옵션 (a). #8274의 agy → tui_o 착지 및 해당 provider writer readiness 확인을 agy legacy 분기 삭제(B4)의 배포 선행 조건으로 둔다. Claude·Codex 삭제 조각 B0~B3은 이 조건과 독립이다. A01–A06은 그때까지 agy 실행을 그대로 받으며 이후 해당 legacy 분기만 제거한다. D 행 중 agy와 코드를 공유하는 곳은 먼저 범위와 호출자만 검토하고, 착지 전 범용 함수를 삭제하지 않는다. 원격 구현 ref는 `refs/review/i8274-design-1` (`5eb6a8cb65fa365d1408e21fe68363018c85c115`)과 `refs/review/i8274-s1-wip` (`91151eb3b84048e1c4263f9ec13b2fc328c9ea15`)를 확인했다. 범위 가드는 실제 `ProviderKind::Antigravity`/채널 라우팅과 writer 증거를 사용한다. agy가 아닌 비TUI·headless·수동 메시지까지 자르는 provider-wide 가드는 두지 않는다.

## R1

`refs/review/i7651-r1-fix5`의 `93aef932a9c6a76645ec36ced833e791a2ff7d61`는 xh CLEAN이고 앞 레그의 판정은 `r1_inert=no`다. `src/services/discord/runtime_bootstrap/o_writer_host.rs:504–515` → `src/services/tui_o/writer/host.rs:609` → `src/services/tui_o/writer/host/first_init.rs:37–199`은 운영 late adoption을 실행한다. R1은 legacy delivery frontier에 따른 `late_adopt`·`deferred`·`adoption` 시작점을 바꾼다. 기존 부팅 source 발견과 현재 writer를 그대로 쓰는 B에는 이 동작이 필요 없다. **R1은 B에서 제외하고 착지하지 않는다.** writer adoption 보류·거절·wake, 부팅 정산의 재설계, replay hold, standby 복구의 검토는 #8295에서 한다.

## 의존 재분류

| 이슈 | 분류 | 근거 |
|---|---|---|
| #7753 | 무관 | 이슈 본문은 #7676/F, 11-07 결정은 #7896을 착수 선행으로 둔다. 수동 legacy reattach는 삭제 준비 목록으로만 넘긴다. 이미 착지한 C2의 sweep 회수 후 wake는 유지한다. [#7753](https://github.com/itismyfield/AgentDesk/issues/7753) |
| #7323 | 삭제 착지 뒤 바로 풀림 | dispatch 전달 원장 통합의 #7651 쪽 조건은 출력 경로 정리의 착지다. #7676 선행은 별도 조건이다. [사용자 결정](https://github.com/itismyfield/AgentDesk/issues/7323#issuecomment-6626227223) |
| #7819 | 삭제 착지 뒤 바로 풀림 | 사라질 출력 시험에 중복 작업을 피하기 위해 남은 시험 양의 재산정을 미룬 결정이다. 재산정 기준은 실제 삭제 범위다. [사용자 결정](https://github.com/itismyfield/AgentDesk/issues/7819#issuecomment-6759374965) |

## 크기

예상 prod 파일 수와 순 코드 줄 수다. 혼합 파일은 같은 파일의 분기 삭제도 1파일로 센다. 설계 문서 커밋의 prod 실측과 구현 조각의 추정을 구분한다. 조각별 파일 수·순증은 공식 `pr_cap_prod.py`로 실측해 리뷰 전 확인한다. 스크립트의 `FILES, NET = 30, 1500`과 브리프 정지선 +1200을 사용하며 삭제 줄은 순증에서 차감된다.

| 조각 | 전수표 | prod 파일 추정 | 예상 추가 / 삭제 / 순증 |
|---|---|---:|---:|
| B0 안내·입력 진척 증명 | S06, S17–20, S22의 필요한 호출 추가·교체 및 새 writer child | 8 | +220 / −40 / +180 |
| B1 legacy live/body 제거 | D01–D10 | 29 | +90 / −570 / −480 |
| B2 watcher 복구 제거 | D11–D15, D22 | 20 | +75 / −475 / −400 |
| B3 inflight legacy 재생 제거 | D16–D21 | 16 | +75 / −1,255 / −1,180 |
| B4 agy 분기와 마지막 legacy-only 호출 제거 | A01–A06, #8274 착지 뒤 | 27 | +50 / −650 / −600 |

총 예상 순증 **−2,480**. 출발점은 B0의 호환·검증이다. B0~B3은 #8274와 독립이며 B4만 #8274 착지 뒤다. 1,000줄이 넘는 파일은 기존 블록 제거와 호출 교체만 한다. 지우는 함수·import·필드의 마지막 참조는 `rg`와 lint no-growth로 확인한다. 공용 helper를 삭제 조각의 순감에 포함하지 않는다. 구현 diff가 예산을 넘으면 조각을 다시 나눈 뒤 리뷰한다.

## DoD 개정안

1. Claude·Codex에서 전수표 D 행의 legacy 본문 게시, watcher 복구와 inflight legacy 재생이 제거되고, #8274 착지와 readiness 확인 후 A 행의 agy legacy 분기가 제거된다.
2. 공용 sweep, FOREIGN 정산, `closed` wake, Herdr row-end와 주기 호출은 현재 모듈에서 계속 작동한다. 현행 receipt·source binding·headless 전송의 호출 경계도 유지한다.
3. 검증된 재시작 중단 episode마다 정확한 채널의 끊김 안내는 **최대 1회**다(모든 상태). 원격 결과를 확정할 수 있으면 정확히 1회 보이고 `Posted`로 닫힌다. Prepared 뒤 history가 끝내 증명하지 못한 경우(`NotFound`·`Ambiguous`·`Unresolved`)는 미정으로 닫고 두 번째 CREATE를 하지 않으며, 그 안내는 보이지 않을 수 있다. 대기 입력의 인계·진행은 안내 결과를 기다리지 않는다. terminal 직전·직후, 두 번의 boot, 경쟁하는 복구 트리거, Discord 성공 뒤 로컬 ACK 손실, Prepared 뒤 POST 전 중단, history miss 뒤 늦은 성공을 시험한다.
4. 재시작 전에 수락한 대기 원본은 동일 id·내용·순서를 유지한다. 실제 provider 전달 또는 기존 receipt 정산까지 V2 custody가 이어지며, 회수 가능한 이전 행의 정산 뒤 다음 입력이 한번 시작한다.
5. `I7651Restart`에서 삭제만 한 모델은 안내 불변식 RED, 수정 모델은 두 불변식과 진행성 GREEN이다. Rust 구현 리뷰에서는 실제 entrypoint에서 각 원인 제거 뮤턴트의 RED와 원복 바이트 일치를 남긴다.
6. 구경로와의 동등성 증명은 DoD가 아니다. R1~R7과 #8295의 정교한 재시작 복구는 이번 착지 조건에서 제외한다.

## pro 첫 리뷰 기준 문장

> #7651 B를 검토해 주세요. 지우는 분기가 legacy 게시·watcher 복구·inflight legacy 재생에 한정되고 #8274 착지 전 agy와 기존 tui_o 공용 sweep/정산/wake가 보존되는지 확인해 주세요. 재시작 중단 episode가 정확한 채널에서 한 번만 안내되고, ACK 유실·재부팅·successor 경합에도 대기 입력 원본이 유실 없이 인계되어 다음 턴이 결국 시작하는지를 기준으로 판정해 주세요. **구경로와의 동등성 증명은 DoD도 리뷰 판정 기준도 아닙니다.** R1 및 #8295 동작은 이번 착지 기준에서 제외합니다.

## 상태 차트

기존 `docs/statecharts/input-single-path/InputOwnership.tla`의 completion-wake 전이와 첫 레그의 `CBSweepInit`·`CBSweepNext`를 재사용했다. 새 `I7651Restart`는 독립 공용 sweep을 그대로 두고 안내 intent/발송/확인과 durable 대기 원본의 모델을 더한다. 동일 채널에 0/1/2개의 중단 episode, 중복 부팅 1회, 응답 없는 원격 발송과 확정 미수락을 검사한다. B0 반영으로 안내 규칙을 `NoticeAtMostOnce`(모든 상태)와 `ClosedNoticeWasDelivered`(닫힌 안내는 전달됨)로 나눴다. `GiveUp`은 history miss를 종결 미정(`unknown`)으로 두는 B0 처분이며 새 CREATE 권한이 아니다. 완료는 `NoticesEventuallySettled`(전달 또는 미정 종결)로 검사하고, `NoticesEventuallyClosed`(전달로 종결)는 원격 확인이 결정적인 cfg에서만 GREEN이다.

| 경우 | 안내 최대 1회 | 닫힌 안내는 전달됨 | 대기 입력 유실 0 | 다음 입력 처리 | 안내 종결(전달·미정) | 전달로 종결 |
|---|---|---|---|---|---|---|
| 수정 전, legacy만 삭제하고 공유 sweep 유지 (`I7651RestartDeleteOnly`) | GREEN | **RED** | GREEN | GREEN | GREEN | 검사 안 함 |
| 수정 후 (`I7651RestartAfter`) | **GREEN** | **GREEN** | **GREEN** | **GREEN** | **GREEN** | 검사 안 함 |
| 원격 확인 결정적 (`I7651RestartDecisive`) | GREEN | GREEN | GREEN | GREEN | GREEN | **GREEN** |
| 원격 확인 영구 불가 (`I7651RestartUnknownForever`) | GREEN | GREEN | GREEN | GREEN | GREEN | **RED**(계약상 기대) |
| history miss 뒤 재생성 (`I7651RestartNotFoundRetry`) | **RED** | **RED** | GREEN | GREEN | RED(2부 상한의 산물) | 검사 안 함 |
| ACK 손실 뒤 확인 없이 재전송 (`I7651RestartBlindRetry`) | **RED** | **RED** | GREEN | GREEN | GREEN | 검사 안 함 |
| 공유 sweep 삭제 과거 반례 (`I7651RestartNoSweep`) | GREEN | GREEN | GREEN. 원본은 대기에 남는다. | **RED** | GREEN | 검사 안 함 |
| 확인 없이 대기 원본 폐기 (`I7651RestartDropInput`) | GREEN | GREEN | **RED** | **RED** | GREEN | 검사 안 함 |

TLC 1.7.4, 9 cfg의 기대 일치를 `scripts/ci/statecharts_tlc.py`로 확인한다. 종료를 위한 native idle, 공유 회수, 큐 drive와 원격 확인 시도(`Resolve` 또는 `GiveUp`)가 공정하게 수행되는 범위의 검사다. 모델의 `Resolve`는 확정 효과/미수락을 아는 포트다. Discord history가 언제 완전해지는지, 실제 capture가 모든 중단을 증명하는지, PG·파일 오류 후 복구를 TLC가 대신 검증하지 않는다. Rust 구현의 관련 실측과 삭제 조각의 gate는 DoD 3–5에서 확인한다.

### D21 watcher 종료 전이

TLC 1.7.4에서 `I7651RestartAfter.cfg`와 그 사본의 `Mut = "beforeD21"`를 비교했다. 수정 전에는 O 미소유 Claude·Codex가 표식과 partial을 함께 보내 `ClaudeCodexNoWatcherPartial`만 깨진다. 수정 후에는 표식만 같은 메시지에 편집하고, 결과 불명은 같은 대상을 편집했거나 전송 효과가 없었던 것으로 남긴다. agy가 보낸 partial은 별도로 센다. 전후 모두 `NoticeAtMostOnce`, `NoInputLoss`, `NextInputEventuallyProcessed`, `CBDeliverOnce`가 성립한다. 대기열은 동일 원본 하나로 추상화했다. `NoticeAtMostOnce`는 보이는 안내 수를 세므로 동일 대상에 대한 PATCH 재시도 횟수와 구별한다.

```mermaid
stateDiagram-v2
    [*] --> Interrupted
    Interrupted --> Marker: Claude 또는 Codex의 기존 메시지 편집
    Interrupted --> WithPartial: agy의 W34 본문 복구
    Interrupted --> Unknown: Discord 편집 결과 불명
    Interrupted --> NextInput: 대기 원본 보존·회수 및 큐 실행
```

| 전이 | 코드 좌표 |
|---|---|
| `RecoverNotice` | watcher의 대상 확인 및 편집 [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L116), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L278), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L326). 남은 continuation 회수 뒤 표식 편집, 편집이 404 Unknown Message로 거절되면 같은 채널에 표식 1회 새 게시 `src/services/discord/formatting/restart_marker.rs:18` (삭제됨). agy partial 추출·교체 [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L576), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L294). 부팅 intent `src/services/discord/recovery_engine/herdr_row_end.rs:262`. 현행 Claude·Codex는 채널 writer의 1초 확인이 부르는 `src/services/discord/turn_finalizer/active_supply.rs`의 `Port::observe_exit`가 provider 종료를 알아보고, `src/services/discord/turn_finalizer/provider_exit.rs`의 `Exited::end`가 끝난 provider의 턴에 안내를 낸다. 재시작 뒤 메일박스에 턴이 없으면 저장된 턴 식별자로 찾고, 안내는 실행 하나에 한 건으로 묶인다. provider가 살아 있으면 턴이 이어지므로 `interrupted`가 아니다. |
| `Prepare`, `Create`, `MissBeforeCreate` | 부팅 writer의 durable prepare와 POST 시도 `src/services/tui_o/writer/restart_notice.rs`, `src/services/tui_o/writer/deliver.rs:499`. |
| `Resolve`, `GiveUp` | 부팅 writer의 pending 확인과 확정·불명 종결 `src/services/tui_o/writer/deliver.rs:691`, `src/services/tui_o/writer/restart_notice.rs:46`. |
| `Queue` | 같은 episode의 row와 mailbox 정산, wake [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L432), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L471), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L538). 공용 회수와 다음 원본 처리 `src/services/discord/relay_recovery_leaked_row_sweep.rs:71`, `src/services/discord/queue_io/input_owner/drive.rs:443`. |
| `Reboot` | 대기 원본 복원 `src/services/discord/runtime_bootstrap/queued_recovery.rs:87`, durable 부팅 안내 확인 `src/services/tui_o/writer/restart_notice.rs:93`. |
| `DropInput` | 대기 원본을 보존하는 `src/services/discord/runtime_bootstrap/queued_recovery.rs:87`의 반례 전이. |
| `ProbeTick`, `NudgeExisting`, `NudgeUnavailable`, `SettleProbe` | D22 probe 진입 [producer_resume_pass.rs · L75](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/relay_auto_heal/producer_resume_pass.rs#L75). 기존 watcher nudge와 재부착 판정 `src/services/discord/health/relay_auto_heal.rs:117`, `src/services/discord/health/relay_auto_heal.rs:136`. |

| W34 운영 진입점 | 합류 |
|---|---|
| watcher 메인 루프의 세션 종료: [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs)의 `tmux_output_watcher_with_restore` | [T3 이전 liveness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/liveness.rs)의 `handle_tmux_watcher_observed_death` → `resume_aborted_restart_turn` |
| 출력 poll의 종료 [T3 이전 loop poll prologue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs#L322) | 같은 watcher 종료 통지 |
| 생존 poll의 종료 [T3 이전 loop poll prologue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs#L550) | 같은 watcher 종료 통지 |
| 결과 없이 빠져나갈 때 감지한 종료 [T3 이전 no result exits](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/no_result_exits.rs#L574) | 같은 watcher 종료 통지 |
| 공용 종료 통지 이후 [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L500) | 행이 있으면 [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L588)에서 편집 진입. 행이 없고 mailbox가 유휴면 기존 대기열 wake. |

### D13 라이브 RuntimeReady 전이

`I7651RestartD13Before`와 `I7651RestartD13After`는 라이브 Claude·Codex TUI 턴의 `RuntimeReady → 종료 영수증 → 대기열 진행`을 더한다. `RuntimeReady`는 기존 실행·새 실행·후속 턴의 행 재소유(stamp 거절)를 고르고, 시작 직후 종료로 `RuntimeReady` 없이 끝나는 경우와 재부팅으로 끊기는 경우도 포함한다. 대기열 drive는 이 영수증이 정산된 뒤에만 움직인다. 수정 전 소유 stamp는 출력 watcher를 claim해 영수증을 watcher가 쥐고, watcher는 본문 뒤에서 재개할 수 있어 종료가 보장되지 않는다. 수정 후 stamp는 locator만 기록하고 bridge가 영수증을 정산한다.

| 설정 | `NoLiveRuntimeWatcher` | `LiveReceiptEventuallySettled` | `NoticeAtMostOnce` | `NoInputLoss` | `NextInputEventuallyProcessed` |
|---|---|---|---|---|---|
| 수정 전 (`I7651RestartD13Before`) | **RED** | **RED** | GREEN | GREEN | **RED** |
| 수정 후 (`I7651RestartD13After`) | **GREEN** | **GREEN** | GREEN | GREEN | **GREEN** |

| 전이 | 코드 좌표 |
|---|---|
| `LiveRuntimeReady` | `src/services/discord/turn_bridge/stream_loop.rs:641`에서 받은 Claude·Codex·ProcessBackend의 좌표를 `src/services/discord/turn_bridge/runtime_handoff_loop.rs`의 `handle_runtime_handoff_loop_message`에서 저장한다. `src/services/discord/turn_bridge/runtime_handoff_loop/guarded_save.rs:122`의 `RuntimeLocator::stamp`가 소유자가 바뀐 행의 갱신을 거절한다. |
| `LiveEndsBeforeReady` | Herdr Claude 미확인 종료는 `RuntimeReady`를 보내지 않는다 `src/services/claude/herdr_turn/first_input.rs:666`. Codex는 `Completed`가 아니면 보내지 않는다 `src/services/codex/herdr_turn.rs:862`. |
| `BridgeSettlesReceipt` | watcher 위임 판정 `src/services/discord/turn_bridge/post_loop_finalize.rs:376`가 거짓이 되어 bridge가 종료 전달을 소유하고, `src/services/discord/turn_bridge/completion_postlude.rs` `run_completion_postlude`에서 `src/services/discord/turn_bridge/finalize_epilogue.rs:44`가 대기 턴 하나를 진행한다. |
| `WatcherSettlesReceipt` | D13 수정 전 모델에서만 도달한다. TB①b에서 tmux wrapper의 watcher 인계도 제거했다. |
| `Reboot` | 끊긴 턴은 기존 `RecoverNotice`·`Queue` 전이로 간다. |

| 진입점 | `RuntimeReady` 생산 | 합류 |
|---|---|---|
| Discord | [당시 `spawn_turn_bridge` 호출](https://github.com/itismyfield/AgentDesk/blob/80fd088005872462e1af934d1950cf055523fd22/src/services/discord/router/message_handler/intake_turn.rs#L1820) | Claude [T3 이전 fresh lifecycle](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/fresh_lifecycle.rs#L148), [T3 이전 warm followup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/warm_followup.rs#L508), [T3 이전 first input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/first_input.rs#L110), `src/services/claude/herdr_turn/first_input.rs:670`. Codex `src/services/codex/tui_session_launch.rs`, `src/services/codex/herdr_turn.rs:866`. 모두 `src/services/discord/turn_bridge/runtime_handoff_loop.rs`의 `handle_runtime_handoff_loop_message`. |
| HTTP | `src/server/routes/agents_turn_target.rs:237` → `src/services/discord/router/message_handler/headless_turn.rs`의 `spawn_turn_bridge` 호출 | 같은 provider 생산자와 같은 합류. |
| 루틴 | `src/services/discord/health/turn_deliver.rs:453` → `src/services/discord/router/message_handler/headless_turn.rs`의 `spawn_turn_bridge` 호출 | 같은 생산자와 같은 합류. |
| 직접 TUI | bridge와 `RuntimeReady`가 없다. 본문은 tui_o가 맡는다. | 해당 없음. |
| 부팅 | `src/services/discord/recovery_engine/restore_inflight.rs`의 `restore_inflight_states`가 `spawn_turn_bridge`를 호출하고 `RestoredOutput::stream`이 `RuntimeReady`를 보낸다. | 같은 합류. 복원된 TUI 턴도 watcher 없이 bridge가 정산한다. 부팅 watcher 복원 자체는 범위 밖. |

### W35 확정 완료 행

`I7651RestartW35Before`와 `I7651RestartW35After`는 재부팅 뒤 같은 채널의 사라진 TUI 앵커를 각각 재게시하거나 건너뛴 뒤 mailbox를 완료한다. 두 설정 모두 TLC에서 깊이 24, 고유 상태 6,300개를 탐색했고 `NoInputLoss`와 `NextInputEventuallyProcessed`를 통과했다. 수정 후 설정은 `NoCommittedAnchorRepost`도 통과했다. 수정 전 설정에 같은 불변식을 적용하면 재부팅 후 `DecideCommittedAnchor`가 `reposted`를 선택하는 세 번째 상태에서 위반한다.

### D11 부팅 복구와 첫 입력

| 단계 | 운영 진입점 | `I7651Restart` 전이 |
|---|---|---|
| 재시작 복구 | `runtime_bootstrap/recovery_flush.rs`의 복구 flush에서 [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs)의 `restore_tmux_watchers`를 호출한다. 전사 미발견 채널은 watcher 연결을 보류한다. 부팅의 `DeadSessionCleanup`은 그대로 호출한다. | `CodexBootRestore` |
| Codex 전사 지연 발견 | `tui_prompt_relay/source_tick.rs`의 `codex_source_phase` → `rehydrate_codex_source_bindings` → `rehydrate_existing_codex_tui_bindings`가 전사와 owner를 복원한다. `restore_codex_owner_channel`은 해당 세션의 소유권을 등록한다. | `CodexRehydrate`. 수정 전은 `CodexWatcherRetry`를 거쳤고 수정 후는 watcher 재등록 없이 읽기 준비 상태로 간다. |
| 부팅 대기 입력과 재시도 | `wake_exact_codex_owners`가 확인된 소스마다 한 번 `queue_io/backstop.rs`의 지연 큐 kick을 요청한다. 부팅의 `queue_dispatch/kickoff.rs`와 idle queue backstop도 대기 입력 실행을 시도한다. `queue_dispatch.rs`의 turn-mode dequeue가 `activity_now`로 판독한다. | `CBLook` 후 `CBPaste` 및 `CBSettle` |
| 새 owner 입력 | `router/message_handler/provider_dispatch/owner_input.rs`의 turn-mode 판독도 `activity_now`를 쓴다. [T3 이전 exact bound](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_presence/activity/unbound/exact_bound.rs)는 단일 local tmux owner의 살아 있는 pane과 검증된 Codex 전사를 요구한다. 판독 및 결과 게시 전에 소스의 일치를 확인한다. | 같은 `CBLook` 준비 조건 |
| 다른 호스트와 기존 실행 행 | `turn_presence/activity/unbound/herdr_bound.rs`와 `unbound/inflight_bound.rs`가 기존 판독을 맡는다. 소유권·호스트·inflight 정보가 불명확한 경우 새 local 경로를 열지 않는다. | D11 설정의 지연 발견 시나리오 범위 밖 |

D11 도입 당시 TLC는 변경 전 272개 상태(깊이 13), 변경 후 224개 상태(깊이 12)를 탐색했다. D19 W32 검증 당시 모델에서 CI와 같은 tla2tools 1.7.4로 `I7651RestartD11Before`(고유 상태 544개, 깊이 14)와 `I7651RestartD11After`(448개, 깊이 13)를 확인했다. 양쪽 모두 `NoInputLoss`, `CBDeliverOnce`, `NextInputEventuallyProcessed`를 통과했고 수정 후에는 `NoCodexWatcherRetry`도 통과했다. 모델은 주기적인 재수화와 대기 입력 재시도를 약공정 전이로 둔다. D11 도입 당시 `I7651RestartAfter`도 고유 상태 99,900개, 깊이 26으로 통과했다.

### D19 W32 중립 안내 호출 절단

아래 Rust 경로는 `src/services/discord/` 기준이다. 두 호출은 모두 `completion_delivery.rs:21`의 고정 문구만 넘긴다.

| 중립 안내 진입점 | 선택 조건과 합류 위치 |
|---|---|
| `Settle::Neutral` | `recovery_engine/herdr_row_end/outcome.rs:68,84`에서 실행은 끝났거나 입력 가능하지만 해당 요청의 결과가 불명인 경우 선택한다. `recovery_engine/herdr_row_end.rs:343,346`에서 전송한다. 같은 문구를 쓰는 `Settle::Notice`는 기존 W30 경로에 남는다. |
| `UnadoptedAnswer::NeutralNotice` | `recovery_engine/completion_delivery.rs:81,105,132`과 `recovery_engine/herdr_admitted_restart.rs:140`에서 선택한 모드가 `recovery_engine/unadopted_answer.rs:27–46`에 도달한다. 고정된 복구 원본이 없는 Claude·Codex TUI 답변은 Unix에서 37행의 전송을 거치고 `body_withheld`를 유지한다. |

| `I7651Restart.tla` 전이 | 코드와 결과 |
|---|---|
| `NeutralBegin` | `recovery_engine/herdr_row_end.rs:357,366–368`에서 채널과 카드를 확인한다. 카드가 있으면 footer 재편집을 억제하고 전송 간격을 지킨다. 카드가 없으면 `noCard`로 간다. |
| `NeutralEdit` → `closed` | `recovery_engine/herdr_row_end.rs:369–370`, `http.rs`의 `edit_channel_message`에서 기존 카드 PATCH가 성공하면 그 카드에 안내 한 건이 남는다. |
| `NeutralEdit` → `noCard` | `recovery_engine/herdr_row_end.rs:371`, `http.rs`의 `is_unknown_message`에서 404와 Discord 코드 10008을 함께 확인한다. |
| `NeutralEdit` → `edit` | `recovery_engine/herdr_row_end.rs:360–365,372`에서 PATCH 응답이 불명확하면 채널을 조회하고 행을 남긴다. 같은 회차에 POST하지 않는다. 다음 회차의 PATCH도 같은 카드를 편집한다. 삭제가 확인되면 해당 카드의 안내는 더 이상 보이지 않는다. |
| `NeutralReserve` | `recovery_engine/herdr_row_end.rs:375–385`와 `recovery_engine/restart_notice.rs:108–118`에서 W30과 같은 `reserve_direct`를 사용한다. 채널·제공자·턴 nonce·생성 세대별로 처음 예약한 호출만 `post`로 간다. 저장 오류면 행을 보존한다. |
| `NeutralPost` | `recovery_engine/herdr_row_end.rs:386–389`와 `outbound/confirmation.rs`의 `send_terminal_notice_http_once`에서 단발 게시한다. 확인되면 `closed`가 된다. 응답이 불명이면 채널을 조회하고 행과 예약을 보존한다. 다음 회차에도 카드가 없으면 `noCard`에서 예약을 다시 확인한다. |
| `NeutralReserve` → `unknown` | 이미 예약된 경우 `NoticeOnly`로 정산한다. 미확정 POST가 반영됐는지와 무관하게 다시 게시하지 않는다. `completion_delivery/commit.rs:23–32`는 `body_withheld`인 선택적 안내를 실패 영수증으로 정산하고 본문 커서를 유지한다. 저장된 `tui_terminal_error`가 있으면 `Delivered`일 때만 안내를 확정한다. |
| `Queue` | `recovery_engine/herdr_row_end.rs:284–289`에서 미확정 행을 보존한다. 정산 시 299–309행에서 행을 지운 뒤 `queue_io/input_owner/closed.rs:42`를 호출한다. 대기 입력 처리는 `queue_io/input_owner/drive.rs:443`에서 진행한다. |

회차 간 재진입을 허용한 예약 전 모델에서는 TLC가 깊이 4에서 `NoticeAtMostOnce` 위반을 찾았다. 카드가 없는 턴의 POST가 반영되고 응답이 유실된 뒤 같은 프로세스의 다음 회차에서 두 번째 POST가 반영됐다. `neutral_notice_unconfirmed_post_settles_on_next_pass_without_repost_pg`는 삭제된 카드에 대해 첫 회차의 행 보존, 두 회차의 POST 합계, 정산 뒤 대기 입력 인수를 검사한다.

D20 병합 전 예약을 반영한 모델을 TLC 2.19로 검사했다. 두 실행에서 `NoticeAtMostOnce`, `NoInputLoss`, `NextInputEventuallyProcessed`, `NoticesEventuallySettled`를 포함한 설정의 모든 검사가 통과했다.

| 실행 | 초기 안내 출처 | 초기 상태 | 고유 상태 | 깊이 |
|---|---|---:|---:|---:|
| 저장소의 `I7651RestartAfter.cfg` 전체 | `boot`, `claude`, `codex`, `agy`, `neutral` | 20 | 232,080 | 27 |
| 임시 한정 설정 | `neutral` | 4 | 32,280 | 21 |

한정 실행은 `I7651Restart`를 확장한 임시 모듈에 `NeutralSpec == RestartSpec /\ restartNotices[1].source = "neutral"`을 정의하고 전체 설정의 `SPECIFICATION`만 `NeutralSpec`으로 바꿨다. `RestartInit`은 두 에피소드가 같은 출처를 쓰도록 초기화한다.

모델의 `copies`는 현재 보이는 안내 수다. 예약 후 전송 전에 재시작하거나 미확정 POST가 반영되지 않으면 안내가 0건일 수 있다. 정확한 에피소드 키를 만들 수 없는 행은 W30과 같이 신규 게시를 생략하고 `NoticeOnly`로 정산하며, 모델의 검증 범위는 키가 있는 행이다. 다음 입력의 진행은 카드 편집·예약이 계속 실패하지 않고, 이후 행 회수와 큐 실행이 공정하게 진행된다는 조건에 달려 있다.

| 남은 W32 호출 | 실제 위치와 census |
|---|---|
| 본문 진입 4곳 | `recovery_engine/completion_delivery.rs:223,358,467`과 `recovery_paths/restart.rs`의 `try_recover_anchor_repost`가 공용 본문 함수에 진입한다. 467행의 상위 호출은 작업 나무 복구 거절 안내 `recovery_engine/restore_inflight.rs`의 `restore_inflight_states` 내 `observe_worktree_recovery_refusal` 호출 두 곳이다. |
| 기존 카드 교체 | `recovery_engine/completion_delivery.rs:552` → `recovery_engine/terminal_text_idempotency.rs`의 `replace_anchored_terminal_text`. `replace_long_message*` 2곳은 교체 한 번과 결과 변환 한 번이다. |
| 카드 없는 본문 송신 | `recovery_engine/completion_delivery.rs:576` → `recovery_engine/terminal_text_idempotency.rs`의 `relay_no_anchor_terminal_text`. 복구 문맥 유무에 따른 `send_long_message*` 2곳이다. |

[`check_tui_o_writer_census`](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/scripts/check_tui_o_writer_census.py)에서 `herdr_row_end.rs`의 `KEEP_NONBODY`는 단일 편집과 단발 게시 각 1곳이다. `terminal_text_idempotency.rs`의 `COV:W32` 및 [`tui_o_body_probes` L18–21](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/scripts/tui_o_body_probes.json#L18-L21)의 본문 관측 대상 4곳은 유지한다. 크레이트 소속과 모듈 목록에는 변경이 없다.

### D16 재시작 보고서와 배수가 끝난 결과

`I7651Restart.tla:291–386`은 요청 α가 준비된 뒤 그대로 커밋되거나, 최종 rename 실패로 취소된 다음 같은 프로세스에서 별도 채널의 β가 커밋되는 경우를 다룬다. `request`는 복원기가 현재 검사하는 행이고 `proof`는 실제 커밋된 요청이다. `DowntimeReject`는 α를 그대로 두고 검사 대상을 β로 옮긴다. 큐의 대기 입력과 진행성은 커밋된 채널 한 곳을 추적한다.

소유 봇은 같은 episode에 한 번만 발송을 예약한다. 예약 직후 재부팅하거나 응답을 잃으면 안내 상태는 `unknown`이다. 응답을 잃은 POST는 도착했을 수도 있고 누락됐을 수도 있다. 안내의 성공 응답은 큐 진행 조건에 포함되지 않는다. 원본이 있는 O 항목은 전체 전달 증명과 PG 영수증이 확보될 때까지 보존한다. 이전 원본이 남아 용량이 부족하면 현재 행도 남는다.

진행성은 소유 봇이 결국 복원을 실행하고, 안내 저장이 가능하며, 필요한 전달 증명과 PG가 복구되고, 보존 기간 안에 다음 복원에서 정산과 잠금 안 행 제거가 성공한다는 전제에 따른다. 재부팅은 최대 한 번이고 활성화된 큐 처리에는 약한 공정성을 둔다.

| TLC 1.7.4 설정 | 생성 / 고유 | 검사 결과 |
|---|---:|---|
| I7651RestartD16Before.cfg | 4,421 / 1,704 | 이전 본문 게시와 세 경계 위반을 검출했다. 상태 수는 예상 위반 네 개를 제외한 완전 탐색 기준이다. |
| I7651RestartD16After.cfg | 5,389 / 1,760 | 안전성 10개와 진행성 2개가 통과했다. |

`expected/input-single-path/I7651Restart.tsv`의 두 행을 공식 검사기로 대조했다. Before는 최초 설계의 구 본문 게시와 이번 수리 전의 세 결함을 함께 모델링한다. After 설정에서 `Mut`만 각각 `d16Failed`, `d16Sibling`, `d16Evict`로 바꾸면 `CommittedRequestOnly`, `OwnerReservesOnly`, `OriginKeptUntilReceipt`가 각각 깨진다. After는 `NoDowntimeBodyPost`, `NoInputLoss`, `NoticeAtMostOnce`, `ClosedNoticeWasDelivered`, `DispatchKeepsRecovery`, `CustodyBeforeClose`, `CBDeliverOnce`, `NextInputEventuallyProcessed`, `NoticesEventuallySettled`도 검사한다.

#### 운영 진입점 전수

Rust 경로는 별도 표기한 경우를 제외하고 `src/services/discord/` 기준이다.

| 진입점 | 코드 경로 |
|---|---|
| CLI와 배포 요청 | `src/cli/dcserver_restart_marker.rs:103`, `scripts/_defaults.sh:1460,1487` → `runtime_bootstrap/spawns.rs,460,479` |
| Gateway 부팅 | `runtime_bootstrap/framework_setup.rs:79` → `runtime_bootstrap/recovery_flush.rs:45` → `runtime_bootstrap/queued_recovery.rs:32` |
| REST worker 부팅 | `runtime_bootstrap.rs:361` → `runtime_bootstrap/queued_recovery.rs:17,25,32` |
| 공통 복원 | `runtime_bootstrap/queued_recovery.rs:74,227` → `recovery_engine/restore_inflight.rs:82,107,211,270,289` → `recovery_engine/restore_inflight/downtime.rs:21` |
| 공통 안내 호출 | `recovery_engine/restore_inflight.rs:1092`, `recovery_engine/restore_inflight/kickoff_identity.rs:29,142`, `recovery_engine/routing_orphan.rs:201`, `recovery_engine/herdr_row_end.rs:341` → `recovery_engine/completion_delivery.rs:383,402`. D16에서는 `recovery_engine/restore_inflight/downtime.rs:41`이 같은 함수를 사용한다. |
| O 인수와 증명 | 위 두 호출은 `recovery_engine/restart_notice.rs:60,74`에서 인수 여부를 확인한다. 기존 인수 호출은 `recovery_engine/completion_delivery.rs:126,147,346`, `recovery_engine/herdr_admitted_restart.rs:125`, `recovery_engine/herdr_row_end.rs:295`, `turn_bridge/terminal_outcome_delivery/completion_proof.rs:9`, `turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs:706`, [T3 이전 o delegated arm](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/o_delegated_arm.rs#L35)에 있다. 증명은 `catch_up/phase1_sweep.rs:130`, `catch_up/phase2_sweep.rs:191`에서 다시 확인한다. |
| 별도 처리 | `recovery_engine/restore_inflight.rs:177–196,257–267`의 Herdr 선행 정산과 agy 순서를 유지한다. Herdr는 `recovery_engine/herdr_row_end.rs:291`에서 기존 보고서를 사용한다. Process·headless·예약·실행 미확정 행과 배수 전 watcher는 D16 범위 밖이다. |

#### 모델 전이와 코드

이 표에서 `downtime.rs`는 `recovery_engine/restore_inflight/downtime.rs`, `o_pending.rs`는 `outbound/completed_turn_ledger/o_pending.rs`를 가리킨다.

| 전이 | 실행 위치와 효과 |
|---|---|
| RestartInit, DowntimePrepare | `inflight/model/state_ops.rs:18`, `restart_report/request.rs`에서 요청 세대와 턴을 대조해 시도 ID를 준비한다. 기존 시도와 세대는 유지한다. |
| DowntimeCommit, DowntimeCancel, DowntimeBeta | `runtime_bootstrap/deferred_restart.rs:140–167` → `runtime_bootstrap/gateway_lease_recovery.rs:366–379`에서 요청 정보와 마지막 배리어 제공자를 구분해 게시한다. rename 실패 뒤에는 `scripts/_defaults.sh:1628`에서 취소하고 새 요청은 같은 커밋 경로를 탄다. |
| DowntimeReject, Reboot | `restart_report/request.rs:29`, `restart_report.rs:265`, `downtime.rs:7`에서 해당 nonce의 증표를 읽어 요청 제공자·채널·턴·세대를 확인한다. 취소·누락·판독 실패 시 정산하지 않는다. |
| DowntimeOwner | `recovery_engine/routing_orphan.rs:45,72`, `recovery_engine/restore_inflight.rs:270`에서 형제를 제외하고 소유 채널명을 재사용한다. Orphan은 기존 정리로 보낸다. |
| CBNativeEnds | `recovery_engine/jsonl_extract.rs:12`, `recovery_engine/terminal_watcher.rs:29,46`에서 성공 결과와 배수를 확인한다. |
| DowntimeRestore, DowntimeAttempt | `recovery_engine/restart_notice.rs:86,174`에서 같은 episode를 예약한다. 새 예약만 `recovery_engine/restart_notice.rs:114`에서 단발 전송한다. |
| DowntimeCapture | `downtime.rs:41–57`, `o_pending.rs:65,188`에서 O 인수 또는 비-O 종료 영수증을 확인한다. 저장 실패는 `recovery_paths/shared.rs:171`, `recovery_paths/restart.rs:744`에서 전송 예산을 쓰지 않고 보류한다. |
| DowntimeProof, DowntimeReceipt | `o_pending.rs:321,387,425`에서 전체 전달 증명과 PG 완료 영수증을 확인한 뒤 일치하는 항목을 제거한다. |
| DowntimeFlush | `runtime_bootstrap/recovery_flush.rs`의 `run_bot_spawn_recovery_and_flush_restart_reports`, `restart_report.rs`의 `flush_restart_reports`에서 보고서를 처리한다. `scripts/_defaults.sh:1391`, `scripts/lib/restart_handoff.py:29`는 만료된 증표의 참조가 남았거나 불명일 때 회수를 보류한다. |
| DowntimeDispatch, DowntimeRetry | 구 dispatch 정산과 재시도 전이는 E②에서 퇴역했다. 현역 `recovery_engine/restore_inflight/downtime.rs`의 `settle`은 O 인수나 종료 영수증이 실패하면 실행 행과 커밋 증표를 남긴다. |
| DowntimeClose · CBCloseToken | `downtime.rs`의 `settle` → `recovery_engine/restore_inflight/kickoff_identity.rs`의 `finish_recovered_turn_mailbox`에서 사서함을 정산한다. |
| DowntimeClose · CBCloseRow | `downtime.rs`의 `settle`, `inflight/clear_store/snapshot.rs`의 `GuardedClearOutcome::for_downtime`에서 잠금 안에 저장 세대·episode·시도 ID를 대조하고 행을 지운다. |
| DowntimeClose · CBCloseBarrier | `downtime.rs`의 `settle`, `queue_io/input_owner/closed.rs`의 `closed`에서 같은 보고서를 정리하고 소유자를 깨운다. |
| CBLook, CBNothingLeft | `router/message_handler/provider_dispatch/owner_input.rs:723`, `queue_io/input_owner/drive.rs:145,443,575`에서 큐 선두를 확인하고 빈 큐는 종료한다. |
| CBPaste | `queue_io/input_owner/drive.rs:41`, `queue_io/input_owner/pump.rs:43,64–65`, `queue_io/input_owner/effect.rs:101`에서 원본을 인계한다. |
| CBSettle | `queue_io/input_owner/effect.rs:175–182`에서 제출된 원본을 정산한다. |

### D20 유휴 캡처 본문과 확정 영수증

저장된 Claude·ClaudeTui 또는 Codex·CodexTui 행에서 고정 범위가 없으면 유휴 복구는 게시 콜백을 주지 않는다. 영수증이 없을 때는 인수 전에 돌아간다. 같은 행의 확정 영수증을 찾으면 기존 소스 검사와 인수, actor와 save generation 재확인을 통과한 경우에만 정산한다. 고정 범위의 증명은 그대로 둔다. 행을 보류한 경우 기존 sweep이 독립적으로 진행한다.

D20 단독 검증에서 TLC 1.7.4로 `I7651RestartAfter.cfg`와 그 사본의 `Mut = "beforeD20"`를 비교했다. `legacyRequest`는 유휴 복구가 본문을 게시 콜백에 넘기는 사건이다. W31에서 중립 안내로 치환될 수 있어 실제 본문 도착까지 뜻하지 않는다. 수정 전에는 세 번째 상태에서 게시 불변식이 깨져 그 불변식만 뺀 사본으로 나머지 속성을 끝까지 확인했다. 두 경우 모두 깊이 26이다. 진행성은 기존 native 종료, sweep과 대기열 처리의 약한 공정성을 전제한다.

| 게시 허용 판정 | 고유 상태 | IdleLegacyBodyNotPosted | IdleReceiptRetiresRow | NoInputLoss | NextInputEventuallyProcessed |
|---|---:|---|---|---|---|
| 변경 전 | 213,120 | 위반 | 통과 | 통과 | 통과 |
| 변경 후 | 166,500 | 통과 | 통과 | 통과 | 통과 |

D19 W32 합류 전 main의 `I7651RestartAfter.cfg`는 깊이 27에서 고유 상태 333,000개를 탐색했다. 위 네 속성과 `OriginalKept`를 포함한 모든 불변식과 진행성 검사를 통과했다.

아래 경로는 `src/services/discord/` 기준이다. `../tui_o/`는 기존 부팅 안내 writer다.

| I7651Restart 전이 | 코드 좌표와 효과 |
|---|---|
| RestartInit, CBSweepInit, Reboot | `runtime_bootstrap/queued_recovery.rs:87,227`에서 대기열을 먼저 복원하고 행을 읽는다. `../tui_o/writer/restart_notice.rs:82,102`에서 남은 안내를 확인한다. |
| RecoverNotice | `recovery_engine/herdr_row_end.rs:262`에서 부팅 안내를 남긴다. `tmux_restart_handoff (T3 이전),326`에서 agy 본문과 Claude·Codex 표식이 갈린다. |
| Prepare, Create, MissBeforeCreate | `../tui_o/writer/deliver.rs:567,585,675`의 준비 기록, POST와 결과 불명. 전송 효과가 없었던 경우도 확인 대상이다. |
| Resolve, GiveUp | `../tui_o/writer/deliver.rs:691,724`, `../tui_o/writer/confirm.rs:188`, `../tui_o/writer/restart_notice.rs:46`에서 확인 결과를 적용한다. |
| DecideCommittedAnchor, FinishCommittedMailbox | `recovery_paths/restart.rs:499`, `recovery_paths/anchor_repost_gate.rs:6`에서 재게시를 판정하고 `recovery_engine/restore_inflight.rs:1759,1766`에서 mailbox와 행을 정리한다. |
| ProbeTick, NudgeExisting, NudgeUnavailable, SettleProbe | [producer_resume_pass.rs · L75](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/relay_auto_heal/producer_resume_pass.rs#L75)에서 탐지하고 `health/relay_auto_heal.rs:117,125,139`에서 기존 watcher 깨우기와 재부착 여부를 정한다. |
| IdlePartialTick | `recovery_engine/idle_captured_response.rs:98,103,168,190`에서 미고정 본문을 거절한다. `inflight/save_store/identity_gate/runtime_stamp.rs:57`과 `recovery_engine/idle_captured_response.rs:25`가 고정 범위를 확인한다. |
| ConfirmIdleReceipt | `recovery_engine/terminal_text_idempotency.rs:27,59`와 `inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs:412`에서 저장된 영수증의 출처와 범위를 확인한다. |
| SettleIdleReceipt | `recovery_engine/idle_captured_response.rs:327,339,353,395,492`에서 actor와 저장 세대를 대조하고, 같은 행의 정산 및 정리 성공을 한 전이로 나타낸다. |
| Queue, CBSweepNext, CBNativeEnds | [producer_resume_pass.rs · L84](https://github.com/itismyfield/AgentDesk/blob/92970bd7920f1052133f028684d839760da2f4d5/src/services/discord/health/relay_auto_heal/producer_resume_pass.rs#L84), `relay_recovery_leaked_row_sweep.rs:61,71`, [T3 이전 foreign recovery](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_direct_pending_start/foreign_recovery.rs)의 독립 회수와 종료 증거 확인. |
| CBSweepRecover, CBSweepClear, CBCloseRow, CBLifecycleClears, CBCloseBarrier | `foreign_recovery (T3 이전),197,63`의 finalizer 또는 수명 종료 정리와 `relay_recovery_leaked_row_sweep.rs:64`의 대기열 깨우기. |
| CBLook, CBNothingLeft, CBPaste, CBSettle | `queue_io/input_owner/drive.rs:446,458,575`에서 원본을 찾고 넘긴다. `queue_io/input_owner/effect.rs:107,183`에서 실행 결과로 정산한다. |
| DropInput | `runtime_bootstrap/queued_recovery.rs:87`의 원본 보존을 깨뜨리는 모델 전용 반례다. |

| 부팅·유휴 복구·명시 종료 진입점 | D20과의 관계 |
|---|---|
| Gateway `runtime_bootstrap/recovery_flush.rs:45`, REST worker `runtime_bootstrap.rs:360`, `runtime_bootstrap/queued_recovery.rs:25` | `runtime_bootstrap/queued_recovery.rs`의 `restore_queued_work` → `recovery_engine/restore_inflight.rs:89,111`. 부팅 시 캡처 정산은 같은 파일 `1535,1538`에서 W31로 간다. |
| 부팅 중 보류된 전송과 Herdr 종료 | `recovery_engine/restore_inflight.rs:157,215` → `recovery_engine/restore_inflight/replay_hold.rs:162`, `recovery_engine/herdr_admitted_restart.rs:127,144`. 종료 안내와 미전달 본문 보류를 구분한다. |
| 유휴 캡처 | `relay_claude_inputs_and_recovery`는 Claude 행을, `replay_and_recover_codex_sources`는 고정 범위 복구가 필요한 Codex 행을 넘긴다. `recovery_engine/idle_captured_response.rs:40,70,81,85`에서 고정 범위가 없는 행만 pane 준비를 확인한 뒤 공통 게시 판정으로 합류한다. |
| Codex 및 Claude 유휴 행 종료 | `tui_prompt_relay/source_tick.rs:35,155` → `recovery_engine/herdr_row_end.rs:118`. `src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs`의 `capture_dormant_partial`은 Codex에 고정 증거를 요구한다. |
| 유휴 sweep, W33, watcher 종료 | `relay_recovery_leaked_row_sweep.rs:71`, `health/recovery.rs:384`, [T3 이전 liveness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/liveness.rs#L207) → `tmux_restart_handoff (T3 이전),588`. 각 경로는 유휴 캡처 콜백과 독립적이다. |
| 명시 종료와 Herdr 취소 | `commands/text_commands.rs:99`, `commands/text_commands/native_stop.rs:12`, `commands/stop.rs:107,125,149` → `turn_stop/judged_stop.rs:293,303,357,321`. 종료 권한과 정산은 이 경로가 소유한다. |
| 재시작, 초기화, 관리 종료 및 런타임 정리 | `commands/restart.rs:237`, `commands/control/clear_teardown.rs:312`, `admin_host_guard.rs`, `health/recovery.rs:287`, `health/recovery/runtime_stop.rs:67`, `turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs:178`은 유휴 게시 판정에 진입하지 않는다. |

`codex_idle_partial_requires_pinned_body`는 격리된 라우터 포트로 등록된 actor를 반환해 유휴 게시 경계를 관찰한다. 기존 인수 조건이나 호스트의 준비 판정을 시험하지 않는다. 영수증이 없을 때와 확정된 뒤 모두 POST·PATCH가 없어야 하며, 재시작한 mailbox가 보관 파일에서 같은 메시지 ID와 본문, 원본 ID 목록을 다음 입력으로 내주어야 한다.

<!-- doc-path-refs: removed ../tui_o/writer/restart_notice.rs src/services/tui_o/writer/restart_notice.rs -->

<!-- doc-path-refs: removed placeholder_controller.rs -->
