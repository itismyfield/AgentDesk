<!-- doc-path-refs: removed src/server/routes/transcript_rotation.rs src/services/turn_orchestrator/queued_head/v2/rotation.rs src/db/transcript_rotation_requests.rs -->
<!-- doc-path-refs: removed src/db/dispatched_sessions/rebind_override.rs -->
<!-- doc-path-refs: removed src/engine/ops/exec_ops.rs -->
<!-- doc-path-refs: removed src/services/claude/tui_session_launch/prepared.rs src/services/claude_compact_trigger.rs -->
# #8472 세션 회전 모형 검증
<!-- doc-path-refs: removed src/services/claude_tui/tui_relay.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/mod.rs -->

제품 코드 기준 `59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2`, 설계 4판과 독립 리뷰 P0=0·P1=0·P2=5. [상태 차트](session-rotation.chart.mmd) · [구현 조각 및 지원 근거](../../design/8472-session-rotation.slices.md)

현행 host 중 §4의 종료·기동 계약을 충족하는 조합은 확인되지 않았다. 미지원 초기 상태에서 요청·장벽·호스트 효과가 0임을 검사한다. 회전 경로의 GREEN은 지원 계약을 준수하는 가상의 adapter에 한한다.

## 진입점 전수표

좌표는 위 기준 SHA의 파일과 줄이다. 모형의 도메인과 전이는 이 표의 경계에서 만드는 사건을 사용한다. 새 접점의 R29 및 C19의 fence는 제품 조각의 구현 대상이다.

