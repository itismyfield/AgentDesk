# TmuxSession
<!-- doc-path-refs: removed src/services/discord/inflight/clear_store/herdr_row_end.rs src/services/discord/inflight/removal/boot_reaper.rs src/services/discord/recovery_engine/restart_notice.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs src/services/discord/recovery_engine/restore_inflight/host_probe_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/routing_orphan.rs -->

The [#8125 API-thread join projection](../input-single-path/thread-ingress.report.md) adds authorization before the cold/warm launch boundary. The historical model and its known violations below remain unchanged; Herdr parent policy and child readiness belong to #8118.

Model written against AgentDesk `origin/main` `e8d94425a04867279ced4ec967e9d93df0d7ec0a` (2026-10-30). Counterexamples were replayed against the code; see `../README.md` for dispositions.

TLC reached 400 states and 820 steps. The chart draws 13 states and 24 arrows.
The chart does not draw 395 steps that stay in one chart state.
The view hides 64 steps, so the chart does not draw them.

## RowOnlyWithTurn breaks
The shortest path has 7 steps:
0. Idle
1. a message arrives: Idle
2. a message starts a turn: Turn starting
3. the server crashes: Server down, turn row on disk
4. the server boots: Restarting, turn row not picked up
5. the recovery probe fails, so the row is left: Restarting, turn row not picked up
6. watcher restore has nothing to do: Restarting, turn row not picked up
7. intake opens: Open, a turn row names a missing session

## RowNamesSession breaks
The shortest path has 7 steps:
0. Idle
1. a message arrives: Idle
2. a message starts a turn: Turn starting
3. the server crashes: Server down, turn row on disk
4. the server boots: Restarting, turn row not picked up
5. the recovery probe fails, so the row is left: Restarting, turn row not picked up
6. watcher restore has nothing to do: Restarting, turn row not picked up
7. intake opens: Open, a turn row names a missing session

## NoDeadlock breaks
The shortest path has 8 steps:
0. Idle
1. a message arrives: Idle
2. a message starts a turn: Turn starting
3. the server crashes: Server down, turn row on disk
4. the server boots: Restarting, turn row not picked up
5. the recovery probe fails, so the row is left: Restarting, turn row not picked up
6. a message arrives: Restarting, turn row not picked up
7. watcher restore has nothing to do: Restarting, turn row not picked up
8. intake opens: Open, a turn row names a missing session

## Rules that hold
PromptOnlyToLiveSession

## Namespace socket absence (code base 75726b3b1d)

`TmuxSocketBoot.tla` specializes the T-A/T-B boot path to a retained row and one waiting
input. It enumerates local/mini/WSL ownership and namespace-missing/other-path/permission/
transient/present observations. The fixed cfg sets `SocketMissingIsMissing = TRUE`.
The before cfg, retained in the implementation evidence, sets it to FALSE.

TLC 1.7.4 / Java 21, direct TLC (no Node rendering), 2026-11-04:

| Rule | Before | Fixed |
|---|---|---|
| LocalMissingUnblocked | counterexample | holds |
| ForeignProtected | holds | holds |
| LiveProtected | holds | holds |
| UncertainProtected | holds | holds |
| NoDuplicateAdmission | holds | holds |

Before: down with local row and missing namespace socket -> Boot -> Restore keeps the row
because the classifier reports ProbeFailed -> Watchers -> OpenIntake admits zero inputs.
Fixed: Restore confirms Missing, the existing missing-session disposition removes the old
row, and OpenIntake admits that input once. Fixed TLC explored 75 distinct states / 90
states generated. The complete statechart checker passed all 21 configs against expected.tsv.

Code replay (line numbers are at the base above):

1. The durable row survives the boot reaper's allowed restart-generation window
   (`inflight/removal/boot_reaper.rs:144-162`). The model starts with that retained row.
2. `platform/tmux.rs:109-121` used to classify tmux's socket ENOENT text as ProbeFailed.
   `session_inventory.rs:340-356` already checks the reported namespace path and lstat.
3. For a host-aware turn, `restart_execution_alive` in `src/services/discord/recovery_engine.rs` returns no observation on ProbeFailed;
   `restore_inflight_states` continues without retiring the row.
4. `runtime_bootstrap/recovery_flush.rs:128` opens intake after the restore passes.
    `create_new_under_lock` in `inflight/save_store.rs` refuses a new turn while the old row still exists.
5. With confirmed Missing, the existing `restore_inflight.rs:1563-1625` missing-session
   notice/disposition runs before intake opens. No new deletion or kill authority is modeled.

The broad TmuxSession model still reports RowOnlyWithTurn, RowNamesSession and NoDeadlock:
its general RestoreDefer also covers real transport failures and kept host guards. Those
are intentionally not reclassified as absence. T-C (the FIFO race) is unchanged. The new
specialized model closes only the namespace-confirmed socket-absence counterexample;
it does not claim every possible deferred restore is fixed.

## 5분 유휴 정리

`TmuxSession.tla`의 `IdleCleanupSpec`은 앞에 있는 지원 거절 행, 사전 분류를 통과한 행과 실행 직전 증명 실패, 기한 경과 후 커서 재개를 모델링한다. TLC가 418개 상태와 882개 전이를 검사했다. 재증명 실패 전이에서 종료 집합의 증가량은 0이다. 분류 전용 HTTP 요청은 종료 집합과 스캔 커서를 바꾸지 않는다.

```mermaid
stateDiagram-v2
    [*] --> 대기
    대기 --> 분류: 5분 tick에서 커서 다음 행 읽기
    분류 --> 대기: 지원 거절 행 소비
    분류 --> 제출가능: 실행 노드가 호스트 지원 확인
    분류 --> 대기: 조회나 분류 중 기한 경과
    제출가능 --> 대기: 제출 전 기한 경과
    제출가능 --> 실행: 커서 기록 후 종료 요청
    대기 --> 조회응답: HTTP 후보 조회
    조회응답 --> 대기
    대기 --> 실행: HTTP 종료 요청
    실행 --> 처리중: 제출 후 스캔 기한 경과
    실행 --> 보존: 소유권·호스트·활동 재증명 실패
    처리중 --> 보존: 재증명 실패
    실행 --> 종료: 재증명 통과
    처리중 --> 종료: 재증명 통과
    보존 --> 대기
    종료 --> 대기
```

### 진입점과 전이 좌표

| 진입점 | 전이 | 코드 |
| --- | --- | --- |
| 리더 5분 tick | 소유 노드 사전 조회 → 원시 페이지 → 실행 노드 분류 | `src/server/maintenance_tick.rs:130`, `src/server/maintenance_tick.rs`, `src/server/maintenance_tick.rs:252`, `src/services/dispatched_sessions/idle_candidates.rs:257`, `src/services/dispatched_sessions/idle_candidates.rs:265`, `src/services/dispatched_sessions/idle_candidates.rs:271` |
| 리더 5분 tick | 지원 거절 행은 소비만 함 → 지원 행에 후보 예산 적용 → 종료 요청 | `src/services/dispatched_sessions/idle_candidates.rs:280`, `src/services/dispatched_sessions/idle_candidates.rs:284`, `src/services/dispatched_sessions/idle_candidates.rs:288`, `src/services/dispatched_sessions/idle_candidates.rs:303` |
| 리더 5분 tick | 제출 전 기한 경과는 이전 커서를 유지하고, 제출 후 기한 경과는 제출한 행 다음부터 재개. 스캔 소진 시 커서 초기화 | `src/services/dispatched_sessions/idle_candidates.rs:232`, `src/services/dispatched_sessions/idle_candidates.rs:265`, `src/services/dispatched_sessions/idle_candidates.rs:276`, `src/services/dispatched_sessions/idle_candidates.rs:280`, `src/services/dispatched_sessions/idle_candidates.rs:325` |
| `POST /api/sessions/idle-cleanup-candidates` | 후보 분류 전용. 원격 소유 노드로 전달한 요청도 같은 입구에서 수신자 fence 확인 | `src/server/routes/domains/runtime.rs:88`, `src/server/routes/dispatched_sessions.rs:133`, `src/services/dispatched_sessions/idle_candidates.rs:87`, `src/services/dispatched_sessions/idle_candidates.rs:160`, `src/services/dispatched_sessions/idle_candidates.rs:173` |
| `POST /api/sessions/{session_key}/kill-tmux` 및 tick 내부 종료 요청 | 현재 소유자 조회 → 신뢰된 실행 노드에 전달 또는 수신자 fence 확인 → 호스트 재확인 → 로컬 활동 재증명 → 종료 또는 보존 | `src/server/routes/domains/runtime.rs:84`, `src/server/routes/dispatched_sessions.rs:145`, `src/services/dispatched_sessions/tmux_cleanup.rs:44`, `src/services/dispatched_sessions/tmux_cleanup.rs:94`, `src/services/dispatched_sessions/tmux_cleanup.rs:132`, `src/services/dispatched_sessions/tmux_cleanup.rs:308`, `src/services/session_host/idle_cleanup.rs:39` |

### 호스트별 구현

| 호스트 | `idle_cleanup_support` | `cleanup_idle` |
| --- | --- | --- |
| tmux | 현재 실행 노드에서 DB 행, 별칭과 마커 판정 통과 시 지원 | 현재 소유권과 활동 재검증을 통과하고 로컬 소스 권한 아래서 증명이 성립할 때만 닫음 |
| Herdr | 저장 레코드 또는 호스트 마커에서 감지하고 지원 거절. 후보 예산과 종료 대상에서 제외 | 지원 거절. 종료 요청이 직접 들어와도 보존 |
| 프로세스 또는 분류 불명 | 지원 거절. 후보 예산과 종료 대상에서 제외 | 실행 경계에서도 거절 |

스캔과 종료 직전 검증에 시작 시 읽은 공용 유휴 기준을 전달한다. 기본값은 6시간이다. SQL은 저장된 hosted 행, 스레드 및 사전 조회에서 탈락한 소유자를 원시 페이지의 `LIMIT 64` 전에 제외한다. 파일 마커나 별칭으로만 식별되는 행은 실행 노드 분류에서 거절하므로 지원 후보 50개와 종료 시도 3개에 들지 않는다. 시험 `native_idle_tick_skips_unsupported_before_budget_pg`는 오래된 Herdr 마커, 소유 불명 행과 스레드가 앞에 있어도 8시간 설정에서 7시간 유휴 세션을 보존하고, 기본값을 적용한 다음 tick에서 해당 세션만 한 번 닫는지 확인한다. 기존 `kill_tmux_route_checks_the_host_before_any_probe_or_write_pg`는 사전 분류 뒤 호스트나 소유권이 바뀌는 경우를 검증한다.

모델은 3개 행, 실행 요청 1개와 커서를 다룬다. SQL 페이지 크기, 숫자 예산, 원격 네트워크 지연 및 프로세스 중단 후 재시작은 모델 범위 밖이다. 차트에서 마지막 행을 소비한 뒤 커서를 처음으로 되감는 대기 상태의 자기 전이를 생략했다.

재현 명령은 `docs/statecharts/session-lifecycle`에서 실행한다.

```sh
~/.codex/skills/statechart/scripts/statechart TmuxSession.tla --config TmuxSessionIdleCleanup.cfg --out "$(mktemp -d)/idle-cleanup"
```

## #8339 agy 프로세스 턴의 재시작 정산

Discord에서 시작한 agy 프로세스 턴은 재부착할 tmux 세션이 없다. [TmuxSession](TmuxSession.tla)의 행 보존과 제거 전이에 대응시킨다. 공지는 [I7651Restart](../input-single-path/I7651Restart.tla)의 `source = "boot"`에 대응한다. 기록된 ACP 실행은 `receipt_settle.rs:362`와 `inflight/process_driver_start.rs:34–44`에서 이 경로와 분리한다. 아래 제품 경로는 별도 표기가 없으면 `src/services/discord/` 기준이다.

| 상황 | 모델 전이 | 코드와 관측 결과 |
| --- | --- | --- |
| 진행 중 재시작 | `Crash → Boot` (TmuxSession 125, 132) | `runtime_bootstrap/spawns.rs:281–290,460–473`에서 drain을 표시한다. `recovery_engine/restart_notice.rs:65–70`에서 이전 세대인지 확인한다. |
| 라우팅 재검사 | `RestoreDefer` (167) 또는 `RestoreMissing` (155) | `recovery_engine/routing_orphan.rs:45–69`, `recovery_engine/restore_inflight.rs:288–298`에서 다른 봇이 인수할 수 있는 ChannelNotAllowed·AgentMismatch는 보존한다. 현재 봇 소유와 ProviderMismatch 고아는 같은 정산을 거친다. |
| 실패 영수증 기록 직후 중단 | `Crash → Boot`에서 행은 계속 held | `recovery_engine/restart_notice.rs:74–81`에서 기록에 실패하면 행을 보존한다. 기록 후 예약 전에 중단되면 다음 복구가 같은 턴 ID로 다시 기록한다. `src/db/turns.rs:284–320`은 최초 결과를 유지한다. |
| 공지 예약 직후 중단 | `RecoverNotice → Prepare` 이후 `Create` 또는 `MissBeforeCreate`, 결과 미확인 시 `GiveUp` (I7651Restart 40–84) | `recovery_engine/restart_notice.rs:28–54`, `src/services/tui_o/store/restart_notice.rs:87–116`에서 채널·제공자·턴 nonce·생성 세대로 한 번만 예약한다. 예약이 남으면 재부팅해도 재전송하지 않는다. POST 전 중단이나 응답 유실 시 보이는 공지는 0~1회다. |
| 제거 직전에 다른 세대 행으로 교체 | `RestoreDefer`의 행 보존 결과 (167) | `inflight/clear_store/herdr_row_end.rs:14–44`에서 잠금 아래 nonce·저장 세대·실행 식별자·현재 세대를 재검사한다. 교체된 행은 남고 `recovery_engine/restart_notice.rs:83–87`에서 반환하므로 후속 턴의 입력 소유권을 닫지 않는다. |
| 동일 행 제거와 다음 복구 | `RestoreMissing → Crash → Boot → RestoreNoRow` (155, 125, 132, 173) | `recovery_engine/restart_notice.rs:83–107`에서 행 제거 성공 뒤 중단 턴의 `turn_finished(failed)`를 내고 입력 소유자에게 종료를 알린다. 다음 복구에는 처리할 행이 없다. |

모델은 PG 영수증과 행 교체를 개별 상태로 추적하지 않는다. 표의 중단 지점은 코드 순서와 모델의 행 상태를 대조한 것이다. 영구 예약은 `Reboot`(91)가 재시도를 허용하는 prepared 상태보다 강한 제약으로, 전송 여부가 불확실한 상태로 취급한다. `NoticeAtMostOnce`(239)는 실제 수신을 보장하지 않는다. 행 제거와 종료 이벤트 사이에 프로세스가 다시 중단되면 영수증은 남지만 이벤트가 생략될 수 있다.

`recovery_engine/restore_inflight/host_probe_tests.rs`의 `agy_drain_restart_closes_the_turn_once_without_posting_partial_output_pg`가 일반 채널·스레드·바인딩 해제 후 다른 봇의 보존과 고아 정산을 확인한다. 행 교체 검사는 `the_exact_clear_removes_only_the_turn_the_pass_read`가 담당한다.
