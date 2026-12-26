<!-- doc-path-refs: removed src/services/dispatches/discord_delivery/transport.rs src/services/dispatches/outbox_route.rs -->
# outbound-port: intent → reservation → nonce → 게시 → receipt

모델 `OutboundPort.tla`.
Discord outbound 값 계약(dedup key·결과·receipt·port)을 Discord 모듈 밖으로 옮길 때,
dedup·nonce 권한과 receipt 기록 순서가 그대로인지 확인한다. `Conv`는 dedup key를 어느 쪽 ID로 만드는지만 바꾼다.

## 수동 게시와 종료 인가 회귀

기준 커밋은 `3b25c1357274c2aba954c728dcdf19aa0f99bd42`, 시험 전용 커밋은
`7055d30f88eecca0e633a1c880fdc20cc830cd02`이다. 한 번의 모델 실행은
기본 전달, 한 작업의 두 청크, 세션 종료 중 하나를 고른다. 기본 전달에서는
부모가 다른 두 스레드와 두 요청을 유지한다. 수동 게시는 봇, 실제 대상,
correlation ID, semantic event ID로 구분한 한 작업을 대표한다.
`a`와 `b`는 같은 작업에 제출된 서로 다른 계획이다. 요청자가 명시적으로
재시도할 때만 다음 시도가 시작된다.

### 진입점 전수표

| 범위 | 진입과 합류 지점 |
|---|---|
| CLI send | `src/cli/run.rs`의 `send` → `src/cli/client/transport.rs`의 `post_full` → `POST /api/discord/send` → `src/services/discord/outbound/send_api.rs`의 `handle_send_with_caller` |
| CLI force-kill | `src/cli/run.rs`의 `Commands::ForceKill` → `post_full` (`CLI_MEDIA`) → `POST /api/sessions/{key}/force-kill` → `src/server/routes/dispatched_sessions.rs`의 `force_kill_session` → `LegacyPermit::authorize` |
| CLI send-to-agent | `src/cli/run.rs`의 `Commands::SendToAgent`에서 message와 handoff를 선택한다. 실패는 `src/cli/client/transport.rs`의 `post_full` → `src/domain/agent_handoff.rs`의 `one_line` 또는 공통 렌더러로 간다. 서버 측은 `src/services/discord/agent_handoff.rs`의 `AgentHandoffError`를 공유한다. |
| 채널, 스레드, 내부 발송, 첨부 | `src/services/discord/outbound/send_gate.rs:27,140,180,389` → `manual_delivery/resolved.rs:180,37,112` → `manual_delivery.rs:275,311` |
| DM | `src/services/discord/outbound/send_api.rs:124,163` → `manual_delivery.rs:283,311` |
| 일반 v3, 저장 nonce | `src/services/discord/outbound/delivery.rs:48,67`, `manual_delivery.rs:437`. 수동 인라인은 `manual_delivery.rs:470`에서 이미 취득한 예약을 사용한다. |
| 공통 종료 경로 | `src/server/routes/domains/runtime.rs:84` → `src/server/routes/dispatched_sessions.rs:136` |
| HTTP JSON, 기존 HTTP 전달 | `src/services/dispatched_sessions.rs:406` → `dispatched_sessions/termination.rs` → `src/services/session_forwarding.rs:309` 또는 `src/services/dispatched_sessions/herdr_kill.rs:18`과 기존 legacy 경로 |
| CLI 로컬 및 서명 전달 | `src/cli/run.rs:219` → `src/cli/client/transport.rs:137`. 두 미디어 형식은 `src/services/cluster/node_registry/force_kill.rs:20,21,195` → `src/services/dispatched_sessions/termination.rs`에서 합류한다. |

### 전이와 코드 좌표

아래 표의 게시 파일은 `src/services/discord/outbound/` 기준이다.
종료의 `force_kill.rs`는 `src/services/cluster/node_registry/force_kill.rs`이다.