| 설계 ID | 현행 file:line | 모형 상태와 전이 |
|---|---|---|
| R01–R02 | `src/services/transcript_rotation/eligibility.rs:26–44` (removed), `src/services/transcript_rotation/schedules.rs:6–8` (removed) | 자격과 blocker·예약, capture의 요구 범위 |
| R03–R04 | `src/db/transcript_rotation_requests.rs:12–33`, `src/services/turn_orchestrator/queued_head/v2/rotation.rs:176–217` | UUID별 PG 소진 op, 같은 op의 Owner 커밋, 휘발 permit과 실제 송신 횟수 |
| R05–R06 | `src/services/turn_orchestrator/queued_head/v2/rotation.rs:142–169,221–249`, `src/server/routes/transcript_rotation.rs:20–61,71–126` | canonical 제출과 동일 커밋의 본문·receipt. 하나의 digest로 축소 |
| R07–R08 | `src/services/turn_orchestrator/queued_head/v2.rs:433–441,481–495`, `src/services/turn_orchestrator/queued_head/compat.rs:28–49` | 일반 입력 custody와 exact revision·실행·incarnation grant |
| R09–R10 | `src/services/tui_o/writer/host.rs:296–320`, `src/services/tui_o/writer/actor.rs:58–80,573–625` | capture frontier, 관측 단계·source, 부채 0의 결합 |
| R11–R12 | `src/services/tui_o/writer/pieces.rs:46–50,121–132`, `src/services/tui_o/writer/deliver.rs:565–611,753–844` | 동일 source의 구간·occurrence·piece를 인덱스로 고정. 전달 키별 Prepared·외부 생성·ACK/history 분리 |
| R13–R14 | `src/services/tui_o/writer/local_retry.rs:22–49,83–120`, `src/services/tui_o/writer/restart_end.rs:23–45,235–259,454–467` | 증거 있는 동일 piece 재시도, 최종 경계, Old source 은퇴 |
| R15–R16 | `src/services/claude/session_handoff.rs` (T3 이전 53–107행), `src/services/session_host/herdr_gate.rs:630–644`, `src/services/session_host/herdr/model.rs:246–283` | raw partial·PTY ACK 대조와 지원 계약의 queue·issue·accept·효과별 취소 폐쇄 |
| R17–R18 | `src/services/session_host/create.rs:30–76,173–195`, `src/services/session_host/recover.rs:249–286` | 고정된 New 실행과 launch 효과, recover의 읽기 증거 |
| R19–R20 | `src/services/claude/herdr_turn/pending.rs:15–69,99–116`, `src/services/claude_tui/session.rs:297–310,444–473` | 위치·프로세스 증거·자기 시작·attach·첫 user record의 서로 다른 단계 |
| R21–R22 | `src/services/claude/tui_session_launch/prepared.rs,119–151`, `src/services/claude/herdr_turn/hold_record.rs:93–98`, `src/services/claude/herdr_turn/hold_resolve.rs:154–227` | 사전에 준비한 정확한 실행, 일반 hold와 startup seed 구분 |
| R23–R24 | `src/services/discord/queue_io/input_owner/drive.rs:117–146,164–206`, `src/services/discord/queue_io/input_owner/recovery.rs:8–44,51–63` | active op 단위 due/watch와 빈 큐 정산 |
| R25–R27 | `src/services/turn_orchestrator/pending_queue_persistence/queued_recovery.rs:91–99`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:188–214`, `src/services/discord/runtime_bootstrap/queued_recovery.rs:54–58,335–343` | crash·Owner 로드·catalog 복원·watch 재등록·Ready 순서 |
| R28–R29 | `src/services/discord/queue_io/input_owner/notice.rs:8–35,90–112`, `src/services/discord/queue_io/retained_notice.rs:47`; `services::transcript_rotation`의 machine·recovery·drain 예정 | 안내 intent·enqueue·receipt와 공통 정산 연결 |
| I01–I03 | `src/services/discord/queue_io/input_owner/ingress.rs:398–417,536`, `src/services/discord/queue_io/input_owner/origin.rs:5–17,156–160`, `src/services/discord/queue_io/input_owner/routine.rs,318,362–366` | managed 입력 하나, 요청과 seed에서 일반 grant 분리 |
| I04–I07 | `src/services/claude_tui/tui_relay.rs:249,279`, [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L142-L152), `src/services/discord/commands/tui_passthrough.rs:274,308`, `src/services/discord/commands/tui_passthrough/herdr_settings.rs:186,205–216` | 직접 입력 출처의 TUI·passthrough·설정 키 |
| I08–I11 | `src/services/discord/health/turn_deliver/inject.rs:475,603–645,810–839`, `src/services/discord/health/turn_deliver/inject/herdr.rs:79–114`, `src/engine/ops/exec_ops.rs:464–513`, `src/services/claude_compact_trigger.rs:237–279,382–434` | health·KE 실제 mutation, active gate |
| I12–I16 | `src/services/turn_orchestrator.rs:1569–1623,2338–2393`, `src/services/turn_orchestrator/episode_identity.rs:249–322,410–444,664–693`, `src/services/turn_orchestrator/episode_identity.rs`, [policy_close (묶음 A 기록 L378–411)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/turn_orchestrator/policy_close.rs#L378-L411); I16 사람 pane은 제품 mutation 경계 밖 | eligible Ordinary 완료에서 시작하는 초기 상태, native turn·draft를 외부 사건으로 추가 |
| C01–C04 | `src/services/discord/commands/control.rs:549–664`, `src/services/turn_orchestrator/queued_head/v2/clear.rs:20–88,171–255`, `src/services/discord/commands/control/clear_teardown.rs:75–79,119`, `src/services/herdr_launch/clear_epoch.rs:46,57,152,204` | control gate·Owner 영속 취소·별도 PG 쓰기·teardown과 부팅의 휘발 권한 폐기 |
| C05–C06 | `src/services/discord/commands/control.rs`의 `cmd_stop`·`cmd_cancel_queued`, `src/services/discord/commands/stop.rs:87,101,119`, `src/services/turn_orchestrator/queued_head/v2/control.rs:387` | 사용자 stop과 대기 입력 취소 분리 |
| C07–C09 | `src/server/routes/herdr_terminate.rs:39,92–94`, `src/services/discord/herdr_terminate.rs:354,394,447`, 현재 `src/services/dispatched_sessions/termination.rs`, `src/engine/ops/exec_ops.rs:530–550` | 명시적 외부 종료와 회전 자체의 턴 절단 분리 |
| C10–C12 | `src/services/session_resume.rs:291–321,500–529`, `src/services/discord/recovery_engine/manual_rebind/mod.rs:334`, `src/db/dispatched_sessions/rebind_override.rs:14–21,54–70`, `src/services/discord/adk_session_selector.rs:20–28`, `src/db/dispatched_sessions.rs` | Old/New/Other 선택 사건, 동일 UUID revision 증분과 clear |
| C13–C14 | `src/services/discord/tui_prompt_relay/session_rotation_settle/selector.rs:89–143`, `src/db/dispatched_sessions/rotation_selector.rs:5–24` | DB-first CAS, false 재조회, 자기 게시 복구, 조건부 PG marker 설치·해제 |
| C15–C18 | `src/services/discord/commands/restart.rs:214–264,302–334`, `src/services/discord/commands/restart/herdr.rs:30,257,375,435`, `src/services/discord/queue_io/input_owner/restart_seed.rs:42–76,79–138,159–165`, [T3 이전 terminal abort exits](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_abort_exits.rs#L117-L153) | restart reset·기존 restart seed와 exact 실행 종료 관측 |
| C19 | `src/services/discord/turn_finalizer/native_completion.rs:142–177`, `src/db/dispatched_sessions/rotation_selector.rs:28–64` | 지연된 Old native finalizer가 이미 진행한 selector 게시와 충돌하는 사건 |

작은 도메인은 일반 입력 1개(I01–I03), 같은 Old source 안의 구간/piece 1–2개와 재시도 1회(R09–R14), Old/New/Other와 Old nonce의 한 번 교체(C10–C19), 부팅 1회(R23–R27)다. 운영상의 수량 제한을 뜻하지 않는다. 요청의 A→B→A projection만 최대 세 예약 시도를 검사하며 일반 회전 projection은 한 op를 사용한다. clear가 지운 행과 삭제·provider 변경은 같은 취소 결과로 축약하며 Unknown은 별도 상태로 남긴다. 정상 완료 origin과 여러 ingress는 위 표의 경계로 합성한다. TTL은 재부팅 연장이 없는 한 번의 만료 사건이다. 외부 서비스의 지연 수락은 별도 탐침이다.

PG 소진·Owner commit·송신을 분리했다. `LatchOnlyIfAsked`의 의미는 적격할 때만 PG 래치를 소진한다는 호환 규칙이다. `NoRepeatedRequest`와 `AskRequiresCommittedOwner`가 실제 송신을 센다. `NoDuplicatePost`는 dedupe 안내의 실제 외부 생성과 원문 piece의 전달 키 전체에 걸친 외부 생성 수를 검사한다. 최종 capture, 게시 권한과 custody는 별도 불변식으로 검사한다.

`BarrierReleases`는 Owner fence와 PG marker가 모두 해제되어야 만족한다. `ReleaseRotationRow`는 terminal commit 및 필요한 clear teardown 뒤 같은 op·owner에서만 marker를 지운다. 부팅은 Owner 신원과 같은 효과 정산 및 watch를 복원한다. 약한 공정성은 이미 가능한 시스템 전이에 적용한다. 지원하지 않는 부분 송신, 영구 불명인 endpoint 또는 실패한 조회에는 정상 완료 증거를 새로 부여하지 않는다. `UnavailableSafety`에서 liveness는 검사하지 않는다.

## TLC 실행

TLC 1.7.4 jar, Java, fingerprint 0, cfg당 TLC worker 1. 기준 커밋의 기존 두 cfg도 실제 실행했다. `FixedCore`는 GREEN 83,071 생성 / 25,020 고유 / 깊이 31 / 10초, `LatchKeyFixed`는 GREEN 848,896 생성 / 206,540 고유 / 깊이 34 / 8초였다. 당시 모형에는 아래 대조가 없었다. 이번 RED는 4판 모형에서 해당 수리를 하나씩 끄거나 witness의 도달을 검사한 결과다.

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar
python3 scripts/ci/statecharts_tlc.py --java java --jar "$TLA2TOOLS" \
  --base 59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2 --head HEAD \
  --jobs 2 --report-json /tmp/i8472-v4-tlc.json
```

