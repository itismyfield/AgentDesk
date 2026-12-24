# #7651 legacy-exit B1-0
<!-- doc-path-refs: removed herdr_row_end.rs src/services/discord/health/recovery/watchdog_pass.rs src/services/discord/health/relay_auto_heal/producer_resume_pass.rs -->
<!-- doc-path-refs: removed src/services/discord/health/watcher_respawn.rs src/services/discord/recovery_engine/completion_delivery.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/idle_captured_response.rs src/services/discord/recovery_engine/manual_rebind/mod.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs src/services/discord/recovery_engine/terminal_text_idempotency.rs -->
<!-- doc-path-refs: removed src/services/discord/relay_recovery/apply.rs -->
<!-- doc-path-refs: removed src/services/discord/tmux_watcher/task_response_authority_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/footer_view_reconciler/mod.rs src/services/discord/inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/outbound/delivery_record/terminal_long_chunks.rs src/services/discord/session_relay_sink.rs -->
<!-- doc-path-refs: removed src/services/discord/session_relay_sink/journal.rs src/services/discord/session_relay_sink/o_adoption_e2e_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/session_relay_sink/short_controller.rs src/services/discord/session_relay_sink/task_notification_context.rs -->
<!-- doc-path-refs: removed src/services/discord/tui_prompt_relay/synthetic_start.rs src/services/discord/turn_bridge/bridge_entry_persist.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/headless_delivery.rs src/services/discord/turn_bridge/headless_delivery/durable_outbox.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/headless_delivery/intake_outbox_argument.rs src/services/discord/turn_bridge/headless_delivery/observation_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/headless_delivery/outcome.rs src/services/discord/turn_bridge/headless_delivery/production_seam_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_loop/types.rs src/services/discord/turn_bridge/stream_tick/o_adoption_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_tick/output.rs src/services/discord/turn_bridge/stream_tick/rollover_guard.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_controller_cutover.rs src/services/discord/turn_bridge/terminal_delivery.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery.rs src/services/discord/turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs -->

코드 기준은 `origin/main`의 `22b1a282a61bb877ee7a7925b97243fb9d7d31c4`다. 범위는 설계 §4 B1-0과 §5의 첫 관측이다. 12-04 07:11 결정에 따라 이전 episode의 재시작 안내는 최대 1회이며 확인 불가 시 0회가 허용된다. #8295는 NOT_PLANNED로 legacy-exit가 대체한다. 제품 코드, 상태 전이, 시험 변경은 0이다. [설계 정본](https://github.com/itismyfield/AgentDesk/issues/7651#issuecomment-7305315411)

## Legacy 생산자와 소비자

