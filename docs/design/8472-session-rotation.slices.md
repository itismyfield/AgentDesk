# #8472 세션 회전 구현 조각

<!-- doc-path-refs: proposed services/transcript_rotation/request.rs services/transcript_rotation/machine.rs services/transcript_rotation/admission.rs services/transcript_rotation/recovery.rs -->

기준 `59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2`. 설계 4판의 제품 착지 순서와 수용 시험 목록이다. [0단계 상태 차트와 TLC 결과](../statecharts/session-rotation/session-rotation.report.md)

## P2-2 제품 범위 결정

현행 지원 호스트가 확인되지 않아 자동 회전 활성화와 실물 종료 adapter 구현을 이번 착지 범위에서 제외한다.

| 조합 | 확인한 구현과 설정 |
|---|---|
| 공통 계약 | `InteractiveSessionHost`에는 일반 송신, 종료 warrant, 읽기 전용 recover가 있다. `HostCapabilities`에는 회전 종료 receipt, 효과 ID별 조회·취소, FreshExact seed의 지원 항목이 없다. [traits.rs:9–57](../../src/services/session_host/traits.rs#L9-L57) · [model.rs:124–133](../../src/services/session_host/model.rs#L124-L133) |
| Herdr | `send_line`은 pane ID·본문·키를 보낸다. 요청에 효과 ID·조회·취소 표식이 없다. 읽기 전용 host registry와 일반 Claude turn·운영 pane close 스위치도 이 증거를 제공하지 않는다. [herdr_gate.rs:632–644](../../src/services/session_host/herdr_gate.rs#L632-L644) · [herdr/model.rs:246–283](../../src/services/session_host/herdr/model.rs#L246-L283) · [herdr_registry.rs:60–91](../../src/services/session_host/herdr_registry.rs#L60-L91) · [runtime_settings.rs:93–106](../../src/config/runtime_settings.rs#L93-L106) |
| tmux | 협조 종료 경로는 literal과 Enter를 따로 적용하고 종료를 관측한다. `send-keys`의 프로세스 결과로는 CLI 수락, native draft 경합, 늦은 효과의 폐쇄를 판정할 수 없다. [session_handoff.rs:53–95](../../src/services/claude/session_handoff.rs#L53-L95) · [tmux_host.rs:206–215](../../src/services/session_host/tmux_host.rs#L206-L215) · [platform/tmux.rs:494–522](../../src/services/platform/tmux.rs#L494-L522) |
| Process·Claude launch | Process host는 terminal 입력 능력이 없다. 현재 Claude TUI launch config에는 첫 user prompt를 정확한 launch·seed 효과에 연결하는 옵션이 없다. 소프트 상한 설정은 API 시작 조건이다. [process_host.rs:21–34](../../src/services/session_host/process_host.rs#L21-L34) · [session.rs:297–310](../../src/services/claude_tui/session.rs#L297-L310) · [runtime_settings.rs:28–30](../../src/config/runtime_settings.rs#L28-L30) |

후속 활성화 판단에는 한 조합에서 효과 ID별 종료 정산·native 경합·동일 실행 기동 복구·첫 seed 기록을 입증한 수용 증거가 필요하다. 공통 machine·recovery는 `InteractiveSessionHost`와 capabilities만 읽는다. 설정이 꺼진 상태에 active intent가 없으면 회전용 잠금·IO·PG 소진이 0이다. 복원된 active intent는 설정과 관계없이 정산한다. 기존 제어와 입력 Owner를 재사용한다.

## 조각 표

줄수는 시험·문서·모형을 제외한 제품 코드 **추가와 삭제의 합** 추정이다. 각 행은 400줄을 상한으로 한다. 파일은 `src/` 기준이며 마이그레이션과 문서는 저장소 루트 기준이다. ①–⑥은 [시험 정책](../agent-maintenance/test-policy.md)의 범주다. P0의 개별 TLC cfg 범주는 결과표에 있다.

| 조각 | DoD | RED 시험 | 파일 | 예상 줄수 | 순서 |
|---|---|---|---|---:|---|
| P0 모형·지원 판정 | 설계 4판의 상태 차트, 대조·witness cfg, TLC 실제 결과, 호스트 근거. | ⑥ `AskPermitRecreated.cfg` 외 결과표의 cfg | `docs/statecharts/{session-rotation/,expected.tsv,index.d/760-session-rotation.md}`, 이 문서 | 0 | 0 |
| P1a Owner 영속 형식 | 기존 snapshot·receipt 로드. Old/New UUID·nonce, 효과 ID, control·due를 왕복 복원. 설정 off·active 없음에서 회전 IO 0. | ② `rotation_snapshot_restores_exact_effects` | `services/turn_orchestrator/queued_head/{v2.rs,v2_types/rotation.rs,v2/rotation.rs}` | 220–320 | 1 · P0 |
| P1b 요청 3단계 | PG consume, Owner commit, 휘발 permit 송신. PG-only·Owner-only crash에서 송신 0, 송신 후 재부팅에서 재송신 0, 래치 유지. | ② `rotation_request_send_is_at_most_once_across_boot` | `db/transcript_rotation_requests.rs`, `services/turn_orchestrator/queued_head/v2/rotation.rs`, `services/transcript_rotation/request.rs` | 180–275 | 2 · P1a |
| P2 전사와 출력 | `services/mod.rs:138`의 `#[cfg(test)]`를 걷어 `transcript_rotation`을 운영 빌드에 넣고 `rotation_tests`만 시험 전용으로 둔다. 해당 Old source의 fresh captured와 부채 0을 모두 검증. Old 종료 뒤 tail과 ACK 유실·재시작·bind에서 같은 piece custody 유지. | ② `rotation_waits_for_fresh_final_capture`<br>② `rotation_output_replay_keeps_piece_identity` | `services/mod.rs`, `services/transcript_rotation/{eligibility.rs,schedules.rs,drain.rs}`, `services/tui_o/writer/{host.rs,restart_end.rs}` | 235–350 | 3 · P1b |
| P5a DB 선택 사건 | revision/event 및 active op·owner 컬럼. 명시적 같은 값 선택은 새 event, heartbeat는 revision 유지. marker claim·삭제는 같은 op·owner에서만 성공. | ③ `rotation_selector_revision_and_marker_are_conditional` | `migrations/postgres/<next>_rotation_selector.sql`, `db/dispatched_sessions/{rotation_selector.rs,rebind_override.rs}`, `db/dispatched_sessions.rs` | 210–330 | 4 · P1b |
| P5b 선택·publication | query 후 캐시 반영, CAS false의 네 결과, exact 자기 SessionStart·receipt. 늦은 native finalizer를 해당 nonce·captured selector revision·active op로 제한해 marker 해제 뒤에도 New·외부 선택 보존. 자기 게시 뒤 seed 확정 실패면 New 정리 후 자기 event 조건부로 Old 복원, 그 결과·receipt 확인 전 장벽 해제 0. | ① `late_rotation_completion_preserves_user_selector`<br>② `rotation_publish_recovers_only_its_own_receipt`<br>② `rotation_seed_failure_after_self_publish_restores_old_selector` (rollback의 PG 성공·Owner 기록 전 crash 포함) | `services/discord/tui_prompt_relay/session_rotation_settle/selector.rs`, `services/discord/turn_finalizer/native_completion.rs`, `services/session_resume.rs`, `services/discord/{adk_session_selector.rs,recovery_engine/manual_rebind/mod.rs}` | 265–390 | 5 · P5a |
| P3 호스트 계약 | capabilities·효과별 정산 결과·사전 manifest 계약 정의. capability 미입증이면 consume·barrier 0. 지원 계약 fixture에서 FreshExact UUID·nonce·seed 원문 보존. | ⑥ `interactive_host_rotation_rejects_unverified_capabilities`<br>⑤ `fresh_exact_manifest_preserves_initial_prompt` | `services/session_host/{traits.rs,model.rs,create.rs}`, `services/claude/tui_session_launch/prepared.rs`, `services/claude_tui/session.rs` | 255–385 | 6 · P1a, P0 지원 판정 |
| P4 공통 효과 정산 | 계약 fixture로 미적용의 늦은 효과 차단, Old 종료 앞 New 기동 0, seed 불명 뒤 재기동 0, 실패한 New의 exact cleanup 검증. 발행된 종료 효과는 수신자가 같은 효과 ID를 닫았다는 조회 결과로만 취소 확정(native draft 관측이나 Owner 자신의 기록은 증거 아님). | ⑥ `rotation_settles_exact_effects_across_lost_replies` | `services/transcript_rotation/{mod.rs,machine.rs,effects.rs}`, `services/session_host/recover.rs` | 260–390 | 7 · P2 출력, P3, P5b |
| P6a direct admission | 같은 composer 임계 구간에서 exact target·revision·incarnation 재확인과 송신. loading·barrier에서 모든 직접 입력 키 0. | ⑤ `rotation_rejects_direct_input_at_mutation_boundary` | `services/claude_tui/{tui_relay.rs,input/submission.rs}`, `services/discord/{commands/tui_passthrough.rs,commands/tui_passthrough/herdr_settings.rs,health/turn_deliver/inject.rs,health/turn_deliver/inject/herdr.rs}` | 170–260 | 8 · P4 |
| P6b KE 동기 브리지 | rquickjs 동기 `Function` 안의 실제 send에 같은 admission 적용. async 락·Owner RPC를 함수 안에서 블로킹하지 않고, 기존 mutation 임계 구간 안에서 New seed 전 키 0. KE kill은 기존 종료 제어로 전달. | ⑤ `sync_ke_send_command_obeys_rotation_admission` | `engine/ops/exec_ops.rs`, `services/transcript_rotation/admission.rs` | 105–180 | 9 · P6a |
| P7a 부팅·marker | 입력 없는 채널도 기존 catalog에서 복구, Old/New·효과 ID 복원 후 일반 wake, terminal commit·teardown 뒤 PG marker를 같은 op·owner 조건으로 해제. release 각 지점 crash 후 marker 정산 계속. | ② `rotation_without_queue_recovers_and_releases_pg_marker` | `services/turn_orchestrator/pending_queue_persistence/queued_recovery.rs`, `services/discord/queue_io/input_owner/{drive.rs,recovery.rs}`, `services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs`, `services/discord/runtime_bootstrap/queued_recovery.rs`, `services/transcript_rotation/recovery.rs` | 250–380 | 10 · P4, P5a, P6b |
| P7b 제어·custody | clear begin·Owner 취소·exact teardown 분리. stop·대기 취소의 기존 의미 보존. 늦은 결과는 cleanup 증거, grant와 새 효과 0. | ② `rotation_clear_owns_inflight_effect_cleanup` | `services/discord/commands/{control.rs,control/clear_teardown.rs,stop.rs}`, `services/turn_orchestrator/queued_head/v2/clear.rs`, `services/herdr_launch/clear_epoch.rs` | 205–320 | 11 · P7a |
| P7c 종료·restart 연동 | 기존 exact terminate·force-kill 결과로만 진행 중 효과 정산. restart reset의 정산 뒤 기존 seed에 별도 권한 부여. | ② `terminate_and_restart_preserve_rotation_effect_authority` | `server/routes/herdr_terminate.rs`, `services/discord/{herdr_terminate.rs,commands/restart.rs,commands/restart/herdr.rs,queue_io/input_owner/restart_seed.rs}`, `services/dispatched_sessions/force_kill.rs`, `services/discord/tmux_watcher/terminal_abort_exits.rs` | 155–240 | 12 · P7b |
| P8a 완료 경계 | detach 전 exact origin·정상 완료 증거 보존. Ordinary release 성공에서만 후보 생성, Owner가 다시 자격 판정. | ⑥ `only_normal_ordinary_completion_wakes_rotation_candidate` | `services/{mod.rs,turn_orchestrator.rs}`, `services/turn_orchestrator/{episode_identity.rs,policy_close.rs,witnessed_release.rs}`, `services/discord/queue_io/input_owner/origin.rs` | 145–230 | 13 · P7c |
| P8b 비활성 통합 | 저장 전용 API receipt와 off 기본 경로 유지. 계약 fixture에서 요청·seed·selector·기존 dedupe 안내를 통합 수용하고 active 중 compact 억제. | ⑥ `rotation_contract_preserves_input_output_and_handoff_receipt` | `server/routes/transcript_rotation.rs`, `services/discord/queue_io/input_owner/notice.rs`, `services/claude_compact_trigger.rs`, `services/transcript_rotation/mod.rs` | 120–205 | 14 · P8a |

동일 Owner·DB 파일을 수정하는 작업은 표 순서로 적용한다. RED 이름은 각 조각의 수용 기준이며 실제 시험은 해당 조각에서 기존 테스트 모듈과 fixture에 추가하거나 확장한다. P4의 수용 시험은 계약 fixture에 한정한다. 외부 프로토콜·CLI 또는 제품 활성화 변경량은 위 추정에 들어 있지 않다.

## P1b 요청 계약 대조

코드 좌표는 저장소 루트 기준이다. 계약 fixture가 `prepare`, `send`, `recover`를 직접 호출한다. `src/services/mod.rs:137–138`에서 요청 모듈을 시험 빌드에만 포함한다. 관측 계약은 Old 실행의 UUID·nonce, 행 ID, 선택 revision, 제어 revision, 현재 시각을 제공한다. 입력 권한이 닫히면 관측값이 없다. 호출자는 실시간 권한 변경을 동기 송신 경계와 직렬화한다.

모형은 Owner 커밋과 송신에서도 `AskEligible` 전체를 요구한다. fixture의 준비 경로는 자격 및 예약 inventory를 PG 대기 전에 한 번 확인하고, 커밋과 송신 경계에서 Old 실행·선택·제어 권한과 마감을 확인한다. 송신 직전에는 Owner 유휴 상태도 확인한다. fixture는 PG 대기 동안 같은 Owner를 빌린다. 운영 mailbox의 `v2_request`는 동기 클로저이므로 후속 배선에서 사전 검사, PG 대기, Owner 재진입·커밋, 송신을 나누고 재진입 시 Owner 신원과 최신 가드를 확인해야 한다. [Owner actor](../../src/services/turn_orchestrator/queued_head/v2/actor.rs#L86)

| 모형 전이 | P1b 코드 좌표와 동작 |
|---|---|
| `Reserve` (SessionRotation.tla:96) | `src/services/transcript_rotation/request.rs:22–59`에서 설정, Owner 유휴, 자격, 예약 및 Old 신원을 확인한다. |
| `AskConsume` (SessionRotation.tla:101) | `src/services/transcript_rotation/request.rs:61–74` → `src/db/transcript_rotation_requests.rs:13–33`. 유일 키의 INSERT가 해당 op를 반환하면 이 호출이 기회를 소진했다. |
| `AskOwnerCommit`, `AskOwnerFailed` (SessionRotation.tla:106,113) | `src/services/transcript_rotation/request.rs:73–79`에서 권한과 마감을 재확인하고 `src/services/turn_orchestrator/queued_head/v2/rotation.rs:185–189` → `src/services/turn_orchestrator/queued_head/v2/commit.rs:17`에서 `MayHaveSent`를 커밋한다. 성공한 호출만 permit을 받는다. |
| `AskSend` (SessionRotation.tla:109) | `src/services/transcript_rotation/request.rs:82–100`에서 permit을 값으로 소비하고 권한을 재확인한 뒤 op와 정확한 Old로 송신 경계를 한 번 호출한다. |
| `Stage`, `Tick`, `AbortPre` (SessionRotation.tla:116,120,123) | `src/services/turn_orchestrator/queued_head/v2/rotation.rs:142,193,225`에서 본문·영수증을 저장하고 기존 영수증 재생을 우선한다. `src/services/transcript_rotation/request.rs:73,92,111–137`에서 권한과 마감을 평가한다. |
| `OwnerClearCommit` (SessionRotation.tla:420) | `src/services/turn_orchestrator/queued_head/v2/clear.rs:171–183,260`에서 배리어 전 요청 ticket을 회수한다. 영수증과 PG 소진 기록은 보존된다. |
| `Crash`, `BootLoad`, `BootReady` (SessionRotation.tla:528,531,548) | fixture가 `src/services/turn_orchestrator/queued_head/v2.rs:190–260`으로 snapshot을 다시 열고 별도로 `src/services/transcript_rotation/request.rs:111–137`을 호출한다. 해당 native UUID에 PG 래치만 있으면 소진으로, 커밋된 유효한 요청은 기존 마감까지 본문 대기로 판정한다. 복구 결과에 송신 권한은 없다. |

| 요청 진입점 | 도달 경로와 처분 |
|---|---|
| 최초 시도 | `src/services/transcript_rotation/request.rs:22`에서 준비하고 `:85`에서 송신한다. 설정 off와 자격 탈락은 PG 접근 전에 끝난다. |
| 중복 시도 | 같은 Owner의 active intent는 `src/services/transcript_rotation/request.rs:37`에서 탈락한다. 다른 Owner·재선택의 동일 UUID는 `src/db/transcript_rotation_requests.rs:23`의 유일 키로 같은 op와 새 op 모두 소진된다. |
| clear | `src/services/discord/commands/control.rs:547,834` → `src/services/turn_orchestrator/queued_head/v2/clear.rs:20,171`. 진행 중 권한 변경은 관측 계약을 통해 검사하며 Owner clear는 열린 요청 ticket을 회수한다. |
| 재시작 | 운영 Owner는 `src/services/turn_orchestrator/queued_head/v2.rs:190`에서 snapshot을 읽는다. 요청 래치 대조는 fixture가 별도로 `src/services/transcript_rotation/request.rs:111`에서 실행한다. `Unspent`는 조회한 UUID의 분류이며, 다른 UUID의 활성 intent가 있으면 준비 단계에서 후보를 거절한다. 기존 상태와 제출 영수증은 `src/services/turn_orchestrator/queued_head/v2/rotation.rs:48,80,100`에서 읽을 수 있다. |

② `rotation_request_send_is_at_most_once_across_boot`는 throwaway PG와 Owner 저장 실패 주입을 사용한다. PG-only와 Owner-only에서 누적 0회, 송신 후 ACK 유실에서 누적 1회, 세 경우 모두 최초 op의 래치 보존을 검사한다.

이 시험은 운영 clear를 호출하지 않는다. clear의 ticket 회수는 snapshot에 배리어 전 요청 attempt가 있을 때 적용된다. 운영 clear의 효과 정산과 custody 시험은 P7b에서 다룬다.

TLC 1.7.4로 `AskCrashFixed.cfg`를 실행해 `NoRepeatedRequest`와 `AskRequiresCommittedOwner`를 포함한 검사를 통과했다(생성 391, 고유 283, 깊이 39). `AskPermitRecreated.cfg`는 깊이 11에서 `BootReady` 뒤 두 번째 `AskSend`로 `NoRepeatedRequest`를 위반했다. [상태 차트와 설계 4판 검증 결과](../statecharts/session-rotation/session-rotation.report.md)

## 리뷰 P2 반영

| 리뷰 | 조각 | 수용 기준 |
|---|---|---|
| P2-1 | P5b | 전수표 C19의 native finalizer와 현재 실행 nonce·선택 revision·active op를 검증한다. |
| P2-2 | P0, P3, P8b | 기준 호스트 근거를 고정하고 capability false·비활성 통합을 수용한다. |
| P2-3 | P6b | KE 동기 실행 문맥에서 실제 mutation과 동일한 임계 구간으로 검증한다. |
| P2-4 | P5a, P7a, P7b | 조건부 marker 해제, terminal commit 뒤 crash 복원, clear teardown 순서를 함께 수용한다. |
| P2-5 | P0, P2 | 리뷰 서술과 달리 `src/services/mod.rs:138–139`에서 `transcript_rotation` 모듈 전체가 `#[cfg(test)]`다(기준·현 main 동일). 설계 §0 서술이 맞다. 운영 배선은 P2 DoD로 둔다. |