### 결과 (4판 모형, 리뷰 rv-i8472-s0c-adcf7c7·2f7deb3 수리 후, 2026-12-04)

`statecharts_tlc.py --jobs 10`: PASS 29/29, 미완 0, 45.4초. 대조 cfg의 위반은 `expected.tsv`의 기대 위반과 같다. 상태 수는 GREEN cfg를 단독 TLC로 다시 돌려 얻었다.

리뷰 수리 두 건:
- 발행된(Issuing) 종료 효과는 native draft 관측만으로 취소 확정하지 않는다. 수신자의 실제 상태 `exitRecv`(InFlight·Applied·Closed)와 Owner의 관측 `exit`를 분리했다. 수신자 쪽 `ReceiverDecline`만 진행 중인 효과 ID를 Closed로 닫고, Owner 쪽 `ProbeExit`는 그 Closed를 읽어서만 Cancelled와 `exitTomb`를 기록한다. `ExitClosureEvidenced`(`exitTomb ⇒ exitRecv = Closed`)가 이를 검사한다. 수신자 상태가 InFlight인데 Owner가 취소한 경우의 늦은 적용은 `ExitLateApply`가 표현한다. 대조 `ExitIssuingFalseCancellation`(표식 없는 취소)과 `ExitForgedTomb`(폐쇄 증거 없이 표식 생성)이 각각 RED다.
- 자기 게시 뒤 seed가 확정 실패하면 New 정리 후 자기 event 조건부로 selector를 Old로 되돌린다(`RollbackSelector`). 그 전에는 abort 해제를 막는다(`Release`의 `~OwnPublished`). 외부 선택이 이미 이겼으면 되돌리지 않는다. 대조 `SeedRejectedAfterOwnPublish`에서 `NoUnseededSelection`이 깨진다.