하나의 행은 런타임 책임 경계를 나타낸다. [기존 B 계획의 전수표](i7651/b-plan.md#전수표)에서 호출군을 가져와 현재 main의 진입점과 소비자를 연결했다. 본문·복구·입력 원본·실행 정산을 함께 보는 이유는 한 호출군이 여러 책임을 가질 수 있기 때문이다.

| 현재 경계 | 생산자 또는 구 상태를 쓰는 곳 (file:line) | 소비자 또는 전송 경계 (file:line) |
|---|---|---|
| Claude idle / Codex rollout | [source_tick.rs:51](../../src/services/discord/tui_prompt_relay/source_tick.rs#L51), [source_tick.rs](../../src/services/discord/tui_prompt_relay/source_tick.rs), [`run_codex_idle_response_tail`](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/discord/tui_prompt_relay/codex_idle_rollout.rs#L660) (삭제됨) | 조사 당시 idle source discovery와 본문 후보가 세션 릴레이로 이어졌다. warm 첫 인수는 기존 Legacy cursor·미전달 tail을 읽는다. [session_relay_sink.rs:619](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink.rs#L619), [first_init.rs:74](../../src/services/tui_o/writer/host/first_init.rs#L74) |
| Bridge stream과 rollover | [stream_tick/output.rs](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/stream_tick/output.rs), [rollover_guard.rs:24](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/stream_tick/rollover_guard.rs#L24) | W14 계열의 preview·rollover와 W10e의 pinned body가 claim을 거쳐 게시된다. [output.rs](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/stream_tick/output.rs), [stream_loop/types.rs:85](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/stream_loop/types.rs#L85) |
| Bridge terminal과 취소·FOREIGN handoff | [terminal_outcome_delivery.rs:452](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_outcome_delivery.rs#L452), [cancel_prompt_replace.rs:238](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs#L238), [foreign_terminal_handoff.rs:569](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_outcome_delivery/foreign_terminal_handoff.rs#L569) | W10 계열의 short/long body, W11의 partial, W13의 FOREIGN fallback. [terminal_controller_cutover.rs:278](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_controller_cutover.rs#L278), [terminal_controller_cutover.rs:422](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_controller_cutover.rs#L422), [terminal_delivery.rs:163](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_delivery.rs#L163) |
| Watcher와 footer | [T3 이전 streaming status tick](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/streaming_status_tick.rs#L509), [provider_output_guard.rs:102](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/provider_output_guard.rs#L102), [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs#L1956) | W01/W02 계열의 terminal·snapshot·stream·task fallback, 기존 답변을 담는 footer refresh. [T3 이전 terminal send](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_send.rs#L241), [terminal_long_chunks.rs](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_long_chunks.rs#L493), [T3 이전 terminal direct fallback edit](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_direct_fallback_edit.rs#L45), [T3 이전 task response authority](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/task_response_authority.rs#L414), [footer_view_reconciler/mod.rs:352](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/footer_view_reconciler/mod.rs#L352) |
| Session·standby sink와 task fallback | [session_relay_sink.rs:619](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink.rs#L619), [`run_standby_relay`](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/discord/standby_relay.rs#L109) (삭제됨), [task_notification_context.rs:343](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink/task_notification_context.rs#L343) | W06 및 W20/W21의 short·chunks·task body, 전달 기록과 다음 cursor. [`deliver_response`](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/discord/standby_relay.rs#L883) (삭제됨), [session_relay_sink/journal.rs:14](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink/journal.rs#L14), [session_relay_sink/short_controller.rs:84](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink/short_controller.rs#L84), [response_chunks.rs](../../src/services/discord/task_notification_delivery/response_chunks.rs) |
| Boot·intake의 watcher/replay | [recovery_flush.rs:55](../../src/services/discord/runtime_bootstrap/recovery_flush.rs#L55), [intake_turn.rs의 handle_text_message](../../src/services/discord/router/message_handler/intake_turn.rs), [T3 이전 watchdog](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/router/message_handler/watchdog.rs#L128) | [`restore_tmux_watchers`](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs)는 부팅 복구를 맡는다. Codex 재수화 뒤 watcher retry는 삭제됐다. [restore_inflight.rs:112](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/restore_inflight.rs#L112)에서 receipt 및 기존 행을 분기한다. wrapper/tail, watcher 재부착, 전달 anchor와 이전 bridge 재생은 [restore_inflight.rs의 restore_inflight_states와 RestoredOutput::stream](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/restore_inflight.rs)에 남아 있다. |
| 주기·수동 복구와 restart report | [watchdog_pass.rs:188](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/health/recovery/watchdog_pass.rs#L188), [watcher_respawn.rs:233](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/health/watcher_respawn.rs#L233), [구 relay_dead_reattach · L119](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/discord/health/relay_dead_reattach.rs#L119), [producer_resume_pass.rs:34](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/health/relay_auto_heal/producer_resume_pass.rs#L34), [manual_rebind/mod.rs:913](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/manual_rebind/mod.rs#L913) | 구 행을 sweep·reattach/redrive하고, 별도 분기에서 W30/31/32 recovery body, idle capture, restart partial을 보낸다. [relay_recovery/apply.rs:183](https://github.com/itismyfield/AgentDesk/blob/6443abf17a699de04704afb66a8c45b4b9881c47/src/services/discord/relay_recovery/apply.rs#L183), [completion_delivery.rs:466](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/completion_delivery.rs#L466), [terminal_text_idempotency.rs:546](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/terminal_text_idempotency.rs#L546), [idle_captured_response.rs:349](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/idle_captured_response.rs#L349), [T3 이전 tmux restart handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_restart_handoff.rs#L277) |
| Inflight·구 lease와 입력 원본 | bridge의 실행·relay 상태 저장, queue snapshot/dispatch marker, 직접 입력의 synthetic 행. [bridge_entry_persist.rs:300](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/bridge_entry_persist.rs#L300), [queued_recovery.rs:31](../../src/services/discord/runtime_bootstrap/queued_recovery.rs#L31), [synthetic_start.rs:77](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/tui_prompt_relay/synthetic_start.rs#L77) | sweep, 상태/API·stop의 행 판정, FOREIGN 정산, V2 원본 인수와 wake. [inflight.rs:388](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/inflight.rs#L388), [channel_runtime.rs · L369](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/discord/health/recovery/channel_runtime.rs#L369), [T3 이전 destructive cancel gate](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/destructive_cancel_gate.rs#L369), [T3 이전 foreign recovery](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_direct_pending_start/foreign_recovery.rs#L349), [input_owner/recovery.rs:8](../../src/services/discord/queue_io/input_owner/recovery.rs#L8), [input_owner/closed.rs:42](../../src/services/discord/queue_io/input_owner/closed.rs#L42) |
| 종료·receipt·재시작 안내 | 검증된 native completion과 receipt가 행의 실행 신원·origin을 읽는다. 이전 Herdr 행 정산은 조건부로 B0 intent를 쓴다. [native_completion.rs:22](../../src/services/discord/turn_finalizer/native_completion.rs#L22), [receipt_settle.rs](../../src/services/discord/receipt_settle.rs), [herdr_row_end.rs:225](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end.rs#L225) | 부팅 receipt, 행 clear 뒤 queue wake, O writer의 안내 원장. [receipt_settle.rs](../../src/services/discord/receipt_settle.rs), [herdr_row_end.rs:294](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end.rs#L294), [restart_notice.rs](https://github.com/itismyfield/AgentDesk/blob/84b08513c0013244998ff98177d5afc001307ca9/src/services/tui_o/writer/restart_notice.rs#L61) |
| Headless 결과와 process mailbox | 정상 terminal과 부팅의 process 결과 복구가 같은 delivery 인자를 조립한다. 인자에는 inflight의 origin 관련 값, generation, producer nonce와 `delivery_bot`이 남아 있다. [terminal_outcome_delivery.rs:899](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_outcome_delivery.rs#L899), [completion_delivery.rs:353](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/completion_delivery.rs#L353), [intake_outbox_argument.rs:83](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/intake_outbox_argument.rs#L83) | W17은 PG outbox 또는 허용된 직접 fallback으로 전달한다. Process mailbox는 bridge 완료 신호 뒤 producer join과 원본 소유를 확인한다. [headless_delivery.rs:272](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery.rs#L272), [outbox_worker.rs:18](../../src/server/outbox_worker.rs#L18), `headless_turn/process_mailbox.rs` (removed) |

## Execution별 전달 기준

`Execution`이 TUI 입력 owner의 인수 여부를 정하고, `InputOrigin`이 실행 중 합류 정책을 정한다. HTTP/routine도 실행 대상이 TUI면 해당 owner로 간다. `can_deliver_directly`는 현재 gateway로 placeholder를 직접 편집할 수 있는지 나타내며, 일반 terminal과 복구도 W17을 호출한다. [origin.rs:147](../../src/services/discord/queue_io/input_owner/origin.rs#L147), [target.rs:63](../../src/services/discord/queue_io/input_owner/target.rs#L63), [terminal_outcome_delivery.rs:452](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_outcome_delivery.rs#L452)

| Execution | 현재 경로와 결과 | TUI legacy 본문 전송 0 | Headless 결과를 다른 곳에서 보관 |
|---|---|---|---|
| `LocalTui` | Claude/Codex 로컬 owner가 입력을 받는다. O가 본문을 소유하면 `OwnedByO`에서 legacy send closure를 실행하지 않는다. identity 오류도 send 전에 멈춘다. Released/Deferred 또는 O가 선택되지 않은 곳은 기존 legacy 경로가 남는다. | O 소유 본문에 적용. 운영 전체 값은 관측 대상. | O의 전송 차단 결과만으로 W17 인수 성공을 판단할 수 없다. |
| `RemoteTui` | 현재 노드의 route는 `Held("remote_placement")`로 원본을 보유하며 실행 노드의 owner와 기존 placement/송신 권한을 따른다. 실행 노드에서도 같은 O/Legacy 본문 경계를 적용한다. | 실행·송신 노드의 O 소유 범위에서 적용. 두 노드의 로그가 필요하다. | 별도 process 결과가 있는 경우 해당 실행의 인수 증거를 본다. |
| `Process` | Process routine은 TUI 입력 owner를 지나지 않는다. Process thread의 확인된 claim은 W17을 쓰고 exact durable outbox identity를 요구한다. `Enqueued`가 본문 내구 인수이고 worker의 `sent`가 `Delivered`다. | 별도 process 출력이다. TUI 채널과 연관돼도 실제 execution을 확인한다. | Exact row가 없거나 확인이 미정이면 caller의 inflight가 보존된다. 이미 enqueue했다면 outbox도 결과를 보관한다. Producer 종료는 mailbox가 별도로 확인한다. |
| `NonTuiProvider` | TUI 입력 owner를 지나지 않는다. 일반 terminal은 사용 가능한 직접 gateway를 쓰며, W17에서는 PG outbox가 가능하면 인수한다. exact가 필수가 아닌 경로는 rollout이 꺼졌거나 identity가 불충분하면 TTL-0로 enqueue한다. PG를 사용하지 못하거나 enqueue 오류가 나면 허용된 경로에서 직접 fallback한다. | TUI 0건의 분모에서 제외한다. | `Enqueued`와 `sent`를 각각 확인한다. 미확인 결과는 inflight가 유지되며 이미 인수한 outbox나 별도 PG 원본 보관 증거도 확인한다. |

TUI claim은 [channel_gate.rs:244](../../src/services/tui_o/cutover/channel_gate.rs#L244)와 [channel_gate.rs](../../src/services/tui_o/cutover/channel_gate.rs)에 있다. W17 worker가 TUI 출처의 legacy 본문을 보내면 해당 전송도 TUI 쪽에 집계한다. Antigravity는 별도 예외다. agy 선택 시 현재 host의 `spawn`은 thread lookup을 설치하고 반환한다. 이 분기나 spool만으로 O 게시 인수를 집계할 수 없다. [o_writer_host.rs:543](../../src/services/discord/runtime_bootstrap/o_writer_host.rs#L543)

`AGENTDESK_HEADLESS_DURABLE_OUTBOX`의 코드 기본값은 false다. Process thread의 exact 요구는 그 값과 별도로 전달된다. `NoRow`와 모호한 전달에서는 inflight를 유지한다. enqueue 후 marker 쓰기에 실패하면 이미 인수된 row의 가시성을 기다린다. [durable_outbox.rs:65](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/durable_outbox.rs#L65), [durable_outbox.rs:123](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/durable_outbox.rs#L123), [durable_outbox.rs:190](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/durable_outbox.rs#L190), [headless_delivery.rs:326](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery.rs#L326), [terminal_outcome_delivery.rs:946](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/terminal_outcome_delivery.rs#L946)

## 기존 회귀 시험

| 지키는 경계 | 기존 시험 |
|---|---|
| LocalTui HTTP 원본 인수와 body claim 차단 | [`an_owner_channel_http_start_is_admitted_by_the_owner_pg`](../../src/services/discord/queue_io/queued_head_owner_entry_tests.rs#L11), [`site_api_keeps_identity_errors_owned_suppression_and_no_claim_independence`](../../src/services/tui_o/cutover/channel_gate/tests.rs#L219) |
| RemoteTui placement 보류와 원래 owner의 복귀 | [`writer_ready_placement_hold_does_not_rewake_its_owner_pg`](../../src/services/discord/runtime_bootstrap/o_writer_host/tests/owner_execution/boot_input_placement_tests.rs#L25), [`foreign_o_input_recovers_once_after_handback_pg`](../../src/services/discord/runtime_bootstrap/o_writer_host/tests/owner_execution/boot_input_gateway_tests.rs#L312) |
| Bridge·watcher·sink의 body와 warm cursor | [`tui_tick_updates_status_without_streaming_a_body`](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/stream_tick/o_adoption_tests.rs#L142), `a_watcher_task_response_that_sends_no_body_leaves_a_pending_adoption` (removed), [`the_host_adopts_a_channel_with_delivered_history_at_legacys_cursor`](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink/o_adoption_e2e_tests.rs#L607), [`a_turn_legacy_owes_after_a_restart_goes_through_legacy_before_o_adopts`](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/session_relay_sink/o_adoption_e2e_tests.rs) |
| Process 인수와 producer·successor 보호 | [`output_origin_delayed_producer_consumer_restore_and_old_format_pg`](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/production_seam_tests.rs#L313), `predecessor_cannot_remove_a_live_or_already_finished_successor` (`headless_turn/process_mailbox/tests.rs` (removed)), [`retained_or_unreadable_inflight_is_preserved_with_its_actor`](https://github.com/itismyfield/AgentDesk/blob/80fd088005872462e1af934d1950cf055523fd22/src/services/discord/router/message_handler/headless_turn/process_mailbox/tests.rs#L220) |
| NonTuiProvider 경로 및 no-direct TUI 경계 | [`tui_no_direct_enqueue_keeps_source_until_real_worker_delivery_pg`](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/production_seam_tests.rs#L21), [`outbox_census_survives_a_different_process_worker_pg`](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery/observation_tests.rs#L506) |
| Receipt·재시작 대기와 writer-ready wake | [`a_blocked_commit_marks_only_a_row_that_owes_an_origin`](../../src/services/discord/receipt_settle_tests.rs), [`a_queue_hold_ends_a_relayed_restarted_turn_before_the_next_input_pg`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end_settle_tests.rs), [`writer_boot_ready_wakes_busy_v2_owner_with_legacy_queue_gate_closed_pg`](../../src/services/discord/runtime_bootstrap/o_writer_host/tests/owner_execution/boot_input_owner_ready_tests.rs#L13) |
| B0 생산자와 최대 1회의 게시 | [`an_o_owned_cut_turn_hands_its_restart_notice_to_the_writer_pg`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end_settle_tests.rs), [`the_actor_posts_a_recorded_restart_notice_once_across_a_restart`](https://github.com/itismyfield/AgentDesk/blob/84b08513c0013244998ff98177d5afc001307ca9/src/services/tui_o/writer/restart_notice_actor_tests.rs#L21), `an_unprovable_post_stays_unknown_across_a_reboot`(#8463 keep 묶음에서 삭제) |
| 불완전한 관측 자료 | [`a_missing_verified_manifest_row_cannot_certify_coverage`](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/legacy_body_census/review_tests.rs#L85), [`headerless_or_truncated_history_never_becomes_empty_success`](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/legacy_body_census/entry_tests.rs#L136), [`dangling_or_cyclic_predecessors_are_inconclusive`](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/legacy_body_census/entry_tests.rs#L501) |

## 관측

2026-12-04 07:28 KST에 코디가 맥·미니에서 `4e2fb200b7`의 관측 블록을 대리 실행했다. 각 노드의 최근 24시간을 대상으로 HTTP GET과 `dcserver.stdout.log*` 읽기만 사용했다. `ch-053`은 그 실행에서 붙인 채널 별칭이다.

| 노드 | 관측 창 (UTC) | Census와 로그 경계 |
|---|---|---|
| 맥 | 2026-12-02 22:28:30Z ~ 2026-12-03 22:28:30Z | 로컬 census `FAIL`을 보존한다. 창은 `INCONCLUSIVE`다. `complete`가 성립하지 않았고 `tui_turns`·`o_ack` 분모가 없었다. 출력의 `restarts=0`은 이 불완전한 census의 값이다. 읽은 로그의 양끝은 창을 감쌌다. |
| 미니 | 2026-12-02 22:28:57Z ~ 2026-12-03 22:28:57Z | 로컬 census와 창, 로그 경계가 모두 `INCONCLUSIVE`다. 로그 경계가 실패한 구체적 이유는 확인되지 않았다. |

| 관측 항목 | 판정 | 확인된 신호와 근거 |
|---|---|---|
| Released/Deferred, warm 첫 인수 | **확인** — 맥의 Deferred 대기 1건. **INCONCLUSIVE** — 채널별 사용 횟수와 warm 첫 인수 완료. | 맥 `ch-053`에서 2026-12-03 20:47:28.405587Z에 `deferred_wait`가 기록됐다. 본문 `result/confirmed`와 warm init 또는 commit 증거가 확보되지 않아 나머지 채널과 횟수는 미확인이다. 미니는 로그 경계와 census 모두 불완전하다. |
| Headless outbox | **확인** — 맥의 worker 시작과 headless prompt 준비 신호. **INCONCLUSIVE** — rollout 플래그의 실제 값, 본문 내구 인수·`sent`, 실패 시 보관처. | 맥에서 `outbox_worker` 26건, `headless_prompt_prep` 24건이 기록됐다. 양 노드 모두 outbox 행 표본을 확보하지 못했다. 이 수치는 로그 신호 횟수다. |
| 재시작 뒤 대기 | **INCONCLUSIVE** — 대기 episode와 원인별 근거 부족. | 맥에서 `composer_busy`, 옛 행 hold, receipt commit/mark 대기, writer 준비에 해당하는 신호를 확보하지 못했다. `deferred_wait` 1건은 adoption 대기다. 미니에서 창을 확인할 수 없어 원인별 건수와 지속 시간은 미확인이다. |
| 사람·봇·헤드리스·직접 입력별 안내 생산자 도달 | **INCONCLUSIVE** — 출처별 중단 episode 분모와 생산자 도달 증거 부족. | 맥에서 `restart_notice` 관련 신호를 확보하지 못했다. 양 노드에서 사람·봇·헤드리스·직접 입력을 중단과 연결할 수 없었고, 미니의 로그 경계도 불완전하다. |

양 노드에서 TUI legacy 본문 전송 0건과 headless 본문의 내구 인수는 각각 미확인이다. manifest 누락·boot 연결 단절·잘린 기록은 `INCONCLUSIVE`로 두며, 로그 신호 미검출과 빠진 분모를 운영 0건으로 환산하지 않는다.

현재 생산자 범위는 재시작으로 끊긴 이전 Herdr 행이다. Claude와 Herdr가 켜진 Codex의 대상 행 중 `NoTerminal`이고 O 소유이며 정확한 episode가 있을 때 B0 intent를 기록한다. 사람·봇·HTTP/routine이 그 실행과 행을 실제로 만들었다면 같은 조건을 통과한다. 실제 process의 output/종료와 TUI 직접 입력의 native 증거는 각각 별도 경로에 있으며, 대응 Herdr 행을 입증할 수 없는 경우 안내 도달을 미확인으로 남긴다. [herdr_row_end.rs:59](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end.rs#L59), [outcome.rs:47](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end/outcome.rs#L47), [BodySource의 출처](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/discord/outbound/body_census.rs#L133), [row end 진단](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end/diagnostics.rs#L171)

### 코디 실행

두 운영 노드에서 일반 업무 턴과 이미 예정된 재시작 전후를 포함하는 같은 UTC 창을 고른다. 기존 routine이 실행됐다면 `GET /api/routines/{id}/runs?limit=10`에서 `runs[].result_json`의 `coverage_start_ms`, `cut_ms`, `stage1`, `complete`, `hosts[].tui_turns`, `hosts[].o_ack`, `hosts[].restarts`와 분모 유무를 읽는다. 루틴의 [기존 평가기](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/src/services/legacy_body_census/evaluation.rs#L475)는 자체 coverage epoch와 paired cut을 사용하므로 별도 로그 창의 숫자와 합치지 않는다. [운영 routine과 판정 기준](https://github.com/itismyfield/AgentDesk/blob/22b1a282a61bb877ee7a7925b97243fb9d7d31c4/monitoring/legacy-body-census.md)

아래 명령을 노드별로 한 번 실행한다. `B10_API`는 해당 노드의 승인된 운영 API 주소, `B10_START_UTC`와 `B10_END_UTC`는 UTC ISO 8601 창이다. GET에 인증이 필요한 경우 기존 인증값을 `B10_API_TOKEN`으로 전달한다. 기존 census routine ID가 있으면 그 호스트에서만 `B10_CENSUS_ROUTINE`을 지정한다. `B10_LOG_DIR`가 없으면 `~/.adk/release/logs`를 쓴다. 현재 로그와 회전본을 창으로 제한한다. stdout은 UTC 시각, 채널·episode 별칭, 고정 분류, 집계만 포함하며 별칭은 실행 한 번에만 유효하다.

```bash
python3 - "$B10_API" "$B10_START_UTC" "$B10_END_UTC" <<'PY'
import json
import os
import re
import sys
from collections import Counter
from datetime import datetime
from pathlib import Path
from urllib.parse import quote
from urllib.request import Request, urlopen

api, start, end = sys.argv[1:]
def stamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))

begin, finish = stamp(start), stamp(end)
assert begin < finish and begin.utcoffset().total_seconds() == finish.utcoffset().total_seconds() == 0
start_ms, end_ms = (int(value.timestamp() * 1000) for value in (begin, finish))
print("window_utc", begin.isoformat(), finish.isoformat())

def get(path):
    token = os.environ.get("B10_API_TOKEN")
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    with urlopen(Request(api.rstrip("/") + path, headers=headers), timeout=10) as response:
        return json.load(response)

aliases = {}
def channel(value):
    if value is None:
        return "-"
    return aliases.setdefault(str(value), f"ch-{len(aliases) + 1:03d}")

def label(value, allowed):
    return value if isinstance(value, str) and value in allowed.split() else "unknown"

try:
    census = get("/api/health/detail")["legacy_body_census"]
    local = census.get("local_evaluation", {})
    coverage = (census.get("coverage_start") or {}).get("started_at_ms") or 0
    cut = census.get("cut_ms") or 0
    covered = (0 < coverage <= start_ms < end_ms <= cut
               and local.get("complete") is True and not census.get("evidence_truncated"))
    print("census", label(local.get("status", "INCONCLUSIVE"),
                          "PASS FAIL INCONCLUSIVE NO_TRAFFIC NO_TUI_BINDING"),
          "window", "COVERED" if covered else "INCONCLUSIVE",
          "coverage_ms", coverage or None, cut or None,
          "epoch_denominators", *(local.get(k) for k in ("tui_turns", "o_ack", "restarts")))
    uses = Counter()
    for index, boot in enumerate(census.get("boot_files", []), 1):
        header = boot["header"]
        if header["started_at_ms"] >= end_ms or (boot.get("end") or {}).get("ended_at_ms", end_ms) < start_ms:
            continue
        selected = boot.get("selection") or {}
        print("selection", index, header["started_at_ms"],
              label(selected.get("selection_source"), "explicit_off explicit_list explicit_all_tui default_all_tui"),
              selected.get("installed"),
              *([channel(value) for value in selected[key]] if isinstance(selected.get(key), list)
                else None for key in ("tui_bindings", "effective", "dormant")))
        for row in boot.get("targets", []):
            if not start_ms <= (row.get("at_ms") or 0) < end_ms:
                continue
            meta = row.get("census") or {}
            if meta.get("output_class") not in ("LegacyBody", "RecoveredLegacyBody", "LegacyBodyRefresh", "UnknownBody"):
                continue
            keys = (
                ("binding_mode", "TUI NON_TUI"),
                ("actual_runtime", "tmux herdr process"),
                ("input_origin", "managed monitor_triggered external_input external_adopted"),
                ("session_temperature", "warm fresh cold"),
                ("reason", "Released Deferred PendingReleased"),
                ("output_class", "LegacyBody RecoveredLegacyBody LegacyBodyRefresh UnknownBody"),
            )
            site = meta.get("site") or ""
            site = site if re.fullmatch(r"W[0-9]{2}[a-z]?|FOOTER-(INITIAL|REFRESH|STRIP)", site) else "unknown"
            uses[(index, channel(row.get("channel")), site, *(label(meta.get(k), v) for k, v in keys),
                  label(row.get("phase"), "begin result not_sent"),
                  label(row.get("outcome"), "confirmed uncertain rejected"))] += 1
    for key, count in sorted(uses.items()):
        print("body_records", *key, count)
except (OSError, ValueError, KeyError, TypeError, AttributeError):
    print("census INCONCLUSIVE")

routine = os.environ.get("B10_CENSUS_ROUTINE")
if routine:
    try:
        runs = get("/api/routines/" + quote(routine, safe="") + "/runs?limit=10")["runs"]
        reports = [row["result_json"] for row in runs if (row.get("result_json") or {}).get("stage1")]
        for report in reports:
            print("paired_census", report.get("coverage_start_ms"), report.get("cut_ms"),
                  report["stage1"], report.get("complete"))
            for host in ("mac-mini-release", "mac-book-release"):
                result = report.get("hosts", {}).get(host, {})
                print(host, *(result.get(k) for k in
                              ("status", "tui_turns", "o_ack", "restarts", "denominator_available")))
        if not reports:
            print("paired_census INCONCLUSIVE")
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        print("paired_census INCONCLUSIVE")

signals = {
    "first activation decided the adoption": "first_adoption",
    "writer host created the channel's init": "first_init_written",
    "writer host left the channel to Legacy": "left_to_legacy",
    "legacy cursor not established": "warm_cursor_unavailable",
    "adoption waits for Legacy": "warm_wait",
    "deferred adoption still waits": "deferred_wait",
    "stalled adoption still waits": "stalled_wait",
    "deferred adoption committed": "deferred_commit",
    "Claude takeover committed": "takeover_commit",
    "Message outbox worker started": "outbox_worker",
    "[prompt-prep] headless channel=": "headless_prompt_prep",
    "restored durable TUI-direct pending-start record": "direct_pending_restore",
    "already enqueued; waiting for visible delivery": "outbox_enqueued",
    "headless outbox enqueue returned no row": "outbox_no_row",
    "postgres enqueue failed for terminal response": "outbox_enqueue_failed",
    "original output remains held in PG": "original_held_pg",
    "headless delivery remained ambiguous": "inflight_retained",
    "dequeue_held": "dequeue_held",
    "herdr row end held a restarted row": "old_row_hold",
    "herdr row end settled a restarted turn": "old_row_settle",
    "turn receipt not committed": "receipt_commit_failed",
    "turn receipt mark not written": "receipt_mark_failed",
    "o_writer_not_ready": "writer_not_ready",
    "writer-ready queue owner unavailable": "writer_queue_owner_unavailable",
    "writer resumed in process after a halt": "writer_resumed",
    "restart notice not recorded": "intent_write_failed",
    "restart notice settled": "notice_settled",
}
log_dir = Path(os.environ.get("B10_LOG_DIR", str(Path.home() / ".adk/release/logs")))
logs = sorted(path for path in log_dir.glob("dcserver.stdout.log*")
              if re.fullmatch(r"dcserver\.stdout\.log(?:\.[0-9]+)?", path.name))
first_seen = last_seen = None
partial_line = False
episodes = {}
for path in logs:
    try:
        with path.open(encoding="utf-8") as stream:
            for raw in stream:
                if not raw.endswith("\n"):
                    partial_line = True
                    continue
                line = re.sub(r"\x1b\[[0-9;]*m", "", raw)
                try:
                    at = stamp(line.split(maxsplit=1)[0])
                except (ValueError, IndexError):
                    continue
                if at.tzinfo is None:
                    continue
                first_seen = min(first_seen, at) if first_seen else at
                last_seen = max(last_seen, at) if last_seen else at
                if not begin <= at < finish:
                    continue
                match = re.search(r'\bchannel(?:_id)?=([0-9]+)\b|\b(?:in|on|for) channel ([0-9]+)\b', line)
                alias = channel(next(x for x in match.groups() if x)) if match else "-"
                nonce = re.search(r'\bturn_nonce="?([a-zA-Z0-9_-]+)', line)
                generation = re.search(r"\bborn_generation=([0-9]+)", line)
                episode = "-"
                if match and nonce and generation:
                    key = (alias, nonce.group(1), generation.group(1))
                    episode = episodes.setdefault(key, f"turn-{len(episodes) + 1:03d}")
                fields = re.findall(r'\b(?:reason|phase|adoption)=["]?([a-zA-Z_]+)', line)
                tags = ("composer_busy ending_busy restarted_herdr_row restarted_herdr_row_unread "
                        "observe commit clear restart_notice restart_notice_unrecorded "
                        "receipt_uncommitted Released Deferred Committed Held Pending")
                duration = re.findall(r"\b(?:held_ms|task_ms)=[0-9]+\b", line)
                duration += re.findall(r"\b(?:composer_busy|ending_busy|observe|commit|clear|restart_notice)=[0-9]+ms\b", line)
                for literal, name in signals.items():
                    if literal in line:
                        outcome = re.search(r"\bnotice=(Delivered|Refused|Unknown)\b", line)
                        print("log", at.isoformat(), alias, episode, name, *(label(x, tags) for x in fields),
                              *duration, outcome.group(1) if outcome else "-")
                if (re.search(r'\bvariable="?AGENTDESK_HEADLESS_DURABLE_OUTBOX\b', line)
                        and "invalid boolean environment variable; using default" in line):
                    print("log", at.isoformat(), "-", "-", "outbox_rollout_defaulted")
    except (OSError, UnicodeError, TypeError):
        print("log_read INCONCLUSIVE")
if partial_line or not first_seen or not first_seen <= begin < finish <= last_seen:
    print("log_bounds INCONCLUSIVE")
else:
    print("log_bounds", first_seen.isoformat(), last_seen.isoformat())
PY
```

기존 로그 신호는 [first activation](../../src/services/tui_o/writer/activation.rs#L121), [deferred adoption](../../src/services/tui_o/writer/deferred.rs), [headless enqueue·보관 로그](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/turn_bridge/headless_delivery.rs#L326), [row hold](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/herdr_row_end/diagnostics.rs#L171), [writer notice 결과](https://github.com/itismyfield/AgentDesk/blob/84b08513c0013244998ff98177d5afc001307ca9/src/services/tui_o/writer/restart_notice.rs#L102)에 있다. 로그로는 outbox 인수·보류·실패 신호까지만 확인한다. 행의 `sent` 여부는 조회하지 않으므로 INCONCLUSIVE로 둔다.

로그 창과 회전 경계를 원본에서 확인하고, `body_records`의 `result confirmed`를 writer/adoption 시각과 대조한다. 사용 횟수의 분모는 동일 창의 확인된 실행과 출처가 있는 request로 잡고 `begin`은 시도 수에만 사용한다. 부팅 연결은 API의 boot 경계를 쓴다. 채널·시각만 같은 중단과 안내는 대응 episode가 유일할 때만 연결한다. `headless_prompt_prep`와 `direct_pending_restore`는 출처의 단서이며 확인된 실행·episode에 대응시킨다. 기존 evaluator가 읽은 manifest, boot 연결, drain 또는 로그 창이 불완전하면 해당 항목은 INCONCLUSIVE로 둔다. 확정 위반은 불완전한 창에서도 양의 증거로 보존한다. 기존 계측으로 플래그·origin·성공 intent나 대기 원인을 식별할 수 없는 경우도 미확인으로 남긴다. 결과 표에는 호스트, UTC 창, 실행·origin·선택 이유별 분모, 별칭별 확인 건수와 미확인 수를 기록한다.

<!-- doc-path-refs: removed ../../src/services/discord/router/message_handler/headless_turn/process_mailbox.rs ../../src/services/discord/router/message_handler/headless_turn/process_mailbox/tests.rs process_mailbox.rs -->
