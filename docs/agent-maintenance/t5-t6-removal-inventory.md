# T5 → T6 철거 인벤토리 — #5464 (#5071 T5)

<!-- doc-path-refs: removed src/services/discord/tui_direct_pending_start.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/idle_captured_response.rs src/services/discord/router/intake_gate/stale_turn.rs -->
<!-- doc-path-refs: removed src/services/discord/relay_recovery.rs src/services/discord/relay_recovery/decision.rs src/services/discord/relay_recovery/destructive_warrant.rs src/services/discord/relay_recovery/idle_tmux.rs -->
<!-- doc-path-refs: removed src/services/cluster/stream_relay/shutdown.rs src/services/cluster/watcher_supervisor.rs src/services/discord/inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/clear_store/identity.rs src/services/discord/inflight/model.rs src/services/discord/inflight/model/identity.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/save_store/identity_gate.rs src/services/discord/inflight/save_store/identity_gate/bridge_entry.rs -->
<!-- doc-path-refs: removed src/services/discord/session_relay_sink.rs src/services/discord/session_relay_sink/journal.rs src/services/discord/tui_prompt_relay/synthetic_start.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/bridge_entry_persist.rs src/services/discord/turn_bridge/completion_postlude.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/completion_postlude/channel_episode_scope.rs src/services/discord/turn_bridge/current_message_anchor.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/finalize_epilogue.rs src/services/discord/turn_bridge/mod.rs src/services/discord/turn_bridge/post_loop_finalize.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_loop/tool_arms/authority.rs src/services/discord/turn_bridge/stream_tick.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_tick/guarded_persist.rs src/services/discord/turn_bridge/stream_tick/guarded_persist_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_delivery.rs src/services/discord/turn_bridge/terminal_outcome_delivery.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery/rowless_receipt.rs src/services/discord/turn_context.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_finalizer/completion_admission_actor.rs -->

<!-- doc-path-refs: removed src/services/discord/relay_recovery/cohort.rs src/services/discord/relay_recovery/authority_observation.rs src/services/discord/relay_recovery/authority_observation/delivery_boundary.rs src/services/discord/relay_recovery/authority_retention.rs scripts/relay_authority_rollout_report.py tests/test_relay_authority_rollout_report.py src/integration_tests.rs scripts/lib_test_inventory_manifest.txt -->
<!-- doc-path-refs: removed src/server/routes/voice_config.rs -->

> **이 리포 사본이 정본이다.** §12-2 기록은 이 파일에서만 갱신한다.
> 워크플로 초안 `/private/tmp/adk-b0814/t6-removal-inventory.md` 는 S1 r1 시점에
> 동결됐고 더 이상 갱신하지 않는다 — `/private/tmp` 산출물은 T5 배포~T6 삭제
> 과도기를 넘겨 살아남지 않으므로, T6 진입 시 이 파일이 존재한다는 가정이
> 성립해야 한다.
>
> Last refreshed: 2026-09-11 (against exact main 2ce825830a3fa9c50629138f55582f4bbf6427f3;
> landed source 대사(對査)가 닿은 최신 지점은 **PR #5848 `d2dd9cbd4a`** 이며, 그 이전 구간도
> 전수 대사는 아니다(대응표 머리말 참조). 그 뒤 구간
> `d2dd9cbd4a..2ce825830a`(17커밋. 이 구간의 PR 번호는 머지 순서와 번호 순서가 달라 연속
> 구간을 이루지 않으므로, 구간 경계는 PR 번호가 아니라 이 git 범위와 아래 SHA
> 열거로 읽는다)은 커밋 단위로 대사하지 않았고, 배달·cleanup
> 권위 표면을 실제로 바꾼 것이 확인된 #5861·#5869 두 건만 개별 확인해 표에 넣었다 —
> **그 구간의 나머지는 미대사다**(아래 "미대사 구간" 항에 목록).
> 운영 rollout 은 2026-09-06 에 enforce/100 으로 전환·배포됐고, live acceptance 는 여전히
> **미측정**이다 — 두 사실을 분리해 읽는다. T5 전체 완료 주장은 하지 않는다.)
>
> **2026-09-12 추가 갱신** (against exact main `d19536f7744dfa7363342a5eef9e0a8756e880fe`):
> 위 2026-09-11 대사 이후 구간 `2ce825830a..d19536f774`(11커밋)를 대사했다. 그중
> `src/services/` 권위 표면을 실제로 바꾼 것으로 확인된 **#5867 `ccb2eddb1b`·#5875
> `afb1cc7727`·#5883 `bff57eb9af`** 세 건만 아래 대응표에 추가했다. 같은 구간의
> #5860 `730ccd418a`(R2a/R2b/R2c)와 #5874 `4160e3d673`(A6 판정)는 각 착지 자신의
> diff가 이미 이 파일을 §12-2대로 갱신했으므로 중복 기재하지 않았다. 나머지
> 6건 — #5879 `c858ee8c10`(#5833 DoD4 테스트 전용)·#5896 `e511252a60`(테스트
> 전용)·#5871 `e0eb13d02f`(이 파일의 직전 2026-09-11 갱신 그 자체)·#5873
> `8f311b38c4`(빌드 인프라)·#5855 `7e0a3b1621`(배포 인프라)·#5882 `d19536f774`
> (source-of-truth 매트릭스 문서) — 는 `src/services/` 권위 표면과 무관하다고
> 판단해 표에 넣지 않았다. 위 "미대사 구간"(`d2dd9cbd4a..2ce825830a`)의 상태는
> 이 갱신으로 바뀌지 않는다 — 그 구간은 여전히 미대사다.

정본 계약: `design-t5-r3.md` §12-2. **T5의 각 구현 슬라이스는, 레거시 경로를 대체할 때마다 그 자리에서
대체된 경로를 이 파일에 기록하고 코드에 deprecated 마킹을 남긴다.** 목적 이중:
① T6 철거를 새 census 없이 마킹 grep의 기계적 작업으로 만든다,
② T5 배포~T6 삭제 과도기에 에이전트가 강등된 코드를 권위로 오인·참조하는 것을 차단한다.

기록 형식: 슬라이스별 1절. 대체가 없으면 **"대체한 레거시 경로 없음(순수 추가)"** 를 명시 기록한다
(빈 절은 "아직 안 썼다"와 구별되지 않으므로 금지).

---

## 현재 판정과 T6 진입 경계 (2026-09-11)

- **운영 dwell을 별도 대기 단계로 두지 않는다.** 전환 뒤 바로 T6의 철거 작업으로 이어 간다.
  다만 즉시 T6 착수는 모든 후보의 무조건 삭제 승인이나 T5 전체 완료 선언이 아니다.
- 아래 S1–S6b는 당시 슬라이스의 대체 범위를 기록한 이력이다. “이 슬라이스에서 미구현”은
  최신 main 전체의 미구현 판정이 아니다. 후속 착지의 실제 범위는 아래 별도 대응표로 읽는다.
- **rollout 과 live acceptance 는 별개 사실이다. 분리해 읽는다.**
  - **rollout — 관측된 것은 단계 램프가 아니라 단일 컷오버다(2026-09-06).** AC3 관측 sink
    (`~/.adk/release/relay_authority/*.jsonl`, 2026-09-04~09-11, `2026-09-11 17:56 KST` 판독 시점
    7,030 레코드 — append-only sink 이라 이후 판독은 더 큰 수를 본다) 전량의 distinct
    `cohort_fingerprint` 는 **2개뿐**이다 — `5ce20688c105144b` = Observe/100(마지막 관측
    `2026-09-06 17:13:38`), `d1d48477e7e326bd` = Enforce/100(최초 관측 `2026-09-06 17:44:41`).
    `cohort_fingerprint` 는 `(mode, percent)` 만 정규화 해싱하므로
    (`discord/relay_recovery/cohort.rs:105-113`, host-independent) 다이얼이 움직였다면 값이
    바뀐다. **관측 구간 안에 5/25/50 지문은 하나도 없다 — 코호트 단계 확대는 관측되지 않았다.**
    percent 는 관측 시작 시점에 이미 100 이었고 2026-09-06 에 뒤집힌 것은 mode 뿐이며,
    코호트 dwell 은 0 이다. (sink 최초 파일이 `2026-09-04.jsonl` 이라 그 이전 다이얼 이력은
    **미측정**이다. 다만 그 구간의 mode 는 Observe = 비집행이다.)
  - **위 사실이 3전제 중 "100% 집행"을 충족하는가 — 충족한다. 단 근거는 다이얼 위치 하나다.**
    `2026-09-06 17:44:41` 이후 관측 전량이 Enforce/100 단일 지문이므로 집행이 100% 폭에서
    서 있다는 사실은 sink 가 직접 뒷받침한다. 그러나 이 판정에 **단계별 관측·dwell 증거는
    포함되지 않는다(존재하지 않았다).** 이 항은 전환·배포가 일어났다는 사실과 그 집행 폭만
    기록하며, 그 결과가 좋았다는 판정이 아니다. sink 는 `host: "local"` / `api_port: 8791`
    단일 호스트 전량이므로 **fleet 범위는 이 근거로 판정되지 않는다 — 미측정.**
  - **live acceptance — 미측정.** 수용 판정의 표본 수 N 과 합격 기준이 정의된 적이 없고,
    전환 이후 그 기준으로 측정한 결과도 없다. **rollback 종료도 선언되지 않았다.** 따라서
    "100% 집행 · live acceptance · rollback 종료" 3전제 중 충족된 것은 첫 항목 하나뿐이고,
    아래 각 절의 조건부 좁은 철거 후보는 **여전히 열리지 않았다.**
  - 기존 절의 live acceptance는 해당 경로의 배달·안전성 수용 증거를 뜻하며 추가 체류 시간을
    요구하지 않는다. 위 rollout 사실은 **AC3 관측 sink 판독**에 근거한다. 라이브 설정 파일과
    fleet 상태 자체의 재측정은 이 갱신의 범위가 아니다.
- source에서 제거가 확인된 구 경로를 다시 철거 후보로 세지 않는다. 남은 호환 코드와
  영구 authority guard를 구분하고, 후보별 선행 증거가 없는 항목만 보류한다.

### 후속 착지 대응표 — captured-episode 권위·operator lease·관측·완료 신호·receipt (T5 전체 대체 아님)