| cfg | 결과 | 위반(기대와 일치) | 생성 / 고유 / 깊이 |
|---|---|---|---|
| FixedCore | GREEN | - | 2,923 / 1,563 / 46 |
| LatchKeyFixed | GREEN | - | 565 / 439 / 39 |
| AskCrashFixed | GREEN | - | 391 / 283 / 39 |
| ExitSettlementFixed | GREEN | - | 423 / 259 / 39 |
| StartupSeedFixed | GREEN | - | 404 / 242 / 41 |
| OutputReplayFixed | GREEN | - | 6,219 / 3,538 / 59 |
| RecoveryCasFixed | GREEN | - | 14,277 / 6,801 / 54 |
| ControlBypassFixed | GREEN | - | 12,984 / 6,326 / 47 |
| CombinedSmall | GREEN | - | 14,369 / 5,772 / 67 |
| UnavailableSafety | GREEN(safety만) | - | 830 / 558 / 35 |
| AskPermitRecreated | RED | NoRepeatedRequest | |
| LatchAtReserve | RED | LatchOnlyIfAsked | |
| RawPartialExit | RED | BarrierReleases | |
| ExitCancelWithoutTombstone | RED | ExitCancellationFinal, NoStrayEffect | |
| ExitIssuingFalseCancellation | RED | ExitCancellationFinal, NoTurnCut | |
| ExitForgedTomb | RED | ExitClosureEvidenced, ExitCancellationFinal, NoTurnCut | |
| ExitPtyAckAsAccepted | RED | ExitReceiptRequiresCommand | |
| ComposerSeedFallback | RED | NoComposerSeed, BarrierReleases | |
| SeedRejectedAfterOwnPublish | RED | NoUnseededSelection | |
| SameUuidAba | RED | RespectExternalSelection | |
| CasFalseAsDone | RED | NoFalseCasCompletion | |
| KeDirectUngated | RED | SeedFirst | |
| BarrierVolatile | RED | BarrierBeforeGrant, ExactEffectIdentity | |
| OutputRekeyOnBind | RED | OutputIdentityStable, NoDuplicatePost | |
| OutputRetryUnknown | RED | NoDuplicatePost | |
| CapturedIgnored | RED | FinalCaptureCovered, NoStaleDrain | |
| RotationWakeMissing | RED | RotationWakeRestored, BarrierReleases | |
| OutputLateRemoteCommit | 탐침 RED | NoDuplicatePost | 회전 수리의 GREEN과 별개 |
| Witness | 17/17 도달 | W_* 전부(W_ExitDeclined·W_SeedRollback 추가) | |

남은 모형 범위(리뷰 P2, 비차단): source 불일치 captured 증거, selector rollback의 PG 성공·Owner 기록 사이 crash·ACK 유실(P5b 회귀 시험 범위), launch 불명 중 clear·claim 전 선택 변경·seed 전 native 입력의 경합 창, retained hold 뒤 custody 재개는 아직 탐색하지 않는다.

<!-- doc-path-refs: removed src/services/discord/health/turn_deliver/inject.rs src/services/discord/health/turn_deliver/inject/herdr.rs -->