| 모델 전이 | 코드와 관측값 |
|---|---|
| Init, Restart | `mod.rs:69`, `transport.rs:94`. 프로세스별 빈 예약표로 시작한다. |
| Reserve, Wait | `delivery.rs:89,98`, `transport.rs:111,116,235`. 선점, 완료 재생, 대기와 해제를 구분한다. |
| PostAttempt, Created | `delivery.rs:485`, `transport.rs:39`. nonce 적용은 Discord의 외부 계약으로 가정한다. |
| SendOk, Finish | `delivery.rs:623,642`, `transport.rs:209`. 성공 영수증을 기록한다. |
| SendFail, SendAmbiguous, Release | `delivery.rs:571,660`, `transport.rs:150,214`. HTTP 응답 유실과 생성 실패는 호출자가 구별하지 못할 수 있다. |
| Retry | `delivery.rs:48,571`. 일시 실패를 받은 호출자의 다음 진입이다. |
| ManualReserve | `manual_delivery.rs:376,406`, `transport.rs:116`. 계획 지문을 한 행에 고정한다. |
| ManualPost | `manual_delivery.rs`, `manual_delivery/image_delivery.rs:6`. 확인한 청크를 건너뛴다. |
| ManualReceipt | `manual_delivery.rs`, `transport.rs:201,209`. 게시 응답이 확인돼야 진행하거나 완료한다. |
| ManualRelease | `transport.rs:150,214`. 진행 수와 계획을 남기고 점유만 해제한다. |
| ManualRetry | `manual_delivery.rs:408`, `transport.rs:116,235`. 불일치는 409로 끝나며 `manual_delivery/resolved.rs:119`의 성공 기록에 도달하지 않는다. |
| Entry | `src/services/cluster/node_registry.rs:130`, `node_registry/registration.rs:30`, `force_kill.rs:48,63,216`. 부팅 키와 실제 loopback을 확인한다. HTTP는 별도 진입이다. |
| Forward | `force_kill.rs:292,351,365,369`, `src/services/session_forwarding.rs:583,649`. 현행 owner로 한 번 전달한다. |
| Verify | `force_kill.rs:160,178,235,259`. 두 등록, 기존 인증, 요청 범위와 서명을 검증한다. 모델의 valid는 이 검사의 합성 결과다. |
| Consume, Replay | `force_kill.rs:265,273,274`. 만료 시각 전까지 ID를 보관하고 재사용을 거절한다. |
| Replace | `src/db/dispatched_sessions/termination.rs:54,190`, `src/services/turn_lifecycle.rs:212`, `src/services/discord/health/recovery/stop_judgement.rs:116,129`. 선택, 행 잠금, 실행 직전의 교체를 거절한다. |
| Apply | `src/services/dispatched_sessions/termination.rs`, `src/db/dispatched_sessions/termination.rs` (`LockedExecution::disconnect`). 동일 실행만 갱신하고 기존 retry 경로를 사용한다. |

### 검증 기록