표의 source 경로는 `src/services/` 기준이다. **각 행은 제목이 아니라 그 커밋의 실제 diff 로
판정했다. 그러나 이 표는 `310f0809..2ce825830a` 전 구간의 전수 대사가 아니다.** 이번 라운드에
미기록으로 확인된 착지(#5813/#5826·#5836·#5838·#5861·#5869)를 추가했을 뿐, 구간 전체를 커밋
단위로 훑지 않았다. 따라서 **어떤 커밋이 이 표에 없다는 사실은 "그 커밋이 권위 표면을 건드리지
않았다"의 증거가 아니다.** 표의 부재를 "대체 없음"으로 읽지 말 것. 아직 대사되지 않은 것으로
확인된 구간은 아래 "미대사 구간" 항에 적는다. 자기 슬라이스가 아직 열려 있는 착지는 그 레인의
기록을 따르며 이 표가 완료로 승격하지 않는다.

| 착지 | 확인한 source / 바뀐 범위 | T6 처분·남은 경계 |
|---|---|---|
| #5761 `09356860fd` (#5755 C2(b)) | `discord/tui_prompt_relay/rehydration.rs` 의 `rehydrate_codex_tui_binding_transaction`. 같은 per-source authority lock 안에서 rollout marker 를 재판정해, 경로·`session_id`·relay namespace 가 모두 같으면 `None`(이번 회차 복구 없음)을 반환한다. dedupe 채널 등록은 소유 채널이 실제로 다를 때만 수행하고, namespace 가 바뀐 경우에만 `last_offset` 을 이월해 새 바인딩을 설치한다. | **대체한 레거시 경로:** 변화 없는 유효 바인딩에도 매 주기 `Some((existing, false))` 를 반환해 성공 로그와 dedupe 채널 재등록을 반복하던 경로. **영구 보존:** 실제 marker 교체·namespace 복구 허용, 동일 source 의 cursor·active inflight 정체성 보존, stale/foreign/duplicate marker 가 유효 바인딩을 교체하지 못하는 잠금. no-op 판정은 호환 우회가 아니라 영구 경계이므로 T6 철거 대상이 아니다. 이 착지는 #5755 의 C2(b) 로컬 수리이며 운영 AC2/AC3 확인은 남아 있다. 행 소실(`Missing`)의 원인 규명이나 배달 증명이 아니다 — **미측정.** |
| #5764 `34869ea957` (#5754 A0) | `discord/turn_finalizer/episode.rs` 신설(+134). `TerminalEvidence` 가 캡처 여부·turn nonce·선택적 `SyntheticClaimSnapshot` 을 finalizer actor 메시지까지 운반한다. `relay_recovery/idle_tmux.rs`·`tmux_reaper.rs` (removed)·`tui_direct_pending_start.rs`·`tui_prompt_relay/session_rotation_settle.rs`·[T3 이전 stale reclaim](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_prompt_relay/synthetic_start/stale_reclaim.rs) 의 제출부가 `submit_terminal_with_claim_snapshot` / `submit_terminal_with_episode_nonce` 로 바뀌었고, row 가 없는 복구 경로도 snapshot 을 만들어내지 않고 원래 관측한 episode 를 전달한다. | **대체한 레거시 경로:** 관측된 legacy `None` 과 미캡처 상태를 구분하지 못한 채 terminal 을 제출하던 경로. **영구 보존:** 캡처 여부와 legacy `None` 의 구분, 복구 경로의 snapshot 날조 금지. 이 착지는 capture/transport 단계이며 terminal admission·finalize **정책은 바꾸지 않았다**. 캡처 nonce 를 쓰는 권위 판단(#5767)과 운영자 release 표면(#5773/#5774)은 이 착지 밖이다. |
| #5768 `33a43d2a54` · #5769 `b0a508c94e` · #5771 `e0f2b18135` (#5767 선행) | #5768 은 recovery fixture 의 captured episode 정합성만 고친 테스트 변경이다. #5769 는 `discord/inflight/clear_store/identity.rs` 에 `clear_inflight_state_for_captured_episode` 를 신설해, 기존 full row identity + restart/rebind 검사에 더해 정규화된 nonce 의 **존재와 값 일치**를 추가로 요구한다(같은 file lock 안). #5771 은 claim preparation 을 [T3 이전 claim](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_prompt_relay/synthetic_start/claim.rs) 로 옮긴 동작 보존 추출이다. | **대체한 레거시 경로: 세 건 모두 없음(순수 추가·테스트·이동).** 기존 ordinary/reconcile clear API 의 nonce 호환성은 그대로 존치한다. #5769 는 착지 시점 프로덕션 호출자 **0** 이고 `TurnKey` 의존도 도입하지 않았다. **영구 보존:** strict API 와 기존 관대 API 의 분리 자체. 세 건 중 어느 것도 권위 전환이 아니며 #5767 의 선행 조건일 뿐이다. |
| #5767 `27e00aec61` (#5754 권위) | [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs) 의 `terminal_projection_settled_turn_id`(u64) 가 `terminal_projection_settled_key`(`TurnKey`)로 바뀌어 채널+turn 쌍으로 식별된다. [T3 이전 completion producer](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/completion_producer.rs) 의 `release_restored_watcher_active_turn_before_panel_edit` 는 `claim_normal_episode` 로 캡처한 episode 에만 release·mailbox finish·cleanup 을 적용한다. `turn_finalizer/episode.rs`(+384)·`finalize.rs`·`terminal_handler.rs`·`cleanup.rs`·`completion_admission_actor.rs`·`turn_bridge/post_loop_finalize.rs` 가 같은 범위로 좁혀졌고, deferred Start 는 recap/save 전에 검증된 admitted nonce 에 결속된다. | **대체한 레거시 경로:** 캡처된 terminal A 가 채널 키만으로 후임 B 의 행·mailbox·admission 을 해제하거나 변조할 수 있던 경로. **영구 보존:** 후임 token/counter/queue/negative-evidence fence, mailbox identity CAS miss 때의 유효 owned-row 복구, 캡처된 tokenless·no-mailbox 메타데이터 finalize 가 foreign episode 를 취소하지 않는 동작. **S4 절의 S3 종료 소유권 fence 와 같은 권위 표면이므로 T6 철거 대상이 아니다.** 이 착지는 #5754 전체를 닫지 않으며 배포를 승인하지 않는다. **이 행의 cleanup 권위 서술은 착지 시점 기준이다 — 아래 #5869 `b635d7bee1`(2026-09-11)이 committed-row cleanup 에 anchor staleness veto 를 추가해 같은 표면을 다시 좁혔다.** |
| #5773 `c416dea456` → #5774 `90c8d520cd` (#5754 요구 4) | #5773 은 [턴 임대 모듈](https://github.com/itismyfield/AgentDesk/blob/90c8d520cd2861b49ccfcdd6cd42fabe8f333c41/src/services/discord/turn_lease.rs)을 신설하고 `TerminalEvent::OperatorRelease` variant 를 추가한다. 관측된 runtime/generation/message/nonce/start 신원이 **정확히** 일치할 때만 inspect·release 하며, actor CAS 재수행과 strict owned-row cleanup 을 반복하되 provider 프로세스·컨텍스트는 보존하고 취소 플래그를 세우지 않는다. `CompletionAdmission` 에 `operator_released` 를 추가해 `mailbox_released && operator_released` 일 때만 barrier 를 우회한다. #5774 는 [CLI](https://github.com/itismyfield/AgentDesk/blob/90c8d520cd2861b49ccfcdd6cd42fabe8f333c41/src/cli/turn_lease.rs)·[서버 라우트](https://github.com/itismyfield/AgentDesk/blob/90c8d520cd2861b49ccfcdd6cd42fabe8f333c41/src/server/routes/turn_lease.rs)·[registry](https://github.com/itismyfield/AgentDesk/blob/90c8d520cd2861b49ccfcdd6cd42fabe8f333c41/src/services/discord/turn_lease/registry.rs) 로 `agentdesk turn-lease inspect\|release` CLI 와 보호 ops 라우트 GET `/api/turn-lease/{provider}/{channel_id}` · POST `/api/turn-lease/release` 를 노출한다. | **대체한 레거시 경로: 없음(순수 추가).** 기존 파괴적 복구 경로를 제거하지 않고 운영자에게 비파괴 대안을 **추가**한다. **영구 보존:** 정확 신원 일치 요구, 큐 payload·순서와 통상 dispatch claim 보존, 그리고 **운영자 허가가 후임의 부정적 배달 증거를 자격으로 바꾸지 못하게 하는 분리**(`OperatorRelease` 는 terminal status panel reconcile 을 발행하지 않는다). registry 는 모호한 provider/channel 소유를 거부한다. `OperatorRelease` 는 **provider 출력이 배달됐다는 증거가 아니다.** cold-start 완료 신호 유실·자동 stall reconcile·실제 운영 수용은 이 착지 밖 — **미측정.** |
| #5807 `97ba5c0227` (#5755 C0) | `claude_tui/hook_bundle.rs` 의 `CLAUDE_HOOK_EVENTS` 에 `PreCompact`·`PostCompact` 2건을 `PostToolUse` 뒤에 등록(Claude 이벤트 9개, matcher 없이 manual·auto 양쪽 수용). Codex 등록은 불변. | **대체한 레거시 경로: 없음(순수 추가).** 배달 권위·다이얼·cohort 를 바꾸지 않는다. **영구 보존:** 두 이벤트 등록 자체와 `HookEventKind` 왕복. #5755 의 C0 만 닫으며 이슈 전체를 닫지 않는다. compaction 이벤트 수신이 실제 compaction 구간의 릴레이 손실을 막는지는 이 착지가 보이지 않는다 — **미측정.** |
| #5810 `ff2f2001c6` → #5851 `f325319527` (#5808) | `cluster/stream_relay/shutdown.rs`의 `shutdown_with_result`가 `Joined`/`NoTask`/`JoinError`를 보존한다. `cluster/watcher_supervisor.rs`의 `observe_relay_shutdown`은 기존 네 shutdown 지점(boot, registry change, lagged reconcile, final drain)에서 결과를 관측한다. | 결과를 버리는 호환 `shutdown` 래퍼는 잔여 호출자·공개 API 호환 확인 뒤에만 좁은 후보다. queue close·admission 차단·join 대기는 보존한다. `Joined`는 배달 ACK나 detached 작업 완료 증명이 아니다. observer 착지는 owner/admission 전환이 아니다. |
| #5841 `5bd3415321` → #5844 `eaa88ed654` (#5833 S2/S3) | `discord/turn_context.rs`의 `BridgeCompletionSignal`이 `Finalized`와 `EntryAborted`를 구분한다. `discord/tui_prompt_relay/claude_idle_bridge.rs` (removed)의 공통 완료 처리는 abort/수신 오류를 실패로 반환하고, Claude/Codex tail의 delivery-failure broad Cancel은 이미 제거됐다. | 제거된 Cancel은 재철거 대상이 아니다. typed abort 분기와 후임 durable 참조 placeholder 보존은 안전 경계다. `Finalized` 자체는 내구 배달 증명이 아니며 S3의 episode-bound witness 후속 전체를 완료시킨 것으로 세지 않는다. |
| #5848 `d2dd9cbd4a` (#5845 D1a2) | `claude_tui/hook_server/relay_receipts.rs`의 `RelayReceiptLedger::begin`은 신규 managed 요청의 freshness를 삽입 전에 검사한다. 같은 pin의 InFlight는 유효 기간 중 425, 만료 후 410을 반환하며 Fresh로 재발급하지 않는다. pin 충돌 409와 terminal 응답 재사용은 유지된다. | freshness·pin 충돌·중복 인가 차단은 영구 보존한다. Legacy 요청, 기존 2시간 pruning, terminal 캐시는 존치하며 이 착지가 cardinality cap·tombstone·quarantine 또는 source/reader/owner 전환을 구현한 것은 아니다. |
| #5813 `d91d59d1d5` → #5826 `bad5b0b90e` (#5808 C1/C2, 2026-09-09·09-10) | `turn_bridge/finalize_epilogue.rs` 의 `finalize_and_drain_queued_turns` 인자가 `watcher_owner_channel_id: ChannelId` → `watcher_delivery_pin: Option<WatcherClaimIncarnation>` 로 바뀌었고, deferred drain 의 watcher 재개는 신설 `resume_pinned_watcher` 가 `pin.adopt_if_current` 안에서만 `resume_offset` 을 쓰고 `paused` 를 내린다. [T3 이전 claims](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/claims.rs) 에 `WatcherClaimIncarnation::capture_for_source`(tmux 세션명·`output_path`·미취소 cancel 이 모두 일치할 때만 포착) 신설. `turn_bridge/mod.rs` 는 `spawn_turn_bridge_with_pin` 을 추가하고 기존 `spawn_turn_bridge` 는 `None` 위임 래퍼가 됐으며, `TurnBridgeContext` 는 `mod.rs` → `context.rs` 로 이동(동작 보존). #5826 은 `terminal_commit_epilogue` generation-separation **characterization 테스트 전용**이고 프로덕션 변경은 `#[cfg(test)] mod` 부착 1건뿐이다. | **대체한 레거시 경로:** 후임 incarnation 이 이미 소유한 watcher 를 채널 키만으로 registry 에서 조회해 `resume_offset` 을 쓰고 `paused` 를 내리던 경로. **영구 보존:** 재개 전 incarnation 일치 요구, `owns_channel_effects` 게이트, 큐 payload·순서 보존. 이 행은 C1/C2 이며 #5808 의 A 체인(위 #5810→#5851 행)과 별개다. **#5813 의 25개 변경 파일 중 확인한 것은 프로덕션 4개(`context.rs`·[T3 이전 claims](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/claims.rs)·`mod.rs`·`finalize_epilogue.rs`)뿐이고 나머지는 미대사** — 이 행을 #5808 C1 전체 범위로 읽지 말 것. |
| #5836 `ee4d936b75` (#5752 A1, 2026-09-10) | `inflight/save_store/identity_gate.rs` 의 `persist_leak_recovery_response_offset_if_matches_identity_locked` 시그니처가 `(&InflightTurnIdentity, expected_current_msg_id: u64)` → `(&InflightTurnState)` 로 바뀌어, 신원과 `current_msg_id` 를 전달된 상태 하나에서 함께 유도한다. 저장 전 경계 검사는 `delivered_offset > full_response.len() \|\| !is_char_boundary(delivered_offset)` 에서 `transfer_end(&delivered.full_response, delivered_offset, &on_disk.full_response)` 가 `Some` 일 것을 요구하는 형태로 대체됐다(prefix 일치까지 요구). 같은 착지의 `inflight/save_store/identity_gate/bridge_entry.rs` 는 `full_response` 와 `response_sent_offset` 을 독립 2필드 경합 판정에서 `(&String, usize)` 튜플 1단위 판정으로 바꿔, 경합 검사와 적용 양쪽에서 두 값을 한 단위로 다룬다. `inflight/model.rs` 의 `transfer_end` 는 이 착지가 신설했다. | **대체한 레거시 경로:** 호출자가 따로 넘긴 `expected_current_msg_id` 만 on-disk 값과 비교하고, 전달 본문과 on-disk 본문의 prefix 일치는 보지 않은 채 char-boundary 만으로 leak-recovery offset 을 승격시키던 inflight save-gate. 그리고 bridge-entry 경로에서 본문과 offset 을 각각 독립 CAS 필드로 보아 한쪽만 바뀐 혼합 쌍을 지속시키던 판정. **영구 보존:** `response_sent_offset` 단조 증가 요구, 신원 불일치 시 파일 무변경, 잠금 안 수행. **#5836 의 6개 변경 파일 중 이 행이 서술한 것은 `identity_gate.rs`·`bridge_entry.rs`·`model.rs` 이고, `health/recovery.rs`·`inflight.rs`·`scripts/lib_test_inventory_manifest.txt` 는 미대사** — 이 행을 #5752 A1 전체 범위로 읽지 말 것. 이 착지는 #5752 의 A1 이며 이슈 전체를 닫지 않는다. 실제 배달 증명이 아니다 — **미측정.** |
| #5838 `383ba68205` (#5833 S1, 선행 #5846 `091f7d95b5`, 2026-09-10) | `inflight/model.rs` 에 `InflightTurnState.external_turn_id: Option<String>` 를 `#[serde(default)]` 로 신설(`INFLIGHT_STATE_VERSION` 범프 없음)하고, `restamp_external_turn_lease` 가 lease 의 `session_key`·`runtime_kind`·`turn_id` 를 한 단위로 각인한다. `tui_prompt_relay/codex_idle_rollout.rs`·`synthetic_start.rs` 2곳의 인라인 2필드 restamp 가 이 호출로 대체됐고, [T3 이전 claim](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_prompt_relay/synthetic_start/claim.rs) 는 생성 시점에 `external_turn_id` 를 채운다. #5846 은 그 생성자를 `claim.rs` 로 옮긴 move-only 선행이다. | **대체한 레거시 경로:** `session_key`·`runtime_kind` 만 개별 대입해 외부 입력 실행 신원을 부분 각인하던 2개 호출지점. **영구 보존:** 레거시 행의 `None` 을 "알 수 없는 실행 신원"으로 읽고 보수적 경로를 타는 규약(`None == None` 도 신원 증명이 아님), 비어 있지 않은 `Some` 일치만 신원 증명으로 인정. 표의 #5833 행(위 #5841→#5844)은 S2/S3 이며 이 S1 과 별개다. #5833 의 S4/S5 는 여전히 착지 범위 밖이고 이 착지가 그것을 완료시키지 않는다. |
| #5861 `8437628476` (#5755 / #5071 T1 S3b 보정, 2026-09-11) | [T3 이전 loop poll prologue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs) 의 post-terminal 억제 경로에서 `advance_watcher_confirmed_end(..., "tmux (T3 이전):post_terminal_no_inflight_suppressed_output")` 호출이 **통째로 삭제**됐다. 로컬 `last_relayed_offset`·generation mtime 기록과 구간당 1회 `journal_watcher::settle_without_transport` 관측은 그대로 남는다. `scripts/check_durable_frontier_writer_call_sites.py` 의 `EXPECTED_CALL_SITES` 에서 같은 파일 항목이 제거되어 durable frontier writer 인구가 48 → 47 로 줄었다. | **대체한 레거시 경로:** transport 증거 없이 억제 관측만으로 **공유 배달 frontier 를 전진**시키던 호출지점. 공유 권위 표면에서 레거시 경로를 실제로 제거한 착지이므로 §12-2 기록 대상이다. **영구 보존:** 억제가 로컬 구간만 소비하고 공유 배달 권위를 움직이지 않는 경계, synthetic claim 이 generation 검증된 공유 frontier 를 계속 읽는 동작, writer 인구 census 게이트. 나머지 억제 경로와 local-consumption 경합은 이 착지 밖이며 #5755·#5071 어느 쪽도 닫지 않는다. 라이브 Discord 배달 증명이 아니다 — **미측정.** |
| #5869 `b635d7bee1` (#5755 / #5464, 2026-09-11) | [T3 이전 terminal commit epilogue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_commit_epilogue.rs) 가 `committed_row_cleanup_allowed = !completion_is_stale_for_newer_turn && !anchor_cleanup_is_stale_for_newer_turn` 를 도입해, cleanup 신원 포착·tombstone 기록/배수·행 clear 3지점이 모두 이 결합 veto 뒤로 들어갔다(기존에는 세 지점 모두 `completion_is_stale_for_newer_turn` 단독 판정). 시작이 terminal 종료보다 앞선 현재 zero-id 행의 통상 cleanup 은 유지된다. 프로덕션 변경 10줄. | **대체한 레거시 경로:** completion staleness 만 보고 anchor staleness 를 보지 않아, 오래된 terminal 이 더 새로운 anchored/external zero-id inflight 행을 제거하거나 그 completion tombstone 을 만들 수 있던 판정. **영구 보존:** id-0 을 포함하는 결합 stale veto, 기존 identity·nonce·restart·rebind 보호. **이 착지는 위 #5767 행이 서술한 terminal cleanup 권위를 3일 뒤 좁힌 보정이므로, #5767 행은 착지 시점 기준으로 읽는다.** #5808 C1/C2, watcher/retention 전체 수용, 과거 인시던트는 이 착지 밖 — **미측정.** |
| #5867 `ccb2eddb1b` (#5071, 2026-09-11) | [T3 이전 utf8 chunk decoder](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/utf8_chunk_decoder.rs)의 `Utf8ChunkDecoder::decode`가 `decode_source`로 바뀌어 `WatcherSourceAuthority`(신설 `source_file` 포함)를 동반한다. partial-scalar carry는 authority 완전 일치·file identity·generation 존재·offset 연속성이 모두 성립할 때만 유지되고, 하나라도 어긋나면 mixed로 남는다(기존 decode byte/output 자체는 무변경). `session_relay_sink.rs`·[T3 이전 turn stream collector](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/turn_stream_collector.rs)·[T3 이전 loop poll prologue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs) 동반 변경. 9파일 +291/−44. | **대체한 레거시 경로:** partial UTF-8 scalar가 연속 read에 걸칠 때 source provenance 없이(파일이 rename/rotate 돼도 구분 없이) 그대로 이어붙이던 `decode`. **영구 보존:** 기존 decoder byte/output 동작 자체, 4축 불일치 시 mixed 유지. PR 본문 자기 판정상 `source_stamp`는 착지 시점 default `Legacy` 경로에서 아직 소비자가 없고, retained-frame handoff·collector-task 런타임 수용은 이 착지 밖 — **미측정.** |
| #5875 `afb1cc7727` (#5464 T5 B3, 2026-09-12) | `inflight/clear_store/identity.rs`에 `InflightTurnIdentity::is_unnameable()`(`user_msg_id == 0 && turn_start_offset.is_none()`) 신설, `guarded_identity_clear_outcome` 등 identity-guarded clear 진입점에서 기존 4축 `matches_state`(user_msg_id·started_at·tmux_session_name·turn_start_offset) 판정과의 결합 조건으로 추가했다. `inflight.rs`·`inflight/model/identity.rs` 동반. 4파일 +330/−14. | **대체한 레거시 경로:** `user_msg_id`(id-0 상시 0)·`started_at`(초 단위 충돌)·`tmux_session_name`(공유 pane, None==None)이 우연히 겹치고 `turn_start_offset`마저 `None`인 id-0 행을 서로 다른 turn과 구분하지 못한 채 mid-turn 삭제를 허용하던 4축 `matches_state` 단독 판정. **영구 보존:** `clear_inflight_state_if_matches_zero_owned`를 통한 id-0 행의 자기 own-row 정리(이 predicate 미경유), `rebind_origin && matches_state && nonce`인 rebind-origin clear 경로(is_unnameable 미적용), nonce·generation exact-episode fencing. `build_inflight_for_guard_tests` 인자 오배치 결함(#5880)은 이 착지 밖 — **미측정.** |
| #5883 `bff57eb9af` (#5464 T5 A7, 2026-09-12) | `relay_recovery/authority_retention.rs` 신설, `prune_observation_dir_once_per_day`가 axis-A(`authority_observation::append_jsonl`)·axis-B(`relay_recovery::append_axis_b_jsonl`) 양쪽 진입점에서 같은 일자 디렉터리에 대해 하루 1회만 호출된다. 보존 윈도 30일, 파일 단위 삭제(라인 필터링 없음). 5파일 +349/−1. axis-B 진입점은 이후 `730ccd418a` 가 제거해, base 기준 프로덕션 호출자는 axis-A 하나뿐이다. | **대체한 레거시 경로: 없음(순수 추가).** `relay_authority/YYYY-MM-DD.jsonl` 공유 관측 싱크에 정리 소유자가 없어 무한 누적되던 상태(§S2/design §5.4/audit §8 L-8)에 처음으로 보존 정책을 붙였다. **영구 보존:** 30일 창(promotion 게이트가 요구하는 13일 세그먼트를 담보), 디렉터리+일자 키 latch, 파일 단위(라인 미필터) 삭제. 라이브 운영 디렉터리는 착지 중 손대지 않았다(테스트는 temp dir만 사용). 삭제 카운트 미기록(#5893), 파괴적 호출부 ratchet 미인식(#5894) 등 알려진 잔여는 이 착지 밖 — **미측정.** **단 "영구 보존"은 싱크가 살아 있는 동안의 정책 의미이고 이 모듈 자체는 S9 회수 대상이다** — `authority_observation.rs` 회수 시 호출자가 0 이 되므로 §S1 "S9 예약 절감치 정정" 의 A3 목록에 141줄로 계상된다. |

#5851의 production-loop 이벤트 테스트는 registry change와 final drain을 행사한다.
lagged 지점은 lexical 검사이고 boot 초기 teardown 목록은 비어 있으므로 네 지점 모두의
runtime 배달 검증으로 확대하지 않는다. #5833 S4/S5 및 #5845 D1e1은 위 착지 범위 밖이며,
이 표는 PARK 항목을 완료로 승격하지 않는다. T5의 S4/S5와 #5833의 동명 S4/S5는 다른 슬라이스다.

**미대사 구간 — `d2dd9cbd4a..2ce825830a`(17커밋).** 이 구간의 PR 번호는 머지 순서와 번호
순서가 달라 연속 구간을 이루지 않는다 — 구간 경계를 PR 번호로 읽지 말고, 이 git 범위와
아래 SHA 열거를 정본으로 삼는다. 이 구간은 커밋 단위로 대사하지
않았다. 위 표의 #5861·#5869 는 배달·cleanup 권위 표면을 실제로 바꾼 것이 확인돼 개별 추가한
두 건이고, **같은 구간의 나머지는 판정되지 않은 채 남아 있다.** 그중 `src/services/` 를 건드린
착지는 #5823 `a7f18f8d1f`, #5849 `cf1bed07d1`, #5859 `d5f062f8ef`, #5862 `2ce825830a`,
#5863 `381acf2b09`, #5864 `254f57486a`, #5865 `b9ce922be1`, #5866 `8e7ac48961`,
#5868 `0e28360ca5` **9건**이며, 권위 표면 접촉 여부와 대체 유무는 **미대사**다. 별도로
#5852 `b7a9165a69` 는 AC3 승격 게이트 스크립트 `scripts/relay_authority_rollout_report.py` 를,
#5853 `1e7441fd77` 는 그 contract CI 배선을 바꿨다 — 둘 다 `src/services/` 밖이라 이 표의
대상은 아니지만 이 문서 아래쪽의 승격 판정 서술을 읽을 때 함께 확인해야 한다.
T6 착수 시 **이 구간부터 다시 대사한다.**

### R2a — 자동 복구의 중복 axis-B 관측 제거

- `automatic_stale_sweep_warrants`, `auto_apply_relay_recovery_for_shared_at`,
  `watchdog_axis_b_warrants`, `stale_turn_axis_b_warrants`의
  `observe_axis_b_candidate` 호출과 관측만을 위한 shared 조회를 제거한다.
  세 production 파일의 합계는 41줄 감소하며, destructive warrant의 bind·판정·반환값
  소비와 actor/durable-frontier 안전 경계는 보존한다.
- R2a 단독 범위에서는 수동 복구·health report·cohort 설정 및
  `observe_axis_b_candidate` 자체가 남는다. 아래 R2b가 후속 범위다.
  R2 전체 철거나 T5 전환 완료로 세지 않는다.
  자동 관측 종료 뒤 새 관측은 수동 복구만 남으므로, 자동 키 부재를 divergence 0으로 해석하면 안 된다.
- 기존 `axis_b_tests` 8개와 `destructive_warrant::tests` 5개는 PR의
  `Library sweep (selection-set gated)`가 `cargo test --lib`로 선택한다.
  해당 ID는 non-PG 제외 문자열에 걸리지 않으며 lib-test manifest에 이미 존재한다.
  관측 재삽입·warrant 결과 우회 변이는 기존 wiring assertion을 실패시키는 범위의
  증거이며, 모든 runtime 분기의 동등성 증거로 확대하지 않는다.

### R2b — 잔여 axis-B 비교·writer·health report 철거

- R2a 코드를 전제로 남은 수동 observer, JSONL writer/queue/counter/report,
  observer 전용 비교 planner와 6개 테스트를 함께 제거한다. 과거 JSONL 파일과
  `relay_authority_rollout_report.py`의 axis-B 분리·무결성 테스트는 보존한다.
- `/api/health/detail`의 `axis_b_observation` 필드는 없어지며 public health에는
  계속 없다. shared dial, axis-A 관측, S3 completion scope·suppression은 유지한다.
- 자동 taxonomy와 `Some(site)` 분기, warrant bind와 `.eligible` 소비, episode guard,
  수동 structural planner 및 실제 attempt reservation은 유지한다. R1/S4 변경과 독립이다.
- **수동 rate-window의 두 번째 refresh도 제거되는 실제 동작 변화다.** planner와
  reservation은 최초 `now_ms`를 공유하지만 관측은 더 늦은 시각으로 window를 갱신했다.
  대기 중 expiry/backoff 경계를 넘은 요청은 이제 최초 시각의 한도에 따라 거절되고,
  다음 요청의 새 시각에서 허용될 수 있다. 정확히 같은 허가 시점을 보장하지 않는다.
- 기존 bounded-retry 테스트에 planner+reserve의 같은 시각을 넣어 expiry/backoff
  직전 거절·경계 허용을 검증한다. 전체 수동 apply 동등성 증거로 확대하지 않는다.
- 이번 PR은 R2a·R2b 철거와 관련 fixture 수리를 함께 포함하며, 위 동작 변화는 배포 후 효과다.
  실제 compile·기존 테스트·독립 리뷰·CI·배포 검증과 T5/T6 전체 완료는 별도 게이트다.

### R2c — R2a·R2b 철거가 남긴 잔여물 정리 (같은 PR #5860 내 수리 라운드)

- **`RelayRecoveryActionKind::ReportRelayUnreachable` variant 제거.** 유일 생산자였던
  `relay_recovery/decision.rs` 의 reachability 합성 planner 가 R2b 에서 삭제되면서 생산자 0 이
  됐고, variant 는 `as_str`·`is_destructive`·`apply` arm 과 **파괴 warrant 진리표의 한 행**
  (`(ObserveOnly | ReportRelayUnreachable, _) => Deny`)으로만 남아 있었다.
  **대체한 레거시 경로: 없음(도달 불가 표면 제거).** `#[allow(dead_code)]` 로 덮지 않고 제거한
  이유는, 진리표 안의 도달 불가 행이 후속 독자에게 "reachability 계층이 여전히 파괴적 액션을
  고를 수 있다"고 읽히기 때문이다. **영구 보존:** `rule()` 의 전역성(totality). 제거 후에도
  구성 가능한 모든 액션이 이전과 동일한 `WarrantRule` 로 매핑되므로 판정 의미는 불변이다.
- **`AxisBSite::StaleTurnIntake` variant 제거.** 유일 생성 지점이 R2b 가 삭제한
  `router/intake_gate/stale_turn.rs` 의 관측 호출이었다. 같은 PR 이 `OperatorRelayRecovery` 를
  variant 째 제거했으므로 처리를 대칭으로 맞춘 것이다. `#[cfg_attr(not(unix), allow(dead_code))]`
  는 유지한다 — `axis_b_site_for_apply` 가 `#[cfg(unix)]` 라서 비unix 에서는 그것만이 생성하는
  `RelayDeadReattach`·`ProbeAutoHealReattach`·`ProbeAutoHeal` **3개**에 생산자가 없기 때문이다.
  나머지 4개는 플랫폼 중립이다.
- **`run_relay_recovery_at(..., now_ms)` 시드 신설.** `run_relay_recovery` 가 `Utc::now()` 를
  **정확히 1회** 포착해 계획과 admission 양쪽에 같은 시각을 공급한다. R2b 가 제거한 관측자는
  계획 뒤에 시계를 다시 읽어 Manual auto-heal window 를 더 늦은 시각으로 굴렸고, 경계에 걸친
  요청이 한 window 에서 계획되고 다음 window 에서 허가됐다. **대체한 레거시 경로:** 계획과
  허가가 서로 다른 시각을 보던 수동 경로. **영구 보존:** 단일 포착 시각 공급.
  `manual_relay_recovery_plans_and_admits_on_one_captured_instant` 가 벽시계보다 앞선 명시 시각으로
  이 불변식을 행동으로 고정한다(어휘 검사 아님).
- 함께 정리: `watchdog_axis_b_warrants`·`stale_turn_axis_b_warrants` 의 죽은 `shared` 파라미터와
  호출부 4곳, `automatic_stale_sweep_warrants` 의 `site` 파라미터를 닫힌 분류로 되살려 미매핑
  사이트를 fail-closed 로 거절한다(shipped 두 사이트는 `ClearStaleThreadProof` 로 종전과 동일).
- 이 수리 라운드는 R2a·R2b 의 철거 범위를 넓히지 않는다. 배포 효과와 T5/T6 전체 수용은 별도 게이트다.

---

## 현재 승인·수용 경계 (2026-09-14)

[현재 정본 체크포인트](https://github.com/itismyfield/AgentDesk/issues/5464#issuecomment-5650847622)에
따라 사용자는 배포와 bounded 실검증을 승인했고 권고 **Stage 2: 7일·500턴**을 채택했다.
과거 runbook의 governing stage UNDEFINED/사용자 비준 대기는 이 결정으로 대체됐다.
9월 12일 328턴·7일 측정은 당시 기록으로 유지하며 최신 바이너리 수용 증거로 승격하지 않는다.
양 노드 main `f41b2dc2c9` 배포 후 원래 adk-cdx의 실제 streaming을 native source 본문과
직접 대조해 확인했다. 9월 14일 03:08 KST(9월 13일 18:08 UTC)의 첫 frame 불확실성은
역사적 관측이며 이후 **첫 frame FAIL 해석은 철회**한다.
봇 `<bot-id>`의 메시지 `<message-id>`는
9월 14일 03:23:40.450 KST 생성·03:57:31.116 KST 편집됐고 현재 root commentary와 일치했다.
직전 연속 chunk ID는 `<previous-message-id-1>`·`<previous-message-id-2>`·`<previous-message-id-3>`이다.
watcher의 `tmux_alive_relay_dead`·`last_relay_offset=0` 표시는 이 실제 배달을 반영하지 못했다.
[#5833 교정 증거](https://github.com/itismyfield/AgentDesk/issues/5833#issuecomment-5655132183)를
기준으로 하며 새 production 버그가 확정됐다는 주장은 하지 않는다.

원래 terminal·exact receipt·자연 release·다음 normal input은 **PENDING**이다.
strong capture `67ffac10068e0cf174608c2af644ebce46da91c2` 진단은 9월 14일 03:58:52 KST
source witness·actual UI·Enforce/100 조건에서 **5 PASS·0 ignored**였지만 live cycle 증거가 아니다.
joined preview→terminal 진단 `02c33a9975be7697b2380c03d02e9cc6425479ec`은
9월 14일 04:12:47.683586 KST(9월 13일 19:12:47.683586 UTC)에 bounded 중복을 **재현**했다.
exact sequence·range·generation·anchor receipt 검사는 통과했으나
[T3 이전 native collector tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/streaming_status_tick/native_collector_tests.rs#L430)에서 visible commentary **실제 2회/기대 1회**로 RED였다.
교정된 local joined 진단 `e2c28ca2a7`은 9월 14일 04:32:12 KST(9월 13일 19:32:12 UTC)
visible commentary **1회·exact receipt PASS**였다. `0bc43d008b`의 pending-delete·successor·
uncertainty 최종 8 controls는 실행 중이며 아직 PASS나 배포로 표시하지 않는다.
actorless cleanup debt 접근은 철회했다. 새 store는 없고 cleanup 실패는 preview를 보존하며,
durable retry를 제공한다는 주장도 없다.

배포된 `f41b2dc2c9`의 원래 streaming 확인은 유지한다. 옛 preview anchor에는 durable
ownership 증거가 없어 소급 삭제할 수 없다. 실제 terminal·exact receipt·자연 release·후속
입력은 대기이며 원래 턴의 자연 완료 전 새 배포는 하지 않는다.
9월 14일 04:15:40 KST(9월 13일 19:15:40 UTC) 완료한 Stage 2 관측은 **400턴·9일,
100턴 부족**이다. A2 frontier 표본은 50건(false 3·true 0·unknown 47), unbound 0·unknown이다.
이는 source count 증명이나 현재 바이너리 수용 증거가 아니며 9월 12일 등 앞선 관측은
역사적 snapshot으로 유지한다. Stage 2 승인과 R6·A2·예산 귀속·rollback GO·T6 미완료는 유지한다.
아래 #5917 OPEN·CI 미완료 서술은 해당 소스 대사 당시의 역사적 상태이며,
현재 상태는 이 문단과 정본 체크포인트를 따른다.

이 승인은 R6 서명·rollback 종료·campaign budget 면제·live acceptance PASS가 아니다.
현재 문서 갱신의 T6 삭제는 **0건**이며 예약 절감치는 실제 철거 credit으로 세지 않는다.
원래 source/actor·identity·lease·receipt·ledger 보호와 기존 예산 귀속 미해결 항목은 유지한다.

## §12-2 추가 — #5917 A/C 최종 소스 대응 (2026-09-13, 수용 대기)

이 절은 main `fe5d192ebf729c6f822600cdfdec228ef1b504ea` 대비 통합 소스
`f7df7ef199b1fab084ca1d98f658e76d6ef1f36a`(tree `121fa6538f30892cc00aaa0c93657ad4ce58dbde`)의
직접 호출 경로만 대사한다. 위 미대사 구간을 닫거나 저장소 전수 census를 대신하지 않는다.
#5910/#5911 watcher-local 수리와 #5912/#5913/#5914/#5915/#5916 선행 변경은 main에 착지했다.
**#5917 core는 OPEN·CI 미완료이며 소스 구현/로컬 주입 transport 리뷰·테스트 증거와
배포·live acceptance·signoff는 별개다. 후자 셋은 이 절에서 승인하지 않는다.**
현재 [체크포인트](https://github.com/itismyfield/AgentDesk/issues/5464#issuecomment-5650847622)와
[PR 증거](https://github.com/itismyfield/AgentDesk/pull/5917#issuecomment-5652838307)를 함께 읽는다.

경로는 `src/services/discord/` 기준이며, 각 행의 대체는 해당 분기만 뜻한다.

| 범위·현재 직접 호출 경로 | 대체한 레거시 경로 / 순수 추가 | 영구 보호·T6 처분 |
|---|---|---|
| A 원래 actor: `synthetic_start.rs` → `bridge_handoff::{prepare_admission,record_admitted,refresh_existing}` → `claude_idle_bridge.rs` (removed)의 `capture` → bridge | idle bridge가 별도 actor를 만들거나 현재 mailbox/anchor를 다시 읽어 합성 턴을 구성하던 경로를, admission에서 포착한 `Arc<CancelToken>`·row·session pin 운반으로 대체한다. | `Arc::ptr_eq` 원래 allocation, `InflightEpisodePin`, PG `HookSessionActorPin`, 외부 입력 lease·직렬 guard를 보존한다. 같은 nonce만으로 successor를 원래 actor로 취급하지 않는다. 영구 identity/lease 보호는 철거 대상이 아니다. |
| A source·재개: `bridge_handoff::{preserve_admitted_source,preserve_continuation,resume_unpublished}`; `claude_idle_runtime.rs` → `resume_unpublished`, `recovery_engine/idle_captured_response.rs` → `capture_dormant_partial` | 기존 row refresh의 source 시작점·진행을 다시 구성하던 경로를 원래 boundary와 consumed/delivered 진행 보존으로 대체한다. continuation·미발행 재개 witness 자체는 **대체한 레거시 경로 없음(순수 추가)**. | 원래 actor/source·episode·session pin, rollover frozen anchor 증명, guarded row save와 foreign/successor 거부를 보존한다. 재개 가능성을 T6 삭제 근거로 쓰지 않는다. |
| A empty terminal: `claude_idle_bridge.rs` (removed)의 reader completion/source 증거 → bridge terminal 경로 | chrome-only/빈 결과를 no-card empty 경로에서 별도로 offset commit하고 synthetic finish하던 경로를, terminal admission 후 recovery guidance를 배달하는 경로로 대체한다. | decoded terminal·source file/generation과 배달 성공에 따른 offset commit 경계를 보존한다. 단순 EOF/control frame을 배달 완료로 승격하지 않는다. |
| C receipt: `terminal_outcome_delivery.rs` → `foreign_terminal_handoff::prepare_receipt_disposition` → `rowless_receipt::decision`; `terminal_delivery.rs`의 `BridgeDeliveryLease::pin_exact_source` → `PinnedBridgeDeliveryLease::commit_after_send` | row 존재/소실·frontier만으로 terminal 배달을 추정하던 해당 분기를 exact source/anchor receipt 판정으로 대체한다. source 교체 뒤 confirmed transport receipt를 다시 미배달로 해석하지 않는다. | provider·source file/generation·nonce·range·owner/delivery channel과 real message receipt, shared delivery lease, reset incarnation을 보존한다. foreign anchor edit 금지와 current/historical receipt 구분은 영구 보호다. |
| C custody·retry: `foreign_terminal_handoff::preserve_or_publish` → `terminal_delivery_custody::persist`; `terminal_delivery_custody::drain` → `turn_bridge::resume_foreign_terminal_custody` → `foreign_terminal_handoff::resume` | **대체한 레거시 경로 없음(순수 추가):** detached terminal payload의 별도 durable custody·재시도 checkpoint를 추가한다. 이것을 기존 row/receipt store 철거 실적으로 세지 않는다. | fsync된 payload·digest·episode identity, custody file lock과 동일 source lease를 유지한 chunk별 real POST receipt 저장, acknowledged prefix부터 재개, 완료 전 custody 유지가 영구 보호다. foreign row clear·cursor advance·anchor adoption 권한은 부여하지 않는다. |
| C completion: `completion_postlude.rs` → `ChannelEpisodeProbe::requiring_captured_actor(is_external_input_tui_direct)` → channel effect 판정 | external-input TUI-direct 완료를 원래 actor 증명 없이 현재 채널 상태만으로 허용하던 분기를 captured actor 필수 판정으로 좁힌다. | 원래 actor/episode·PG session pin, completion ledger·task settlement와 successor 채널 효과 차단을 보존한다. delivery custody 인계는 채널 완료 권한이나 latest-binary 수용 증거가 아니다. |

**철거·예산 경계:** 이 갱신의 실제 T6 삭제는 0건이며 production 변경도 0줄이다.
[승인 #5464](https://github.com/itismyfield/AgentDesk/issues/5464#issuecomment-5351858098)의
구조 신호는 ledger/lease veto를 받는 후보 지목자로 존치한다. 원문 literal “destroy all signals”는
현 승인 해석이 아니다. [resync](https://github.com/itismyfield/AgentDesk/issues/5464#issuecomment-5649045672)의
최신 cycle 요구를 유지한다. 기존 Enforce/100 관측은 최신 바이너리 배달 증명이 아니며,
새 dwell을 요구하지도 않는다. 필요한 rollback·identity·lease·receipt·ledger 보호는 계속 보존한다.
승인 band는 S9 전 prod net **+1.0k..+2.1k**, S9 후 **+0.4k..+1.7k**다.
위 exact core 범위 실측은 raw **107파일 +11,348/−1,253**, prod **+5,017/−1,093 = +3,924**,
tests net **+5,828**, generated net **+337**, tooling net **+6**이다.
기존 landed **+2,830**/projection **+3,200**에 이 delta를 흡수하려면 귀속 근거가 필요하며,
현재 attribution/final budget은 미해결이다. raw PR 예외는 campaign budget 면제가 아니다.
§S1의 예약 **−1,148/−1,357**은 old base `26687f6264` 값이고 현재 절감 credit이 아니다.
이 절은 pending-source 인벤토리이며 T5 완료·T6 무조건 삭제·rollback 종료 선언이 아니다.

---

## §12-2 추가 — T6 D1 스트림 루프 구 판정·이중 경로 배선 철거 (2026-09-17, 착지)

이 절은 base `origin/main d72504ca89` 위의 T6 슬라이스 **D1** 만 대사한다. 사용자가 S4 산문이
요구한 선행조건 3개(100% 집행 / live acceptance / rollback 종료)를 승인했고, 다이얼이
`relay_authority_mode: enforce` / `relay_authority_cohort_percent: 100` 이라는 사실은 커밋
`730ccd418a` 본문에 기록돼 있다. **D1 은 S4 산문의 배선 절반만 집행한다 — 술어 본체·공용
다이얼·cohort·관측 계약은 손대지 않는다.**

**철거 후 의미:** `GuardedSaveOutcome::Missing` 이 코호트와 무관하게 항상
`VisibleMutationAuthority::Suppressed` 로 매핑된다. `IdentityMismatch`(exact-episode veto)와
`IoError`(retryable)는 움직이지 않는다. 100% enforce 다이얼 아래에서 이미 실행되던 경로이므로
집행 의미 변화는 없고, 코호트가 `false` 로 되돌아갈 채널이 구조적으로 사라진다.

경로는 `src/services/discord/` 기준이다.

| 범위·현재 직접 호출 경로 | 철거한 레거시 경로 | 영구 보호·후속 처분 |
|---|---|---|
| S4 판정: `turn_bridge/stream_tick/guarded_persist.rs` 의 `visible_mutation_authority_after_guarded_save` | `cohort_admits: bool` 파라미터, `GuardedSaveOutcome::Missing if cohort_admits => Suppressed` 의 guard, 그리고 `Missing` 이 `AuthorityLost` 로 떨어지던 fall-through arm 을 철거했다. 이제 `Missing => Suppressed` 가 무조건이다. | `IdentityMismatch => AuthorityLost`(exact-episode veto)와 `IoError => Retry`(일시 저장 실패)는 그대로다. S2 관측점 `record_stream_loop_gate` 호출도 그대로다. |
| S4 배선(tick): `turn_bridge/stream_tick.rs` | tick 진입 1회 코호트 읽기(`let cohort_admits = stream_loop_suppression_cohort_admits(channel_id.get())`)와 게이트 호출부 2곳의 인자, 그리고 import 이름을 철거했다. | 16개 `authorize_visible_mutation!` 사이트와 dirty flush 의 판정 경로 자체는 불변이다. |
| S4 배선(tool-arm): `turn_bridge/stream_loop/tool_arms/authority.rs` | restart fence 와 terminal tool-result fence 의 코호트 문의 2곳(`let cohort_admits = …`)과 게이트 인자 2곳, use 블록의 술어 import 를 철거했다. | `stream_tool_outcome_after_restart_authority` 와 `terminal_tool_result_transition_permission` 의 매핑은 불변이다. `Missing` 이 `Suppressed` 가 되면서 restart arm 은 `AuthorityLost` 대신 `Continue` 로 귀결된다. |
| **D1 범위 밖, T6-1 에서 철거** — 술어 본체 `guarded_persist.rs` 의 `stream_loop_suppression_cohort_admits` | D1 시점에는 S7a 진입 게이트(`bridge_entry_rowless_cohort_admits`)가 위임 호출해 남겼다. | T6-1 이 진입 게이트와 함께 본체와 전용 테스트 `the_shipped_dial_admits_no_channel_to_the_stream_loop_enforcement_cohort` 를 철거했다(§12-2 추가 참조). |
| **D1 범위 밖** — 공용 rollout 다이얼 `relay_authority_mode`/`relay_authority_cohort_percent`, `relay_recovery/cohort.rs`, `relay_recovery/authority_observation.rs`, `relay_recovery/authority_retention.rs` | 없음. | 전부 S9 회수 경계다. 관측 두 모듈은 T6-2 가 철거했고(§12-3 추가), 다이얼과 `cohort.rs` 는 T6-3 가 철거했다(§12-4 추가). |
| **철거하지 않음** — `WatcherStateSnapshot.reachability_observation`, `axis_b_exact_episode_required` 등 `skipped_reason` 문자열 | 없음. | 이름이 observation/axis_b 라 관측처럼 보이나 전자는 `relay_recovery/destructive_warrant.rs` 가 소비하는 **증거 입력**이고 후자는 **집행 거부 사유**다. 둘 다 영구 보존이다. |

**테스트 처분:** `guarded_persist_tests.rs` 의 어휘 pin
`the_tick_reads_the_enforcement_cohort_once_and_both_gate_sites_use_that_read` 는 고정 대상
소스가 사라져 전삭했다. 두 테스트는 의미가 반전돼 개명했다 —
`recorded_stream_gate_old_mirrors_the_shipped_authority_mapping` →
`recorded_stream_gate_new_mirrors_the_shipped_authority_mapping`(production 이 이제
`stream_gate_new` 하나와만 거울이고, `stream_gate_old` 는 단조성 바닥으로만 남는다),
`a_vanished_row_suppresses_inside_the_cohort_and_still_ends_lifecycle_outside_it` →
`a_vanished_row_suppresses_without_ending_stream_lifecycle`. 뒤쪽은 CI 명명 계약 레인
`t5-s4-missing-row-cohort-lifecycle` 의 선택자이므로 `scripts/relay_authority_contract_targets.json`·
`scripts/check-ci-runner-hardening.sh`(job_sha256 재핀)·`.github/workflows/ci-pr.yml`·
`tests/test_fast_check_ci_wiring.py` 를 같은 커밋에서 함께 갱신했다. 레인 `minimum` 은 1 그대로이며
어떤 캡·베이스라인도 올리지 않았다. tool-arm 쪽
`the_restart_fence_asks_the_cohort_and_a_vanished_row_still_ends_the_arm` 은
`a_vanished_row_suppresses_the_restart_fence_without_ending_the_arm` 로 개명했다(레지스트리 밖, 이후 #8463에서 삭제).

**슬라이스 독립성:** D1-P 와 D1-T 는 분리 불가다. 게이트 인자를 지우는 순간 그 인자를 넘기는
테스트 호출지점이 컴파일되지 않으므로 한 커밋으로 착지해야 하고 되돌릴 때도 한 덩어리다.
D1 은 다른 슬라이스를 선행으로 요구하지 않는다.

**부수 효과 1건(중립):** 롤백 런북 `relay-authority-acceptance-rollback.md`(T6-4 에서 삭제) 가
기록한 "다이얼이 무음으로 `Legacy/0` 으로 복귀해 `AuthorityLost` 가 부활한다"는 위험은 D1 이후
**스트림 게이트에 한해** 구조적으로 소멸한다(무조건 `Suppressed`). 진입 게이트(S7a) 쪽 같은
위험은 그대로 남는다.

**철거·예산 경계:** 이 갱신의 실제 T6 삭제는 `git diff --numstat origin/main -- src/` 기준
**+59/−181 = 순증 −122줄**(production −24 / 테스트 −98)이다. census 예측은 −130(production −23 /
테스트 −107)이었고 차이 −8 은 전부 census 가 `추정` 으로 표시한 테스트 재작성 두 건에서 나온다 —
`recorded_stream_gate_*_mirrors_the_shipped_authority_mapping` 과 vanished-row 테스트를 예측보다
덜 공격적으로 줄여 16셀 전수 커버리지와 unmoved 셀 단언을 그대로 남겼기 때문이다. 문서 갱신을
포함한 리포 전체 순증은 **+183/−206 = −23줄**이다. 캡·베이스라인·레지스트리 숫자는 하나도 올리지
않았다(CI 명명 레인 `minimum` 은 1 그대로, `#5321` 게이트 핀과 `job_sha256` 은 내용 변경에 따른
재핀이며 완화가 아니다).

## §12-2 추가 — T6-1 집행 게이트 무조건화 (S7a 진입·D2·C1·cancel handoff) (2026-09-24)

base `origin/main c55d93e350`. 사용자가 2026-09-24 #5071 live acceptance 를 수용하고 rollback 을
종료했으며, 두 노드 모두 `relay_authority_mode: enforce` / `relay_authority_cohort_percent: 100`
(fingerprint `d1d48477e7e326bd`)이다. 아래 네 게이트는 그 다이얼에서 이미 실행되던 `Enforce` 경로를
무조건으로 굳힌다. **cohort 모듈의 `admits`/fingerprint/rollout report, config 다이얼,
`authority_observation`, Python 리포트는 손대지 않는다(T6-2~T6-4).**

| 범위 | 철거한 레거시 경로 | 영구 보호·후속 처분 |
|---|---|---|
| A1 S7a 진입: `turn_bridge/bridge_entry_persist.rs` | `bridge_entry_lifecycle_can_continue`(Saved 만 계속), `bridge_entry_rowless_cohort_admits`(다이얼 읽기), `bridge_entry_disposition_continues` 의 `cohort_admits` 인자와 코호트 밖 분기. | `entry_gate_new` 매핑과 "`ContinueRowless` 는 이미 있는 anchor 위에서만" 전제는 그대로다. 식별 불일치·`IoError` 는 계속 턴을 끝낸다. |
| A2 D2: `turn_bridge/stream_tick/guarded_persist.rs` | 술어 본체 `stream_loop_suppression_cohort_admits`(A1 이 마지막 호출자였다). | — |
| A3 C1: [T3 이전 rowless delivery authority](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/rowless_delivery_authority.rs) | `RowlessDeliveryAuthority.cohort_admits` 피연산자. 후보 유지는 `ledger_obligation_open \|\| delivery_lease_present`. | ledger·lease 두 피연산자와 다섯 exact-episode veto 는 그대로다. |
| A4 cancel handoff: [T3 이전 cancel handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/cancel_handoff.rs)(2곳)·[T3 이전 completion](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/cancel_handoff/completion.rs)(1곳) | `enforcement_admits(channel)` 조건 3곳. | 행 부재(`Ok(None)`) 확인, 원래 턴 스냅샷의 identity·nonce·provider·channel 결합, generation·source identity·reset incarnation·receipt 검사는 그대로다. |
| dead code 최소 처리: `relay_recovery/cohort.rs` | A3·A4 이후 호출자가 없어진 `enforcement_admits` 와 전용 테스트 `shipped_defaults_admit_no_channel_to_the_enforcement_cohort`. | `admits`·`cohort_fingerprint`·`rollout_report` 는 관측·health 가 계속 소비하므로 T6-2 이후 회수 경계다. |

**테스트 처분:** 코호트 전제 테스트 `an_uninstalled_live_config_leaves_the_entry_rowless_cohort_empty`,
`the_deployed_enforce_dial_governs_every_channel_and_observe_governs_none`(+ `run_dial_child`),
`the_shipped_dial_admits_no_channel_to_the_stream_loop_enforcement_cohort`,
`rowless_evidence_is_inert_outside_the_enforcement_cohort_5464_c1` 은 전삭했다.
`recorded_entry_gate_old_mirrors_the_shipped_lifecycle_gate` 는 코호트 안 행 단언을 그대로 옮긴
단일 outcome×anchor 행렬 `entry_gate_matrix_over_outcome_and_anchor` 로,
`rowless_candidacy_requires_the_cohort_and_one_positive_operand_5464_c1` 은 2×2 진리표
`rowless_candidacy_requires_one_positive_operand_5464_c1` 로 바꿨다. 명명 레인
`t5-s7a-entry-outcome-matrix` 선택자를 갱신하고 `t5-s7a-live-dial-isolation` 레인은 삭제했다.

**롤백 수단 변화:** 다이얼을 `observe`/`legacy`/좁은 cohort 로 옮겨도 이 네 게이트는 되돌아가지
않는다(런북 Rollback 절에 "dial-reclaim 대상 아님" 명시). 되돌리는 수단은 코드 revert 뿐이다.

**철거·예산 경계:** `git diff --numstat origin/main -- src/` 기준 **+96/−369 = 순증 −273줄**이다.

### §12-2 마킹 계약 — 형식이 갈려 있어 마킹 grep 으로 census 를 못 한다

§12-2 는 "대체한 레거시 경로에 deprecated 마킹을 남겨 철거를 마킹 grep 의 기계적 작업으로
만든다"를 계약으로 둔다. 2026-09-17 base `d72504ca89` 실측 상태:

- §12-2 가 지정한 `#[deprecated]` 형식은 `src/` 전체에 **0건**이다. `src/services/` 에서
  `deprecated` 문자열을 포함한 파일은 `session_forwarding/trusted_target.rs` 와 `claude.rs`
  **2개뿐**이고 **둘 다 릴레이 밖**이다.
  재현: `rg -c '#\[deprecated' src/` · `rg -l -i 'deprecated' src/services/`.
- 이 리포에서 실제 통용되는 철거 마킹은 `#[allow(dead_code)] // #NNNN: <사유>` 다.
  `src/services/discord/` 에 **190건**(`cfg_attr` 형 포함), 그중 **79건**이 같은 줄에 `#NNNN`
  이슈 참조를 단다.
  재현: `rg -n 'allow\([^)]*\bdead_code\b' src/services/discord/ | wc -l`.
- 별도 census 레인 실측: 호출자 0 후보 **40건 중 26건**이 이 주석을 달고 있다.

**두 형식이 갈려 있어 §12-2 가 의도한 기계적 census 가 성립하지 않는다.** `#[deprecated]` 로
grep 하면 0건이 나오지만 그 0건은 "철거할 것이 없다"는 뜻이 아니다. 죽었다는 사실은
`#[allow(dead_code)] // #NNNN` 형태로 코드에 적혀 있고, 그 190건은 인벤토리로 승격돼 있지 않다.

따라서 이 슬라이스의 좌표는 마킹 grep 이 아니라 **landed commit 역추적 + 심볼 전수 검색**으로
얻었다 — 인벤토리가 지목한 landed commit(S4 `a5e8c64d65`/PR #5489, S5 `626d1b899e`/PR #5493,
S6a `7d97f385ad`·`a9407c0ba4`·`f219523758`/PR #5495·#5496·#5497)을 직접 읽고 각 커밋이 추가한
심볼을 현재 트리에서 `rg` 로 재확인해 생존/부재를 판정했다. 다음 철거 슬라이스도 같은 방법을
쓰고, `#[allow(dead_code)] // #NNNN` 190건을 별도의 인벤토리 후보 풀로 읽어야 한다.

---

## §12-3 추가 — T6-2 S9 관측 기록 철거 (2026-09-25)

base `origin/main ed53d261a7`. 관측 기록은 판정 값에 관여하지 않았으므로(모든 기록 함수가 `()` 반환)
배달·게이트 동작 변화는 없다. 경로는 `src/services/discord/` 기준이다.

| 범위 | 철거한 것 | 남긴 것·후속 |
|---|---|---|
| 관측 모듈 | `relay_recovery/authority_observation.rs`, `authority_observation/delivery_boundary.rs`, `relay_recovery/authority_retention.rs` 전량과 `relay_recovery.rs` 의 mod 선언 | 디스크의 `relay_authority/*.jsonl` 은 코드 밖이라 그대로 둔다. retention pruner 가 사라져 새 파일은 더 생기지 않고 기존 파일도 지우지 않는다. |
| 기록 호출 | `bridge_entry_persist.rs`(진입), `stream_tick/guarded_persist.rs`(tick), `post_loop_finalize.rs`(loop exit), `completion_postlude/channel_episode_scope.rs`(scope 기록·`completion_suppressions` 카운터), `terminal_outcome_delivery/rowless_receipt.rs`(receipt 결정), `current_message_anchor.rs`(unbound anchor 정리) | `channel_episode_scope` 의 `relay_authority_completion_suppressed` warn 로그는 남는다. `rowless_receipt::decision` 은 disposition 만 계산한다(증거 튜플 제거). |
| 진입 게이트 | `entry_gate_new`/`LifecycleVerdict` 위임 | `bridge_entry_disposition_continues` 가 같은 매핑을 직접 match 한다(`Saved` 계속, `RowAbsent` 는 기존 anchor 위에서만, 나머지 종료). |
| health | `/api/health/detail` 의 `relay_authority_observation` 블록(registry·standalone 두 조립점) | `relay_authority_rollout` 블록은 T6-3 몫이다. |

**테스트 처분:** 두 관측 모듈 테스트 22개, health 형태 pin 2개, 관측 기록을 읽던
`recorded_stream_gate_new_mirrors_the_shipped_authority_mapping`,
`exact_receipt_terminal_decision_records_only_evaluated_frontier_5521`,
`cleanup_gateway_outcomes_reach_operation_observations` 를 삭제했다. 대신
`entry_gate_matrix_over_outcome_and_anchor` 는 명시 기대표로, health 쪽은 registry 스냅샷 계층의
`retired_observation_blocks_are_absent_from_registry_health_snapshots` 와 `/api/health/detail` 의
registry·standalone 두 조립점을 함께 고정하는
`retired_observation_blocks_are_absent_from_both_health_response_arms` 로, anchor 정리는
`cleanup_deletes_the_candidate_and_queues_it_only_when_delete_fails` 로 바꿨다. 스트림 게이트의
(bridge 의도·행은 위임) 칸은 `visible_authority_distinguishes_bridge_self_delegation_and_foreign_projection`
에 단언 1개로 남겼다(이후 #8463에서 해당 시험 삭제).

**남은 참조(후속 슬라이스 몫):** `config.rs` 의 `records_authority_observations`/`consults_cohort` 와
`cohort::admits` 는 소비자가 0 이 되어 T6-3 에서 다이얼과 함께 회수한다(그때까지 rustc dead_code
경고 3건 — `config.rs` mode predicates(`records_authority_observations`/`governs_destructive_authority`/
`consults_cohort`), `relay_recovery/cohort.rs` 의 `cohort_bucket`·`admits`). Python 리포트·그 테스트·
롤백 런북의 `authority_observation`/`authority_retention` 언급은 T6-4 가 파일째 정리한다.
`ARCHITECTURE.md` 트리는 `regen-docs.yml` 이 main 에서 재생성한다.

## §12-4 추가 — T6-3 공용 rollout 다이얼·cohort 철거 (2026-09-25)

base `origin/main cfeff89307`. T6-1 이 네 게이트를 무조건화하고 T6-2 가 관측 기록을 철거한 뒤
다이얼을 읽는 곳은 `/api/health/detail` 의 보고 블록뿐이었다. 판정에 쓰이는 소비자가 없었으므로
배달·게이트 동작 변화는 없다. 경로는 `src/` 기준이다.

| 범위 | 철거한 것 | 남긴 것·후속 |
|---|---|---|
| config 다이얼 | `config.rs` 의 `RelayAuthorityMode` enum·3술어(`records_authority_observations`/`governs_destructive_authority`/`consults_cohort`)·`is_legacy_relay_authority_mode`, `config/runtime_settings.rs` 의 `relay_authority_mode`/`relay_authority_cohort_percent` 필드와 `is_empty` 두 항 | `RuntimeSettingsConfig` 는 `deny_unknown_fields` 가 없어 배포 yaml 에 남은 두 키는 무시된다. `retired_relay_authority_dial_keys_are_ignored_on_parse` 가 `load_from_path` 로 고정한다. |
| cohort | `services/discord/relay_recovery/cohort.rs` 전량(`cohort_bucket`·`admits`·`cohort_fingerprint`·`rollout_report`)과 mod 선언 | `session_relay_sink/journal.rs` 의 `cohort_bucket` 은 delivery journal 전용 별개 함수라 그대로다. |
| health | `/api/health/detail` 의 `relay_authority_rollout` 블록(registry 스냅샷 필드·standalone 조립점) | 부재는 기존 두 retired-block 테스트의 키 목록에 추가해 고정한다. |

**호출 그래프 증명:** base 에서 `cargo build --lib` 의 rustc dead_code 경고가 이 표면에 3건
(`config.rs` 3술어, `cohort.rs` 의 `cohort_bucket`·`admits`)이었다. 나머지 공개 심볼
(`cohort_fingerprint`·`rollout_report`)과 두 필드의 비테스트 소비자는 `rg` 기준
`health/snapshot.rs`·`routes/health_api.rs` 의 보고 블록과 `runtime_settings.rs::is_empty` 뿐이었다.
철거 후 전체 경고는 343 → 340, never-used 계열은 226 → 223 이고 새 경고는 없다.

**테스트 처분:** `cohort.rs` 테스트 12개, `relay_authority_dial_defaults_dormant_and_round_trips_each_knob_alone`,
`relay_authority_rollout_is_published_on_the_detail_build_only`,
`standalone_relay_authority_rollout_publishes_the_whole_dormant_block` 를 삭제했다.
`bot_settings_write_back_preserves_unknown_keys_inside_modelled_sections` 의 modelled 키는
`delivery_journal_cohort_percent` 로, native collector 테스트의 설치 config 는 기본값으로 바꿨다.

**운영 config:** `~/.adk/release/config/agentdesk.yaml` 의 `runtime:` 에
`relay_authority_mode: enforce` / `relay_authority_cohort_percent: 100` 이 남아 있다. 새 바이너리는
두 키를 무시하므로 수정하지 않았다. bot-settings 의 `serde_yaml::Value` patch writer 는 두 키를
보존하지만, whole-`Config` `save_to_path` writer 8곳("두 항목의 A6 판정" 절에 기록)을 한 번 거치면 두 키는
사라진다. 두 키는 더 이상 어떤 판정에도 쓰이지 않으므로 사라져도 무해하다.

**남은 참조(T6-4 에서 삭제):** 롤백 런북, `scripts/relay_authority_rollout_report.py` 와 그 테스트,
`relay-report-evidence.yml` 워크플로. CI 레인 이름
`t5-s4-missing-row-cohort-lifecycle` 은 선택자 계약이라 이름만 남는다.

**철거·예산 경계:** `git diff --numstat origin/main -- src/` 기준 **+34/−806 = 순증 −772줄**이다.

## §12-2 추가 — T6 도달 불가 분기(슬라이스 3) **철거 보류(HOLD)** (2026-09-17)

base `origin/main d72504ca89`. census `CENSUS-UNRECORDED-2026-09-17.md` 의 `## 도달 불가 분기`
절은 단일 원인 `queue_status_card_enabled()`(`queue_reactions/queue_status_presentation.rs:4-6`, 인자 없는
`const fn` 이 `false` 를 반환) 아래 **756줄**을 "컴파일은 되지만 런타임에 도달 불가" 로 올렸다.
**이 슬라이스는 그 756줄을 한 줄도 철거하지 않는다** — `git diff --numstat origin/main -- src/`
기준 삭제 0줄이다.

**판정: 영구 폐기가 아니라 꺼둔 피처 플래그다.** 상수가 `false` 라는 사실은 도달 불가성의
증거이지 폐기의 증거가 아니다. 이 구별이 이 슬라이스의 전부다 — 지우는 순간 되켤 방법이 사라진다.

### 판정 근거 (전부 실측)

| 확인 항목 | 실측 결과 | 가리키는 방향 |
|---|---|---|
| 플래그 도입 커밋·이슈 | `5976708d40`(2026-07-17, PR #4597, 이슈 #4248·#4329). 파일은 이 커밋에서 신설됐고 상수는 **처음부터 `false`** 다 — `true` 였다가 뒤집힌 적이 없다 | 중립 |
| 그 이슈들의 종결 사유 | #4248·#4329 둘 다 `CLOSED/COMPLETED`(2026-07-16). 다만 둘의 스코프는 "리액션 UX 를 넣는다" 이고 **카드 경로의 폐기를 선언하지 않는다** | 중립 |
| 카드 경로를 소유한 이슈 | **#4754 `OPEN`**, `priority:P1`, `status:landed-partial`, 최종 갱신 2026-09-06. 제목이 "button-driven manual steering + **per-message busy-queue placeholders**" 다 | **되켤 수 있다** |
| #4754 가 이 코드를 어떻게 다루는가 | 이슈 본문 Feasibility 절이 [표시 정책](https://github.com/itismyfield/AgentDesk/blob/d19536f7744dfa7363342a5eef9e0a8756e880fe/src/services/discord/router/queue_status_presentation.rs#L1-L6)과 [채널별 placeholder 선택·재사용](https://github.com/itismyfield/AgentDesk/blob/d19536f7744dfa7363342a5eef9e0a8756e880fe/src/services/discord/router/intake_gate/queue_effects.rs#L789-L930)을 지목하며 "'One placeholder per input' requires **INVERTING this coalescing policy** — the biggest lift" 라고 적는다. 철거 대상이 아니라 **반전 대상**으로 기재돼 있다 | **되켤 수 있다** |
| 되켜는 구현의 실재 | 브랜치 `feat/4754-manual-steer-button-v2` 의 `f680658189`(2026-08-02, PR #5107, slice B)가 이 상수를 **`false` → `true`** 로 뒤집고, doc 를 "Queue acceptance has one channel-scoped card. The card exposes the explicit manual-steer control" 로 바꾸고, 테스트를 `queued_user_messages_render_one_manual_steer_card` 로 개명하며, `queue_effects.rs` +47 · `intake_gate.rs` +8 을 **이 카드 경로 위에** 얹는다 | **되켤 수 있다** |
| 되켜는 작업의 현재 상태 | PR #5107 은 `CLOSED`(미머지, 2026-08-02), 브랜치는 origin/main 에 694 커밋 뒤처져 있다. 그러나 #4754 의 최신 판정 코멘트는 "**설계 GO 는 유지하고 순서만 뒤로 둔다**" 이며 T5 와의 파일 충돌을 연기 사유로 명시한다 — 취소가 아니라 **연기** | **되켤 수 있다** |
| 코드의 `#[allow(dead_code)] // #NNNN` 마킹 | 이 가족 어디에도 **없다**. `render_visible_queued_ack` 가 `debug_assert!(queue_status_card_enabled())` 로 시작하지만, 이는 "죽었다" 가 아니라 "이 경로는 플래그가 켜져야만 들어온다" 는 **전제 선언**이다 | 폐기 근거 부재 |
| 문서의 되켤 계획 | #4754 코멘트가 다섯 계약(live identity / 복원 안전성 / replay 멱등 / capacity / stale click)과 **계약 6(주입 비인터럽트성)** 을 재개 시 선행 확인 항목으로 박제해 두었다. 설계 전문 `scratchpad/design-4754-authority-r3.md` 는 유실됐고 그 코멘트의 계약표가 정본이다 | **되켤 수 있다** |

### 철거 대상이 **다른 살아 있는 계약의 입력**이기도 하다

[`reuse_any_queued_placeholder_for_channel`](https://github.com/itismyfield/AgentDesk/blob/d19536f7744dfa7363342a5eef9e0a8756e880fe/src/services/discord/router/intake_gate/queue_effects.rs#L868-L950)은 census 가 "도달 불가
함수에서만 호출됨" 으로 분류한 102줄이지만, **#5035 Contract G 의 모듈 문서가 이 함수를 기전으로
삼아 서술돼 있다** — `placeholder_controller/queued_card_gate.rs:4-6`·`:37` 이 "하나의 카드가 여러
큐 항목을 대표한다(이 함수가 소유권을 최신 도착으로 옮기므로)" 와 "re-key 된 고아 매핑을 이
함수가 여전히 주워 갈 수 있다" 를 Contract G 의 오차 방향 논증에 쓴다. 그 파일은 **다른 레인
소유(이 슬라이스의 금지 파일)** 다. 함수만 지우면 손댈 수 없는 파일의 계약 서술이 근거를 잃는다.

또한 #4754 의 마지막 코멘트는 `reuse_any_queued_placeholder_for_channel` 과 channel-scope re-key
의 production 제거 여부를 **#5141 item 1 흡수의 수용 기준(census 항목)** 으로 걸어 두었다. 지금
데드코드 명목으로 먼저 지우면 그 수용 기준은 측정 불가가 된다 — "per-entry 전환의 결과로
사라졌는가" 를 물을 수 있어야 하는데, 무관한 사유로 이미 사라져 있게 된다.

### CI 배선 결합

`queue_status_presentation::tests` 는 fast-check 레인의 고정 선택자다 — `justfile:123` 과
`tests/test_fast_check_ci_wiring.py:137` 이 같은 명령 문자열을 핀으로 들고 있다. 모듈을 지우면 이
두 파일을 함께 고쳐야 하고, 그것은 "도달 불가 분기 정리" 가 아니라 CI 레인 축소다.

### 이 슬라이스가 실제로 한 것

코드 삭제 없음. 대신 재발 방지 기록 2건:

1. `queue_reactions/queue_status_presentation.rs` 의 상수에 **"parked, not retired"** doc 를 붙여
   #4754·`f680658189`·PR #5107 을 코드 자리에서 가리키게 했다. 다음 census 가 `false` 한 줄만
   읽고 같은 오판을 반복하지 않도록 하는 것이 목적이다. 동작 변경 없음.
2. 이 절. **이 가족은 인벤토리상 "철거 후보" 가 아니라 "보류(HOLD)" 다.**

### 철거를 다시 제안하기 전에 참이어야 할 것

아래 중 **하나라도** 성립하지 않으면 재제안은 기각이다.

- #4754 가 `CLOSED` 이고 종결 사유가 "카드 UX 폐기" 로 명시돼 있다 (현재: `OPEN`/P1).
- 또는 #4754 가 카드 없는 설계로 재작성돼, per-message placeholder 요구가 스펙에서 빠졌다.
- `feat/4754-manual-steer-button-v2` 가 삭제·폐기됐고 되살릴 계획이 없다.
- #5141 item 1 의 수용 기준에서 `reuse_any_queued_placeholder_for_channel` 항목이 해소됐다.
- `queued_card_gate.rs` 의 Contract G 서술이 이 함수를 더 이상 기전으로 쓰지 않는다.

---

## S1 — cohort infra (배포 no-op) · 브랜치 `feat/5464-t5-s1-cohort`

**S1: 대체한 레거시 경로 없음(순수 추가).**

- 철거 대상 **0건**. deprecated 마킹 **0건**.
- 근거 (열거, 이 슬라이스 diff 전량):

  | 추가물 | 성격 | 대체한 것 |
  |---|---|---|
  | `config::RelayAuthorityMode` + 3술어 | 신규 enum. 기존 enum의 variant를 흡수하거나 대체하지 않는다 | 없음 |
  | `runtime.relay_authority_mode` / `runtime.relay_authority_cohort_percent` | 신규 YAML 키 2개. 기존 키의 rename·alias·deprecation이 아니다 | 없음 |
  | `relay_recovery::cohort`(신규 파일) | 신규 모듈. `session_relay_sink::journal::cohort_bucket`(Uuid 키, delivery-journal 전용)와 **키·소비처가 모두 다르므로 대체가 아니다** — 그 함수는 obligation UUID를 받고 이 함수는 채널 id를 받는다. 두 롤아웃은 독립이고 journal 쪽은 존치 | 없음 |
  | `relay_recovery.rs`의 `#[path]` `mod cohort` (+2줄) | 신규 선언 | 없음 |
  | `DiscordHealthSnapshot.relay_authority_rollout` (detail 전용) | 신규 필드. 기존 필드를 대체·이름변경하지 않는다 | 없음 |
  | `health_api::relay_authority_rollout_health_json` (standalone 분기) | 신규 함수 | 없음 |

- **프로덕션 소비처 — S1 시점 2곳, 둘 다 읽기 전용이고 detail 게이트 뒤에 있다:**
  1. `health::snapshot`의 registry 분기 — `DiscordHealthSnapshot.relay_authority_rollout` 을
     `include_mailbox_details` 로 게이트해 `cohort::rollout_report` 로 채운다.
  2. `server::routes::health_api::relay_authority_rollout_health_json` — standalone 분기,
     `health_response` 의 `if detailed` 블록 안.

  `cohort::admits` 와 S1이 추가한 술어(`records_authority_observations` /
  `governs_destructive_authority` / `consults_cohort`)의 프로덕션 호출자는 **0**이다
  (`admits` 는 그래서 `#[allow(dead_code)]`). 즉 S1은 어떤 판정 경로도 갈아끼우지 않았고,
  따라서 강등되어 "권위로 오인될 수 있는" 구 경로가 생기지 않았다.

  *r1 초안 정정:* 초안은 이 소비처를 "health 발행 경로 1개"로 적었다. 같은 문서의 추가물 표와
  `impl-t5-s1.log` 는 두 지점을 모두 열거하고 있었으므로 문서 내부 불일치였다. 이 수치는 T6 grep
  작업의 출발점이므로 2로 정정한다 — 판정(읽기 전용 / detail 게이트 / 대체 0)은 바뀌지 않는다.
- **AC2-R 위반 7부류(§3.4 + ERRATUM R3-E3)의 구조 판정기는 T6 대상이 아니다** (§12-3):
  후보-지목자 코드는 T5 최종 아키텍처의 영구 구성품이다. S1이 그 어느 것도 만지지 않았다는 사실은
  이 판정과 일관된다.

### S1이 T6에 남기는 유일한 항목 (철거가 아니라 **회수**)

§6.1 **S9(핀 회수, 선택)** 행이 이 슬라이스의 산출물 일부를 회수 후보로 이미 예약하고 있다
(그 행이 적어둔 **−230 prod 는 S1 시점 수치이며 현재 실측치가 아니다** — 아래 정정 절 참조).
S1 지분은 다음과 같고, **T6 철거 대상이 아니라 S9 회수 대상**이므로 deprecated 마킹을 하지 않는다
(마킹은 "지금 강등됐다"는 뜻이고, 이들은 롤아웃이 끝날 때까지 유효한 권위다):

- `RelayAuthorityMode` enum + 3술어, `runtime` 2필드
- `relay_recovery/cohort.rs` 전량
- health detail `relay_authority_rollout` 발행 스캐폴딩 2곳

회수 진입 조건은 S9의 것과 동일하다 — enforce 100% 집행이 확정되고 롤백 계획이 닫힌 뒤.
enforce 100% 집행은 2026-09-06 enforce/100 전환으로 확정됐고, **롤백 계획 종료는 아직
선언되지 않았다.** 두 조건 중 하나만 충족됐으므로 회수는 열리지 않았다.

#### S9 예약 절감치 정정 — −230 은 S1 시점 수치다 (2026-09-12 재측정, base `26687f6264`)

−230 은 S1(#5470) 착지분만 반영한 값이다. 단 그 PR 자기보고 **+238** 은 착지 커밋에서 재현되지
않는다 — 같은 정의로 재측정하면 스쿼시 머지 `af89885c8b` 가 **+261**, 스쿼시 전 브랜치 커밋
`667dec6a3` 이 **+238** 이고 차이 23줄은 전량 `cohort.rs`(124 → 147, 스쿼시 직전 리뷰 수리분)다.
이 리포의 기준 SHA 는 착지(트렁크 first-parent) 커밋이고 `667dec6a3` 은 트렁크에 없으므로, S1
기준값은 `af89885c8b` 의 **+261** 이며 +238 은 브랜치 시점 값으로만 인용한다(`change-surfaces.md`
의 former `src/config.rs` 항목에 있던 "the landed commit `667dec6a3`" 오기는 같이 정정했다). −230 은 +238 과 8줄, +261 과 31줄
차이라 "일치"가 아니라 같은 자릿수의 근사다.
이후 §S2 가 같은 행에 `authority_observation.rs`(prod 759)를, A7(#5883)이
`authority_retention.rs`(prod 141)를 얹는 동안 한 번도 재계산되지 않았다. 재측정치는
**기준에 따라 둘**이고 둘 다 이 리포 자신의 정의를 쓴다 —
`scripts/generate_inventory_docs.py` 의 `split_prod_test_lines`(프로덕션 = 전체 줄 −
`#[cfg(test)] mod` 블록) + `production_rust_files()`(`*_tests.rs`·`tests.rs`·
`integration_tests.rs` 제외). `namespace_size_caps.py` 의 raw 줄수 정의가 아니다.

| 기준 | 재측정 | 구성 |
|---|---|---|
| **A3 목록** — 예약 파일 전량만 | **−1,148 prod** | `authority_observation.rs` 759 + `cohort.rs` 248 + `authority_retention.rs` 141 |
| **컴파일 클로저** — A3 목록 + 소비자를 잃는 줄 | **−1,357 prod** | 1,148 + 위성 209(`config.rs` 85 / `health_api.rs` 28 / `health/snapshot.rs` 22 / 기록 5호출지점·4파일 38 / mod 선언 6 / cohort 게이트 소비자 2개 30) |

클로저의 판정 경계는 cohort 게이트 소비자 2개(합 30줄)다 — enforce/100 에서는 삭제가 아니라
무조건분기로 접히므로 회수분에 넣을지는 설계 판단이다.

`config.rs` 85 의 유도: S1 이 그 파일에 넣은 160줄 중 프로덕션은 3훵크(enum+3술어+skip guard 74 /
`runtime` 2필드 9 / `is_default` 2)뿐이고, 나머지 75줄은 `#[cfg(test)] mod` 안이라 prod 가 아니다.
`기록 5호출지점·4파일 38` 의 유도: **38 은 prod 줄수**이고 **호출지점 수는 5** 다 — §S2 "기록 3지점"의
*지점* 용법이 걸리는 것은 38 이 아니라 5 쪽이다. 38 은 base `26687f6264` 에서 그 5호출지점의 호출식과
각 호출에 붙은 `#5464 T5 S2` 설명 주석 블록을 합산한 값이다 — `bridge_entry_persist.rs:300-307`
(주석 3 + 호출 5) 8 / `channel_episode_scope.rs:162-173`(호출 12) 12 / 같은 파일 `:184`(호출 1) 1 /
`post_loop_finalize.rs`(주석 4 + 호출 4) 8 / `guarded_persist.rs:114-122`(주석 3 + 호출 6) 9
= **38**. 따라서 38 도 나머지 위성 항목과 같은 prod 줄수 단위이고 그래야 위성 합 209 가 성립한다.
`4지점`→`5호출지점` 상향에도 38 이 그대로인 것은 stale 이 아니다 — 38 은 지점 수의 함수가 아니다.

**A3 목록이 `authority_retention.rs` 를 포함하는 근거** (S1 지분·S2 지분과 같은 형식으로 남긴다).
이 파일은 `authority_observation.rs` 의 순수 종속이다 — `prune_observation_dir_once_per_day` 의
프로덕션 호출자는 base 기준 `authority_observation.rs:656`(`append_jsonl` 내부) 하나뿐이고, A7 착지
시점의 axis-B 진입점 `relay_recovery::append_axis_b_jsonl` 은 `730ccd418a`("retire axis-B recovery
observation")가 통째로 제거했다. S9 가 `authority_observation.rs` 전량을 회수하면 호출자가 0 이 되어
이 파일도 함께 사라진다. 위 클로저의 "mod 선언 6" 도 이미 `relay_recovery.rs:51-52`(이 파일의 선언)를
회수분으로 세고 있다. A7 행(`:105`)의 "영구 보존"은 싱크가 살아 있는 동안의 정책 의미이지 이 모듈의
S9 면제가 아니다 — 그 행도 같이 갱신했다.

**한계 — 정본 §6.1 의 S9 행 원문은 아무도 읽지 못했다.** `design-t5-r3.md` 가 리포·파일시스템
어디에도 없어 −230 의 원 정의는 2차 자료(#5464 감사 코멘트 A3 행 + S1 PR 자기보고)로 재구성한
것이다. "S1 시점 수치"라는 귀속은 그 재구성에 근거한 판정이지 원문 대조가 아니며, 클로저 값도
정적 열거일 뿐 `cargo` dead-code 판정으로 검증하지 않았다.
같은 booking 을 `change-surfaces.md`(former `src/config.rs` 항목)은 **§6.3** 으로 가리킨다 — 원문이 없어 어느 절 번호가
맞는지 판정할 수 없으므로 두 포인터를 모두 열어 둔다.

---

## S2 — 축 A 관측 (순수 + JSONL, 배포 no-op) · 브랜치 `feat/5464-t5-s2`

**S2: 대체한 레거시 경로 없음(순수 추가).**

- 철거 대상 **0건**. deprecated 마킹 **0건**.
- S2가 계산하는 `*_new` 술어는 **어느 판정 경로도 대체하지 않는다.** 모든 기록 지점이 `()` 를
  반환하므로 호출자는 관측값을 소비할 수 없고, 배송되는 판정은 전량 기존 `*_old` 경로다.
  즉 "강등되어 권위로 오인될 수 있는 구 경로"가 생기지 않는다 — 구 경로가 여전히 **유일한**
  권위다. `entry_gate_new` / `stream_gate_new` 는 S4·S7a가 집행을 가져갈 때 비로소 대체자가
  되며, **그 시점의 인벤토리 기록은 그 슬라이스들의 DoD**다.
- **no-op 주장의 범위 (r2 정정)**: 이 주장은 **판정·배달 값**에 대한 것이다 — 어느 호출자도
  관측값을 소비하지 않으므로 값은 불변이다. **timing 은 포함되지 않는다**(legB 판정): 기록 ON
  상태에서 매 stream tick 이 전역 mutex 를 동기 획득하고, loop exit 과 **후임 턴의 진입 게이트**가
  동기 JSON 직렬화 + 파일 append 를 수행한다. 특히 후임 진입의 선행 IO 는 그 턴의 lifecycle
  게이트·앵커 생성보다 **앞서므로** 느린 파일시스템은 새 턴의 첫 가시 편집을 지연시킨다.
  배송 다이얼(`Legacy`/`0`)에서는 틱당 relaxed load 1회가 전부이고 나머지는 실행되지 않는다.
- 근거 (열거, 이 슬라이스 diff 전량):

  | 추가물 | 성격 | 대체한 것 |
  |---|---|---|
  | `relay_recovery/authority_observation.rs`(신규 파일) | 신규 모듈. 기존 관측·메트릭 모듈을 흡수하지 않는다 — `discord::metrics` 는 턴 소요/토큰을 계속 자기 파일에 쓰고, 이 모듈은 `relay_authority/` 라는 별도 디렉터리를 쓴다 | 없음 |
  | `relay_recovery.rs` 의 `#[path] mod authority_observation` (+2줄) | 신규 선언 | 없음 |
  | `entry_gate_old` / `stream_gate_old` | 배송 중인 술어의 **거울**. 원본을 대체하지 않으며, 두 파일의 mirror 테스트가 원본과의 일치를 전 입력 도메인에서 강제한다 | 없음 (거울은 대체가 아니다) |
  | `entry_gate_new` / `stream_gate_new` | 아직 소비처 0. 대체는 S4/S7a에서 발생 | 없음 (**S4/S7a 예약**) |
  | `lease_range_shape` + `LeaseRangeShape` | 신규 순수 분류기. `BridgeLeaseAcquire::NoRange` 판정을 복제하지 않고 그 정의역만 3분류한다 | 없음 |
  | JSONL 이벤트 로그 `relay_authority/YYYY-MM-DD.jsonl` | 신규 sink. `metrics/` 의 파일을 대체·병합하지 않는다 | 없음 |
  | `DiscordHealthSnapshot.relay_authority_observation` (detail 전용) | 신규 필드. S1의 `relay_authority_rollout` 을 대체하지 않고 **옆에 선다** — S1 필드는 다이얼(mode/percent/fingerprint), S2 필드는 링+카운터다 | 없음 |
  | `health_api::relay_authority_observation_health_json` (standalone 분기) | 신규 함수. S1의 `relay_authority_rollout_health_json` 과 같은 이유로 같은 자리에 선다 | 없음 |
  | `scripts/relay_authority_rollout_report.py`(신규, prod 0) | 신규 집계 스크립트. 기존 리포트 스크립트를 대체하지 않는다 | 없음 |

- **S1 코드 변경 1건 — 대체가 아니라 S1이 명시적으로 위임한 후속 처리:**
  `cohort::admits` 의 `#[allow(dead_code)]` 를 제거했다. S1의 그 속성 독스트링이
  *"S2 is the first caller; dropping this attribute belongs to that slice"* 라고 스스로
  위임하고 있었고, S2의 `authority_observation::observing_dial` 이 그 첫 호출자다.
  판정 로직·시그니처·해시 벡터는 불변이므로 T6 대상이 아니다.

- **프로덕션 소비처 — S2 시점 5곳.** 기록 3곳은 전부 `()` 반환, 발행 2곳은 읽기 전용·detail 게이트 뒤:
  1. `turn_bridge::bridge_entry_persist::establish_bridge_entry_authority` — 진입 게이트 기록.
     `bridge_entry_lifecycle_can_continue(outcome)` 호출 **직전**에 삽입했고 `outcome` 은 불변이다.
  2. `turn_bridge::stream_tick::guarded_persist::visible_mutation_authority_after_guarded_save`
     — 스트림루프 게이트 기록 1곳으로 `authorize_visible_mutation!` 16개 사이트 전량을 덮는다.
     반환값 `authority` 는 기록 전에 계산되어 그대로 반환된다.
  3. `turn_bridge::post_loop_finalize::run_post_loop_finalize` — loop-exit 기록 + 턴당 단일 flush.
  4. `health::snapshot` registry 분기 — `include_mailbox_details` 게이트.
  5. `server::routes::health_api::relay_authority_observation_health_json` — standalone 분기.

  `turn_bridge/mod.rs` 는 **무접촉**이다(핫파일 raw 헤드룸 0). 접촉한 turn_bridge 하위 3파일은
  핫파일 목록에 없고 `check_hotfile_ratchet.py` green 으로 확인했다.

- **AC2-R 위반 7부류의 구조 판정기는 여전히 T6 대상이 아니다**(§12-3). S2는 그중 어느 것도
  만지지 않았다.

- **파일 집합 (git 실측).** r1의 "설계 S2 행 9파일과 일치, 초과 0"과 r2의 정정("코드 7 … 총계
  15") 둘 다 부정확했다(legA P2-2 → P2-4로 재발). 손으로 세는 것을 그만두고
  `git diff --name-status` 실측으로 고정한다. rc에서도 같은 방식으로만 갱신한다.

  아래 r1~r3 행은 **리뷰 캡을 소진한 작업 브랜치**(`feat/5464-t5-s2`, HEAD `6bd7b66b2`)의 측정이며
  그 커밋들은 이 커밋의 조상이 **아니다** — rc가 `origin/main` 위에서 재구성했기 때문이다.
  라운드별 증감의 이력으로만 읽고, 이 커밋의 정본 측정은 **rc 행**이다.

  | 범위 | 명령 | 파일 | 구성 |
  |---|---|---:|---|
  | r1 (이력) | `git diff --name-status af89885c8 1bc554cd7` | **13** | 코드 8 + 생성물 3 + 문서 1 + 스크립트 1 |
  | r2 (이력) | `git diff --name-status 1bc554cd7 537267768` | 11 (신규 2) | 신규 = `guarded_persist_tests.rs`, `tests/test_relay_authority_rollout_report.py` |
  | r3 (이력) | `git diff --name-status 537267768 6bd7b66b2` | 5 (신규 0) | 코드 1 + 스크립트 1 + 파이썬 테스트 1 + 문서 1 + 생성물 1 |
  | rc 델타 (이력) | `git diff --name-status 6bd7b66b2 HEAD -- <S2 슬라이스 17경로>` | 7 (신규 1<sup>‡</sup>) | 코드 2 + 스크립트 2 + 파이썬 테스트 1 + 문서 1 + 생성물 1<sup>†</sup> |
  | **S2 누계 (정본)** | `git diff --name-status 945d70a07 HEAD` | **17** | 코드 9 + 생성물 3 + 문서 1 + 스크립트 3 + 파이썬 테스트 1 |

  <sup>†</sup> rc 행의 생성물 1 = `lib_test_inventory_manifest.txt`. 내용 차이는 `origin/main`
  이 `af89885c8` → `945d70a07` 로 전진하며 바꾼 8줄이고, **rc 자신이 더한 lib 테스트는 0건**이다
  (rc의 신규 회귀는 전부 파이썬이다). S2 누계가 이 매니페스트에 더하는 항목은 r1~r3의 16건 그대로다.

  <sup>‡</sup> rc 신규 1 = `scripts/test_only_module_skip_pin.py`. **재착지가 드러낸 선재 게이트
  결손이다** — r2가 만든 전체-테스트 파일 `guarded_persist_tests.rs` 가 writer-gate 의 whole-file
  skip 집합에 핀되지 않아 census 가 `96 skipped / 95 pinned` 로 어긋났고, 이를 읽는 파이썬 게이트
  4건(`test_durable_frontier_writer_call_sites` 2, `test_intake_outbox_done_writer_call_sites` 2)이
  red 였다. r1~r3 의 게이트 실행이 이 4건을 targeted 목록에 넣지 않아 놓쳤다. 핀 1줄로 닫았고
  4건 모두 green 이다. 경로 목록이 16 → 17 로 늘어난 유일한 이유다.

  현재 basename 제외는 `tests.rs`·`*_tests.rs` 이름 규칙으로 판정하므로 위 핀 추가는
  이력이다. 생산 모듈의 basename 시험 파일 마운트는 거부하고 resolver 경로만 고정한다.

  r1의 코드 8 = 설계가 열거한 5(`authority_observation.rs`, `bridge_entry_persist.rs`,
  `post_loop_finalize.rs`, `guarded_persist.rs`, `snapshot.rs`) + `health_api.rs` +
  `relay_recovery.rs`(mod 선언) + `cohort.rs`(S1 위임 건) — 설계의 5는 mod 선언 파일과 S1
  위임 건을 계상하지 않았다. 생성물 3 = `ARCHITECTURE.md`,
  `docs/generated/route-inventory.md`, `scripts/lib_test_inventory_manifest.txt`. 누계의
  코드 9 = 위 8 + r2 신규 `guarded_persist_tests.rs`, 스크립트 2 =
  `relay_authority_rollout_report.py` + `ci-script-checks.sh`. r2가 적은 "총계 15"는 바로
  그 `guarded_persist_tests.rs` 를 빼먹은 값이며, 같은 커밋의 `ARCHITECTURE.md` 가 그 파일을
  트리에 추가하고 있었으므로 내부 모순이었다. **"초과 0"은 여전히 사실이 아니다** — 초과분은
  전부 의무 산출물(생성물·게이트 배선·회귀 테스트)이지만 0은 아니다.

### S2 r2 — 관측 무결성 결손 정정 (dual r1 리뷰 P1 6건, ERRATUM R3-E4)

r1의 기록기는 판정·배달을 바꾸지 않았지만 **기록된 데이터가 승격 게이트에 쓸 수 있는가**에서
결손이 있었다. r2가 닫은 것과, 닫지 않고 **재이관**한 것을 구분해 남긴다.

- **재이관 1건 — `rowless_no_range_share` 는 S7a 소유**(legA P1-1, E4-6). `Missing`-at-entry
  턴은 배송 진입 게이트가 `End` 로 판정해 `turn_bridge/mod.rs` 에서 즉시 반환하므로
  `run_post_loop_finalize` 에 **구조적으로 도달할 수 없다**. 따라서 rowless × loop_exit = ∅ 이고
  r1의 `LoopExitObservation.rowless_continuation` 은 프로덕션에서 영구 `false` 였다. 항상-거짓
  필드를 방출하는 것은 false-green 벡터이므로 **필드를 삭제**했고, 스크립트의 미측정 필드는
  `frontier_already_covers` / `unbound_anchor_left` / **`rowless_no_range_share`** 3개로 정정했다.
  측정 가능 시점은 S7a 집행 착지 이후 — **그 시점의 재도입은 S7a의 DoD**다.
- **관측 시각 필드 추가**(legA P1-2, E4-5). `ts` 는 발행 시각이므로 축출-발행되는 목표 모집단이
  후임 턴 도착 시각으로 오귀속됐다. 방출 스탬프에 `observed_at`(턴의 `started_at`)을 추가하고
  당시 스키마를 `relay_authority.axis_a.v2` 로 bump했고, 스크립트의 window·지문 구간 산정·`--days`
  필터를 전부 관측 시각 기준으로 전환했다. S3의 completion scope 레코드 추가로 현재 스키마는
  `relay_authority.axis_a.v3`이다. 출하 다이얼이 `Legacy`/`0`이라 v2 기록은 생성되지 않았으므로
  기존 레코드를 재분류하는 마이그레이션 부담이 없다.
- **턴 신원 4축**(legB P1-1). 버퍼 매처가 `(user_msg_id, started_at)` 2필드였다 — 같은 초에
  시작한 `user_msg_id == 0` TUI-direct 연속 턴을 구분하지 못해 전임의 지연 tick/loop-exit이
  후임 버퍼를 오염·소멸시켰다. 버퍼는 이제 정본 `InflightTurnIdentity` 를 들고, 턴 도중 불변인
  3축(`user_msg_id`/`started_at`/`turn_start_offset`)으로 판정한다. 4번째 축
  `tmux_session_name` 은 **런타임 핸드오프가 턴 도중 재대입하는 축**이므로(프로덕션도
  `refresh_stream_tick_expected_identity_after_handoff` 로 기대 신원을 재유도한다) 엄격 비교가
  아니라 채택(adopt)한다 — 엄격 비교는 tmux 런타임을 띄우는 모든 턴을 stranded 로 만든다.
- **stranded·유실 관측**(legA P1-3, E4-4). 축출-flush 는 "지연 발행"이 아니라 **조건부 발행**이다
  (후임 부재 / 다이얼 하강 / 프로세스 재시작 시 유실, 상한 채널·프로세스당 1턴). 모듈독의
  *"published late, never lost"* 를 정직 문면으로 교체하고, health 트리아지에
  `resident_buffers`(미발행 잔류)와 `sink_dropped_records`(JSONL 유실 누적)를 노출했다.
  종료 flush 훅은 **의도적으로 만들지 않았다** — 새 배선 기계 없이 카운터로 관측한다.
- **승격 스크립트 fail-closed**(legB P1-2 + legA P2-4). `loop_exit_coverage` 는 항진명제
  (`loop_exit <= bridge_entry`)여서 loop-exit 0건도 PASS였다. 이제 `loop_exit`/`bridge_entry`
  와 `stream_loop`/`bridge_entry` **비율 하한 0.5**, 그리고 unusable 라인 비율 **상한 1%** 가
  기준이다(초과 시 warning 아니라 FAIL). 하한을 1.0 으로 두지 않은 근거: 목표 모집단은
  loop-exit 에 정당하게 미도달하고, visible mutation 이 없는 턴은 stream 레코드가 정당하게
  없다. 그러나 표본의 절반이 결손인 window 는 "브리지가 S4 를 막을 비율로 실패 중"이거나
  "sink 가 유실 중"이며 둘 다 승격을 멈춰야 한다.
- **지문 재진입 구간 분리**(legB P1-3). 단일 bucket 합산을 관측 시각 gap(48h) 기반 구간 분리로
  교체하고, 승격 기준 전량을 **최신 연속 구간 하나**에서만 평가한다. — **이 절의 두 주장은
  r3에서 정정됐다**: (i) "합산되지 않는다"는 48h 미만 다이얼 이탈에서 거짓이었고 (ii) 48h의
  "빈 달력일" 근거는 분할 판별이 못 된다. 아래 "S2 r3" 절이 정본이다.
- **스트림 거울 16셀 전수**(legA P1-5). r1 mirror 테스트는 12셀만 돌았고 빠진 열
  `(authority_unchanged=false, bridge_owns_relay=true)` 이 바로 이 fence 의 주 시나리오였다
  (`intended_authority` 는 저장 전, `authority_unchanged` 는 저장 후 계산). 4셀을 추가해
  "full three-operand product" 문면을 사실로 만들었다.
- **`TRIAGE.channels` 유계화**(legA P2-3). 링 깊이만 유계였고 채널 엔트리는 영구 누적이었다.
  채널 상한 32 + least-recently-recorded 축출.

### S2 r3 — 승격 게이트의 구간 정직성 (dual r2c 리뷰 P1 3건)

r2가 닫은 것은 "기록된 데이터"였고, r3가 닫는 것은 **그 데이터를 읽는 승격 게이트**다. 세 P1은
전부 "구간(segment) 하나에서만 평가한다"는 문면이 코드와 어긋난 자리였다.

- **다이얼 경계는 시계가 아니라 입력의 증언**(legA/legB r2c P1-1). r2는 지문별로 버킷을 나눈
  **뒤에** gap을 봤으므로, F 두 구간 사이에 다른 지문 G의 표본이 끼어 있어도 그 증거를 버리고
  F의 gap이 48h 이하면 병합했다. 재현: 120턴/4일 + 100턴/4일 사이에 22h36m 다이얼 이탈 →
  220턴/8일 단일 구간으로 `promotion_ready=True`. 이제 `segment_events` 는 **전역 관측시각
  순서**로 걸으며 다음 표본의 지문이 다르면 그 자리에서 자른다 — 끼어듦은 다이얼이 움직였다는
  직접 증거이고 이미 입력에 있다. gap 48h는 **보조 휴리스틱**으로 남긴다(다이얼이 관측 집합을
  아예 떠나 표본이 0인 구간은 끼어듦으로 증언되지 않는다). 경계 비교는 `>` → `>=` 로 고쳐 정확히
  48h가 병합되지 않게 했다. r2 문면의 "빈 달력일 ≥1 ⇒ 연속 불가" 논증은 **철회**한다: 성질
  자체는 참이지만 gap ∈ (24h, 48h) 의 **비분할** 쌍도 같은 성질을 가지므로 분할 판별 근거가 못
  되고, `window_days` 는 distinct day 를 셀 뿐 연속일을 요구하지 않는다(legA r2c §6).
- **`line_integrity` 를 나머지 5기준과 같은 스코프로**(legB r2c P1-2). 6개 기준 중 이것만
  `load_events` 의 전역 tally를 썼고 `--days` 이전에 계산됐다. 재현: 대상 구간의 3.08% 손실이
  이력 10,000줄과 나뉘어 0.19%로 통과. 유실 라인은 **날짜를 알 수 없으므로**(그것이 unusable의
  정의) 구간에 시각으로 귀속할 수 없다 → tally를 **파일 단위**로 보관하고, 대상 구간의 레코드가
  실제로 읽힌 파일들만 분모로 쓴다. 전역 tally는 `line_integrity_all_files` 로 **표시만** 한다.
  잔여(숨기지 않고 선언): 대상 구간의 사용 가능 레코드가 **하나도 없는** 파일은 스코프 밖이므로,
  통째로 깨진 하루치 파일은 전역 tally에만 나타난다.
  ⚠️ **이 파일 단위 분모는 아래 "S2 rc" 절에서 다시 교체됐다** — 희석의 절반만 닫혔음이
  재현됐다. 현행 정본은 그 절이다.
- **stranded 유실을 정본 안에서 가시화**(legA r2c P1-3). `publish` 가 한 턴의 3개 site 레코드를
  한 번에 쓰므로 전체-턴 유실은 site 비율의 분자·분모를 함께 줄인다 — entry-only 목표 모집단에
  대해서는 커버리지를 **0.667 → 1.000 으로 개선**시킨다(재현). 따라서 site-coverage 하한은
  이 부류의 유실을 **원리적으로 볼 수 없다**. 방출 레코드에 `publish_reason`
  (`loop_exit` | `evicted`)을 추가해 스크립트가 축출-발행 비율을 표시하게 했다. 스키마는
  additive라 v2 유지(미배포, 마이그레이션 0), 키 세트 12→13→**14**.
  **새 승격 기준은 만들지 않았다** — 아래 이관 항목 참조.
- **모듈독 정정 (거짓 안전 논거 제거).** r2 모듈독의 두 절 — 유실이 *"counted rather than
  argued away"* 이고 *"site-coverage floors … block promotion instead of pass on a thinner
  denominator"* — 은 stranded 모집단에 대해 **둘 다 거짓**으로 판정됐다. `sink_dropped_records`
  는 sink가 **시도했다 실패한** 레코드만 세므로 stranded 유실은 어느 카운터도 올리지 않고,
  커버리지 하한은 위 이유로 반대 방향으로 움직인다. 그 자리에는 이제 코드가 실제로 보장하는
  것만 쓴다: 유실 상한(채널·프로세스당 1턴), 편향 방향(목표 모집단 쪽), 카운터가 세는 것과 못
  세는 것, 게이지의 비내구성(프로세스-로컬, 재시작 시 소멸, 승격 정본에 없음), 그리고
  coverage floor가 전체-턴 유실을 못 보는 이유. r1에서 붕괴된 "thinner denominator" 논거는
  **되살리지 않았다** — `append_jsonl` 독스트링의 같은 논거는 sink 유실 모집단에 대해서는
  성립하므로 그 자리에만 남아 있다.
- **죽은 4번째 축 제거**(legA r2c P2-1). `identity.tmux_session_name` 은 `adopt_runtime_handoff`
  자신의 가드에서만 읽히는 write-only 축이었다(`is_turn` 은 3축, `TurnStamp` 에 없음,
  `TurnObservation` 은 `Serialize` 미파생, 트리아지 미노출) — 제거하면 출력이 바이트 동일하다.
  adopt 기계를 삭제하고 버퍼는 3축을 인라인으로 든다. 잔여 충돌 정의역 2개를 독스트링에 선언:
  (1) 이 완화가 여는 「3축 동일 ∧ session 상이」는 프로덕션 타이밍에서 구성 불가(핸드오프는
  초 단위, `started_at` 은 1초 해상도), (2) 「4축 전부 동일」은 정본 자신의 선재 성질이며 엄격
  4축 비교로도 닫히지 않는다.
- **`SITE_COVERAGE_FLOOR` 자기차단 한계 선언**(legA r2c P2-5). 목표 모집단이 window의 50%를
  넘으면 하한은 **영구 FAIL**이고, 그 실패는 S4가 고치려는 현상 그 자체다. 임계값은 바꾸지
  않는다(fail-closed 유지) — 탈출구는 더 낮은 숫자가 아니라 S4가 더 좁은 모집단이나 모집단별
  분모를 들고 오는 것이다. 스크립트 상수 독스트링에 그대로 적었다.
- **반례 테스트 검출력 정렬**(legA r2c P2-2). 후임 턴을 2틱으로 만들어 `ticks` 단정이 문면대로
  검출자가 되게 했다 — 2필드 매처로 되돌리면 전임의 지연 tick 1개가 후임 버퍼에 들어가므로
  `ticks == 1` 단정은 우연히 통과했고, 실제 검출자는 `old_ended_lifecycle` 하나뿐이었다.
- **`--days` 비용 특성**(legA r2c P2-8②). 필터 축은 관측시각이지만 `load_events` 는 항상 전체
  파일을 읽는다 — 판정 window만 좁히고 I/O는 줄이지 않는다는 사실을 도움말에 명시했다.
  (`line_integrity` 가 파일 단위 스코프가 되면서 `--days` 가 분모를 무시하던 P2-8① 도 닫혔다.)

**r3에서 만들지 않은 것**: 새 승격 기준 0, 새 health 카운터 0, 종료 flush 훅 0, 임계값 변경 0.

### S2 r3가 S4로 이관하는 항목 1건 (코드 변경 없음)

**축출-발행 비율을 승격 기준으로 삼을지는 S4 소유다.** r3는 `publish_reason` 을 정본에 넣고
스크립트가 `publish_reasons` / `evicted_publication_share` 를 **표시**하게 했을 뿐이고, 이 값에
대한 하한·상한은 두지 않았다. 근거: (a) 정당한 축출 비율의 실측 분포가 없다 — 목표 모집단
(`Missing`-at-entry, `AuthorityLost`)은 **정의상 축출-발행되므로** 건강한 window에서도 이 비율은
높다. (b) 표시된 비율은 "유실될 수 있었던 표본의 비율"이지 "유실된 표본의 비율"이 아니다 —
후자는 정의상 로그에 없다. 임계값을 지금 정하면 근거 없는 숫자가 fail-closed 로 굳는다.
결정해야 할 것: (i) 이 비율에 상한을 둘지, (ii) 축출 모집단을 분리한 별도 커버리지 분모를 쓸지,
(iii) 아니면 S4의 집행이 목표 모집단을 loop-exit 도달 가능하게 만들어 이 비율 자체를 떨어뜨리는
것으로 갈음할지. 소유: **S4** (§8 L-8 보존 정책과 같은 런북에서 결정되어야 한다).

**rc 보강(r3c P2-6) — 이 비율은 피해와 역행한다.** stranded 로 실제 유실된 턴은 로그에 아예
없으므로 비율을 **올리는 게 아니라 내린다**. 전량 유실된 window 는 `0.0` 을 보고하며, 이는
"축출이 한 번도 없었던 건강한 window" 와 구별되지 않는다. 즉 **낮은 값은 안심 신호가 아니고,
정보를 담은 것은 높은 값뿐이다**. 상한을 검토하는 (i) 이 방향 문제를 그대로 물려받는다 —
상한은 높은 쪽만 잡으므로 전량 유실을 통과시킨다. 스크립트 모듈독에 같은 문장을 적었다.

### S2 rc — origin/main 위 재구성 재착지 + 잔여 P1 폐쇄 (dual r3c 리뷰)

r3까지의 작업 브랜치는 리뷰 캡 3라운드를 소진했고, r3c dual 리뷰는 **그 내용 전체가 검증 완료이되
잔여 P1 정확히 1건**으로 판정했다(양 leg 수렴, 각자 독립 재현). 라운드를 하나 더 여는 대신
`origin/main` 위에서 **재구성**해 재착지했다 — cherry-pick 이 아니라 재작성이며, 위 r1~r3 절의
내용은 그대로 검증 자산으로 유지된다. 아래 세 가지만이 r3 브랜치 HEAD 대비 실질 델타다.

- **잔여 P1 폐쇄 — `line_integrity` 분모를 대상 구간 자신의 레코드로 교체**(legA/legB r3c P1-1).
  r3의 파일 단위 분모는 희석의 **절반만** 닫았다. daily 파일명은 **발행일**이고 다이얼은 하루
  중간에 움직이므로, 대상 구간의 **첫 파일에는 직전 구간의 그날치 레코드가 동거**한다 — 구간
  탄생의 예외가 아니라 기본값이고, 대상 표본이 가장 얇을 때(하한이 가장 필요할 때) 동거가 가장
  심하다. 재현(r3 자신의 F→G→F 형태): 대상 630줄 + unusable 20줄 = 3.08% FAIL 이어야 할 것이
  동거 1,530줄 때문에 `20/2180 = 0.92%` PASS 로 읽혀 `promotion_ready` 가 뒤집혔다. 뒤집기
  임계도 특정된다 — 동거 1,350줄(450턴)에서 정확히 1.00%. 넓게 올렸다 좁게 되돌리는 표준
  롤아웃이 이 비율을 만든다.
  **교체**: 분모 = 「대상 segment 의 usable 레코드 수 + 대상 파일들의 unusable 라인 수」.
  동거 usable 라인은 분모에서 빠지고 `cohabiting_usable_lines` 로 **표시**돼 배제가 감사 가능하다.
  **보수성 선언(문면에 명시)**: 유실 라인은 날짜를 알 수 없어 동거 구간들 사이에 나눌 수 없으므로
  **대상에 통째로 부과**된다 → 남의 오염이 깨끗한 대상을 FAIL 시킬 수 있다(**잔여 ①**, false-red
  방향 — 승격 게이트가 틀려도 되는 방향). r3 문면이 배제 방향만 선언하고 **포함 방향(fail-open)을
  선언하지 않았던 것**도 이때 함께 정정했다(r3c P2-1). `scoped_integrity` 독의
  *"Same scope as the other five criteria"* 는 문자 그대로 거짓(초집합)이었으므로 삭제했다.
  **정정(rc r2, legA rc P1-1)**: rc 문면 3곳이 「잔여 ①과, 대상 레코드가 하나도 없는 파일이
  스코프 밖이라는 **잔여 ②** 는 둘 다 false-red」라고 적었으나 **잔여 ②는 방향이 반대다 —
  fail-open 이다**. 스코프 밖 파일의 unusable 라인은 분자와 분모에서 **함께** 빠지므로
  `U/(R+U)` 를 `(U−u)/(R+U−u)` 로 **낮추는** 연산이고, 판정을 완화한다. 이 라벨은 r3c P2-1이
  같은 잔여를 "배제 방향(fail-closed)"으로 적은 것을 승계한 결과이며, 잔여 자체는 rc가 만든 게
  아니라 파일 단위 스코프 시절부터 있던 것이다 — 그러나 그것을 "선언 완료"로 주장한 것이 rc이므로
  여기서 정정한다. 도달 형태: 스키마 bump 후 mixed-version 운용으로 대상 구간 9일 중 하루치
  파일이 통째로 `schema_mismatch` 가 되면 `scoped 0/810 = 0.0% PASS` 인데 전체 로그의
  `1000/1810 = 55.25%` 가 unusable 이고 `promotion_ready=True` 다. 정상 운영 형태로는 이력 파일에
  쌓인 junk 36줄이 통째로 기준 밖으로 나가 `0/630 = 0.0%`(전체 `36/846 = 4.26%`)가 된다.
  **잔여 ②는 여섯 기준 어느 것도 보지 못하므로 런북 독자가 표시로 감시해야 한다** — 이 라운드에
  `cohabiting_usable_lines` 와 **대칭인 표시 필드** `out_of_scope_unusable_lines`(스코프 밖
  unusable 라인 수)를 추가해 배제량을 감사 가능하게 했고, 그 필드와 `line_integrity_all_files`
  비율이 감시 수단이다. 둘 다 **표시일 뿐 판정 입력이 아니며 새 기준은 추가하지 않았다**(기준은
  여전히 정확히 6종). 잔여 ②의 근본 폐쇄는 잔여 ①과 마찬가지로 유실 라인 위치 기반 날짜 추정이고,
  S4 소관이다.
- **선재 자기결함 폐쇄 — `load_events` 의 비-dict JSON 라인**(legA r3c P2-2, r1 유래).
  `3` / `"tail"` / `true` / `null` / `[1,2]` 는 전부 유효한 JSON 이라 decode 를 통과한 뒤
  `event.get("schema")` 에서 `AttributeError` 로 **프로세스를 죽였다**. 방향은 fail-loud 라
  조용한 오판정은 아니지만, 밟히는 입력이 하필 `MALFORMED_LINE_CEILING` 이 **존재 이유로
  선언한 바로 그것**(교차프로세스 인터리빙 — 한 writer 의 라인 조각이 단독으로 파싱됨)이라,
  방금 스코프를 고친 기준이 **아예 평가되지 못하는** 경로가 열려 있었다. `isinstance(event, dict)`
  가드로 다른 쓰레기 라인과 같은 unusable tally(`schema_mismatch`)에 흡수한다. 회귀 1건.
  r3c 가 "내구 산출물 어디에도 소유자가 없다"고 지적한 항목이며, 이관이 아니라 **폐쇄**로 처리했다.
- **P2 7건 처분.** 문면·낡은 상호참조는 이 커밋에서 정정하고, 코드 성격은 아래 이관 절에
  소유자를 명시해 넘겼다. 처분표:

  | 항목 | 처분 | 자리 |
  |---|---|---|
  | P2-1 파일 스코프 잔여가 한 방향만 선언됨 | **정정** (P1 폐쇄에 흡수) | 스크립트 모듈독 + `scoped_integrity` 독 |
  | P2-2 `load_events` 결함에 소유자 없음 | **폐쇄** (결함 자체를 수정) | `load_events` + 회귀 1건 |
  | P2-3 지문이 증언하는 것은 "호스트 간 불일치" | **정정 + 이관** | `segment_events` 독 · `cohort.rs` 독 / 소유 S4 |
  | P2-4 gap 휴리스틱이 덮는 경우 열거 1갈래 누락 | **정정** | `segment_events` 독 |
  | P2-5 `open_turn` 의 *"flushing, never dropping"* 절대 표현 | **정정** | `open_turn` 독 (층위 한정 병기) |
  | P2-6 `evicted_publication_share` 의 방향 미문서화 | **정정 + 이관** | 스크립트 모듈독 / 소유 S4(기존 이관 항목에 병합) |
  | P2-7 키 세트 6개 "단정으로 고정"이 실제로는 없음 | **폐쇄** (단정을 추가) | `test_the_criteria_key_set_is_exactly_the_six_axis_a_gates` |
  | P2-8 `cohort.rs` L-7 상호참조가 두 라운드째 낡음 | **정정** | `cohort.rs` 독 (정본 판별자 = 끼어든 지문) |

**rc에서 만들지 않은 것**: 새 승격 기준 0, 새 health 카운터 0, Rust 판정·배달 경로 변경 0,
임계값 변경 0. Rust 델타는 독스트링 2곳뿐이다.

### S2 rc가 S4로 이관하는 항목 2건 (코드 변경 없음)

1. **유실 라인의 날짜 귀속은 S4 소유.** rc 의 분모는 unusable 라인을 파일 단위로만 귀속하므로
   동거 구간의 오염이 대상에 부과된다(false-red). 완전한 해는 파싱 실패 라인을 **앞뒤 datable
   라인 사이 위치로 날짜 귀속**하는 것이고, 그것은 이 슬라이스가 얹을 기계가 아니다. 지금
   방향이 보수적이라 승격을 잘못 열지는 않으므로 긴급하지 않다. 소유: **S4**.
2. **`cohort_fingerprint` 의 호스트 무관성은 S4 소유**(r3c P2-3). 지문은 `mode` + `percent`
   만 담고 host 를 담지 않는다. 따라서 끼어듦은 "다이얼이 움직였다"가 아니라 "관측 모집단 안에서
   지문이 갈렸다"를 증언하며, config 배포가 호스트별로 어긋난 동안에는 두 호스트의 표본이 초
   단위로 교차해 구간이 파편화되고 target 이 영구히 작아진다. 방향은 fail-closed(승격이 막힐
   뿐)라 지금 고치지 않는다 — 고치려면 지문에 host 를 넣어야 하고, 그러면 **호스트마다 별도
   구간**이 되어 승격 판정 자체를 다시 설계해야 한다. 결정해야 할 것: 호스트별 판정으로 갈지,
   배포 수렴을 전제로 둘지. 소유: **S4** (위 축출-비율 항목과 같은 런북).

### S2가 T6/S9에 남기는 항목 (철거가 아니라 **회수**)

§6.1 **S9** 행이 `authority_observation.rs` 전량을 회수 후보로 이미 예약하고 있다(그 행의
−230 prod 는 S1 시점 수치다 — 재측정치와 그 한계는 §S1 "S9 예약 절감치 정정" 절에 있다).
S2 지분은 그 파일 전체 + 두 health 발행 지점 + 기록 3지점이며, **회수 진입 조건은 S1과 동일**하다 —
enforce 100% 집행이 확정되고 롤백 계획이 닫힌 뒤. S1 절과 같은 이유로 enforce 100% 집행만 충족됐고
롤백 계획 종료는 미선언이므로 회수는 열리지 않았다. deprecated 마킹은 하지 않는다(롤아웃이
끝날 때까지 유효한 권위다).

추가로 T6가 아니라 **운영**에 남는 항목 1건: JSONL 이벤트 로그에 **보존 정책이 없다**(설계 §5.4,
§8 L-8). 승격 판정에 ≥7일 window가 필요하므로 파일이 남아야 하고, 그 이상은 무한 누적이다.
S2는 정리 책임자를 만들지 않았다 — 설계가 그것을 S2 범위로 두지 않았기 때문이며, 소유는 §8 L-8에
그대로 남는다.

### S1 리뷰 후속 이관 2번 ("소유: S2 착수 전")에 대한 S2의 판정

아래 "후속 이관" 2번은 *mixed-version whole-config rewrite 가 신규 다이얼 키를 유실한다* 이고
소유가 **S2**로 지정돼 있었다. S2의 판정: **호환 계약을 세우지 않고 진행한다.**

근거는 S2가 이 knob를 쓰는 방식이 관측 전용이라는 점이다. 키가 유실되면 다이얼은 `Legacy/0` 으로
돌아가고 그 효과는 **관측이 멈추는 것**이 전부다 — 판정·배달 경로는 S2에서 다이얼을 읽지 않으므로
불변이고, 유실 방향은 fail-safe(더 적게 관측)이지 fail-open이 아니다.

**r2 정정 — 이 fail-safe 논거가 무엇에 의존하는지.** r1은 "표본이 줄면 ≥200턴/≥7일 바닥에서
걸리므로 얇은 분모로 통과할 수 없다"고 적었다. legB P1-2가 이 논거를 붕괴시켰다: 턴 개수만 세는
바닥은 **다른 노드/다른 구간의 entry-only 200턴**으로 충족될 수 있고, 그 window 에는 S4가 승격될
근거인 stream-gate 증거가 한 건도 없다. 즉 "관측 중단 → 승격 차단"은 자동으로 성립하지 않는다.
논거는 이제 **항목별 completeness 게이트에 의존한다** — 위 "S2 r2" 절의 site-coverage 비율 하한
(loop_exit/bridge_entry, stream_loop/bridge_entry ≥ 0.5), unusable 라인 상한 1%, 그리고 승격
기준을 최신 연속 구간 하나에서만 평가하는 segmentation. 이 세 가지가 있을 때 비로소 부분 유실이
"얇은 분모로 통과"가 아니라 **FAIL**이 된다. 이관받는 S4/S6는 이 게이트가 여전히 살아 있음을
전제로만 fail-safe 를 주장할 수 있다.

**r3/rc 정정 — 그 세 게이트 중 둘은 r2 시점에 실효가 없었고, 하나는 r3 시점에도 아직 없었다.**
segmentation 은 48h 미만 다이얼 이탈에서 두 window 를 병합했고(r2c P1-1, 재현), unusable 라인
상한은 전역 분모라 이력으로 희석됐다(r2c P1-2, 재현). r3가 segmentation 은 닫았으나 라인 상한은
**절반만** 닫았다 — 분모를 파일 단위로 좁혔을 뿐이라 같은 daily 파일에 동거하는 다른 구간의
라인이 그대로 희석에 참여했고, 3.08% 손실이 0.92%로 읽혀 승격이 뒤집혔다(r3c P1-1, 양 leg 수렴·
재현). **rc가 분모를 대상 구간 자신의 레코드 수로 교체해 닫았다** — 아래 "S2 rc" 절. 따라서 이
논거가 세 게이트 전부에 대해 실효를 갖는 것은 **rc 시점부터**다. 단 **전체-턴 유실은 여전히 이 세
게이트 밖이다** — site 비율은 원리적으로 그것을 볼 수 없고, 위 "S2 r3" 절의 `publish_reason`
표시가 그 자리를 대신하되 기준은 아니다. S4/S6는 이 한계까지 함께 전제해야 한다.

**따라서 이 항목의 소유는 S4/S6(집행 슬라이스)로 이관한다.** 거기서는 키 유실이 집행 중단을
뜻하므로 관측 중단과 달리 계약이 필요하다. 후속 이관 절의 1번(폭 클램프 fail-open)과 소유가
같아지며, 두 항목은 같은 롤아웃 런북에서 함께 결정되어야 한다.

---

## S3 — completion ownership 관측·억제

**S3: 대체한 레거시 경로 없음(순수 추가 + 기존 completion 효과 게이트).**

- L-21 옵션 A인 TUI-direct synthetic mailbox token/nonce의 bridge 운반은 이번 슬라이스에서
  구현하지 않았다. synthetic 턴 수명을 바꾸는 라이브 경로 리스크보다 안전성을 우선했다.
- 대신 옵션 B로 non-permitting completion을 다이얼·코호트와 무관한 경고로 관측하며, `turn_source`를
  completion 기록에 추가한다. health 누적 `completion_suppressions` 카운터는 §12-3(T6-2)에서
  retire됐고, `relay_authority_completion_suppressed` warning 로그만 잔존한다.
- 실측 triage에서 TUI-direct `Foreign` 억제와 namespaced session의 `TURN_ACTIVE` 잔류 빈도·영향을
  확인한 뒤 옵션 A 또는 동등한 episode-bound witness 운반을 재평가한다. 이 재평가는 T6 철거가
  아니라 후속 설계 항목이며, health counter retire와 무관하게 채택 전까지 현재 잔여를 해결됐다고
  간주하지 않는다.

## S4 — 스트림 중 내구 행 소실 억제 집행 · a5e8c64d65 / PR #5489

**S4는 선택된 rollout 채널에서 내구 행 소실만으로 스트림 수명을 끝내던 레거시 경로를
대체했다. 이 코드 착지만으로 운영 rollout·live acceptance 완료를 판정하지 않는다.**

- **대체된 경로:** 스트림 중 보호 저장이 내구 행 소실을 확인하면, 선택된 채널에서는 현재
  Discord 가시 변경만 억제하고 정상 종료 처리까지 수명을 이어 간다. 한 틱의 모든 가시 변경과
  마지막 저장은 그 틱 진입 때 선택된 결과를 공유하고, 도구 재시작 및 종결 도구 결과 전환 경계는
  각 진입 때 같은 판정 규칙을 새로 적용한다.
- **계속 살아 있는 경로:** 출하 기본값·관측 모드·rollout cohort 밖에서는 종전의 권위 상실과
  조기 종료가 그대로 동작한다. 부분 rollout과 rollback 동안의 호환 경로이며, 진입 시 내구 행
  부재 판정은 이 슬라이스가 대체하지 않았다.
- **조건부 좁은 철거 후보 — 배선 절반 집행 완료 (T6 D1, 2026-09-17):** 원문은 "100% 집행,
  live acceptance, rollback 종료가 별도로 확인된 뒤에만 내구 행 소실을 권위 상실로 바꾸는 구
  판정과 S4 전용 이중 경로 선택을 후보로 삼을 수 있다. 공용 rollout 다이얼·cohort와 관측·health
  경로는 기존 S9 회수 계약을 따르며 이 후보에 포함되지 않는다"였다. 세 선행조건이 승인된 뒤
  **구 판정과 S4 전용 이중 경로 배선은 T6 D1 에서 철거됐다**(아래 "§12-2 추가 — T6 D1" 참조).
  **술어 본체 `stream_loop_suppression_cohort_admits` 는 남았다** — 철거 집합 밖의 살아 있는
  호출자 `turn_bridge/bridge_entry_persist.rs` 의 `bridge_entry_rowless_cohort_admits`(S7a 진입
  게이트)가 위임 호출하며, 그 파일 독스가 "S4 and S7a enforce under ONE dial"로 공유를 명시한다.
  본체 철거(D2)는 S7a 진입 게이트 철거가 선행돼야 하고, 공용 rollout 다이얼·cohort는 그대로
  S9 회수 경계를 따른다. 순서는 **D1(완료) → S7a 진입 게이트 철거 → D2 → S9 다이얼 회수**다.
  **S7a 진입 게이트 철거와 D2 는 T6-1 에서 완료됐다**(위 "§12-2 추가 — T6-1" 참조).
- **영구 보존:** 다른 턴의 정확한 episode가 확인되거나 실제 전달 주체가 바뀐 경우의 권위 상실,
  일시 저장 실패 때의 가시 변경 억제와 재시도, 같은 위임 권위 아래 bridge 가시 변경만 억제하는
  동작은 남아야 한다. 내구 행 소실 뒤 정상 종료 처리에 도달한 낡은 bridge가 후임을 오염시키지
  않도록 현재 mailbox episode를 다시 확인하는 S3 종료 소유권 fence도 영구 경계다.

## S5 — 자동 파괴 후보의 별칭 불변 도달성 관측 · 626d1b899e / PR #5493

**S5: 대체한 레거시 경로 없음(순수 추가). 구조 판정이 계속 유일한 출하 권위였으며,
이 landed slice 자체는 rollout 또는 live acceptance의 증거가 아니다.**

- **S5가 대체한 레거시 동작:** 없음. 당시 자동 파괴 소비자 옆에서 구조 판정과 같은 시점의
  도달성 판정을 비교·기록하는 증인을 추가했지만, 관측 결과는 반환 권위가 아니었고 기존 복구
  결정을 바꾸지 않았다. 기록할 판정이 없거나 관측 기록이 실패해도 구조 기반 복구는 계속됐다.
- **S6a가 뒤이어 대체한 동작:** S5 시점에는 비교 결과와 무관하게 구조 판정만 자동 파괴를
  결정했다. S6a는 선택된 집행 채널의 자동 후보에 같은 정본 판정의 거부권을 결합했다. 따라서
  S5 증인은 S6a의 선행 비교 근거이지 병렬 권위가 아니며, S6a 밖의 출하 기본값·관측 모드·
  cohort 밖·증거 부재·수동 복구·비유닉스 구조 경로는 계속 살아 있다.
- **조건부 좁은 철거 후보 — 이미 철거됨 (2026-09-17 정정):** 원문은 "100% 집행, live
  acceptance, rollback 종료가 모두 확인된 뒤에만 구조 판정과 새 인가의 차이를 rollout 증거용으로
  병기하던 S5 전용 기록·누적·상세 진단과 소비자 옆의 독립 관측 배선을 S6a의 관측 회수 후보와
  함께 검토할 수 있다"였다. **이 후보는 커밋 `730ccd418a`(PR #5860, 2026-09-12,
  "refactor(relay): retire axis-B recovery observation", 19파일 +357/−1195)에서 이미 전량
  철거됐고 현재 트리 잔여는 0줄이다.** 그 커밋이 `AXIS_B_SCHEMA`·`AXIS_B_TRIAGE`·`AXIS_B_SINK`·
  `AXIS_B_WRITER`·`AXIS_B_DROPPED_RECORDS`·`AXIS_B_WRITE_FAILURES`·`AxisBWrite`·
  `AxisBObservationReport`·`AxisBStamp`·`AxisBRecord`·`axis_b_dial`·`axis_b_stamp`·`record_axis_b`·
  `axis_b_sink`·`enqueue_axis_b_jsonl`·`axis_b_jsonl_path`·`with_axis_b_writer`·
  `append_axis_b_jsonl`·`axis_b_observation_report` 19개 심볼과 소비자 옆 독립 관측 배선
  (`observe_axis_b_candidate` 호출 5곳: 자동 소비자 4곳 + 수동 1곳)을 함께 제거했다.
  재삽입은 `relay_recovery.rs` 의 ratchet 테스트 두 개가 0으로 고정한다 —
  `destructive_consumers_cannot_read_reachability_for_routing` 가 `axis_b_observation_report`·
  `AxisBObservationReport`·`AXIS_B_TRIAGE` 와 `observe_axis_b_candidate` 라우팅을 금지 목록으로
  잡고, `automatic_warrant_wiring_is_pinned_at_the_four_direct_consumers` 가 호출 수를 고정한다.
  **이 문단을 T6 잔여로 계상하면 안 된다.** 공용 rollout 다이얼·cohort와 다른 슬라이스도 쓰는
  관측·health 계약은 기존 S9 회수 경계를 그대로 따른다.
- **영구 보존:** 모든 자동 후보가 같은 정본 도달성 판정을 쓰고 후보와 인가가 일대일로
  결속된다는 보장, 별칭·재노출·포맷 부수경로로 다른 판정을 만들지 못하게 하는 정적 전수 잠금,
  정본 동등성 CI gate는 남아야 한다. 증거 부재 때 복구 가용성을 보존하고 관측 실패를 파괴 권위로
  승격하지 않는 경계도 영구적이다.

계보상 S5는 S4를 유일한 parent로 삼아 바로 착지했고, 그 뒤 별도 main 작업 43369ed9 / PR #5494가 끼어든 다음 S6a의 첫
커밋이 착지했다. 따라서 S4에서 S6a까지의 합성 범위에는 S5와 별도 작업이 함께 들어간다.
이 인벤토리는 그 범위를 한 슬라이스로 세지 않고 S4, S5, S6a의 exact landed commit을 각각
판정한다.

## S2 이관의 현재-main 처분

아래 표는 S1–S2의 역사적 이관 문구를 고치지 않고, 이번 refresh 대상 landed diff에서 실제로
귀결된 범위만 덧붙인다.

| 기존 이관 | 2026-09-04 landed 처분 |
|---|---|
| 스트림·진입의 새 판정 | 스트림 중 내구 행 소실 셀만 S4의 선택된 채널에 집행됐다. 진입 판정과 진입 시 행 부재 비율 측정은 이번 대상 커밋들에서 바뀌지 않았다. |
| 축출-발행 비율 | 표시값으로 남았고 새 승격 기준이나 별도 분모가 추가되지 않았다. S4는 해당 턴이 정상 종료 처리에 도달할 수 있게 했을 뿐이며 개선 실측이나 수용 증거는 없다. |
| 관측 무결성 | 파싱 불가 라인의 날짜 귀속과 호스트를 담지 않는 지문으로 인한 구간 파편화는 그대로다. 기존 보수·완화 방향과 운영 감시 의무도 유지된다. |
| rollout 설정 호환 | 범위 초과 폭을 전원 허용으로 올리는 동작과 mixed-version 전체 설정 재작성 때 다이얼 키가 사라지는 문제는 S4, S5, S6a, S6b 어디에서도 해결되지 않았다. 둘 다 rollout 전제 조건으로 남는다. |
| 로그 수명 | 관측 JSONL의 보존 정책은 정해지지 않은 운영 항목으로 남는다. |

## S6a — 자동 파괴 후보의 도달성 인가 · 7d97f385ad / PR #5495; a9407c0ba4 / PR #5496; f219523758 / PR #5497

**S6a는 비교·기록만 하던 도달성 판단을 자동 파괴 후보 8부류의 veto-only 인가로 전환했다.
이 landed chain 자체는 rollout 또는 live acceptance의 증거가 아니다.**

- **대체된 경로:** probe 자동복구의 watcher 재부착, watchdog의 stale-idle 및 명시적-background
  정리, 신규 intake의 stale-turn 해제, relay-dead 재부착, probe 자동복구의 고아 정리, 주기적
  stale-session sweep, 부팅 reconcile sweep에서 구조 신호만으로 파괴를 승인하던 경로가
  구조 후보와 도달성 거부권의 결합으로 바뀌었다. 구조상 거짓인 후보를 참으로 올리지는 않는다.
- **계속 살아 있는 경로:** registry·snapshot·도달성 증거가 없으면 인가는 기권하고 구조 판정이
  계속 결정한다. 비유닉스에서도 같은 이유로 종전 구조 기반 복구가 유지되며, 운영자가 대상을
  지정한 수동 복구는 자동 인가 밖에 남는다. 이들은 복구 가용성과 권한 분리를 위한 영구 경계이지
  일괄 철거할 레거시 우회가 아니다.
- **조건부 좁은 철거 후보 — 관측·진단은 이미 철거됨 (2026-09-17 정정):** 원문은 "rollout
  비교용 관측·진단은 live acceptance와 rollback 종료 뒤에만 회수 여부를 검토할 수 있다"였다.
  **그 관측·진단은 S5 와 같은 경로였고 같은 커밋 `730ccd418a`(PR #5860, 2026-09-12)가 전량
  철거했다. 현재 트리 잔여는 0줄이다.** `health.detail.axis_b_observation` 투영도 함께
  제거됐고, `health/snapshot.rs`의 시험이 public 응답에서 필드 부재를
  고정한다. 문서 자신이 "현재 즉시 철거 가능한 S6a 권위 경로는 없다"고 적었으므로 관측·진단까지
  사라진 지금 **S6a 잔여는 0 이며 T6 잔여로 계상하면 안 된다.**
- **후보에서 제외 (선행조건 미충족):** "구 버전의 episode 신원이 fleet에서 소멸했음이 별도로
  입증되는 경우 그 신원 부재 호환 기권"(`relay_recovery/destructive_warrant.rs` 의
  `EpisodeEvidence::OperandAbsent => eligible: true`)은 좌표는 특정되지만 그 전제가 승인된 세
  선행조건(100% 집행 / live acceptance / rollback 종료)에 포함되지 않는다. 아래 영구 보존의
  "도달성 증거 부재 때의 기권"과 표면이 인접해 오판 위험이 높으므로 후보에서 제외한다.
- **영구 보존:** 자동 후보와 인가의 일대일 결속, 명시적 episode 불일치 거부, registry·snapshot·
  도달성 증거 부재 때의 기권, 전송 상태가 불명확할 때 일반 파괴를 막는 동작, 내구 episode를
  예약한 비파괴 재부착의 복구 예외, 수동 복구 분리는 남아야 한다. PR #5496과 #5497은 이 의미를
  비유닉스에서도 빌드 가능하게 보정했으며 유닉스 판정이나 철거 경계를 넓히지 않았다.

S6a가 이관한 적용 시점 경쟁 창은 S6b의 세 커밋에서 후보 재확인과 적용 직전 재관측으로 귀결됐다.

## S6b — stale 복구 적용 시점 권위 재확인 · 8af71993ca / PR #5499; d4d05707f0 / PR #5505; 9cdb5724a2 / PR #5506

**S6b는 파괴 적용 전의 세션 후보·inflight 증거·외부 생존 권위를 단계적으로 다시 확인하도록
바꿨다. 병렬로 남긴 구 구현이나 rollout 선택기는 없다.**

- **대체된 경로:** PR #5499는 후보를 읽은 뒤 넓은 조건만으로 세션을 갱신하던 경로를, 후보
  시점의 공급자·상태·활성 dispatch·heartbeat와 stale 자격이 적용 때도 같은지 확인하는 경로로
  바꿨다. 이는 행 전체의 임의 변경을 막는 보장은 아니다. 프로브 실패를 부재로 보지 않는 안전측
  분류는 부모 트리에 이미 있었고, 이 PR은 그 동작의 증인을 고정했을 뿐 새 교체로 세지 않는다.
- **대체된 경로:** PR #5505는 inflight 저장소를 읽지 못한 경우를 확정 부재로 축약하던 이진
  판정을 대체했다. 완전히 읽힌 저장소의 무주장만 부재이며, 읽기 불능과 복수 주장은 미확정으로
  보존하고 단일 주장은 진행값이 아닌 안정된 episode 신원으로 식별한다.
- **대체된 경로:** PR #5506 전에는 공용 stale-heartbeat 복구가 후보 시점의 inflight 권위를
  읽지 않았고, 운영자의 inflight 부재 복구는 후보 시점에 한 번만 읽었다. 둘 다 적용 직전 재확인이
  없었다. 이제 inflight 기준선을 먼저 잡고 파괴 적용 직전에 생존 상태와 inflight 권위를 다시
  읽으며, 생존 상태가 더는 종결이 아니거나 존재 상태·episode 신원이 바뀌면 그 회차만 보류한다.
- **철거 후보:** S6b 자체는 0건이다. 후보 투영 미재확인, 불완전 관측의 부재 축약, 적용 직전
  외부 권위 미재확인 경로는 landed diff에서 이미 교체됐으며, 새 안전 fence는 T6에서 걷어낼
  호환 코드가 아니다.
- **영구 보존:** 후보 재확인, 확정 부재가 필요한 자격 판정에서 불완전·복수 주장을 막는 처리,
  안정된 episode 비교, 적용 직전 재관측, 운영자에게 새 snapshot 재평가를 요구하는 retryable
  hold가 남아야 한다. 같은 episode와 안정된 미확정 상태는 전이만으로 막지 않으며, 변화가 있으면
  해당 회차만 보류한다. 보류는 저장되지 않고 다음 회차가 새 기준선에서 다시 판단하므로 영구
  latch가 아니다. 주기·부팅 stale sweep과 운영자 복구의 두 자격 분기가 이 안전 fence를 통과한다.

외부 재관측과 데이터베이스 적용 사이는 공통 lock으로 원자화되지 않았다. 따라서 이 절은 landed
안전 경계의 인벤토리일 뿐 모든 적용 시점 경쟁 창이나 운영 rollout의 종결 판정이 아니다.

---

## 후속 이관 (S1 리뷰에서 확정, S1 스코프 밖 — 코드 변경 없음)

S1 dual 리뷰(legA/legB)에서 나왔고 S1에서 결정하지 않은 항목이다. 각 항목의 **소유 슬라이스**가
결정 주체이며, S1 r2 수리 커밋은 이 두 항목에 대해 코드를 바꾸지 않았다.

1. **cohort 폭 클램프의 극성이 fail-open이다 — 롤아웃 런북 결정 사항.**
   `cohort::admits` 와 `cohort::rollout_report` 는 `percent.min(100)` 으로 범위 초과값을 100으로
   **올린다**(코드와 두 곳의 독스트링이 일치하므로 정직성 문제는 아니다). 결과: `Enforce` 에서
   `20` 을 `200` 으로 오타하면 소비자가 배선된 뒤에는 즉시 전 채널 등록이고, health 블록은
   `cohort_percent` 필드에 **클램프된 값만** 발행하므로(리포트 필드 독스트링이 그 선택을 명시)
   오퍼레이터에게 "오타"라는 단서가 남지 않는다. `u8` 파싱이 256 이상을 거르므로 도달 가능한 오타
   구간은 `101..=255` 다. 설계에 극성 규정이 없어 S1 계약 위반은 아니다.
   결정해야 할 것: (a) 집행 전 validation으로 `>100` 을 거부할지, (b) raw / effective 를 health에
   함께 노출할지, (c) fail-open 을 명시적으로 승인하고 런북에 오타 복구 절차를 넣을지.
   소유: S4/S6 집행 슬라이스의 롤아웃 절차.
2. **mixed-version whole-config rewrite가 신규 dial 키를 유실한다 — S2 착수 전 호환 계약 필요.**
   구 바이너리는 `RuntimeSettingsConfig` 에 `deny_unknown_fields` 가 없어 신규 키 2개를 무시하고
   읽을 수 있지만, `discord::settings::write::save_bot_settings` 가 부르는
   `persist_bot_auth_to_yaml_checked` 는 `config::load_from_path` 로 typed `Config` 를 읽고 수정한 뒤
   `serde_yaml::to_string` 결과로 `agentdesk.yaml` **전체를 다시 쓴다** — 구 parser가 무시한 키는 그
   rewrite에서 **사라진다**. Discord의 여러 config/control 커맨드가 이 writer를
   호출하므로 downgrade 또는 mixed-version 운영에서 도달 가능하다. 이는 기존 typed whole-file
   writer의 일반적인 forward-field 보존 한계이고 S1이 새 writer를 도입한 것은 아니다. S1 시점의
   결과는 health 다이얼이 `Legacy/0` 으로 되돌아가는 관측 변화에 그친다(admission 소비자 0).
   결정해야 할 것: unknown-YAML 보존 또는 mixed-version 금지 계약 중 어느 쪽을, S2가 이 knob를
   관측/집행에 쓰기 전에 세울지. 소유: S2 착수 전.

### 두 항목의 A6 판정 (2026-09-11, #5071 T5 A6)

두 항목의 소유는 위 "S1 리뷰 후속 이관 2번에 대한 S2의 판정" 절에서 S4/S6 집행 슬라이스로
이관됐고, "같은 롤아웃 런북에서 함께 결정되어야 한다"로 남아 있었다. 그런데 롤아웃(cohort
5→25→50→100, `Enforce` 전환)은 그 결정 없이 진행됐다. 그러므로 이 판정은 롤아웃 **전** 전제가
아니라 **이미 집행 중인 상태에 대한 사후 확정**이며, 남은 위험은 처음 기록된 방향의 역방향이다 —
새 채널을 잘못 등록시키는 쪽이 아니라, 롤백하거나 다이얼을 되돌릴 때 무음으로 `Legacy/0` 으로
복귀해 `AuthorityLost` 가 부활하는 쪽이다. 두 항목 모두 "지금 무엇이 집행되고 있는가"를
health에서 확인 가능하게 만드는 문제로 수렴하므로 함께 닫는다.

**1번(폭 클램프 fail-open) — (b) raw/effective 병기를 택했다.** 클램프의 극성은 바꾸지 않는다.
(a) `>100` 거부를 택하지 않은 이유는 거부를 구현할 유일한 훅인 `config::validate_config` 의
도달 범위가 hot-reload 경로에 국한되지 않기 때문이다. 이 게이트는 `config::load_from_path` 와
`config::load` 양쪽 안에서 실행되고, 두 함수의 프로덕션 호출부는 **각각 20곳과 10곳**이며 여기에
`discord::settings::write` 의 직접 호출 1곳을 더해 **총 31곳**이다
(`config_live_reload::reload_from_path` 은 그 20곳 중 하나일 뿐이다. 재현:
`git grep -n 'load_from_path\|config::load()'` 후 `#[cfg(test)]` 경계로 분류).
즉 거부는 직전 스냅샷 유지에 그치지 않고 Discord 설정 쓰기(`settings/write.rs:245` — A6가 테스트를
추가한 바로 그 파일)를 실패시키고, voice-config 라우트에 HTTP 500 을 내며, CLI 진입점 4곳을
실패시킨다. 막으려던 miswidened cohort 보다 폭발 반경이 넓다. 부팅은 이 반경 밖이다 —
`config::load_graceful` 은 `validate_config` 를 호출하지 않는다.
거부 경로에 증거가 없었다는 최초 서술은 사실이 아니다: `config_live_reload` 는 `Rejected` 시
경로와 에러 문자열을 WARN 으로 남긴다. 다만 config 재로드 상태는 health 에 전혀 노출되지 않으므로
그 WARN 이 거부 경로의 유일한 통지 수단이고, 클램프 경로에는 그에 대응하는 로그가 A6 이전까지
**아예 없었다**(`effective_cohort_percent` 에 클램프 발동 시에만 찍히는 WARN 1건을 추가해 닫았다).
`cohort::effective_cohort_percent` 가 클램프의 유일한
정의가 되고, `RelayAuthorityRolloutReport` 는 `cohort_percent`(집행값) 옆에
`cohort_percent_configured`(YAML 원문값)와 `cohort_percent_clamped`(둘이 다를 때만 `true`)를
함께 발행한다. 두 조립 지점(standalone `health_api`, registry `health/snapshot`) 모두 detail
게이트 뒤에서 같은 producer를 전달하므로 새 필드도 detail 전용이다. 도달 가능한 오타 구간은
`u8` 파싱이 `256+` 를 거르므로 여전히 `101..=255` 다.

**2번(mixed-version whole-config rewrite) — 이미 닫혀 있었다. A6는 계약만 핀으로 고정했다.**
이 항목이 지목한 `persist_bot_auth_to_yaml_checked` 의 `serde_yaml::to_string(&Config)` 전체
재직렬화는 PR #5803(이슈 #5750, main `2836b954f8`)이 `patch_bot_settings_yaml` 로 교체하면서
사라졌다 — 원본 문서를 `serde_yaml::Value` 로 파싱한 뒤 소유 키만 patch하므로 typed `Config` 가
모르는 키는 원문 그대로 남는다. 즉 **unknown-YAML 보존(코드 경로)** 이 이미 채택된 상태이고,
mixed-version 금지 문서 계약은 필요 없다. 다만 그 PR이 남긴 회귀 테스트
(`bot_settings_write_back_preserves_unowned_document_keys`)는 **최상위 미모델 섹션** 모양만
단언했고, 이 항목이 실제로 위협하는 모양 — 모델링된 섹션(`runtime`) **안쪽**의, 구 바이너리가
파싱하고 버리는 신규 키 — 은 단언되지 않았다. A6는 프로덕션 코드를 바꾸지 않고
`bot_settings_write_back_preserves_unknown_keys_inside_modelled_sections` 하나로 그 모양을
고정했다. 잔여는 이 항목 밖이며 이미 별도로 기록돼 있다: whole-`Config` `save_to_path` writer
는 A6 당시 **프로덕션 8곳**이었다. `server/routes/voice_config.rs:151`·`server/routes/agents_crud.rs`·
`server/routes/agents_setup.rs:530`·`services/discord_config_audit.rs` (`write_runtime_config`)·
`runtime_layout/config_merge.rs:38` (삭제됨)·`cli/migrate/apply.rs:638` (삭제됨)·
`services/onboarding/mod.rs:1331`·`services/onboarding/mod.rs:1805`.
이전 기록의 "4곳"은 뒤 4곳을 누락한 과소 계수였다(`onboarding/mod.rs` 의 두 곳은 같은 파일의
`#[cfg(test)]` 블록이 1180-1214·1236-1259·2916-2930 로 모두 작아 프로덕션 함수
`write_agentdesk_discord_config`·`write_agentdesk_channel_bindings` 안에 있다). 재현:
`git grep -n 'save_to_path' -- src/` 후 `#[cfg(test)]` 경계로 분류하고 정의 1행을 뺀다.
PR #5803이 이 writer 들을 명시적으로 유예했고 이슈 #5750 코멘트 5593859378이 후속으로 들고 있다.


## PR #5927 — cooperative cancel → same-turn successor (review candidate, 2026-09-15)

Based on main `23eb9bba132ad71f0336645705ab8597a59d1c1c`; this entry describes only this PR, not a later-main census or completion of #5071/#5464.

- Replaces cooperative-cancel loss of watcher-local original source/parser/body with [T3 이전 cancel handoff](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/cancel_handoff.rs) custody on the existing channel relay coordinate. A matching replacement consumes it before polling, including already-parsed terminal EOF, without replaying the exact terminal ACK.
- Removes monitor finalization merely because its watcher was cooperatively cancelled. Pure shutdown retains its previous behavior. Delivery/completion/progress remain guarded by the existing original turn nonce, opened-file, generation/reset, watcher incarnation and receipt/lease checks.
- Adds continuation wiring; **no legacy delivery authority is replaced or approved for T6 removal**. Existing terminal and no-transport settlement decisions remain.
- Process-local, captured original episode/source only. In the Enforce cohort, a genuinely absent inflight projection may resume from the original captured row/nonce/source; it must not recreate a row or infer identity from the successor. Corrupt/unreadable or foreign rows and replaced sources cannot acquire that capsule and remain retained without a detached drain. Hard process loss, all outer-loop cancellation edges and live daemon acceptance remain outside this slice; this is not a crash-durable store or receipt.
- Rowless delivery reuses the existing sink, source/destination receipt and lease gates. Captured immutable episode metadata is not send permission. Original actor completion goes through the existing finalizer only after an exact matching receipt; an ACK high-watermark alone cannot release the actor, and stale completion cannot release its successor.
- Native tests cover two successive cancellations and immediate re-cancellation before polling, body/native decoder carry, incomplete JSON/UTF-8, no-new-append EOF, source replacement and admission-fence rejection, one visible body, and rowless exact receipt -> original actor release -> next input. These are injected collector/sink tests, not latest-binary live daemon acceptance. New destructive-call baseline sites are test fixtures only.