- Before에서 계획 a의 두 영수증 뒤 계획 b가 완료를 재사용해 `NoMixedReceipts`가 깨졌다.
- After의 plain TLC는 692,212개 상태를 생성하고 서로 다른 상태 173,448개를 확인했다. `NoMixedReceipts`, `MismatchNoPost`, `ReuseConfirmed`, `PermitSafety`와 기존 안전성 및 종료 속성이 통과했다. 암호 구현과 실제 네트워크는 모델 범위 밖이다.
- RED에서 workspace check가 통과했다. 진행 중, 부분 확인, 완료 뒤 변경 요청의 응답은 각각 500, 200, 200이었다. 두 번째 요청에서 추가 게시 1회가 발생했다. DM도 바뀐 본문에 기존 영수증을 반환했다.
- 새 시험 `send_to_agent_preserves_structured_errors`는 ① 실제 회귀, ⑤ CLI 외부 계약이다. 두 경로에서 대상, 사용 가능한 채널 종류, Discord 거절 상세가 사라졌다. 공통 오류 대조군은 두 경로 모두 `Error: denied` 한 줄이었다.
- 기존 `manual_chunk_retry_requires_receipts_and_resumes_after_last_ack`과 DM·첨부 시험은 ①②⑤, `force_kill_loopback_requires_full_and_encodes_session_as_one_segment`, `worker_profile_routes_preserve_execution_auth_and_remove_admin_methods`, `e08_force_kill_retires_then_applies_effects_once_pg`, `e08_non_owner_real_forward_once_pg`는 ①④⑤다. RED에서 구 JSON 서버는 성공했고 Runner의 전달 표시는 PG 진입까지 허용했다. 원격 CLI가 Herdr 검사까지 도달했고 구 capability에 1회 전달됐다.
- GREEN에서 `79bb978a10eb8088ebd89e60ef60f473e0d4b4c1`의 workspace lib·tests 검사와 수동 발송 24건, 부팅 등록 1건, CLI 34건, Worker 인가 1건, 기존 tmux 종료 1건이 통과했다. 원격 시험의 7자리 채널 ID는 운영 채널 검증에서 제외됐다. `ca2bb11818def53958eb7f5f450595f5eff1997b`에서 실제 길이의 ID와 운영 키 생성기를 사용해 `e08_` 6건 모두 통과했다. 중복을 뺀 표적 시험은 총 67건이다.
- `send_to_agent_preserves_structured_errors`에서 두 경로 모두 구조화 오류 세 종류와 일반 오류 `Error: denied`를 stderr 한 줄로 출력했고 stdout은 비었으며 종료 코드는 1이었다. `send_offline_exits_once_with_emergency_hint`에서도 서버 부재 시 같은 출력 구분과 종료 코드, 한 줄 장애 안내를 확인했다.
- `manual_chunk_retry_requires_receipts_and_resumes_after_last_ack`에서 계획 변경은 세 시점 모두 409였고 누적 게시 시도는 각각 2, 2, 3회로 유지됐다. 같은 계획은 미확인 두 번째 청크부터 재개했고 다른 작업은 두 청크를 별도로 발송했다. `manual_reservation_replays_first_receipt_before_dm_retry`에서 DM 계획 변경도 409였다.
- `registration_row_carries_one_boot_pg`와 `e08_non_owner_real_forward_once_pg`에서 등록과 전달 경계를 확인했다. 후속 실행으로 바뀌면 409로 거절하고 새 턴을 보존했다. 응답 유실 시 owner의 200과 발급자의 502, 원래 턴 취소와 retry 한 건을 확인했다. `e08_force_kill_retires_then_applies_effects_once_pg`는 CLI의 Herdr 거절과 일반 HTTP 종료를, `key_promotion_current_primary_force_kill_has_physical_effect_pg`는 현재 키와 별칭으로 같은 tmux 세션이 종료됨을 확인했다.
- `src/cli`의 시험을 제외한 제품 줄 수는 분기점 `0bc93c8d441e535ee81febae62b8af1c7f815fc7` 대비 49줄 감소했다. 수리 시작점 대비 transport에서 10줄 늘고 run에서 8줄 줄었다. 수리 전체 `src`는 시험 포함 801줄 늘었다. 부팅 키 등록, 서명 검증과 단일 사용 기록, 동일 실행에 대한 조건부 DB 쓰기가 제품 순증의 주된 이유다.
- [당시 송신 관측 검사](https://github.com/itismyfield/AgentDesk/blob/80fea812a73008c8544e38757c5590600b4c88f3/scripts/check_tui_o_writer_census.py) (removed)에서 확인한 W19 수동 발송 호출은 기존 3곳과 일치했다. 삭제한 선택 필드와 청크 보조 키는 `scripts/crate_split/partition.json`과 `scripts/crate_split/tests/test_vistool.py`의 기대 목록에 없었다.
- 설치본의 실제 봇, 접두, 회신 여부, 턴 시작, 장문과 첨부의 동등성은 별도 E2E 대상이다. 메모리 예약은 프로세스 재시작이나 Discord ACK 유실 구간의 중복 방지를 보장하지 않는다.

## 규칙

- `NoDuplicatePost`: 같은 intent의 Discord 게시는 1번 이하.
- `NoSilentLoss`: 요청이 모두 끝났는데 게시가 없으면 적어도 한 요청이 transient/permanent 실패를 들고 있다.
- `NoSuccessWithoutReceipt`: sent/duplicate는 자기 intent의 실제 게시를 가리킨다.
- `NoPostWithoutReservation`: 모든 게시 시도는 그 key의 예약을 쥔 요청만 한다(nonce가 중복을 가려도 잡는다).
- `EveryRequestSettles`(PROPERTY): 모든 요청이 끝난다.

## 결과 (plain TLC, `scripts/ci/statecharts_tlc.py`)

| cfg | Conv / Nonce / 응답 없는 생성 / 변형 / 재시작 | 깨진 규칙 |
|---|---|---|
| Before | serenity / enforced / 있음 / 계획 미고정 / 1 | NoMixedReceipts |
| After | domain / enforced / 있음 / 계획 고정 / 1 | - |
| AfterInProcess | domain / none / 없음 / 없음 / 0 | - |
| AfterNoNonceAmbiguous | domain / none / 있음 / 없음 / 0 | NoDuplicatePost |
| AfterNoNonceRestart | domain / none / 없음 / 없음 / 1 | NoDuplicatePost |
| LossyKey | lossy / enforced / 있음 / 없음 / 1 | NoSilentLoss, NoSuccessWithoutReceipt |
| RecordBeforePost | domain / enforced / 없음 / 게시 전 기록 / 0 | NoSilentLoss, NoSuccessWithoutReceipt |
| NoReserve | domain / none / 없음 / 예약 생략 / 0 | NoDuplicatePost, NoPostWithoutReservation |
| NoReserveNonce | domain / enforced / 없음 / 예약 생략 / 0 | NoPostWithoutReservation |

`EveryRequestSettles`는 모든 cfg에서 성립한다.
NoNonce 두 cfg는 현재 코드의 알려진 한계다. 메모리 deduper는 재시작·재시도를 넘지 못하고, durable outbox도 게시 뒤 정산 전에 죽거나 응답을 잃으면 같은 안내를 한 번 더 보낼 수 있다. 기본 설정의 outbox 안내에는 nonce가 없다. nonce는 루틴 실패 알림·루틴 입력, headless 이미지 전달, 그리고 `AGENTDESK_HEADLESS_DISCORD_NONCE`를 켠 headless 전달에만 붙는다.
LossyKey는 Serenity ID → 값 ID 변환이 thread parent를 버리면 다른 intent가 남의 receipt를 받는다는 것을 보인다. 변환은 단사여야 한다.

## 모델 밖

- idempotency window 0(`without_idempotency`) 생산자: dedup을 호출자가 맡으며 이번 이동과 무관.
- Discord nonce 재생 창의 시간 한계: 외부 계약이며 이번 이동이 바꾸지 않는다.
- split/compact/파일 fallback·thread parent 재시도: 같은 예약 안의 전송 변형이며 receipt 기록 위치는 같다.
- durable `message_outbox`·delivery_record·receipt_index: 별도 소유자이며 이번 이동이 건드리지 않는다.
- 취소(`CancelToken`): 호출자 의사에 따른 Skip이며 손실 규칙 대상이 아니다.

## caller 흐름 (`OutboundCallerFlow.tla`)

코드 SHA `ae9e46fdfe114591d20bce6abec816c0467f15d4`. routine 로그·이슈 공지·dispatch 완료 요약 caller가 결과를 어떻게 다루는지(재시도·fallback·관측 순서)와,
send가 어느 deduper를 쓰는지를 본다. `Entry`: caller가 공유 deduper를 넘김(이동 전) / adapter port가 묶음(이동 후) / caller가 새 deduper를 만듦(변형).

| 모델 값 | 범위 | 코드 |
|---|---|---|
| routine edit 결과 | ok / transient(→Err) / permanent·missing(→replacement send) / skip(→Err) | `src/services/routines/discord_log.rs:574-622` |
| routine send | window 0(예약 없음), 결과 → Ok/Err | `discord_log.rs:572,626-650` |
| 이슈 공지 send | review_notification(예약), Skip → Err | `src/services/issue_announcements.rs` |
| dispatch 요약 send | review_notification(예약), Duplicate·Skip → Ok(()) | `src/services/dispatches/outbox_route.rs:491-515` |
| 관측 | 매 raw HTTP 시도 begin/result 기록 뒤 반환 | [`outbound::raw_output` L136,153,190-200](https://github.com/itismyfield/AgentDesk/blob/ae9e46fdfe114591d20bce6abec816c0467f15d4/src/services/discord/outbound/raw_output.rs#L136-L200) |

규칙: `ReplacementOnlyAfterAuthoritativeEditFailure`, `ObservedBeforeOutcome`, `NoDuplicatePost`, `OkHasReceipt`, `SettledOutcome`, PROPERTY `EveryRequestSettles`.

| cfg | 깨진 규칙 |
|---|---|
| RoutineBefore / RoutineAfter | - |
| IssueBefore / IssueAfter | - |
| OutboxBefore / OutboxAfter | - |
| RoutineFallbackOnTransient | ReplacementOnlyAfterAuthoritativeEditFailure |
| RoutineObserveAfter | ObservedBeforeOutcome |
| OutboxFreshDeduper | NoDuplicatePost |

dispatch 요약의 Skip→Ok(())는 기존 동작이다. 같은 key의 예약을 쥔 다른 요청이 실패를 들고 재시도 권한을 가진다(`OutboundPort` NoSilentLoss). 모델은 이를 `ok_skip`으로 따로 둔다.
모델 밖: 이슈 공지의 edit는 deduper를 거치지 않는 직접 edit이고 실패를 HTTP 상태와 함께 돌려준다(fallback 없음). routine 로그의 thread 생성·HealthRegistry 경로, durable 재시도 주기는 이번 이동과 무관하다.
