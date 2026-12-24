<!-- doc-path-refs: removed kanban.rs src/server/routes/kanban.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight.rs src/services/discord/inflight/host_recovery_guard.rs src/services/discord/inflight/model.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/model/identity.rs src/services/discord/inflight/removal.rs src/services/discord/inflight/save_store/identity_gate.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/save_store/identity_gate/captured_nonce.rs src/services/discord/inflight/store.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/terminal_receipt_stamp.rs src/services/discord/router/message_handler/foreign_row.rs -->
<!-- doc-path-refs: removed src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs src/services/discord/turn_bridge/bridge_entry_persist.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/completion_postlude.rs src/services/discord/turn_bridge/guards.rs src/services/discord/turn_bridge/mod.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/response_delivery.rs src/services/discord/turn_bridge/retry_state.rs src/services/discord/turn_bridge/stream_loop.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_loop/content_arms.rs src/services/discord/turn_bridge/stream_loop/exit_reconcile.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_tick/runtime.rs src/services/discord/turn_bridge/terminal_receipt_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/turn_analytics.rs src/services/stream_json_cli/runner/agy_recording.rs src/services/turn_orchestrator/policy_close.rs -->
# #8339 antigravity 채널을 중계 + `agy acp`로 옮기는 설계
<!-- doc-path-refs: removed src/services/discord/health/recovery/carried_turn_close.rs src/services/discord/inflight/removal/boot_reaper.rs src/services/discord/inflight/restart_mark.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_admitted_restart.rs src/services/discord/recovery_engine/restore_inflight.rs -->

<!-- doc-path-refs: proposed src/services/agy_acp/steer.rs src/services/discord/turn_bridge/receipt_origins.rs -->
<!-- doc-path-refs: proposed src/services/discord/runtime_bootstrap/recorded_recovery.rs src/services/discord/runtime_bootstrap/recorded_recovery_tests.rs src/services/discord/commands/control/recorded_clear_tests.rs src/services/discord/outbound/o_writer_io/agy_tests.rs -->
<!-- doc-path-refs: external src/v1/error.rs apps/server/ packages/provider-acp/ AcpSessionRuntime.ts AntigravityAcpSupport.ts AntigravityAdapterV2.ts AntigravityProtocol.ts AntigravitySessionFiles.ts AntigravityTurnOutcome.ts AntigravityEditLocation.ts antigravityAuthSupport.ts adapter.ts acp_agent.rs jsonrpc.rs -->

이 문서는 설계만 담는다. **현재 판은 r2c-2다.** 원문은 [#8339 issuecomment-7309561153](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7309561153)(2026-12-01, 기준 `15e43e494a`)이고, 이 문서는 그 결정을 옮겨 적은 것이다. 새 판단은 더하지 않는다. 결정의 출처는 다음과 같다.

- 11-23 결정(범위·자동 용도·steering): [issuecomment-7086082701](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7086082701), [issuecomment-7086206539](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7086206539)
- 조각 2 메모(11-29): [issuecomment-7246419730](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7246419730)
- 생각 글 게시(#8549, 12-01): [issuecomment-7292901723](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7292901723)
- 전제 변경(12-01): [issuecomment-7300814830](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7300814830)
- 중계 결정 1~8번(12-01): [issuecomment-7300979107](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7300979107). 앞의 '중계를 만들지 않는다'([issuecomment-7300883949](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7300883949))는 이 댓글로 취소됐다.
- '유실 0·중복 0'의 정의(12-01 14:12 메인 결정): [issuecomment-7301526170](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7301526170)
- r2c(12-01): [issuecomment-7308752646](https://github.com/itismyfield/AgentDesk/issues/8339#issuecomment-7308752646). r2c-2는 r2c를 고친 판이다. r2c-2가 다루지 않는 r2c의 판정(#8160)만 여기서 따로 인용한다.

코드 좌표는 r2c-2의 기준 커밋이 아니라 **현재 origin/main `de266a1f39`**에서 `git grep -n`으로 다시 확인한 값이다. 아직 없는 코드는 'S*x*에서 생김'으로 적는다. 경로 약어는 r2c-2와 같다. `S` = `src/services`, `D` = `S/discord`, `O` = `S/tui_o`.

부록 A의 옛 판(r1, `5021d25794` 기준, 채널 상주 자식 방식)은 지우지 않았다. 절마다 현재 판과의 관계를 표시했다. 현재 판과 다르면 현재 판을 따른다. 현재 판이 다루지 않는 내용은 **미결/옛 판**으로 표시만 했다.

## 1. 쟁점별 결정과 코드 좌표

이 절은 #8339 DoD 1(쟁점마다 결정과 코드 좌표)에 해당한다.

| 쟁점 | 결정(현재 판) | 근거 | 결정이 기대는 코드(origin/main `de266a1f39`) | 조각 |
|---|---|---|---|---|
| 방식·프로세스 수명 | **중계 + ACP.** `agy acp`는 AgentDesk의 자식이 아니라 herdr pane에서 도는 **중계 프로세스**의 자식이다. AgentDesk 재시작·크래시·배포와 수명이 갈린다. 중계는 판단하지 않는 펌프다. 양방향의 모든 줄을 append-only 기록 파일에 순서대로 남기고, 파일 오프셋이 순번이다. 중계 프로토콜은 버전을 적고 작게 유지한다. 중계 교체는 턴이 없을 때만 한다. Windows(비대상)는 기존 자식 방식을 유지한다. 중계는 첫 조각이고, 자식 방식으로 뒤 조각을 만든 뒤 갈아엎지 않는다. | 중계 결정 1·2·7·8. 전제 변경 댓글의 '결정: ACP 유지' | 중계 기록·전송: `src/services/agy_acp/relay/mod.rs:25-26`(`Header`·`Record`·`Controller` 재노출), `src/services/agy_acp/relay/journal.rs:15-18`(`relay.log`·`control.sock`·`VERSION = 1`). 입출력 경계(줄 단위 `Event::Line`·`Eof`·`Exited`): `src/services/agy_acp/child.rs,92-102`. launch·herdr pane 권위는 **S1b에서 생김** | S1a(착지), S1b |
| 재시작 생존·부팅 소유권 | **내구 소유권(K)이 일반 retirement보다 먼저다.** K는 provider, 실제 destination, O turn ID·nonce·lease revision, relay execution nonce·log ID, clear epoch를 묶은 episode 참조다. 최초 reaper의 준비 단계에서 age loader를 거치지 않고 canonical row, relay header/Intent, O journal을 읽어 K를 발견한다. 분류는 일반 복구·recorded 인계·증거 보존 세 가지다. 일반 301초, HotSwap 901초, Drain 1801초, 서버 E→E+2 이상에 같은 규칙을 쓴다. loader·stamp·unlink·세대 무효화는 잠금 안에서 같은 분류를 다시 쓴다. `settle_boot`의 첫 루프 전에 recorded 행을 분할한다. 생존이 확인된 relay에는 다시 붙어 이어 읽는다. 사망이 확정되면 검증된 prefix의 terminal부터 정산한다. 생사가 불명이면 보존한다. 정상 shutdown·배포는 detach다. 전역 OFF에서도 기존 K는 복구한다. | 중계 결정 3, r2c-2 §1 r2b P1-1, §2 '부팅 소유권' | 부팅 준비 호출 `src/services/discord/runtime_bootstrap.rs:312` → `src/services/discord/runtime_bootstrap/native_input.rs:23,49`(최초 reaper). reaper `src/services/discord/inflight/removal/boot_reaper.rs:93,113,154`. 분류·무효화 `src/services/discord/inflight/removal.rs`. stamp `src/services/discord/inflight/terminal_receipt_stamp.rs:21,57`. restore보다 먼저 도는 세대 무효화 `src/services/discord/runtime_bootstrap/queued_recovery.rs:203`. 부팅 영수증 `src/services/discord/receipt_settle.rs`. 행이 없으면 끝나는 restore `src/services/discord/recovery_engine/restore_inflight.rs:102-104`. 발견 함수 `recorded_recovery.rs::discover_before_reap`는 **S3a에서 생김** | S3a |
| '유실 0·중복 0'의 뜻 | 내구 접수한 입력·기록·게시 의무는 조용히 사라지지 않는다. AgentDesk 재시작에서는 계속 실행하고 이어 게시한다. 중계·OS 사망에서 실행 여부가 불명확한 입력은 자동 재실행하지 않고 사용자에게 알린다. 게시가 불명확하면 의무를 보존한다(B-noreturn과 같다). | 12-01 14:12 메인 결정 | 위 행과 아래 'terminal 권위' 행의 좌표 | S3a~S4d |
| 무활동 종료 | 15분 고정 강제 종료를 없앤다. 열린 도구 호출이 있거나 자식·손자 프로세스가 일하고 있으면 멈춤으로 보지 않는다. 멈춤이 확실하지 않으면 사용자에게 알리기만 하고 죽이지 않는다. 무출력 시간만으로 멈춤을 판정하지 않는다(antigravity-cli#1961). | 중계 결정 6, 전제 변경 댓글 | `src/services/agy_acp/actor.rs:62`(`inactivity: Duration::from_secs(15 * 60)`). 제거와 활동 판정은 **S3b에서 생김** | S3b |
| 취소·terminate·clear(제어) | 공통 stop·clear·terminate·health 진입점은 원래 K에 intent를 내구 기록하고, 제어와 종료 증거 전달을 한 뒤 O를 깨운다. 같은 execution에 대한 유효한 hard terminate는 prompt 종료 직후에도 이행한다. bridge는 종료 broadcast와 abandon guard 전에 권한을 넘긴다. finalizer는 최초 mailbox finish보다 먼저 위임한다. clear는 herdr 조기 반환과 active token 제거보다 먼저 durable fence를 세우고, 기존 `ActivePolicy::Preserve`로 대기 입력만 정리한다. 늦은 stop·clear·Drop은 후속 episode에 닿지 않는다. | r2c-2 §1 r2b P1-2, §2 '제어와 위임' | O보다 먼저 소비하는 지금 자리: `src/services/discord/health/recovery/runtime_stop.rs:54,67,134`, `src/services/discord/receipt_settle.rs`(`Cancelled`), `src/services/discord/turn_finalizer/episode.rs:48,60`, `src/services/discord/turn_bridge/completion_postlude.rs`. 넘겨줄 자리 `src/services/discord/turn_bridge/guards.rs:52,132`(`relinquish_bridge_authority`·`defuse`), Drop `:82,308`. 진입점 `src/services/discord/commands/control.rs:549,675,836`, `src/services/discord/turn_stop/judged_stop.rs:295,304`, `src/services/turn_lifecycle.rs:129,308`, `src/services/agy_acp/turn.rs:26`, `src/services/agy_acp/actor.rs:180` | S3b, S4b |
| 실행 중 입력(steering) | A1의 내구 Need·Barrier와 A2의 입력별 결과·조기 notice를 유지한다. 지금 actor의 callback과 '마지막 prompt 결과' 집계는 S2에서 교체한다. epoch당 action 접수 시도는 한 번이고, ACK가 불명이면 새 Barrier로 확인한다. B-noreturn에 따라 B가 거절되면 A가 정상 종료한 뒤에도 안내하고, B는 원래 턴에 남는다. busy Discord는 합류 fence를 쓰고, HTTP busy(iMessage)는 기존 큐로 간다. 대기 정리에서 B가 active membership에 편입되는 판정과 fence를 공유하고, B에는 waiting drop SQL을 적용하지 않는다. | 11-23 범위 정정(steering 필수), r2c-2 §1 끝, §2 '제어와 위임' | 교체 대상 `src/services/agy_acp/actor.rs:332-365,372-381`. busy 진입 `src/services/discord/router/intake_gate/busy_inject.rs:284,374`. waiting drop SQL `src/services/queue/cancel_effects.rs:488,524` | S2, S5(배선) |
| 턴 종료·stopReason·#8160 | ACP 경로에서 **stopReason을 받는 것만으로는 lease 잔존이 사라지지 않는다.** S4의 절단점 시험으로 판정한다(r2c §9의 S4b/c는 r2c-2에서 S4b~S4d로 나뉘었다). 백그라운드 명령이 끝나 stopReason 뒤에 오는 글의 귀속은 S1(관측)에서 먼저 잰다. | r2c §9, 전제 변경 댓글 '설계에 더할 것', 이슈 본문 S4 시작 조건 | 턴 영수증 `src/db/turns.rs:249,349,377`. O 재생 `src/services/tui_o/writer/agy_delivery/mod.rs:98,136,262`. 절단점 RED 이름(`restart_after_long_send_debt_clear_before_terminal_mirror_does_not_repost`)은 **S4에서 생김** | S1(관측), S4 |
| 출력·게시 경로(입구 변환) | ACP 이벤트는 stream-json 스풀을 거치지 않고 tui_o 게시 원장(`agy-delivery` journal, O 권위)에 바로 들어간다. 앱의 `AgyProjection`을 생산 경로에 연결한다. 지금의 terminal-only shadow adoption·Legacy body owner 대신 recorded adapter가 Pending까지 승계한다. POST는 scope 있는 port로 `post_origin → owner_guarded → Scope::acquire`를 지나 실제 DB 권한을 검사한다. 각 piece의 첫 HTTP 전에 destination의 Discord 이력 경계와 bot을 내구 고정하고, iMessage 합성 ID로 검색하지 않는다. 읽기 실패·일치 0건/복수는 Held이고 다시 게시하지 않는다. **생각 글**(`agent_thought_chunk`)은 버리지 않고 라벨 줄 `-# 💭 생각`을 붙여 게시한다. 최종 본문(Done의 누적 글)과 '누적 글이 비면 실패' 판정에는 생각 글을 섞지 않는다. | #8274 11-27 범위 결정, #8549(12-01 생각 글), r2c-2 §1 반박 P1-2·P1-4, §2 '권한 출처'·'POST와 재확인', §5 | 생각 갱신 `src/services/agy_acp/wire.rs:95,122`. scope 없는 지금 POST `src/services/discord/outbound/o_writer_io/agy.rs:30,35`, projection `:105`. 소유권 검사 `src/services/discord/outbound/o_writer_io.rs:105,198`. `src/services/cluster/intake_router_hook/owner_record/output.rs:80,191`. iMessage 합성 ID(bit 63) `src/services/discord/queue_io/input_owner/origin.rs:100`. Legacy body owner `src/services/tui_o/writer/host/agy_host.rs` (삭제됨, #8339). runtime 모듈 노출 `src/adk_runtime_lib.rs:101` | S4a, S4c |
| terminal 권위(Consume) | 단계는 `필수 notice·생각·본문·footer Receipt → Consume → Inflight → Release → Queue → Complete`이고, 각 단계는 '다음에 할 일'이다. O만 소비한다. 봉인한 plan에 DB turn ID, identity, 최신 내구 membership 원본 집합, 입력별 결과, notice 참조, terminal outcome, 확정 시각을 고정한다. B 거절과 A 정상은 Failed로 집계한다. DB에는 recorded 전용 검증·쓰기 진입점을 두고, 검증과 쓰기를 한 트랜잭션으로 묶는다. 기존 terminal과 identity·outcome·원본 집합·확정 시각이 맞을 때만 멱등 성공이다. 충돌하면 쓰기 전에 반환한다. 행은 K로 잠가 제거하고 디렉터리 sync까지 확인한다. actor는 정확한 K·revision·token을 제거하는 같은 명령 안에서 active debit을 한다. | r2c-2 §1 r2b P1-2·반박 P1-5·P2-3, §2 'Consume'·'Inflight·Release' | 원본을 합치는 지금 영수증 `src/db/turns.rs:249`(r2c-2 지적: outcome은 유지하고 원본만 합침). 원본 조회 `src/services/agents/input_result.rs:101`. journal `src/services/tui_o/store/agy_delivery.rs:76,152,159`. lease `src/services/turn_orchestrator/lease_release.rs:21,40`, `src/services/turn_orchestrator/episode_identity.rs:180`, `src/services/turn_orchestrator/policy_close.rs:72,446`. 응답 뒤 debit하는 지금 projection `src/services/discord/outbound/o_writer_io/agy.rs:105`. Consume 단계와 DB 진입점은 **S4b에서 생김** | S4b |
| 행 없는 journal·Queue 완료 | O root의 canonical destination 아래 `agy-delivery/<id>.json`을 독립으로 열거한다. inflight·lease·소켓이 없어도 저장 단계부터 다시 연다. Queue 완료 증거는 `EmptyChecked`(checked 읽기로 대기·인계 모두 없음)와 `DurableHandoff`(같은 원본의 내구 접수·handoff·처분)뿐이다. 메모리 빈 큐, `started=false`, grant, 예약은 증거가 아니다. EIO·파싱 오류·보류는 Held다. V1은 dequeue 전에 전문과 head를 marker에 저장하고, C의 내구 접수·처분·재큐잉 뒤에만 그 marker를 retire한다. V2는 drive가 내구 인계·처분이나 확인된 빈 front를 회신한다. AGY도 REST·standby에서 prepare/refresh와 writer 시작을 받는다. | r2c-2 §1 r2b P1-3·반박 P1-1·P1-3·P1-6·P2-1·P2-2, §2 'journal 독립 발견과 Queue 완료' | journal 위치 `src/services/tui_o/store/agy_delivery.rs:86`, 채널 열거 `src/services/tui_o/store/mod.rs:279`. 예약만 하고 Ok인 wake `src/services/discord/outbound/o_writer_io/agy.rs:166-167`. claim에서 marker를 지우는 자리 `src/services/turn_orchestrator/dispatch_reservation.rs:90`. checked reader `src/services/turn_orchestrator/pending_queue_persistence.rs:721,833`. V2 `src/services/turn_orchestrator/queued_head/v2.rs:481,579`, drive `src/services/discord/queue_io/input_owner/drive.rs:108,117,232`. iMessage `src/services/discord/router/intake_dispatch/queued.rs:273,317`, `src/services/imsg_reply/agy_input.rs:169`. Claude·Codex만 준비하는 자리 `src/services/discord/runtime_bootstrap/owner_execution.rs:70,78-79,150,156-157`. writer host `src/services/discord/runtime_bootstrap/o_writer_host.rs:221,865`, `src/services/discord/runtime_bootstrap/o_writer_host/owner_port.rs:47`. 부팅 reconcile `src/services/discord/runtime_bootstrap/queued_recovery.rs:336`, standby `src/services/discord/runtime_bootstrap.rs:441,466`. `pending_journals`는 **S4c에서 생김** | S4c, S4d |
| 권한·#8299 | ACP 클라이언트는 `agy acp --dangerously-skip-permissions`로 띄운다. 권한 규칙 파일이나 ACP 권한 요청 처리로 바꾸는 안은 채택하지 않았다. 평소 권한 요청은 0건이다. AgentDesk가 떨어져 있는 동안 온 요청에는 중계가 답하지 않고, 다시 붙은 AgentDesk가 답한다. `--agent` 금지 시험과 `systemPrompt.append` 차감 실측·강제 fallback 스위치는 완료 조건에서 뺐다(공급자가 4배 차감을 되돌림). 상시 지침은 작업 폴더의 `AGENTS.md`·`GEMINI.md`를 우선한다. | 중계 결정 5, 전제 변경 댓글, 조각 2 메모 조건 3 | `src/services/agy_acp/mod.rs:144-149`(argv: `acp`·`--dangerously-skip-permissions`·`--app-data-dir`) | S1(인자는 착지), S2 |
| 모델 | **미결/옛 판.** r2c-2는 모델에 대해 새 결정을 하지 않았고, 조각 표에서 S3b('재부착·제어·모델·활동')에 넣었다. 옛 판 11절('세션 `configOptions` 안에서만 고르고 `-p`로 되돌아가지 않는다')은 S3b 착수 때 다시 대조한다. | 이슈 본문 S3, r2c-2 §4 | 모델 목록 문구 `src/services/discord/model_catalog.rs` (`model_hint`) | S3b |
| 범위·경로 판정 | 대상은 provider=antigravity로 사람이 대화하는 Discord 채널 전부(`-ag` 채널, 스레드·DM 포함)와 인증 iMessage다. 같은 접수 계약을 쓴다. 자동 용도(루틴·provider_exec·dispatch·봇 입력·위임 작업 입력)의 agy 실행 경로는 바꾸지 않는다. 전역 OFF는 새 admission만 닫고, 기존 journal·relay 복구는 계속한다. | 11-23 결정·범위 정정, r2c-2 §3 '최초 접수·합류', §5 '폐기', §8 | 원본·선택 `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs,89,138,191,225`, `src/services/discord/router/message_handler/provider_dispatch.rs:303`, `src/services/turn_host.rs:434`. 첫 inflight 저장 `src/services/discord/router/message_handler/intake_turn.rs` | S5 |
| 6시간 유휴 정리(#8409) | 미완료 Consume·Release·Queue O 의무가 하나라도 있으면 idle 정리 대상에서 빠진다. 나머지 완료 조건은 이슈 본문 'S6' 체크리스트다. | r2c-2 §3 '강제 정지·health·idle', 이슈 본문 | `src/services/discord/session_idle_cleanup.rs:45` | S6 |
| 계획 재시작·배포·되돌리기 | restart 표지는 K를 보존하고, 정상 종료는 detach다. rollback의 정지 전 검사에 relay wire/log, 절차 해석, O·marker reader 지원을 넣는다. 지원 reader가 없는 rollback은 활성 relay와 미정산 기록이 해소된 뒤에 한다. 사용 중인 중계 바이너리는 실행이 끝날 때까지 보존한다. 옛 inflight v9에 K가 없으면 기존 판정이다. v1 journal은 기존 decoder로 읽고 v1 Complete에 Consume을 소급하지 않는다. recorded 접수부터 v2를 쓴다. | r2c-2 §2 '부팅 소유권' 3, §8 | SIGTERM `src/services/discord/runtime_bootstrap/shutdown.rs:5`, 재시작 표지 `src/services/discord/inflight/restart_mark.rs:60`, rollback 검사 `scripts/lib/deploy_rollback.sh`의 `_rollback_would_revert_o_ledger`와 `_rollback_would_revert_o_spool`, v1 journal 검사 `src/services/tui_o/store/agy_delivery.rs:55-60,106-109` | S3a, S4c, S5 |
| 상태 차트 | 내구 K·raw·marker·journal과 휘발 claim·controller·wake를 나눈다. recorded cfg에서는 `WatchdogKill` fairness와 무조건적 `EveryInputSettles`를 제거한다. 규칙과 PROPERTY는 5절에 있다. | r2c-2 §7 | `docs/statecharts/agy-acp/AgyAcpSession.tla:286,370,396,415,429,439`, `docs/statecharts/tui-o-writer/WriterAdoption.tla:552`(`AgyApplyEnd`의 일괄 kick/claim) | 별도 커밋 |

## 2. 조각 순서와 상태

r2c-2 §4의 조각 표를 따른다. 줄 수는 r2c-2의 구현 전 추정(제품 물리 추가 줄, 시험·TLA·문서 제외)이다. 상태는 2026-12-04 기준이다.

| 조각 | 범위 | 제품 파일 상한 / 추가 줄 | 상태 |
|---|---|---:|---|
| S1a | 실제 중계 기록·pump·Barrier | 16 / 870–1,280 | **진행.** S1-1(dormant Unix recorded relay transport, `f37433c041`)이 main에 착지했다 |
| S1b | launch·herdr 권위 | 12 / 440–650 | **진행** |
| S2 | 내구 절차·입력별 fold | 12 / 740–1,140 | 착수 전 |
| S3a | 부팅 소유권(재부착) | 14 / 270–420 | 착수 전 |
| S3b | 제어·모델·활동(무활동 종료 제거 포함) | 20 / 680–1,030 | 착수 전 |
| S4a | notice·생각·본문·plan | 13 / 500–770 | 착수 전 |
| S4b | terminal 권위(Consume·정확한 행 제거·lease 해제) | 26 / 400–650 | 착수 전 |
| S4c | journal 독립 발견·게시 권한 | 20 / 370–620 | 착수 전 |
| S4d | 큐(marker 보존·checked Queue 판정) | 22 / 330–550 | 착수 전 |
| S5 | 원본 권한·배선·호환·**사람 채널에 ACP 켜기** | 16 / 470–800 | 착수 전 |
| S6 | 6시간 유휴 정리(#8409 통합) | 9 / 190–300 | 착수 전 |
| 합계 | | 조각당 최대 26 / 5,260–8,210 | |

- S1a와 S2는 꺼진 채 착지한다. S3·S4 구동을 검증한 뒤 S5에서 켠다.
- 이슈 본문의 S4 시작 조건(게시 요청 전 장애로 저널이 HandedOff에 남는 경우, 확인 1,000건 한도)과 S5 시작 조건(HTTP Cancel이 stale-session GC 뒤에도 실행 중인 relay를 명시 취소)은 이슈 본문을 따른다.
- 운영 활성화에는 r2c-2 §6–7의 검증과 r2b의 실제 agy 실측이 남아 있다.

## 3. 관련 이슈 방향

각 이슈에 남긴 댓글(2026-12-04 03:17 KST)을 요약한다.

| 이슈 | 방향 | 댓글 |
|---|---|---|
| #8297 agy E2E 셀 | **이 이슈에 남는다. 대상이 바뀐다.** 헤드리스 셀(O3~O5)은 만들지 않는다. 사람 채널과 같은 중계 + ACP 경로를 도는 시험 셀을 만든다. 이 셀이 #8339 마지막 DoD의 수용 증거라서 **S5 전에 있어야 한다.** 시나리오는 짧은 답, 긴 답, 연속 턴, `!stop`, 작업 중 입력, 재시작 뒤 이어짐이다. | [issuecomment-7387912405](https://github.com/itismyfield/AgentDesk/issues/8297#issuecomment-7387912405) |
| #8160 긴 답 Done 오프셋 | **흡수, 남는 일 없음(닫힘).** 헤드리스 stream-json 경로의 수리는 이 이슈로 끝났다. ACP 쪽 같은 부류는 #8339 S4 절단점 시험으로 흡수한다. | [issuecomment-7387913034](https://github.com/itismyfield/AgentDesk/issues/8160#issuecomment-7387913034) |
| #8299 권한 우회 | **남는 일 없음(닫힘).** ACP 경로도 `--dangerously-skip-permissions`를 쓴다. 권한 규칙 파일 대체가 필요해지면 새 이슈로 연다. | [issuecomment-7387913611](https://github.com/itismyfield/AgentDesk/issues/8299#issuecomment-7387913611) |
| #8274 agy 출력 tui_o 전환 | **#8339로 흡수됐다(11-28 닫힘, 다시 열지 않음).** agy 출력은 ACP 이벤트를 `agy_delivery` journal에 바로 넣는 경로로 게시한다. 남은 DoD 가운데 긴 답·Done 정산·재시작 수렴은 S4 시험으로 가고, 실기·E2E는 #8297 셀로 간다. 배포 뒤 antigravity LegacyBody 0건 확인은 S5 뒤 확인 항목이다. 댓글은 이것을 추정으로 표시했고, r2c-2가 이 지표를 직접 적지는 않았다. | [issuecomment-7387927591](https://github.com/itismyfield/AgentDesk/issues/8274#issuecomment-7387927591) |
| #8409 6시간 유휴 | S6에 통합했다(이슈 본문). | — |

## 4. 상태 변경·소비 진입점

이 절은 #8339 DoD 2(진입점 전수표)에 해당한다. 함수 단위 전수표는 r2c-2 §3의 표를 그대로 따른다. 아래는 그 검색 패턴을 현재 main에서 다시 센 값이다. **일치 줄/파일**에는 정의와 시험도 들어 있다. 기준 커밋과 수가 다른 묶음은 그 뒤 코드가 바뀐 것이다. r2c-2의 규칙대로 각 조각 착수 때 다시 대조한다.

```sh
P='<아래 패턴>'
git grep -nE "$P" origin/main -- '*.rs' |
  awk -F: '{files[$2]=1} END {for (f in files) n++; print NR "/" n}'
# O 묶음만 pathspec을 'src/services/tui_o/writer/agy_delivery/*.rs' 'src/services/discord/outbound/o_writer_io/agy.rs'로 좁힌다.
```

| 묶음 | 대상 | r2c-2(`15e43e494a`) | 현재(`de266a1f39`) |
|---|---|---:|---:|
| B | 부팅 reaper·restore·세대 무효화·부팅 영수증 | 61/26 | 61/26 |
| R | 재시작 표지·native 준비·standby·scoped probe | 57/22 | 57/22 |
| T | terminal 영수증 생산자 | 57/36 | 59/38 |
| H | stop·clear 상위 진입점 | 78/25 | 77/24 |
| C | inflight clear·stamp | 297/108 | 283/104 |
| U | `row_removed::{unlink,removed}` | 16/8 | 16/8 |
| L | active lease·waiting drop | 14/7 | 12/7 |
| W | idle·owner wake | 72/50 | 67/49 |
| Q | 큐 kickoff·iMessage 큐·O 채널 열거 | 26/15 | 24/15 |
| O | O replay·효과·단계 | 35/3 | 35/3 |
| M | dispatch marker·checked queue | 146/51 | 130/49 |
| G | owner 권한·port·writer 실행 | 93/36 | 96/38 |
| V | V2 front·handoff | 143/72 | 105/64 |
| X | 인접 terminal 생산·조회 | 36/26 | 35/25 |

패턴 원문은 r2c-2 §3의 코드 블록에 있다. 입력 출처 분류는 1절 '범위·경로 판정' 행과 r2c-2 §3 '최초 접수·합류' 행을 따른다. 출처별 세부(봇 입력, dispatch, 위임 작업, 복구 재전달, 큐 복원 입력)는 부록 A의 8절에 있고, **미결/옛 판**이다.

## 5. 상태 차트 규칙(r2c-2 §7)

```text
Boot → Discover → ProtectBeforeReap → Attach/Barrier/Fold | FoldDeadPrefix | Held
Stop/Clear/Terminate → Intent → Control → Evidence → O
Receipts → Consume → ClearExactRow → ReleaseExactTokenAndDebit
         → QueueDue → JudgeHead → CheckedEmpty/DurableHandoff → Complete
Boot + NonCompleteJournal → ReopenAtStage
```

- 효과와 단계 저장 사이마다 Crash를 둔다. DB owner 단독 교체, 같은 프로세스의 actor 응답 유실, marker 쓰기·RAM claim·내구 인계, wake 예약·C 실행 시작은 독립 전이다.
- INVARIANT: `RestoreBeforeRetirement`, `RestartPreservesLive`, `OnlyOTerminal`, `PostRequiresOwner`, `BadMemberRequiresNotice`, `NoMissingOrigin`, `ConflictWritesNothing`, `NoSuccessorMutation`, `CompleteNeedsQueueEvidence`.
- PROPERTY: `RelayRediscovered`·`ContinuationProgress`, `HalfCustodyProgress`·`ForcedTerminationProgress`, `TerminalSettlementProgress`·`OrphanJournalProgress`, `QueueWakeProgress`. 복구 호출이나 Attached, wake/Complete 플래그를 전제에 넣지 않는다.
- 안정된 서비스·권한·저장소에서 내부 발견·fold·drive에 fairness를 둔다. 공급자 종료나 외부 POST 성공은 강제하지 않는다.
- S4d의 Queue 완료 전이는 [AgyAcpQueueCompletion.tla](../../statecharts/agy-acp/AgyAcpQueueCompletion.tla)와 [설정](../../statecharts/agy-acp/AgyAcpQueueCompletion.cfg)에 있다. 릴레이 연결과 부팅 복구는 [AgyAcpRelay.tla](../../statecharts/agy-acp/AgyAcpRelay.tla), 세션·steering은 [AgyAcpSession.tla](../../statecharts/agy-acp/AgyAcpSession.tla)와 [보고서](../../statecharts/agy-acp/agy-acp.report.md)에 있다.

### S4d Queue 완료 판정

기록된 출력의 전달이 확정된 뒤 `AgyProjection`은 이전 세대의 `DrainRestart` 행만 `GuardedClearOutcome::for_downtime`으로 정리한다. 잠금 안에서 같은 episode·실행·저장 버전과 재시작 시도를 확인한 뒤 행과 재시작 표식을 함께 지운다. 같은 세대나 다른 재시작 모드의 보호는 풀지 않는다.

`QueueDue`의 저장 단계는 `Stage::Queue`다. 같은 provider·봇 토큰·destination에서 먼저 `load_waiting_queue`로 디스크의 대기열을 mailbox에 복원한다. 부팅 시 큐를 읽지 않는 Utility 봇도 이 경로를 쓴다. 기존 지연 wake를 요청한 뒤 actor의 선두와 저장 파일을 함께 판정한다. `CheckedEmpty`는 actor와 checked 큐에 선두가 없고 예약·marker도 없을 때 성립한다. `DurableHandoff`는 현재 dispatch 예약의 primary와 병합 원본 목록이 신뢰 가능한 채널 marker와 일치하고, 그 예약의 선두가 큐에서 빠졌을 때 성립한다. 예약·marker가 모두 없어도 주입 중이 아닌 선두를 actor와 신뢰 가능한 저장 큐가 같은 원본·세대·본문으로 보유하면 내구 접수로 판정한다. 선두 제거와 다음 턴 시작은 기존 dispatch만 맡는다. marker만 남은 재시작에서는 기존 wake가 그 선두를 복구한 뒤 다시 판정한다. 읽기 실패, 한쪽에만 남은 선두, 상태 불일치는 `Held`로 돌려 `Queue`를 보존한다. 현재 agy 배선의 V1 판정이며 V2 snapshot과 V2 actor는 `Held`로 응답한다.

| 진입 경로 | 호출 좌표와 역할 |
|---|---|
| 정상 채널 실행 | `src/services/discord/router/message_handler/intake_turn.rs`에서 Discord 입력의 agy 실행 문맥을 만들고, `src/services/discord/router/message_handler/provider_dispatch.rs:503`이 `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs`의 `execute`로 넘긴다. ACP 분기는 `src/services/agy_acp/mod.rs:78`로 간다. |
| iMessage·HTTP 입력 | `src/server/routes/agents_turn_deliver.rs:259`의 선택을 거쳐 `src/services/discord/router/message_handler/headless_turn/replay_start.rs:72`에서 문맥을 만든다. 큐를 지난 입력은 `src/services/discord/router/intake_dispatch/queued.rs:311`에서 `src/services/imsg_reply/agy_input.rs:169`의 내구 바인딩을 확인한다. |
| 저널 최초 실행과 재개 | `src/services/tui_o/writer/agy_delivery/mod.rs:98`의 `open`과 `:109`의 `recover`가 같은 `Journal::open`(`src/services/tui_o/store/agy_delivery.rs:108`)을 사용하고 `mod.rs:147`의 `advance`에서 저장 단계부터 진행한다. 현 호출은 시험에 한정된다. |
| 큐 wake 진입 | `AgyProjection::wake_queue`가 `src/services/discord/queue_io/waiting_inputs.rs:83`으로 큐를 읽고 지연 요청을 넣는다. 기존 immediate 요청은 `src/services/discord/queue_io/backstop.rs:236`, 큐 등록·writer-ready 요청은 `src/services/discord/queue_io.rs:408,430`, 부팅 조정·turn completion은 `src/services/discord/queue_io/backstop.rs:635,657`로 진입한다. 지연 요청은 `backstop.rs`의 예약·작업을 지나 owner wake 또는 `queue_io.rs:488`의 유휴 kickoff에 닿는다. |
| V1 큐 실행과 증거 판정 | `src/services/discord/queue_dispatch/kickoff.rs:137`에서 선두를 요청하고 `src/services/discord/mailbox_ops.rs:302`와 `src/services/turn_orchestrator.rs:2134`의 선두 재확인을 거쳐 `turn_orchestrator.rs:2158`에서 marker를 저장한다. agy의 읽기 전용 판정은 `src/services/turn_orchestrator/queued_head.rs:590`에서 `src/services/turn_orchestrator/queued_head/agy_queue.rs:41`로 전달한다. |
| V2 큐 실행 | 기존 owner wake는 `src/services/discord/queue_io/input_owner/drive.rs:145`에서 시작하고 `:443,575`에서 선두를 판정한다. agy 저널은 이 경로의 grant나 RAM claim을 증거로 사용하지 않는다. |

| 모델 전이 | 대응 코드 |
|---|---|
| `Discover`, `Attach` (릴레이 모델) | 릴레이 실행 경계 확인 `src/services/agy_acp/relay/launch.rs:171`, `src/services/agy_acp/relay/transport.rs:116` |
| `Crash`, `Boot`, `Stabilize`, `ReopenAtStage` | 저장 쓰기 `src/services/tui_o/store/agy_delivery.rs:192`, 저장 단계로 열기 `src/services/tui_o/writer/agy_delivery/mod.rs:109,118`. 크래시는 저장 단계·marker를 보존하고 RAM 예약·wake를 잃는다. `Stabilize`는 재개 호출과 읽기가 가능한 환경을 나타낸다. |
| `ScheduleWake`, `Backstop` | `AgyProjection::wake_queue`, `src/services/discord/queue_io/backstop.rs:90-93,489,792` |
| `RestoreProviderFront`(Utility 제외), `PersistHandoff`, `RestoreHandoff`, `AcceptHandoff` | `src/services/turn_orchestrator/dispatch_reservation.rs:498,573`의 큐·marker 복구, `src/services/turn_orchestrator.rs:1943,1757`의 marker 게시·claim. |
| `JudgeHead` → `CheckedEmpty` / `DurableHandoff` | `src/services/turn_orchestrator/queued_head/agy_queue.rs:41,63`, checked reader `src/services/turn_orchestrator/pending_queue_persistence.rs:751,847` |
| `RefuseUnsettled` | `src/services/tui_o/writer/agy_delivery/producer.rs:336-341`에서 앞 실행이 미정산이면 인계를 거절한다. |
| `RetryWake`, `Complete` | `src/services/tui_o/writer/agy_delivery/mod.rs:268-279,404-416`. 실패로 `Held`이면 다음 `advance`가 같은 wake를 다시 요청한다. |

다음 표는 S4d 최초 판정이다. 미예약 선두와 재시작을 포함한 c3 판정은 [Queue 완료 보고서](../../statecharts/agy-acp/agy-acp.report.md#queue-completion-with-a-waiting-successor-8339-c3)에 있다. TLC 2.19에서 수정 전의 예약 성공 전이와 수정 후의 증거 전이를 대조했다. 수정 전 liveness 반례는 예약 뒤 `Complete`를 저장하고 wake가 시작되기 전에 크래시해, 부팅 뒤 선두가 남은 상태로 멈춘다. Queue 완료 모델은 예약 직후와 판정 직후의 크래시를 포함해 106개 도달 상태를 검사했다. 진척 규칙은 안정화 이후 재개·wake·저장에 대한 모델 fairness를 전제로 한다. 실제 저널 발견과 writer 기동은 S4c의 범위다.

| 속성 | 수정 전 | 수정 후 |
|---|---|---|
| `CompleteNeedsQueueEvidence` | 위반 | 통과 |
| `NoMissingOrigin` | 통과 | 통과 |
| `NoSuccessorMutation` | 통과 | 통과 |
| `QueueWakeProgress` | 위반 | 통과 |

## 6. 시험(r2c-2 §6)

r2c-2 §6의 RED·GREEN 표가 정본이다. 시험 이름과 위치는 다음과 같다. 신규 파일은 해당 조각에서 생긴다.

| 시험 | 조각 |
|---|---|
| `runtime_bootstrap/recorded_recovery_tests.rs::boot_live_relay_before_reap`(신규) | S3a |
| `health/recovery/runtime_stop/agy_acp_stop_tests.rs::stop_preserves_notice_debt`, `commands/control/recorded_clear_tests.rs::clear_preserves_membership`(신규), `turn_bridge/terminal_receipt_tests.rs::cancel_and_drop_delegate` | S3b, S4b |
| `writer/agy_delivery/agy_delivery_tests.rs::consume_is_atomic_and_resume_is_exact`, `o_writer_io/agy_tests.rs::release_reply_loss`(신규) | S4b |
| `o_writer_io/agy_tests.rs::confirm_first_imsg_piece_after_lost_post_reply`, `::post_checks_current_db_owner`(신규) | S4c |
| 부팅 시험 `::discover_orphan_journal_with_real_port`(신규) | S4c |
| `writer/agy_delivery/agy_delivery_tests.rs::agy_queue_completion_requires_durable_evidence` | S4d Queue 완료, 범주 ② |

- r2c-2 표의 뮤턴트 열은 r2c-2 원문 그대로 둔다. 12-02 시험 정책([test-policy.md](../../agent-maintenance/test-policy.md), 뮤턴트 실행 금지·6범주)과 어떻게 맞출지는 **미결**이다. r2c-2보다 뒤에 정해진 정책이라 r2c-2가 다루지 않았다. 각 조각 착수 때 정한다.

## 7. r2c-2 밖의 남은 항목

- **미결/옛 판:** 부록 A의 모델(11절), SDK 직접 구현(13절), T3 Code 이식표(14절), `interaction_*` 중계와 업스트림 오류 판정(옛 조각 3), 18절의 미확인 가정 U1~U14. r2c-2는 이 항목들을 다시 판정하지 않았다. 해당 조각 착수 때 현재 코드와 대조한다.
- **대체됨:** 부록 A의 0절(결정 요약), 3절(진입점 전수표, `5021d25794` 기준), 5절(채널 상주 자식 수명, 15분 무활동 감시, 부팅 옛 자식 정리), 9절(#8160을 #8274 writer로 흡수), 12절 끝(#8297 방향), 15절(이슈 방향), 16절(조각 1·2a·2b·3), 17절(상태 차트 요약)은 이 문서의 1~6절로 대체됐다.

## 부록 A. 옛 판(r1, `5021d25794` 기준)

> 아래는 11-23~11-24 판(채널 상주 자식 방식)이다. 절 머리의 **[상태]** 줄이 현재 판과의 관계를 적는다. 현재 판과 다르면 1~6절을 따른다. 옛 판의 줄 번호는 `5021d25794` 기준이라 지금 코드와 다를 수 있다.

### 0. 결정 요약

> **[상태]** 대체됨 → 1절(쟁점별 결정과 코드 좌표).

| 쟁점 | 결정 |
|---|---|
| 범위 | provider가 antigravity로 정해지는 **모든** Discord 채널을 대상으로 한다. 그 채널의 스레드와 antigravity 봇 DM도 포함한다(2절). 채널 이름이나 ID 목록은 두지 않는다. |
| 경로 판정 | 다음을 모두 만족하면 ACP 경로로 간다. ① 전역 스위치 `agy_acp.enabled` 켜짐 ② 턴 provider = Antigravity ③ 사람이 쓴 입력(Discord 사람 작성 또는 인증된 iMessage) ④ dispatch가 아님. 그 밖의 입력은 지금 경로(`agy --print`)로 간다. 스위치는 전체 하나이고 기본은 꺼짐이다. 조각 2 운영 확인 뒤 켠다. |
| 입구 | 분기점은 `stream_json_turn::execute_request`(`src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs`) 한 곳이다. ACP 이벤트는 기존 `StreamMessage`와 `AgySpool` 기록으로 바꾼다. 그 아래(turn_bridge, agy writer, 스풀, 외부 입력, shadow)는 그대로 둔다. |
| 프로세스 수명 | **채널 상주**(destination당 `agy acp` 자식 하나). 재부착은 `session/resume`으로 하고 기록을 재전송하지 않는다. `session/load`는 대체 경로로만 쓰며, 이때 응답 전 갱신은 버린다. AgentDesk가 재시작하면 Windows는 dcserver job이 자식 트리를 닫고, Unix는 부팅이 옛 자식 그룹을 정리한다(5.2-12). 그 뒤 다음 입력이 새 자식을 띄워 resume한다. |
| 실행 중 입력 | **steering이 ACP 경로의 기본 동작이다**(6절). steer prompt 오류는 종류와 상관없이 그 입력을 큐로 돌리지 않는다(범위 축소 B-noreturn, 코디 결정 i8339-scope-1123). 입력은 턴의 구성원으로 남고, 재전송하지 않으며, 턴의 게시 하나가 안내 한 줄과 함께 덮는다(6.4). 턴의 prompt가 열려 있는 동안 들어온 사람 입력은 그 턴에 `session/prompt`로 보내 턴에 합친다. 턴의 답 게시 하나가 그 입력까지 덮는다. steering을 끄는 방법은 전역 스위치뿐이다. |
| 취소 | `!stop`은 `session/cancel`을 보내고 `stopReason:"cancelled"`를 기다린다. 15초 안에 오지 않으면 그 **자식만** 종료한다. Unix는 자식 전용 process group 신호, Windows는 `taskkill /PID … /T /F` 트리 종료이고, 둘 다 기존 `process.rs` 함수를 그대로 부른다. AgentDesk와 다른 destination은 건드리지 않는다(5.2-13 표). |
| 턴 종료 | 턴은 그 턴에 열린 모든 prompt의 응답(stopReason)이 도착했을 때 끝난다. #8160은 이것만으로 사라지지 않는다(9절). |
| 권한 | **D1 = A(사용자 결정).** `agy acp --dangerously-skip-permissions`로 띄우고, 그래도 오는 `session/request_permission`에는 `allow_once`로 자동 답한다(10절). |
| 모델 | 세션의 `configOptions`(`id:"model"`) 안에서만 고른다(일반 외부 클라이언트는 Gemini만). 목록에 없으면 실패를 한 번 게시하고, `-p`로 몰래 되돌아가지 않는다. |
| SDK | 공식 crate는 쓰지 않는다. v1의 필요한 부분만 tokio·serde_json으로 직접 구현한다(13절). |
| 사용 형태 전제(D0) | **사용자 결정(agy-acp-1123)으로 전제를 확정했다.** 사람이 직접 모는 대화형 클라이언트로 `agy acp`를 띄우는 방식을 허용된 형태로 본다. |
| 조각 | 4개(1, 2a, 2b, 3), 추정 합계 prod 31파일 / +2,550이다(파일 중복 포함). 조각마다 상한 아래다(16절). |

### 1. 근거

> **[상태]** 일부 대체. 약관·FAQ·포럼 행은 12-01 전제 변경(Antigravity 추가 약관 6조 개정)으로 더 이상 이 이슈의 근거가 아니다. 프로토콜·T3 Code·SDK 행은 미결/옛 판.

| 근거 | 내용 | 출처 |
|---|---|---|
| agy ACP 문서 "Work with the agent" | Steering: "Sending a prompt while a turn runs steers that turn instead of starting a new one." Cancel: "Cancelling a turn ends open tool calls and abandons pending permission requests." Sessions: "Resuming a session reopens the conversation without replaying its history." 이미 규칙이 정한 행동에는 허가 질문을 하지 않는다. steering에 대해 문서가 말하는 것은 이 한 문장뿐이다. 앞 prompt의 응답 형태, 큐잉, 거절은 적혀 있지 않다. | https://antigravity.google/docs/ide/extensions/acp (2026-11-23 조회) |
| agy 모델 | "Gemini models are available in every client. Third-party models are only offered to JetBrains IDEs …, Zed, and Xcode." | 같은 문서 "Models and thinking level" |
| 권한 규칙 | `~/.gemini/antigravity-cli/settings.json`의 `permissions.allow/deny/ask`에 `action(target)` 형식으로 적는다. 우선순위는 Deny > Ask > Allow이고, 명시 규칙이 실행 모드보다 앞선다. | https://antigravity.google/docs/permissions |
| FAQ | "`agy -p` is intended for direct scripting and CI workflows. Wrapping `agy` inside third-party coding agents or applications … is not supported under consumer plans." | https://antigravity.google/docs/faq |
| 포럼 10-26·11-09·11-12 | 10-26·11-09: 개인 단일 사용자가 대화형으로 쓰는 공식 ACP 클라이언트는 허용되며 Gemini 모델만 쓴다. 조건은 수정하지 않은 `agy acp`가 직접 인증하는 것이다. 11-12: harness 안의 모델 공급자로 쓰거나 `--dangerously-skip-permissions`로 모는 것은 consumer 로그인에서 비준수다. | https://discuss.ai.google.dev/t/tos-clarification-is-t3-code-official-antigravity-acp-agent-permitted-under-the-antigravity-terms-of-service/192027, https://discuss.ai.google.dev/t/personal-app-using-the-official-agy-acp-binary-with-google-ai-pro-permitted/198889, https://discuss.ai.google.dev/t/policy-question-omp-hosting-unmodified-antigravity-acp-for-one-user/199753 |
| ACP 명세 | `session/load`는 "MUST replay the entire conversation", `session/resume`은 "MUST NOT replay"(2026-04-22 안정화)다. `session/cancel`은 알림이며 에이전트는 진행 중 prompt에 `cancelled`로 답한다. stopReason은 `end_turn`·`max_tokens`·`max_turn_requests`·`refusal`·`cancelled`다. v1은 실행 중 두 번째 prompt를 규정하지 않는다. v2 초안은 "Clients MAY send `session/prompt` in any state … What inserting during active work means … is up to the Agent"라고 적는다. | https://agentclientprotocol.com/protocol/v1/session-setup, https://agentclientprotocol.com/protocol/v1/prompt-turn, https://agentclientprotocol.com/protocol/v2/prompt-lifecycle |
| `agy acp --help`(1.5.14) | `--dangerously-skip-permissions`, `--process-per-session`, `--app-data-dir`(기본값 `antigravity-cli`), `--gemini-dir`, `--log-file`, `--login`, `--sandbox`가 있다. `--settings`와 `--model`은 **없다**. | 로컬 실행(프롬프트 전송 없음) |
| T3 Code | MIT, https://github.com/pingdotgg/t3code @ `c89ca0a2f2c1d996d9b461568860991febaca04f`. steering 처리는 `packages/provider-acp/src/server/adapter.ts:566-571,9149,9789-9885`, 버전 게이트는 `apps/server/src/provider/acp/AntigravityAcpSupport.ts:76-84`에 있다. | 14절 |
| ACP Rust SDK | `agent-client-protocol` 5.5.1(Apache-2.0) @ `34aea54f7314b42563b09112fe40b0cd5eb29b8a`, schema `=1.21.2` 고정 | 13절 |

### 2. 범위: provider=antigravity 채널

> **[상태]** 범위는 현재 판 1절 '범위·경로 판정'과 같다. 좌표는 옛 판이다. 2.3의 전역 OFF는 현재 판을 따른다(새 admission만 닫고 기존 journal·relay 복구는 계속). 설정 키·reload 등급·전환 절차는 미결/옛 판.

#### 2.1 대상 정의

대상은 "채널 → provider 결정 경로가 Antigravity를 내는 채널"이다. 실행 시점에는 그 결과가 턴의 provider(`StreamingTurn.provider`)로 이미 정해져 있다. 그래서 ACP 판정은 그 값만 본다. 이름이나 ID를 따로 대조하지 않는다.

| 결정 단계(우선순위) | 좌표 | 내용 |
|---|---|---|
| 1. 에이전트 채널 바인딩 | `src/services/channel_roles/config_projection.rs:51-80`(`find_channel_binding`), `:82-92`(`binding_provider`), `src/services/channel_roles.rs:35` | `agents[].channels`의 provider 키 → 채널 provider → 에이전트 provider |
| 2. 채널 이름 접미사 | `src/services/discord/settings/validation.rs:4-33`(`channel_supports_provider`), `src/config/onboarding.rs:94`(`provider_from_channel_suffix`), `src/domain/provider/catalog.rs`(`-ag`) | 바인딩이 없을 때 쓴다. `-ag` → antigravity |
| 3. 기본 provider | `src/services/provider/runtime.rs:88-110` | org schema가 없을 때만 쓴다 |
| DM | `validation.rs:10-12` | antigravity 봇 DM이면 provider는 Antigravity다 |
| 스레드 | `src/services/tui_o/cutover.rs:181,210` | 부모가 antigravity인 스레드는 자기 destination과 세션 키를 갖는다. ACP actor도 destination마다 따로 둔다 |

#### 2.2 채널별 분기

| 분기 | 코드 | ACP에서 다른 점 |
|---|---|---|
| 일반 대화 채널 | 2.1 그대로 | 이 문서의 기본 흐름 |
| 위임형(비서) 채널 | 턴 안에서 agy가 AgentDesk API로 다른 에이전트에 일을 넘긴다(`agent_handoff` (`src/server/routes/agents.rs`) → `src/services/agents/delegation.rs:82-118` `handoff_origin`). 결과 카드는 outbox 봇 게시로 돌아온다(`delegation.rs:243-298`). | ① 위임 호출은 agy의 셸 도구(로컬 API 호출)라서 `session/request_permission` 대상이다. D1 = A라서 별도 allow 규칙 없이 동작한다. 사람이 관리하는 규칙 파일에 deny가 있으면 그 규칙이 먼저다(10절). ② 결과 카드는 봇 게시라 새 agy 입력이 아니다. 지금처럼 ACP 턴을 만들지 않는다. ③ 카드의 [중단]은 작업자 턴을 멈추고, agy 턴과는 무관하다. |
| antigravity 에이전트가 위임 **받는** 쪽 | API handoff로 들어오는 작업 입력 | 시스템 입력이라 ACP 자격이 없다. 지금 경로로 간다. 이 입력은 consumer 로그인으로 도는 자동 agy가 되므로 12절의 후속 F1로 둔다. |

#### 2.3 스위치

- 설정 키는 `agy_acp.enabled`(bool, 기본 false) 하나다. 채널별 목록은 두지 않는다.
- 값은 부팅 때 `bootstrap::install_boot_snapshots`가 한 번 읽어 `agy_acp::ENABLED`에 고정한다(reload 등급 Restart). 판정은 `execute_request` 첫 줄에서 이 값만 읽는다. IO, 잠금, 프로세스 준비는 판정 뒤에만 한다.
- 꺼져 있으면 지금 코드와 동작이 같다(dormant).
- 실행 중 설정 reload는 경로를 바꾸지 않는다. 전환은 운영 절차(세션 종료 → 설정 변경 → dcserver 재시작)로 하고, 새 부팅의 세션부터 새 값을 쓴다.

### 3. agy 경로 진입점 전수표

> **[상태]** 대체됨 → 4절(r2c-2 §3 전수표와 현재 main 재집계).

`5021d25794` 기준이다. **분기**는 바뀌는 좌표, **보강**은 ACP를 위해 더하는 좌표, **유지**는 그대로 두는 좌표다.

| # | 좌표 | 역할 | ACP 영향 |
|---:|---|---|---|
| 1 | `src/domain/provider/catalog.rs`, `src/domain/provider.rs`, `src/domain/provider.rs` | 별칭, StreamJsonCli(Agy) 어댑터 | 유지 |
| 2 | 2.1절 표의 결정 경로 | 채널 → provider | 유지(판정 입력) |
| 3 | `src/services/discord/router/message_handler/intake_turn.rs,1782,1824` | `AgyForeground` 생성, blocking 실행 | 유지. 사람 작성 플래그를 인자로 하나 넘긴다 |
| 4 | `…/provider_dispatch/stream_json_turn.rs:51-122` | Discord·iMessage 원본 자격 | 보강(사람 작성 플래그) |
| 5 | `…/provider_dispatch/stream_json_turn.rs:181-194,196-211` | 스풀 예약, `-p` 실행 | **분기**(`acp_selected` → `agy_acp::run_turn`) |
| 6 | `…/provider_dispatch.rs:305-317,531-533` | iMessage 턴 경로 고정, StreamJsonCli 분기 | 유지 |
| 7 | `src/services/stream_json_cli/dialects/agy.rs:18-122`, `runner.rs:59-240`, `codec.rs:115-360` | `-p` argv, spawn, 취소, 코덱 | 유지(지금 경로) |
| 8 | `src/services/stream_json_cli/runner/agy_recording.rs` (삭제됨, #8339), `src/services/tui_o/store/agy_spool.rs`의 `AgySpool` | 스풀 기록 규약 | 삭제했다. ACP 출력은 `agy-delivery` journal에 쓰고, `agy_spool.rs`에는 `ImessageSource`와 `AgyTarget`만 남는다 |
| 9 | `src/services/tui_o/store/agy_spool/replay.rs` (삭제됨, #8339), `src/services/tui_o/writer/host/agy_host.rs` (삭제됨, #8339), `src/services/tui_o/writer/agy_delivery/mod.rs:87,98`, `src/services/discord/outbound/o_writer_io/agy.rs:20-93`, `src/services/tui_o/channel_policy/agy.rs:40-66` | 스풀 재생, writer, 전달 | 스풀 재생은 삭제했다. writer와 전달은 유지 |
| 10 | `src/services/discord/runtime_bootstrap/queued_recovery/agy_shadow.rs` (삭제됨, #8339), `…/runtime_bootstrap/o_writer_host.rs:549` | 부팅 shadow, writer host | 부팅 shadow는 삭제했다. writer host는 유지 |
| 11 | `src/services/imsg_reply/agy_input.rs:52-142`, `src/server/routes/agents_turn_deliver.rs:255`, `…/agents_turn_deliver/agy_input.rs:28`, `…/router/intake_dispatch/queued.rs:102,248,407`, `…/headless_turn/replay_start.rs:72-87`, `…/recovery_engine/restore_inflight.rs:139` | iMessage custody, 큐, 복구 보류 | 유지 |
| 12 | `src/services/discord/router/intake_gate.rs`의 `handle_event` → `busy_inject::offered`, `IntakeQueueCommitSource::BusyActiveTurn` | **실행 중 Discord 입력** | 유지(giant, 손대지 않음) |
| 13 | `src/services/discord/router/intake_gate/busy_inject.rs:283-298`(`offered`), T3 이전 311–357행(`attempt`), (`settle`: ➕ 반응, 핸드백 시 큐 앞자리와 checkpoint 전진) | busy inject | **보강**. Antigravity ACP 턴이면 `covers` 앞에서 `acp_steer::offer`를 부른다. 핸드백 경로는 쓰지 않는다. 본체는 새 child `intake_gate/busy_inject/acp_steer.rs`(부모 `busy_inject.rs`의 `mod` 한 줄)에 둔다 |
| 14 | `src/services/discord/health/turn_deliver/inject.rs:342-367`(`has_inject_turn`), `:399-410`(`resolve`: Claude/Codex 외에는 `provider_unsupported`) | 주입 대상 판정 | 유지. ACP 분기는 13에서 먼저 처리한다 |
| 15 | `src/services/discord/health/turn_deliver/prepared.rs:75`, `src/services/discord/health/turn_deliver.rs:322-355` | HTTP 입력. agy 선택 채널은 주입하지 않는다 | 유지(iMessage는 큐에 남긴다, 6.5절) |
| 16 | `src/services/discord/commands/control.rs:76-97,544,670,831`, `src/services/turn_lifecycle.rs:98`, `src/server/routes/queue_api.rs:209`, `src/server/routes/kanban.rs:147` | clear·stop·API 취소 | **보강**(clear/reset 때 자식을 닫고 세션을 지운다). 취소는 CancelToken을 통한다 |
| 17 | `src/services/discord/turn_bridge/retry_state.rs:184`, `src/services/discord/inflight/host_recovery_guard.rs` | 세션 리셋 | **보강**(ACP 세션 삭제) |
| 18 | `src/services/discord/commands/model_picker.rs` (`cmd_model`), `src/services/discord/model_catalog.rs` (`model_hint`) | 모델 | **보강**(세션 `configOptions`) |
| 19 | `src/services/discord/turn_bridge/stream_loop/content_arms.rs:339-357`, `…/turn_bridge/response_delivery.rs:116-127`, `src/services/discord/inflight/store.rs:497`, `…/turn_bridge/stream_tick/runtime.rs:222` | #8160 | 유지(9절) |
| 20 | `src/db/turns.rs:246-285`(`consumed_origin_ids`) | 한 턴이 여러 원본을 소비한 영수증 | 유지. steering 입력의 원본을 여기 더한다 |
| 21 | `src/services/routines/agent_executor/launch.rs:6-72`, `src/services/provider_exec.rs:102-121`, `src/config/test_instance/agy_cell.rs:42-124`, `scripts/e2e/agy_cell/E-65.yaml` | 루틴, 단순 실행, E2E 셀 | 유지(12절) |
| 22 | `src/services/discord/turn_stop/interrupt_policy.rs (T3 이전 32행),67`, `src/services/provider/registry.rs` (`resolve_kind_runtime_path`), `src/services/provider_auth_profile.rs:212,308` | 인터럽트 계획, 바이너리, 인증 overlay | 유지. ACP 자식도 같은 overlay를 쓴다 |

### 4. 입구 변환 경계

> **[상태]** 출구(`StreamMessage`와 `AgySpool`)는 대체됨 → 1절 '출력·게시 경로'(ACP 이벤트를 `agy-delivery` journal에 바로 넣는다). 4.1의 생각 행은 #8549 결정으로 고쳤다. stopReason별 매핑 세부는 미결/옛 판(S2·S4a). 4.2(턴 밖 갱신)는 미결이다. stopReason 뒤 글의 귀속은 S1 관측에서 먼저 잰다. 4.3·4.4는 대체됨.

#### 4.1 매핑

ACP 어댑터(`agy_acp::turn`)는 기존 runner와 같은 두 출구로만 내보낸다. 하나는 `Sender<StreamMessage>`(turn_bridge), 다른 하나는 예약된 `AgySpool`(writer)이다. steering된 턴에서도 출구는 이 둘뿐이다. 이어지는 글은 같은 턴의 출구로 계속 흐른다.

| ACP 입력 | 내부 이벤트 | 스풀 | 비고 |
|---|---|---|---|
| attach 결과 sessionId | `Init`(4.3절 값) | `init(uuid)` | UUID가 아니면 실패로 닫는다 [U1] |
| `agent_message_chunk` | `Text` | `delta` | 열린 prompt가 하나도 없을 때 온 것은 버리고 수만 센다(4.2절) |
| `agent_thought_chunk` | `Thinking{summary: None}` | 없음 | **고침(#8549, 12-01):** 글을 버리지 않고 라벨 줄 `-# 💭 생각`을 붙여 게시한다. Done의 누적 글과 '누적 글이 비면 실패' 판정에는 섞지 않는다(1절 '출력·게시 경로') |
| `tool_call` / `tool_call_update` | `ToolUse` / `ToolResult` | 없음 | 크기를 제한한다(T3 `AntigravityProtocol.ts:379-409`) |
| `plan`·`available_commands_update`·`current_mode_update`·`config_option_update`·`session_info_update` | 없음(진단) | 없음 | 모델 목록 캐시만 갱신한다 |
| `usage_update` | `StatusUpdate`(알려진 필드) | 없음 | [U2] |
| `session/request_permission` | 없음 | 없음 | 정책으로 답한다(10절) |
| `fs/*`·`terminal/*` 요청 | 없음 | 없음 | capability를 false로 알리고, 요청이 오면 -32601로 답한다 |
| 턴의 **마지막** 열린 prompt 응답 `end_turn` | `Done{누적 글}` | `done` | 누적 글이 비면 실패다(`codec.rs:429`와 같은 규칙) |
| steering된 앞 prompt의 `end_turn` | 없음(턴 계속) | 없음 | 6.2절 |
| 턴 토큰이 취소된 턴의 종료(`cancelled` 응답, 강제 종료, 취소 기한 포함) | 없음(추가 terminal 메시지 0) | `fail(Cancelled)` | `-p` runner와 같다: 취소를 보면 메시지 없이 끝나고(`runner.rs:172-176,240-241`) 스풀만 `Cancelled`로 닫는다(`runner.rs:80-82`). 취소 표시와 정산은 turn_bridge의 기존 취소 경로가 맡는다(`stream_loop.rs:222-225`) |
| 토큰 취소 없이 agy가 스스로 낸 `cancelled` | `Error` | `fail(Cancelled)` | 그대로 |
| `max_tokens`·`max_turn_requests` | 글이 있으면 `Done`과 잘림 안내, 없으면 `Error` | `done`/`fail` | [U3] |
| `refusal` | `Error` | `fail` | T3 `AntigravityTurnOutcome.ts:143-158`(쿼터) |
| JSON-RPC 오류(-32000 등) | `Error` | `fail(Spawn)` | 인증 안내만 게시하고 로그인 URL은 중계하지 않는다 |
| EOF, 기한 초과 | `Error`(취소 중이면 cancelled) | `fail` | 턴의 모든 입력에 대해 |

업스트림 오류 문장이 `end_turn`으로 오는 경우가 있다. T3는 대화 DB step type 17로 이를 가린다(`AntigravityTurnOutcome.ts:88-245`). 이 판정은 조각 3에서 붙인다 [U11]. 그 전에는 지금 `-p` 경로와 똑같이 그 문장이 게시된다.

#### 4.2 턴 밖 갱신

백그라운드 명령이나 `schedule`이 prompt 응답 뒤에 스스로 출력을 흘리는 경우가 있다(T3 `AntigravityProtocol.ts:49-66`). 열린 prompt가 없을 때 온 출력은 소유할 입력이 없다. 그래서 다음 턴에 섞지 않고 버리며, 수와 로그만 남긴다. 지금 `-p` 경로에서도 이런 출력은 없다. 게시는 후속 후보로 둔다.

#### 4.3 세션 ID와 스풀 예약

- ACP 세션 ID는 공용 provider 세션 칸에 넣지 않는다. 대신 `<runtime_root>/agy_acp/<destination>/session.json`에 둔다. 이 파일은 소유자 전용이고, 원자적으로 교체하며, symlink를 거부한다.
- turn_bridge에는 요청이 가져온 세션 값을 그대로 돌려준다. 공용 칸이 그대로인지는 [U4]로 둔다.
- 스풀 예약은 attach 뒤, 그리고 턴 첫 `session/prompt`보다 앞에 한다. `resume` 칸에는 실제 세션 ID를 적는다.
- #8274 2절의 "예약 전 spawn 금지"는 "예약 전 prompt 금지"로 읽는다. 이 해석은 [설계 이탈]이며 리뷰 대상이다. steering 입력은 스풀 형식을 바꾸지 않는다. 대신 턴의 inflight `input_origin_ids`와 turns `consumed_origin_ids`에 원본을 더한다(6.2절).

#### 4.4 바뀌는 파일과 그대로 두는 파일

- **새 파일:** `src/services/agy_acp/{mod,rpc,wire,child,turn,store,attach,steer,permission,outcome}.rs`, `src/services/discord/router/intake_gate/busy_inject/acp_steer.rs`, `src/services/discord/turn_bridge/receipt_origins.rs`
- **바뀌는 파일:** `stream_json_turn.rs`(분기, 플래그), `intake_turn.rs`(인자 하나), `src/config` 한 곳(`agy_acp.enabled`, 기한), `src/services/mod.rs`(mod 한 줄), `intake_gate/busy_inject.rs`(ACP 호출 한 곳), `control.rs`, `retry_state.rs`, `host_recovery_guard.rs`, `model_picker.rs`, `model_catalog.rs`, `recovery_engine/restore_inflight.rs`(호출 한 줄), `turn_bridge/turn_analytics.rs`(영수증 병합 호출), `turn_bridge/mod.rs`(mod 한 줄)
- **가시성만 바꾸는 giant 파일:** `src/services/process.rs`(`from_persisted`의 `cfg(test)` 제거, `unix_process_presence`를 `pub(crate)`로)
- **그대로:** 3절의 유지 행 전부. `intake_gate.rs`(1,414줄)는 손대지 않는다.

### 5. 프로세스 수명

> **[상태]** 대체됨 → 1절 '방식·프로세스 수명'·'재시작 생존'·'무활동 종료'(12-01 중계 결정). 채널 상주 자식, 15분 무활동 감시(5.2-8), 부팅 실패 처리(5.2-10), 옛 자식 그룹 정리(5.2-12)는 현재 판에서 중계 재부착과 무활동 판정으로 바뀌었다. Windows(비대상)는 기존 자식 방식을 유지하므로, 5.2의 Windows 설명은 Windows에 한해 미결/옛 판으로 남는다. 5.3의 `systemPrompt.append` 실측·fallback 스위치는 12-01에 완료 조건에서 뺐고, app-data-dir는 미결/옛 판.

#### 5.1 비교와 선택

| | 턴마다 `agy acp` | destination 상주 |
|---|---|---|
| 흐름 | 입력 → spawn → initialize → resume → prompt → stopReason → 종료 | 첫 입력 → spawn → initialize → resume/new → prompt…(턴 사이 유지) → 죽음·clear·유휴 만료·재시작 때만 다시 띄움 |
| 비용 | 턴마다 기동과 resume 왕복이 든다(T3 메모로는 기동마다 약 1GB 압축 해제, [U5]) | destination마다 상주 메모리가 든다. 유휴 만료 30분으로 줄인다 |
| steering | 턴 안에서만 가능하다. 턴 경계와 프로세스 경계가 같아 늦게 온 입력이 종료와 경합한다 | 세션이 살아 있어 자연스럽다 |
| 위험 | 반환 경계는 단순하다. 사용 형태가 `-p` 자동 루프처럼 보인다 | incarnation 간 늦은 응답, clear 뒤 옛 세션, 취소 무응답, steering 경합을 막아야 한다 |
| 모델 | PerTurn GREEN | Design·DesignLoad GREEN. 변이는 각각 `expected.tsv`의 규칙만 깬다(17절) |

**선택: 상주.** 허용된 사용 형태(D0)인 "사람이 모는 대화형 클라이언트"에 맞는다. 기본 동작인 steering과 세션을 유지하는 cancel도 상주 세션에서 의미가 있다.

#### 5.2 상주 규칙

1. destination마다 actor 하나가 자식 하나와 세션 하나를 소유한다. 자식은 기존 `configure_child_process_group`(`src/services/process.rs:84-97`, Unix는 `process_group(0)`, Windows는 `CREATE_NEW_PROCESS_GROUP`)으로 띄운다. 지금 stream-json runner가 이미 이 방식이다(`src/services/stream_json_cli/runner.rs:104-106`). 종료는 새로 만들지 않고 기존 플랫폼 분기를 그대로 쓴다. Unix는 자식 PGID에만 신호를 보내고, Windows는 자식 PID 기준 `taskkill /PID <pid> /T /F`로 그 트리만 끝낸다(`process.rs:579-583`). 진입점별 호출은 13의 표다. AgentDesk 자신이나 다른 destination의 자식에는 닿지 않는다. `--process-per-session`은 쓰지 않는다.
   - `agy_acp::child`는 자식을 `std::process::Child`로 띄우고 기존 `StreamChild`(`src/services/process/stream_child.rs:13-149`)에 맡긴다. 전용 blocking 스레드 하나가 `StreamChild::wait`(`:137-148`)를 돈다. stdin·stdout은 runner처럼 reader·writer 스레드와 채널로 actor에 잇는다.
   - `StreamChild`에는 **자식 전용** `CancelToken::new()`(`src/services/provider.rs:269`)를 넘긴다. 턴의 CancelToken은 넘기지 않는다. 그 토큰을 취소하면 `wait`가 `terminate`를 부른다. 상주 자식은 턴보다 오래 살기 때문이다.
   - 자식을 거두기 전까지 Unix PID는 재사용되지 않는다. 그래서 종료 시점의 identity 확인도 기존 함수에 맡긴다.
2. spawn 명령은 `agy acp --dangerously-skip-permissions --app-data-dir <D> [--gemini-dir <P>]`이다(D1 = A, 10절). cwd는 채널 작업 폴더, env는 기존 auth overlay에 `AGY_CLI_DISABLE_AUTO_UPDATE=1`을 더한 것이다. 사설 `TMPDIR`을 쓴다.
3. initialize에는 `protocolVersion: 1`, `clientInfo{name:"agentdesk"}`를 보낸다. 다른 클라이언트로 위장하지 않는다(T3 구버전의 `zed` 위장 금지). fs·terminal capability는 false로 둔다. 응답의 capability와 `agentInfo.version`은 기록한다.
4. authenticate는 보내지 않는다. 캐시된 자격을 쓴다. -32000이면 인증이 필요하다는 안내를 게시하고, 로그인 URL은 중계하지 않는다.
5. attach는 다음 순서다. 저장 세션이 없으면 `session/new`다. 있으면 resume capability가 있을 때 `session/resume`, `loadSession`만 있을 때 `session/load`를 쓰되 응답 전 갱신은 버린다. 거절되면 `session/new`로 열고, 그 턴의 답 앞에 맥락 손실 안내 한 줄을 붙인다.
6. prompt는 스풀 예약과 inflight 저장(write-ahead)을 끝낸 뒤에만 쓴다.
7. 대기 맵 키는 `(incarnation, request id)`다. 리더 task는 자기 incarnation이 아닌 줄을 버린다. steering된 앞 요청은 자기 응답이 올 때까지 맵에 남긴다.
8. 무활동 15분 또는 취소 15초가 지나면 그 자식만 강제 종료한다(13 표의 "강제 종료"). 열린 턴은 실패 또는 취소로 닫는다.
9. 유휴 30분이 지나면 정상 종료한다(13 표의 "정상 종료"). 저장 세션은 남긴다.
10. 부팅 때 자식을 미리 띄우지 않는다. 내구 기록이 있고 종료 기록이 없는 턴은, inflight `input_origin_ids`에 든 입력(steering된 입력 포함)을 모두 덮는 실패 안내로 닫는다. 다시 보내지 않는다. 종료 기록이 있는데 게시가 안 된 턴은 writer가 게시한다. 첫 spawn 전에 12의 옛 자식 정리를 끝낸다.
11. incarnation 번호는 actor 메모리에만 둔다. 재시작하면 옛 리더 task가 없으므로 내구 기록이 필요 없다.
12. **소유 자식 정리(크래시 뒤).** 부모가 죽을 때 자식이 같이 죽는지는 플랫폼마다 다르다.
    - spawn 직후 `<runtime_root>/agy_acp/<destination>/child.json`에 `{pid, pgid, starttime, macos_lstart_hash}`를 원자적으로 쓴다(`crate::domain::atomic_write::prepare`→`publish`, `src/domain/atomic_write.rs:51,85`). identity 값은 기존 `ProcessIdentity::capture`(`process.rs:177`)의 `persisted_starttime`·`persisted_macos_lstart_hash`(`:269,273`)다. 13 표의 종료가 끝나 `StreamChild::wait`가 돌아오면 기록을 지운다.
    - **Windows:** dcserver는 자식을 띄우기 전에 자기 자신을 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job에 넣는다(`src/services/platform/windows_job.rs:16-56`, 호출 `src/cli/dcserver.rs:881-885`). 크래시를 포함해 dcserver가 끝나면 OS가 자식 트리 전체를 닫는다. 그래서 부팅 때 남은 `child.json`은 신호 없이 지우기만 한다. Windows에는 PID 재사용을 가릴 identity가 없다(`ProcessIdentity::probe`·`process_group_probe`는 `cfg(unix)`). 기록된 PID에 `taskkill`을 보내면 남의 프로세스를 죽일 수 있어서 보내지 않는다.
    - **Unix:** 자식이 다른 그룹에 있으므로 고아로 남을 수 있다. 부팅은 그 destination의 첫 spawn 전에 `agy_acp::child::sweep_recorded`로 아래 표를 적용한다. 리더만 죽고 손자가 남은 그룹도 이 표가 정리한다.

    | 리더 `ProcessIdentity::from_persisted(..).probe(pid)` | pid 존재 `unix_process_presence(pid)` | 그룹 `process_group_probe(pgid)` | 처리 |
    |---|---|---|---|
    | `Same` | — | — | `kill_pid_tree_if_identity_matches(pid, identity)`(`process.rs:519-536`). 그룹이 `Gone`이 되면 기록을 지운다 |
    | `GoneOrReused` | `Gone` | `Live` | 리더만 죽고 하위 프로세스가 남은 경우다. POSIX는 그룹이 살아 있는 동안 그 번호를 새 PID로 주지 않으므로 이 그룹은 옛 자식의 것이다. `kill_pid_tree(pgid)`(`:506-516`)는 리더가 없으면 그룹에 SIGTERM을 보내고, 그룹이 남으면 SIGKILL을 보낸다(`:545-576`). `Gone`을 확인한 뒤 지운다 |
    | `GoneOrReused` | `Live` | 무관 | PID가 재사용됐다면 옛 그룹은 그 전에 이미 사라졌다(같은 POSIX 규칙). 신호 없이 지운다 |
    | `GoneOrReused` | `Gone` | `Gone` | 지운다 |
    | `ProbeError`, 또는 처리 뒤에도 그룹 `Live` | | | **보류.** 기록을 유지하고 그 destination에는 spawn하지 않는다. 이번 입력은 "이전 agy 정리 실패" 실패 안내로 닫는다(조용한 유실 아님). 다음 입력에서 다시 판정한다 |

    - `process.rs`(1,255줄)는 가시성만 바꾼다. `from_persisted`(`:260-261`)의 `#[cfg(test)]`를 떼고, private `unix_process_presence`(`:338-339`)를 `pub(crate)`로 연다. 새 책임은 얹지 않는다.
    - 정리가 끝나기 전에는 같은 destination에 새 자식을 띄우지 않는다. 옛 자식이 같은 세션을 계속 쓰는 상태에서 새 자식이 resume하는 일을 막기 위해서다(모델 `SweepOrphan`).
13. **종료 진입점과 부르는 함수.** 모든 진입점은 아래 두 동작 중 하나로 모인다. 직접 신호를 보내는 새 함수는 만들지 않는다.
    - **강제 종료:** 자식 전용 토큰 취소 → `StreamChild::wait`가 `StreamChild::terminate`(`stream_child.rs:125-135`) 호출 → `process::kill_child_tree`(`process.rs:588-595`) → `kill_pid_tree`(`:506-516`).
    - **정상 종료:** stdin writer를 닫고 `StreamChild::wait`가 2초 안에 돌아오는지 본다. 돌아오지 않으면 강제 종료로 넘어간다. 2초는 [U14]로 정한다.

    | 진입점 | 동작 | Unix에서 실제로 일어나는 일 | Windows에서 실제로 일어나는 일 |
    |---|---|---|---|
    | Cancel(`!stop`·`/stop`·API cancel) | `session/cancel` 알림만 보낸다. 15초 안에 `cancelled`가 없으면 아래 "기한 초과" | 프로세스 동작 없음 | 같음 |
    | Terminate(hard stop) | 강제 종료 | `kill(-pgid, SIGTERM)` → 200ms → 리더 identity가 맞거나 리더가 없고 그룹이 남으면 `kill(-pgid, SIGKILL)`(`process.rs:545-576`) → `child.kill`·`wait` | `taskkill /PID <pid> /T /F`(`:579-583`) → `child.kill`·`wait` |
    | `/clear`·`!clear` | 열린 prompt가 있으면 강제 종료. 없으면 `session/close`(지원 시) 뒤 정상 종료 | 위 둘 중 하나 | 위 둘 중 하나 |
    | stop(서비스 정지, 스위치 끄기, 유휴 만료) | 정상 종료 | stdin EOF로 끝나면 `observe_exit`가 남은 그룹을 SIGTERM→SIGKILL한다(`stream_child.rs:51-111`, WNOWAIT로 PID를 잡은 채). 2초를 넘기면 강제 종료 | stdin EOF로 끝나면 거두기만 한다. 2초를 넘기면 강제 종료 |
    | 기한 초과(취소 15초, 무활동 15분) | 강제 종료 | Terminate와 같다 | Terminate와 같다 |
    | 자식 스스로 종료(EOF) | 없음(`wait`가 돌아옴) | `observe_exit`가 남은 그룹을 정리한다 | 거두기만 한다. 손자가 남을 수 있고 dcserver가 끝날 때 job이 닫는다. 지금 `-p` 경로(`StreamChild`의 Windows 분기)와 같다. 넓히지 않고 후속 F3로 둔다 |
    | AgentDesk 크래시 | 다음 부팅의 12 | 12의 표 | job이 이미 닫았다. 기록만 지운다 |

#### 5.3 시스템 프롬프트와 저장소 분리

- 시스템 프롬프트: `_meta.antigravity.systemPrompt.append`를 지원한다고 알려 오면 new/resume 때 한 번 보낸다(T3 `AntigravityAcpSupport.ts:86-104`). 그렇지 않으면 세션의 첫 prompt와, 해시가 바뀐 뒤 첫 prompt에만 기존 봉투(`dialects/agy.rs:124-127`)를 붙인다. steering prompt에는 붙이지 않는다 [U7].
- app-data-dir: 기본값은 분리(`antigravity-acp`)다. 전환 뒤 첫 턴은 새 세션이며, 맥락 손실 안내를 붙인다. 공유했을 때 기존 `-p` 대화를 resume할 수 있는지는 조각 2 운영 확인으로 정한다 [U6].

### 6. 실행 중 입력과 ACP steering

> **[상태]** 원칙(B-noreturn: steer 오류는 큐로 돌리지 않고 턴에 남아 안내로 덮인다, HTTP iMessage 실행 중 입력은 큐)은 현재 판과 같다. 세부 절차(6.2-3 inflight write-ahead, 6.2-3a 영수증 병합)는 현재 판의 내구 Need·Barrier·Intent, 입력별 결과, O Consume으로 대체됨 → 1절 '실행 중 입력'·'terminal 권위'. 6.4.1(오류 분류)·6.4.2(F4)·6.5는 미결/옛 판.

#### 6.1 (a) 지금 agy의 busy 입력 처리

1. Discord 메시지가 실행 중인 agy 채널에 들어온다. `intake_gate.rs`에서 `busy_inject::offered`가 먼저 이 메시지를 받는다(`busy_inject.rs:283`).
2. `owner_takes`·`covers`(env `ADK_BUSY_INJECT_DISCORD_CHANNELS` 게이트, `busy_inject.rs:22-92`)를 지나면 `attempt`로 간다. `has_inject_turn`(`inject.rs:342-352`)은 mailbox에 cancel token이 있으면 provider와 상관없이 참이다. 그러나 `resolve`(`inject.rs:399-410`)가 Claude/Codex 외에는 `provider_unsupported`로 `NotSent`를 낸다.
3. `settle`(`busy_inject.rs`)은 `NotSent`를 받으면 false를 돌려준다. 메시지는 `intake_gate.rs`의 `handle_event`에서 `BusyActiveTurn` 큐로 들어가고, 앞 턴이 끝난 뒤 새 턴(새 `agy -p` 프로세스)으로 실행된다.
4. HTTP iMessage는 `turn_deliver/prepared.rs:75`에서 agy writer 선택 채널이면 주입하지 않는다. 큐 custody로 간다(`intake_dispatch/queued.rs:102`).
5. 정리하면 지금 agy에는 busy inject가 없다. 실행 중 입력은 항상 다음 턴이 된다.

#### 6.2 (b) ACP에서의 순서, 응답, stopReason

T3 기준 의미는 다음과 같다(`adapter.ts:566-571`). agy는 실행 중 두 번째 `session/prompt`를 받으면 앞 prompt에 `end_turn`으로 답하고, 같은 턴을 새 prompt 아래에서 이어 간다. 도구와 하위 에이전트는 그대로 둔다. agy 1.5.0 이상이 이렇게 동작하고, 1.4는 큐잉한다(`AntigravityAcpSupport.ts:76-84`). 공식 문서에는 앞 응답의 형태가 적혀 있지 않다 [U13]. 그래서 설계는 두 동작(steer, 큐잉) 모두에서 같은 결과가 나도록 만든다.

1. **받기:** 사람이 쓴 Discord 입력 B가 `busy_inject::offered`에 들어온다. provider가 Antigravity이고 스위치가 켜져 있으며 그 destination에 ACP 턴 T가 있으면, `covers` 게이트보다 먼저 `acp_steer::offer(B)`를 부른다.
2. **판정(actor 안, 원자적):** T에 열린 prompt가 하나라도 있으면 steer를 받는다. 열린 prompt가 없으면(T가 마지막 응답을 받아 닫히는 중이면) `NotSent("turn_closing")`를 낸다. B는 아직 보내지 않았으므로 지금 BusyActiveTurn 큐로 간다.
3. **내구 기록(write-ahead):**
   - `inject_disposition::claim_source`는 메모리 표와 Weak lease라서(`src/services/discord/inject_disposition.rs:239-258`) 부팅 복구의 근거가 될 수 없다. 내구 소유자는 T의 inflight 행이다.
   - prompt를 쓰기 전에 B의 원본을 T의 기존 inflight `input_origin_ids` 칸(`src/services/discord/inflight/model.rs:151`)에 더한다. 저장은 기존 identity-gated 저장 `save_inflight_state_if_identity_unchanged`(`src/services/discord/inflight/save_store/identity_gate.rs:44-53`)를 쓴다. 새 칸도 새 저장 함수도 없다. `inflight/model.rs`(1,441줄)는 giant라 손대지 않는다.
   - 저장이 `Saved`가 아니면(T의 행이 바뀌었거나 IO 오류) B를 보내지 않고 `NotSent` → 지금 큐로 보낸다. 보내지 않았으므로 중복도 유실도 없다.
   - 저장한 뒤에만 checkpoint를 B 너머로 옮기고 prompt를 쓴다. 그래서 catch-up은 B를 다시 실행하지 않는다.
   - 부팅·표시된 행·강제 정지의 영수증(`src/services/discord/receipt_settle.rs`)은 디스크 행의 이 칸을 그대로 읽는다. `src/db/turns.rs:239-289`가 합집합으로 누적한다. 다만 bridge의 완료 영수증은 메모리 사본을 쓴다. 그래서 완료 직전에 디스크 원본을 병합한다(아래 3a). 그러면 B는 T의 답, 취소, 실패 중 어느 쪽이든 T의 게시 하나와 영수증 하나에 덮인다.
   - 칸에서 원본을 빼는 일은 없다. steer 오류가 와도 B는 T의 구성원으로 남는다(6.4). 그래서 제거와 저장 사이의 경계가 없다.
   - 그래서 steer가 실패한 B도 T의 `consumed_origin_ids`에 남는다. 이것은 의도다. catch-up과 부팅이 B를 다시 실행하지 않게 하고, 다시 보낼지는 안내를 본 사람이 정한다. 다시 보낸 글은 새 message id다.
   - 어느 steer가 오류로 끝났는지와 그 종류는 actor 메모리에만 둔다. 게시의 안내 문구를 고르는 데만 쓴다. 재시작으로 잃어도 부팅 실패 안내가 B를 덮으므로 유실은 아니다.
3a. **완료 영수증 직전 디스크 원본 병합:**
   - **문제:** bridge는 시작할 때 inflight를 메모리로 복제한다(`src/services/discord/turn_bridge/mod.rs:427`, `turn_bridge/stream_loop.rs:121-133`). B의 write-ahead는 디스크 행에만 들어가고, bridge 사본은 다음 stream tick 병합에서야 B를 안다. 그 전에 취소가 오면 bridge는 tick 없이 끝난다(`stream_loop.rs:220-225`). 종료 저장 병합은 pending message 후보가 있을 때만 돈다(`turn_bridge/stream_loop/exit_reconcile.rs`). 그래서 완료 영수증(`turn_bridge/completion_postlude.rs:904-919` → `turn_bridge/turn_analytics.rs:26-67`, `consumed_origin_ids: &inflight_state.input_origin_ids`는 `:49`)에 B가 빠질 수 있다. 영수증 뒤에 행을 지우면 B를 소유한 내구 증거도 사라진다. 1e 델타 리뷰 P1이다.
   - **계약:** `record_terminal_receipt`(`turn_analytics.rs:26-67`)가 `TurnReceipt`를 만들기 직전에 새 child `turn_bridge/receipt_origins.rs`의 `latest_origins(provider, channel_id, &inflight_state) -> ReceiptOrigins`를 부른다. 이 함수는 그 턴의 최신 디스크 행을 읽어 메모리 원본과 병합한다.
     - 읽기는 기존 `inflight::load_inflight_state_read_only_result`(`src/services/discord/inflight.rs:917-933`)다. 없음(`Ok(None)`)과 읽기 실패(`Err`)를 구분한다.
     - 소유 판정은 bridge 완료 경로가 이미 쓰는 두 검사다. `InflightTurnIdentity::from_state(&inflight_state).matches_state(&row)`(`inflight/model/identity.rs:57-63`)와 `row.owned_by_turn_nonce(inflight_state.turn_nonce.as_deref())`(`inflight/save_store/identity_gate/captured_nonce.rs:12-15`)다.
     - 새 원장도 새 inflight 필드도 없다. 거대 파일 `completion_postlude.rs`(1,078줄)는 손대지 않는다. 바뀌는 곳은 `turn_analytics.rs`(562줄)의 호출 몇 줄과 새 child 하나, 부모 `turn_bridge/mod.rs`의 `mod` 한 줄이다.

   | 디스크 읽기 결과 | 처리 | 이유 |
   |---|---|---|
   | 같은 identity·nonce의 행 | 메모리 원본 뒤에 디스크에만 있는 원본을 순서대로 더한다(중복 제거). 그 목록으로 기록한다 | B를 포함한다 |
   | 다른 턴의 행(identity 또는 nonce 불일치) | 합치지 않는다. 메모리 원본만 기록한다 | 남의 원본을 이 턴의 소비로 적지 않는다 |
   | 행 없음(`Ok(None)`) | 메모리 원본만 기록한다 | 행을 지우는 다른 주인은 모두 지우기 전에 디스크 행으로 영수증을 기록한다(`receipt_settle.rs` 모듈 계약 1-2행, 아래 표). 영수증은 합집합으로 누적되므로 잃는 원본이 없다 |
   | 읽기 실패(`Err`) | **기록하지 않는다.** 빈 목록 성공으로 보지 않는다. 기존 보류 경로 `receipt_settle::keep_marked`(`receipt_settle.rs`)로 행에 표시를 남기고 false를 돌려준다. 그러면 `completion_postlude.rs:904-919`의 `receipt_kept`가 참이 되어 행을 지우지 않는다. 다음 admission의 `settle_marked_row`(`:186-195`)나 부팅의 `settle_boot`(`:204-243`)가 디스크 행 그대로(B 포함) 기록한다 | 소유권을 확인하지 못한 채 행을 지우면 B의 증거가 사라진다 |

   - **같은 경계를 쓰는 경로 전수(ACP 턴):**

   | 경로 | 영수증을 쓰는 곳 | 읽는 원본 | 병합 |
   |---|---|---|---|
   | 정상 완료 | `completion_postlude.rs:904-919` → `turn_analytics.rs:26-67` | bridge 메모리 | **거친다** |
   | `!stop`·`/stop`·API cancel | 토큰 취소 → `stream_loop.rs:220-225`(cancel 분기, tick 없음) → 같은 postlude | bridge 메모리 | **거친다** |
   | `/clear`·`!clear` | `commands/control/clear_teardown.rs:243-255` `stop_released_turn`(`PreserveSession`: 행을 지우지 않음) → 토큰 취소 → 같은 postlude | bridge 메모리 | **거친다** |
   | Terminate·기한 초과·자식 EOF | actor가 자식 종료(5.2-13) → 턴 `Error` → bridge → 같은 postlude | bridge 메모리 | **거친다** |
   | DB 기록 실패 뒤 | `keep_marked` → `settle_marked_row`(`router/message_handler/foreign_row.rs:45,84`) 또는 `settle_boot` | 디스크 행 | 필요 없음 |
   | 크래시 재시작 | `recovery_engine/restore_inflight.rs:104` `settle_boot`(`receipt_settle.rs`), `BootReceipts::settle_cleared`, 2a의 ACP 부팅 실패(5.2-10) | 디스크 행 | 필요 없음(디스크가 정본) |
   | 계획 재시작(`restart_mode`) | bridge는 영수증을 쓰지 않고 행을 남긴다(`completion_postlude.rs:896-902`의 `bridge_epilogue_clears_inflight`) → 부팅 | 디스크 행 | 필요 없음 |
   | health 강제 정지 | `health/recovery/runtime_stop.rs:124,163,244` → `receipt_settle::stopped`(`receipt_settle.rs`) | 디스크 행 | 필요 없음 |
   | bridge 진입 거절 | `turn_bridge/bridge_entry_persist.rs:510` → `entry_aborted`(`receipt_settle.rs`) | 디스크 행 | 필요 없음 |
   | tmux·watcher·herdr·native 경로(`tmux_watcher/*`, `turn_finalizer/native_*`, `recovery_engine/herdr_admitted_restart.rs:173`, `health/recovery/carried_turn_close.rs:454`) | ACP 턴은 tmux·watcher·herdr·native를 쓰지 않는다 | — | 해당 없음 |

   - **모델:** 새 변수 `settlerView`(영수증을 쓰는 쪽이 이미 아는 원본)와 동작 `StreamTick`을 두었다. `StreamTick`은 fair가 아니어서, 취소·`/clear`·종료·재시작이 tick보다 먼저 올 수 있다. 새 규칙 `NoMissingOrigin`(게시가 덮은 입력은 그 턴의 영수증에 있다)을 더했다. 변이 ReceiptFromMemory(병합 없이 메모리 원본만)가 이 규칙을 깬다.
4. **전송:** 같은 세션에 `session/prompt{prompt:[B 본문, 첨부]}`를 새 request id로 보낸다. 시스템 봉투는 붙이지 않는다. B 메시지에 ➕ 반응을 단다(`INJECTED_REACTION`과 같다).
5. **응답:**
   - T의 앞 prompt A가 `end_turn`으로 응답해도 B의 prompt가 열려 있으면 T는 계속된다. Done을 내지 않는다.
   - B 이후의 `agent_message_chunk`는 T의 같은 누적 글과 스풀로 이어진다.
   - T의 **마지막** 열린 prompt가 응답하면 그 stopReason으로 T를 닫는다. `end_turn`이면 `Done{A부터 이어진 전체 글}`이다.
   - 큐잉하는 agy(1.4)는 A를 정상 종료한 뒤 B를 새 agy 턴으로 실행하는데, 그 경우도 같은 규칙으로 하나의 T에 담긴다.
6. **취소:** `!stop`이 오면 열린 prompt 전부에 대해 `cancelled`를 기다린다. T는 취소 안내 하나로 닫히고, 그 안내가 A와 B를 함께 덮는다.

#### 6.3 (c) 답 게시 정확히 1

- 게시 단위는 턴이다. T의 terminal 게시(답, 실패 안내, 취소 안내 중 하나) 하나가 T의 모든 구성원(A와 steering된 B들)을 덮는다. B만의 답 게시는 따로 없다. B에는 ➕ 반응이 접수 표시로 달리고, 영수증은 `consumed_origin_ids`다.
- 상태 차트 규칙:
  - `AtMostOnePost`: 입력마다 덮는 게시가 1개 이하
  - `EveryInputSettles`: 받은 입력은 결국 게시 하나에 덮인다. steering 입력과 steer가 실패한 입력도 포함한다
  - `AnswerCoversWholeSteer`: 턴 게시는 구성원의 prompt가 모두 응답한 뒤에만 한다
  - `NoAnswerForRefusedSteer`: steer가 실패한 입력은 안내 없는 답으로 덮이지 않는다. 그 입력을 덮는 게시는 실패 안내 한 줄을 갖는다
  - `NoDuplicateExecution`: 받아들여진 prompt 쓰기는 입력마다 1회
  - `DurableOwner`: 보낸 입력은 언제나 그 원본을 inflight에 가진 턴의 구성원이다
  - `PostOnlyWithDisposition`: 게시 뒤에는 그 턴의 내구 종료 기록이 있다
  - `NoReviveAfterClear`: clear 때 이미 보낸 입력은 다시 큐에 들어가지 않는다(clear 뒤 늦게 온 steer 오류 포함)
  - `NoMissingOrigin`: 게시가 덮은 입력은 steering 입력을 포함해 그 턴의 영수증 `consumed_origin_ids`에 있다(6.2-3a)
- 이 규칙들을 Design에서 확인했다. 도달성 증인 세 가지도 Design에서 실제로 일어남을 확인했다. "steering된 입력이 턴의 답으로 덮임", "실패한 steer가 턴 게시에 덮임", "clear 뒤에 실패한 steer가 턴 게시에 덮임"이다(17절).

#### 6.4 (d) 거절, 무시, 실패의 처리

| 경우 | 처리 | 모델 |
|---|---|---|
| 턴이 닫히는 중(열린 prompt 없음) | `NotSent` → 지금 BusyActiveTurn 큐로 가서 다음 턴이 된다. 닫히는 턴에 합치지 않는다 | 변이 SteerAfterClose(합치면 `AnswerCoversWholeSteer` 위반) |
| B의 `session/prompt`가 오류로 끝남(종류 무관) | B를 T의 구성원으로 둔다. 큐로 돌리지 않고 재전송하지 않는다. ➕는 그대로 둔다(접수 표시). T의 terminal 게시 하나가 B를 덮고 안내 한 줄을 붙인다. 실행 전 거절(6.4.1 ①)이면 "B는 전달되지 않았다. 다시 보내 달라", 결과 불명(②)이면 "B는 처리 결과를 확인하지 못해 다시 실행하지 않았다"다 | `SteerErrored`, 규칙 `NoAnswerForRefusedSteer`, 변이 SteerErrorSilent(안내 없이 덮음)·SteerErrorRequeue(큐로 돌림) |
| `/clear` 뒤에 B의 steer 오류가 늦게 옴 | 위와 같다. B는 T의 구성원이라 clear가 멈춘 T의 취소·실패 게시가 B를 덮는다. 되살아날 경로가 없다 | `Clear`, 규칙 `NoReviveAfterClear`. 변이 SteerErrorRequeue는 이 경로에서 B를 큐로 되살려 그 규칙을 깬다 |
| agy가 앞 응답만 주고 B를 큐잉(1.4) | 6.2-5와 같다. 결과가 같다 | AgyResponds가 가장 오래된 prompt부터 답함 |
| 앞 응답 `end_turn`을 턴 끝으로 잘못 처리 | 금지한다. 턴 끝은 마지막 열린 prompt의 응답이다 | 변이 SteerEarlyClose |
| B는 받았지만 답이 B를 반영하지 않음 | 프로토콜로는 감지할 수 없다. 게시 하나에 덮였으므로 유실은 아니다. 사람이 다시 말한다 [U13] | — |
| 취소, 기한 초과, EOF, 재시작 | 턴 하나의 취소 또는 실패 안내가 A와 B를 함께 덮는다. 다시 보내지 않는다 | Design(Crash·Boot, WatchdogKill, AgyDies) |
| 전송 전 actor가 죽음(자식 없음) | `NotSent` → 큐 | — |

##### 6.4.1 steer prompt 오류 분류(안내 문구 선택)

분류는 안내 문구를 고르는 데만 쓴다. 어느 쪽이든 큐로 돌리지 않고 재전송하지 않는다. 그래서 분류가 틀려도 중복이나 유실은 생기지 않는다. 문구만 틀린다. 모르는 오류는 ②다.

| 분류 | 응답 | 근거 |
|---|---|---|
| ① 실행 전 거절 확실("전달되지 않았다, 다시 보내 달라") | `-32700` Parse error, `-32600` Invalid request, `-32601` Method not found, `-32602` Invalid params(요청 해석·검증 단계), `-32000` Authentication required("before this operation can be performed"). 로컬에서 요청 줄을 쓰기 **시작하기 전에** 파이프가 닫혀 있었던 경우 | ACP schema `ErrorCode`(`agent-client-protocol-schema` 1.21.2 `src/v1/error.rs:145-200`). JSON-RPC 표준 코드의 의미 |
| ② 결과 불명("결과를 확인하지 못해 다시 실행하지 않았다") | `-32603` Internal error, `-32800` Request cancelled(정의가 "Execution of the method was aborted"라 일부 실행을 배제하지 않는다), `-32002` Resource not found(일반 코드라 실행 전 세션 조회 실패라는 증명이 안 된다), 그 밖의 모든 코드(`Other`), 응답 기한 초과, 요청 줄을 쓰기 시작한 뒤의 EOF·파이프 오류 | 같은 schema. T3도 일반 오류를 턴 실패로 처리한다(`packages/provider-acp/src/server/adapter.ts:9337-9386`). 오류로 답한 에이전트도 이미 시작한 도구는 끝낼 수 있다고 전제한다(`:9359-9365`). T3가 재전송하는 "Agent is already processing"(`:158-185`)은 다른 에이전트(pi-agent-core)의 전용 문구라 agy 근거로 쓰지 않는다 |

앞(첫) prompt의 오류는 분류와 상관없이 지금처럼 턴 실패 안내로 닫고 재전송하지 않는다(4.1절).

##### 6.4.2 걷어 낸 반환 설계(후속 후보 F4)

1c·1d는 실행 전 거절이 확실한 B를 큐 앞자리로 되돌리는 설계를 두었다. 그 구성은 내구 Returning 기록, steer 원장, 티켓 없는 `requeue_front` 반환, 부팅 복구, `/clear`의 반환 종료였다. 1d 델타 리뷰가 `/clear` 직후 늦은 거절로 입력이 되살아나는 경합을 찾았고, 코디 결정 i8339-scope-1123으로 이 경계 전체를 걷어 냈다.

이 설계가 맡던 비용은 거절된 드문 입력을 사람이 다시 보내는 것으로 바꾼다. 2b 운영 확인([U13])에서 steer 거절이 잦다고 나오면 후속 F4로 되살린다. 되살릴 때는 1d 델타 리뷰 3절의 최소 계약을 함께 넣는다. clear 시점의 Member 입력에 대한 내구 clear epoch로 늦은 Member→Returning 전이를 막아야 한다. 1d 설계는 `refs/review/i8339-design-1d`(`fe8797c4e7`)의 6.4.2·6.4.3에 남아 있다.

#### 6.5 범위 밖

- HTTP iMessage의 실행 중 입력은 큐에 남긴다. #8274 1b의 원본별 custody 계약(`prepared.rs:75`, `queued.rs:248-287`)을 바꾸지 않기 위해서다. iMessage steering은 후속 F2로 둔다.
- 명령(`!stop` 등)과 `DISPATCH:` 접두는 `offerable`(`busy_inject.rs:236-244`)이 거른다. 그러나 `offerable`은 봇 여부를 보지 않는다. 그래서 `acp_steer::offer`가 사람 작성 여부(`author_is_bot == false`이고 허용된 자동화 작성자가 아님)를 직접 확인한다. 봇 입력은 steering하지 않고 지금 큐로 보낸다.

### 7. 인접 경로와 ACP 대응

> **[상태]** 대체됨 → 1절 '취소·terminate·clear'. 취소 15초 기한과 모델 변경 행은 미결/옛 판.

| 경로 | 좌표 | ACP |
|---|---|---|
| `!stop`·API stop/cancel | `control.rs:670`, `turn_lifecycle.rs:98`, `queue_api.rs:209`, `kanban.rs:147` → CancelToken | 열린 prompt가 있으면 `session/cancel`을 보내고 `cancelled`를 기다린다. 15초를 넘기면 그 자식만 강제 종료한다(5.2-13). prompt를 쓰기 전이면 쓰기를 취소하고 입력을 큐로 돌린다. 대기 중인 permission 요청에는 `cancelled`로 답한다. 자식은 남긴다 |
| Terminate(hard stop) | CancelToken | 기한 없이 곧바로 **그 destination 자식만** 강제 종료하고 취소 안내를 낸다(5.2-13: Unix 그룹 신호, Windows `taskkill /T /F`). AgentDesk와 다른 destination은 계속 돈다 |
| `/clear`·`!clear` | `control.rs:544,831`(큐 폐기, 턴 중단, provider 세션 삭제, agy는 Noop `:90`) | 기존 순서에 다음을 더한다. steering된 입력은 T의 구성원이라 T의 취소·실패 게시가 덮는다. clear 뒤 늦게 온 steer 오류도 같다(6.4). 열린 prompt가 있으면 자식을 강제 종료하고, 없으면 `session/close`(지원 시) 뒤 정상 종료한다(5.2-13). `session.json`을 지운다. 다음 입력은 `session/new`다 |
| 자동 재시도 세션 리셋, 호스트 복구 정리 | `retry_state.rs:184`, `host_recovery_guard.rs` | `session.json`을 지우고 자식을 정상 종료한다 |
| 모델 변경 | `model_picker.rs` (`cmd_model`) | 다음 턴 첫 prompt 전, 유휴 세션에 `session/set_config_option{configId:"model"}`을 보낸다. 거절되면 그 입력은 실패로 한 번 게시한다 |
| 효과 수준 | — | `thought_level` 옵션이 있을 때만 쓴다(조각 3) |
| 재시작·부팅 | `restore_inflight.rs:139`, agy shadow | 5.2-10(steering된 입력도 inflight 원본으로 덮음), 5.2-12(Unix 옛 자식 그룹 정리, Windows는 기록 삭제) |
| 자식 자체 종료 | — | EOF가 열린 턴을 실패로 닫는다. 다음 입력이 respawn과 resume을 한다 |

### 8. 입력 출처 분류

> **[상태]** 미결/옛 판. 현재 판의 접수 계약은 1절 '범위·경로 판정'과 4절.

| 출처 | 작성자 | 소유자 | ACP 자격 | ACP 전송 |
|---|---|---|---|---|
| Discord 채널·스레드·DM 메시지 | 사람(`author_is_bot=false`, `intake_gate.rs:906`) | intake 메일박스 → `intake_turn` | 있음 | 턴이 없으면 새 턴 `session/prompt`, 있으면 steering(6절) |
| Discord 봇 메시지(E2E Test-Announce, 다른 에이전트, 위임 결과 카드) | 봇 | intake | 없음 | 지금 경로(카드는 입력이 아니다) |
| dispatch·파이프라인 | 시스템 | dispatch | 없음 | 지금 경로 |
| 위임 handoff로 들어오는 작업 | 시스템(다른 에이전트) | API handoff | 없음 | 지금 경로(F1) |
| 인증된 iMessage(`/turn/deliver`) | 사람 | `imsg_reply::agy_input` | 있음 | 턴이 없으면 `session/prompt`, 실행 중이면 큐(6.5절) |
| 루틴, `provider_exec` | 시스템 | 각 호출자 | 없음 | 지금 경로(12절) |
| 복구·catch-up 재전달 | 원 입력의 작성자 | recovery engine | 원 입력을 따름 | 내구 기록이 있는 입력은 실패 안내로 닫고 다시 보내지 않는다 |
| 큐에서 복원된 입력 | 큐 기록의 작성자(생산 큐 저장·복원은 bot 플래그를 보존한다. `queued.rs:496,583`의 `author_is_bot:false`는 `#[cfg(test)]` fixture다) | intake | 큐 기록의 사람 증거를 `queued_submission`에서 ACP 판정까지 그대로 넘길 때만 [U8]. 출처 필드가 없는 옛 큐는 자격 없음 | 증거가 없으면 지금 경로 |

### 9. 턴 종료와 #8160

> **[상태]** 대체됨 → 1절 '턴 종료·stopReason·#8160'. #8160은 #8274 writer가 아니라 #8339 S4 절단점 시험으로 흡수한다.

**stopReason만으로는 #8160이 사라지지 않는다.**

- #8160은 turn_bridge의 authoritative Done 처리에서 생긴다(`content_arms.rs:339-357`, 조건 `response_delivery.rs:116-127`). 이 처리가 rollover로 얼린 메시지가 있는데도 오프셋을 0으로 되돌린다. 그러면 단조 저장 거부(`inflight/store.rs:497`)와 권한 상실 정지(`stream_tick/runtime.rs:222`)로 이어진다.
- ACP 어댑터도 `Text` 델타와 `Done{누적 글}`을 내므로 같은 조건을 만든다. steering된 턴은 글이 더 길어지므로 조건을 더 자주 만족한다.
- ACP가 없애는 부분은 프로세스 종료를 기다리던 턴 끝 판정뿐이다. 이제 마지막 응답 하나가 끝을 확정한다.
- 남는 수리는 11-14 결정대로 #8274 writer가 흡수한다. ACP 조각은 같은 긴 답 fixture를 넣었을 때 `-p` 코덱과 ACP 어댑터가 turn_bridge에 같은 메시지열을 준다는 것만 시험한다(넓히지 않음).

### 10. 권한과 #8299

> **[상태]** 플래그(`--dangerously-skip-permissions`)는 현재 판과 같다. AgentDesk가 떨어져 있는 동안의 권한 요청은 현재 판을 따른다(중계는 답하지 않는다). `allow_once` 자동 응답, `interaction_*` 처리는 미결/옛 판.

- **D1 = A(사용자 결정).** ACP 자식을 `agy acp --dangerously-skip-permissions`로 띄운다(`agy acp --help` 1.5.14에 있는 플래그). 그래도 오는 `session/request_permission`에는 `allow_once`를 고른다. 없으면 `allow_always`를 고른다(T3 `AntigravityAcpSupport.ts:156-220`, `adapter.ts:1626-1634`와 같은 순서). 사람이 관리하는 프로필 `settings.json`의 명시 규칙(특히 deny)은 agy가 계속 먼저 적용한다(1절 권한 규칙 행: 명시 규칙이 실행 모드보다 앞선다). AgentDesk는 그 파일을 쓰지 않는다.
- Claude·Codex 채널과 같은 권한 수준이다(#8299 A안과 같은 판단). 포럼 11-12 답변은 consumer 로그인에서 이 플래그를 harness 도구에 쓰는 것을 비준수로 적었다. 사용자는 D0·D1 결정에서 이를 감수했다. 이 근거는 1절에 남긴다.
- 위임형 채널의 로컬 API 호출(2.2절)은 별도 규칙 파일 없이 동작한다.
- `interaction_*` 질문은 권한이 아니라 선택지 질문이다(T3 `AntigravityProtocol.ts:68-73`). 조각 1·2에서는 `cancelled`로 답하고 안내를 남긴다. 조각 3에서는 Discord에 선택지로 보인다.
- 취소할 때 대기 중인 permission 요청에는 `{outcome:"cancelled"}`로 답한다(ACP 명세).
- #8299의 `-p` 변경은 지금 경로(남은 시스템 입력)에 그대로 적용한다. ACP 경로도 같은 플래그를 쓰므로 두 경로의 권한 수준이 같다.

### 11. 모델

> **[상태]** 미결/옛 판. S3b 착수 때 다시 대조한다(1절 '모델').

- 일반 외부 클라이언트에는 Gemini 모델만 열린다. `clientInfo` 위장으로 다른 모델을 얻지 않는다.
- 채널 모델 설정은 "다음 턴 첫 prompt 전 `set_config_option`"으로 동작한다. 목록에 없는 값이면 사용 가능한 목록과 함께 실패를 한 번 게시한다. `-p`로 되돌아가지 않는다.
- `/model` 목록은 ACP 채널이면 actor가 마지막으로 본 `configOptions`를 쓴다. 세션이 없으면 "첫 대화 뒤 갱신"이라고 표시한다. `model_catalog.rs`의 `model_hint` 문구는 스위치가 꺼졌을 때만 쓴다.

### 12. 자동 용도 현황(그대로 둠)

> **[상태]** 자동 용도 경로를 바꾸지 않는 것은 현재 판과 같다. F1은 미결. 마지막 #8297 단락은 대체됨 → 3절.

- 파이프라인 리뷰는 더 이상 agy를 쓰지 않는다. 프로필 질문 루틴은 Gemini API 키 모드로 옮겼다. consumer 로그인으로 도는 자동 agy는 없다(코디 델타 11-23).
- 코드 경로(루틴 `agent_executor/launch.rs`, `provider_exec.rs:102`, dispatch, 봇 입력, 위임 작업 입력)는 바꾸지 않는다. ACP 자격이 없으므로 지금 경로를 지나간다.
- 남은 시스템 입력이 antigravity 채널로 들어오면 그 채널의 인증으로 `-p`가 돈다(위임 handoff, dispatch, 봇 입력). 이것을 consumer 로그인에서 막을지는 후속 **F1**로 둔다. F1 후보는 두 가지다. 하나는 antigravity 대상 시스템 입력을 거절하고 안내하는 것, 다른 하나는 API 키 프로필로 돌리는 것이다.
- #8297의 헤드리스 셀(O3~O5)은 보류 중이다. agy E2E는 ACP 경로를 기준으로 다시 정한다. ① 시험 instance에서 가짜 ACP 에이전트(스크립트 stdio)로 짧은 답, 긴 답, steering, `!stop`, 재시작 뒤 이어 말하기를 시험한다. ② 실제 agy 확인은 사람이 시험 채널에서 한다. 봇 입력으로 실제 agy를 모는 셀은 만들지 않는다.

### 13. 공식 SDK와 직접 구현

> **[상태]** 미결/옛 판.

| | crate(`agent-client-protocol` 5.5.1) | schema crate만(`=1.21.2`) | 직접 구현(선택) |
|---|---|---|---|
| 의존 | 61~75 crate. `process` 기능은 두 번째 reactor를 쓴다 | 32 crate(proc-macro 위주) | 없음 |
| 맞음 | 콜백이 dispatch를 막는다(`jsonrpc.rs:1342-1346`). cwd를 지정할 수 없다(`acp_agent.rs:80-86`) | 타입이 정확하다 | 필요한 v1 부분만 |
| 변동 | 6주에 메이저 2회. schema가 정확히 고정되어 있다 | schema minor를 따라가야 한다 | 모르는 변형은 `Value`로 받아 관용 |
| 크기 | — | 전송부 +400~600 | 약 +900 |

직접 구현 범위는 다음과 같다.

- 줄 단위 JSON-RPC 2.0(16 MiB 상한, JSON이 아닌 줄은 버림)
- `(incarnation, id)` 대기 맵
- 보내는 메서드: `initialize`, `session/new`, `session/resume`, `session/load`, `session/prompt`(steering 포함), `session/cancel`, `session/set_config_option`, `session/close`
- 받는 메시지: `session/update`, `session/request_permission`
- `fs/*`·`terminal/*`은 거절

v2는 범위 밖이다 [U9].

### 14. T3 Code에서 가져올 것

> **[상태]** 미결/옛 판. '15분 무활동 감시' 행은 대체됨(현재 판은 15분 고정 종료를 없앤다).

T3 Code(MIT, `c89ca0a2f2c1d996d9b461568860991febaca04f`)는 읽기만 했다. 동작을 Rust로 옮길 때 옮긴 파일 머리에 MIT 고지를 유지한다. Zed는 참고하지 않았다.

| agy 특유 동작 | T3 위치 | Rust 이식 |
|---|---|---|
| 스레드당 자식 하나, 재사용 | `adapter.ts:7771-7795` | 그대로(destination당) |
| 인증 URL이 JSON이 아닌 stdout 줄로 나옴 | `antigravityAuthSupport.ts:646-710` | 버린다. 중계하지 않는다 |
| eager `authenticate` | `AntigravityAcpSupport.ts:125` | 보내지 않는다 |
| resume 우선, load replay 차단 | `AcpSessionRuntime.ts:2446-2470,1838-1863` | resume 우선. load는 대체 경로로만 쓰고 응답 전 갱신을 모두 버린다 |
| resume 실패 시 조용히 new | `adapter.ts:8027-8048` | new로 열되 맥락 손실 안내를 붙인다 |
| 실행 중 prompt = steer, 앞 prompt는 `end_turn`, 한 턴이 여러 prompt에 걸침 | `adapter.ts:566-571,9149,9789-9885`, `AntigravityAcpSupport.ts:76-84` | 의미는 그대로다(턴 하나, 마지막 응답이 끝). 닫히는 턴에는 steer하지 않는다. T3는 "settle된 prompt 너머로도" steer하지만 AgentDesk는 큐로 보낸다 |
| cancel 15초 뒤 종료 | `AcpSessionRuntime.ts:2608-2660` | 그대로 |
| 업스트림 오류가 `end_turn`으로 옴 | `AntigravityTurnOutcome.ts:88-245` | 조각 3, 읽기 전용 |
| `refusal`이 쿼터를 뜻함 | `AntigravityTurnOutcome.ts:143-158` | 그대로 |
| prompt 끝이 턴 끝과 다름(백그라운드) | `AntigravityProtocol.ts:49-66` | 턴은 stopReason으로 닫는다. 턴 밖 출력은 버리고 센다 |
| 권한과 `interaction_*` | `AntigravityAcpSupport.ts:156-220`, `AntigravityProtocol.ts:68-73` | D1 = A: 플래그와 `allow_once` 자동. `interaction_*`는 조각 3에서 Discord 선택지로 보인다 |
| prompt 오류 처리 | `adapter.ts:158-185`(다른 에이전트의 busy 재전송), `:9337-9386`(일반 오류는 턴 실패), `:9343-9349`(-32800을 삽입 전 취소로 보는 것은 자체 close 직후에만) | 일반 오류는 재전송하지 않는다. 6.4.1의 ① 목록만 반환한다 |
| fs read true, write false | `AntigravityAcpSupport.ts:131-139` | 둘 다 false |
| 모델은 `configOptions`와 `set_config_option` | `AntigravityAcpSupport.ts:238-327` | 그대로 |
| 편집 위치, 일회용 세션 정리 | `AntigravityEditLocation.ts`, `AntigravitySessionFiles.ts:117-168` | 버림 |
| 15분 무활동 감시 | `AntigravityAdapterV2.ts:300-301` | 그대로. steering 때 시계를 다시 맞춘다(`adapter.ts:9836-9846`) |
| 환경 정리 | `antigravityAuthSupport.ts:202-245` | 자동 업데이트 끔과 TMPDIR은 그대로. 가짜 `SSH_CONNECTION`은 쓰지 않는다 |

### 15. 기존 이슈 방향

> **[상태]** 대체됨 → 3절.

- **#8274 계속.** ACP 어댑터는 스풀 생산자를 하나 더할 뿐이다. 3절 9~11행은 바뀌지 않는다. 예약 시점 해석(4.3절)만 리뷰 대상이다. steering 입력은 스풀 형식을 바꾸지 않고 턴 영수증의 원본 목록에 들어간다.
- **#8297 재정의.** 헤드리스 셀(O3~O5)은 보류를 유지한다. agy E2E는 가짜 ACP 에이전트 셀과 사람 확인으로 바꾼다(12절).
- **#8160 흡수 유지.** #8274 writer로 흡수한다(9절).
- **#8299 두 경로 모두 같은 권한 수준.** D1 = A로 ACP 경로도 `--dangerously-skip-permissions`와 `allow_once` 자동 응답을 쓴다.

이슈 댓글 초안은 레인 보고서에 있다.

### 16. 조각 계획

> **[상태]** 대체됨 → 2절. 옛 조각 1은 #8368로 착지했다(기본 꺼짐).

| 조각 | 범위 | 소유 파일(prod) | 추정 | 수용 시험 | 운영 확인 |
|---|---|---|---|---|---|
| 1. 판정과 ACP 핵심(dormant) | `agy_acp.enabled`(기본 꺼짐), `acp_selected`, 사람 출처 판정(8절, [U8]), JSON-RPC 전송, wire 타입, actor(spawn, initialize, new, prompt, cancel, EOF, 기한, incarnation fence), **`StreamChild` 기반 자식 수명과 `child.json`, 플랫폼별 종료, Unix 부팅 전 옛 그룹 정리**(5.2-1, 5.2-12, 5.2-13), 4.1절 매핑, 스풀 기록 | `agy_acp/{mod,rpc,wire,child,turn}.rs`, `stream_json_turn.rs`, `intake_turn.rs`(인자), `src/config` 한 곳, `services/mod.rs`, `process.rs`(가시성 2줄) | 10파일 / +1,050 | ① **자동 경로 불변:** 스위치가 꺼져 있으면 어떤 agy 턴도 ACP 준비를 부르지 않는다. 켜져 있어도 루틴, `provider_exec`, dispatch, 봇 작성(E2E Test-Announce), 원본 claim이 없는 HTTP 헤드리스, 위임 작업 입력은 `execute_streaming`/`execute_recorded`로 간다. 이것을 생산 진입점 `execute_request`에서 단언한다. ② 가짜 에이전트 fixture로 짧은 답, 긴 답, 빈 답, cancelled, EOF, 기한, 옛 incarnation 응답을 넣어 메시지열과 스풀을 확인한다. ③ 긴 답에서 `-p`와 ACP가 같은 메시지열을 낸다. ④ 공용 세션 칸이 그대로다(최초 입력·clear 직후의 None 포함, [U4]). ⑤ **그룹 격리:** 두 destination에 가짜 에이전트(손자 프로세스 하나씩)를 띄우고 한쪽에 hard stop을 하면, 그 자식과 손자만 죽고 시험 부모 프로세스와 다른 destination은 산다. 자식 전용 그룹을 끈 변이에서는 이 시험이 실패한다. 같은 시험의 `cfg(windows)` 판은 `taskkill /T /F` 경로로 손자까지 죽는지 본다(ci-nightly `full_windows`, windows-latest). ⑥ **Unix 부팅 정리:** `child.json`이 맞는 살아 있는 그룹만 정리하고, pid만 같고 시작 시각이 다르면 건드리지 않는다. 리더는 죽고 손자만 남은 그룹(리더 PID 없음, 그룹 `Live`)은 정리한 뒤 spawn한다. probe 오류는 보류와 실패 안내 1회로 끝나고 spawn하지 않는다. Windows 부팅은 기록만 지우고 신호를 보내지 않는다. | 없음 |
| 2a. 세션 수명 | `session.json`, resume/load/거절, 부팅 orphan 실패, clear·리셋·호스트 복구, 모델, 유휴 만료 | `agy_acp/{store,attach}.rs`, `control.rs`, `retry_state.rs`, `host_recovery_guard.rs`, `model_picker.rs`, `model_catalog.rs`, `recovery_engine/restore_inflight.rs` | 8파일 / +700 | LoadLeak, RerunSent, ClearKeeps를 각각 RED 재현에서 GREEN으로 만든다. 거절 resume은 new와 안내 1회, 목록 밖 모델은 실패 1회다. PG 시험은 `pg_throwaway.sh`로 돌린다. | 시험 채널에서 짧은 답, 긴 답, `!stop`, `/clear`, dcserver 재시작 뒤 이어 말하기를 1회씩 확인한다. [U1][U12]를 닫는다. |
| 2b. steering | **busy 입력 → steering**(`acp_steer::offer`, 사람 작성 확인), prompt 전 원본의 inflight write-ahead(6.2-3), steer 오류의 안내 문구(6.4, 6.4.1) | `agy_acp/steer.rs`, `agy_acp/mod.rs`(mod 한 줄), `agy_acp/turn.rs`(안내 줄), `intake_gate/busy_inject/acp_steer.rs`, `busy_inject.rs`(mod 한 줄과 호출 한 곳), `turn_bridge/receipt_origins.rs`, `turn_bridge/turn_analytics.rs`(호출 몇 줄), `turn_bridge/mod.rs`(mod 한 줄) | 8파일 / +450 | SteerEarlyClose, SteerAfterClose, SteerErrorSilent, SteerErrorRequeue, ReceiptFromMemory를 각각 RED에서 GREEN으로 만든다. **원본 영수증(6.2-3a):** 가짜 ACP 에이전트로 B의 write-ahead 저장 직후 stream tick을 막고 `!stop` → 디스크 영수증 `consumed_origin_ids`에 A·B 모두. 같은 지점에서 `/clear`도, 재시작도(부팅 영수증에 A·B). 디스크 읽기 실패를 넣으면 영수증 미기록·행 표시 유지·다음 admission에서 A·B 기록. 디스크 행이 다른 턴이면 그 원본을 합치지 않음. 병합 호출을 지운 뮤턴트는 `!stop`·`/clear` 시험이 B 누락으로 RED. steering 입력은 게시 0개 추가, ➕와 `consumed_origin_ids`, 재시작 뒤 catch-up 재실행 0. steer 오류(두 종류 각각)는 재전송 0, 큐 반환 0, 종류에 맞는 안내 1줄. steering 중 `/clear`를 하고 steer 오류를 늦게 넣으면 큐 반환 0, B를 덮는 게시는 T의 취소 게시 정확히 1. 같은 상황에서 clear 직후 재시작해도 재전송·재큐잉 0. write-ahead 저장이 실패하면 prompt 0, `NotSent` → 큐 1. 봇 작성 입력은 steering하지 않는다. | 시험 채널에서 **실행 중 입력(steer)**과 steer 오류를 프로토콜 로그로 확인한다. [U13]의 wire 순서와 거절 빈도를 기록한다. [U6][U7]을 닫은 뒤 `agy_acp.enabled`를 켠다. 오류 코드 분류 확정은 스위치 전 필수가 아니다. |
| 3. 상호작용과 진단 | `interaction_*` 중계, 업스트림 오류 판정, `thought_level`, 진단(destination별 자식, incarnation, 턴 밖 출력 수, steer 수, 거절 수, 결과 불명 수) | `agy_acp/{permission,outcome}.rs`, `agy_acp/turn.rs`, 진단 route 한 곳, `model_picker.rs` | 5파일 / +350 | `interaction_*` 기한 뒤 거절, 취소 때 `cancelled` 응답, 오류 step fixture | 시험 채널에서 선택지 질문 1회 |
| 합계 | | 파일 중복 포함 | 31파일 / +2,550 | | |

- 조각 1은 +1,050, 2a는 +700, 2b는 +450으로 각각 +1,200 정지선 아래다(추정).
- 2b +450 = 아래 +400에 영수증 병합 약 +50(새 child `receipt_origins.rs` 약 40줄: 읽기·판정·병합·보류 분기, `turn_analytics.rs` 호출과 보류 연결 약 8줄, mod 한 줄)을 더한 값이다.
- steering 본체 +400의 근거: 가장 가까운 기존 코드인 `busy_inject.rs`(Discord 쪽 offer·attempt·settle과 핸드백)이 빈 줄과 주석을 뺀 코드 209줄이다(1e에서 측정). `acp_steer.rs`는 예약과 핸드백이 없어 그보다 작게 약 150줄로 잡았다. actor 쪽 `agy_acp/steer.rs`(열린 prompt 판정, write-ahead 저장, 전송, 오류 종류 기록)는 약 180줄, `turn.rs` 안내 줄은 약 30줄, mod·호출 줄은 약 10줄이다. 합계 약 +370이고 여유를 두어 +400으로 적었다. 1d의 +750에서 원장, 반환 결과 표, 부팅·clear 호출, 가시성 변경이 빠졌다. 1이 +1,150을 넘을 것 같으면 그룹 격리와 옛 그룹 정리(`child.rs`의 해당 부분)를 1b로 나눈다. 1b가 끝나기 전에는 스위치를 켜지 않는다.
- 스위치는 2b 운영 확인 뒤 켠다. 2a만 있을 때 실행 중 입력은 지금처럼 큐로 간다(`acp_steer::offer`가 없으므로 기존 `NotSent` 경로).
- 1,000줄이 넘는 파일(`intake_turn.rs`, `intake_gate.rs`, `provider_dispatch.rs`)에는 인자 전달이나 호출 한 줄만 더하거나 아예 손대지 않는다. 본체는 `agy_acp/`와 `intake_gate/busy_inject/acp_steer.rs`에 둔다. `acp_steer`는 `intake_gate.rs`(1,414줄)가 아니라 `busy_inject.rs`(547줄)의 자식으로 둔다. 그래야 giant에 `mod` 줄도 더하지 않는다.
- 추정 근거는 #8274 조각 실측(1/+340, 2/+465, 3/+560)과 SDK 조사의 LOC 추정이다. 구현 뒤 `pr_cap_prod.py`로 실측한다.

### 17. 상태 차트 결과 요약

> **[상태]** 대체됨 → 5절. 지금 커밋된 모델과 보고서는 이 옛 판 기준이다.

- **규칙(안전 10개와 PROPERTY 1개):** 입력마다 게시 1개 이하(`AtMostOnePost`), 받은 입력은 결국 덮임(`EveryInputSettles`, PROPERTY), prompt 실행 1회(`NoDuplicateExecution`), 남의 응답으로 닫지 않음(`NoForeignResponse`), clear 뒤 옛 세션 금지(`NoPromptToClearedSession`), 게시에는 내구 종료 기록이 있음(`PostOnlyWithDisposition`), steering 입력 조건 2개(`AnswerCoversWholeSteer`, `NoAnswerForRefusedSteer`), 보낸 입력의 내구 소유자(`DurableOwner`), clear 뒤 되살아남 0(`NoReviveAfterClear`), steering 입력의 영수증 누락 0(`NoMissingOrigin`).
- **결과:** 설계 3구성(Design: 상주·resume·steering·steer 오류는 턴에 남기고 안내·완료 영수증 직전 원본 병합·옛 자식 정리, DesignLoad, PerTurn)은 모든 규칙을 통과한다. 변이 10개와 합본 1개는 각각 `expected.tsv`의 규칙만 깬다. 14개 구성 모두 `scripts/ci/statecharts_tlc.py`에서 일치한다(보고서).
- **1e(B-noreturn)에서 바뀐 것:**
  - `SteerRejected`, `ReturnToQueue`, Returning 변수를 걷어 냈다. steer 오류는 두 종류 모두 `SteerErrored` 하나로 모았다. 입력은 턴에 남고, `Settle`이 실패 안내를 붙인다(`noticed`).
  - 반환 변이 3개(SteerRefuseDrop, SteerReturnVolatile, ClearReturnsOld)를 지웠다.
  - `NoAnswerForRefusedSteer`를 "실패한 steer를 덮는 게시는 실패 안내를 갖는다"로 개정했다. 새 변이 SteerErrorSilent(안내 없이 덮음)가 이를 깬다.
  - `NoReviveAfterClear`는 "clear 때 이미 보낸 입력은 다시 큐에 들어가지 않는다"로 넓혔다. 1d 델타 리뷰의 반례는 "clear 때 Member였던 입력이 늦게 거절되어 되살아남"이었다. 이것을 변이 SteerErrorRequeue(오류 난 steer를 큐로 돌림)가 8걸음으로 재현하고 이 규칙을 깬다. 두 prompt 열림 → `/clear` → steer 실패 → 큐로 돌아감이다. Design에서는 막힌다. 경계가 같은 이유로 RerunSent와 합본 Mutants도 이 규칙을 깬다.
  - SteerEarlyClose·SteerAfterClose는 이제 `AnswerCoversWholeSteer`와 `NoAnswerForRefusedSteer`를 깬다. 일찍 게시된 steer가 그 뒤 실패하면 안내가 빠진 게시가 된다.
- **1f에서 더한 것:** bridge 메모리와 디스크 write-ahead의 경계를 넣었다(`settlerView`, `StreamTick`, `receiptHas`). 새 규칙 `NoMissingOrigin`과 변이 ReceiptFromMemory를 더했다.
  - 변이의 최단 경로는 8걸음이다: 두 prompt 열림 → agy 종료(EOF) → 게시와 영수증(B 없음).
  - 취소 경로도 따로 확인했다: 두 prompt 열림 → `!stop` → `session/cancel` → 취소 기한 → 게시와 영수증(B 없음). 같은 모델에 검사용 불변식을 더해 rc=12로 확인했고, 이 불변식은 커밋하지 않았다.
  - Design에서는 증인 `NoMergeOnCancel`이 "취소된 턴의 영수증에 B가 병합으로만 들어감"이 실제로 일어남을 보인다. 재시작은 부팅이 디스크 행으로 정산하므로 병합 없이도 B가 들어간다.
- **모델 밖:** 플랫폼별 종료 호출(Unix 그룹 신호, Windows `taskkill /T`와 dcserver job). Windows는 job이 크래시 때 트리를 닫아 orphan이 생기지 않는다. 그래서 모델의 orphan 경로가 두 플랫폼을 함께 덮는다. 신호가 남의 프로세스에 닿지 않는지는 조각 1 프로세스 시험 ⑤⑥이 맡는다.
- **도달성:** Design에서 steering 응답, 실패한 steer의 턴 게시, clear 뒤 실패한 steer의 턴 게시, 취소된 턴의 영수증 병합이 실제로 일어남을 증인 불변식 위반(rc=12)으로 확인했다.
- 상세는 [보고서](../../statecharts/agy-acp/agy-acp.report.md)에 있다.

### 18. 사용자 결정과 미확인 가정

> **[상태]** D0의 근거는 12-01 전제 변경으로 바뀌었다(약관 6조 개정). D1(권한 우회 플래그)은 현재 판과 같다. F1~F4와 [U1]~[U14]는 미결/옛 판이다.

- **D0: 닫힘.** 사용자 결정(agy-acp-1123)으로 "사람이 직접 모는 대화형 클라이언트"를 전제로 확정했다. 착수 전 필수 목록에서 뺐다.
- **D1: 닫힘, A.** 사용자 결정으로 `--dangerously-skip-permissions`와 `allow_once` 자동 응답을 쓴다(10절).
- **F1(후속 후보):** antigravity 채널로 들어오는 시스템 입력(위임 작업, dispatch, 봇)의 consumer 로그인 `-p` 실행 처분.
- **F2(후속 후보):** 실행 중 iMessage의 steering.
- **F3(후속 후보):** Windows에서 자식이 스스로 끝난 뒤 남은 손자 정리(자식별 job object). 지금 `-p` 경로와 같은 동작이라 이번에 넓히지 않는다. dcserver가 끝날 때는 런타임 job이 정리한다(5.2-13).
- **F4(후속 후보):** 실행 전 거절된 steer의 자동 큐 반환. 2b 운영 확인에서 steer 거절이 잦으면 되살린다. 1d 설계(`fe8797c4e7`의 6.4.2·6.4.3)에 1d 델타 리뷰 3절의 clear epoch fence를 더해야 한다(6.4.2).
- **[U1]** ACP sessionId가 UUID인가. 일반 ACP는 형식을 정하지 않는다. 조각 1의 wire·스풀 경계를 고정하기 전에 실제 `session/new` 결과로 확인한다. 확인 전에는 UUID를 전제하지 않는 문자열로 다룬다.
- **[U2]** `usage_update`와 `StatusUpdate`의 필드 대응. 프로토콜 로그로 본다. U2·U3·U5·U10은 착수 차단 사유가 아니다. 정해진 fallback과 fixture로 진행하고 실측으로 보완한다.
- **[U3]** agy가 `max_tokens`·`max_turn_requests`를 실제로 쓰는가. 프로토콜 로그로 본다.
- **[U4]** 공용 세션 칸이 바이트 단위로 그대로인가. 기존 ID뿐 아니라 최초 입력과 clear 직후의 None도 보존해야 한다. 기존 Init 처리는 `Some(sid)`를 쓰므로 "요청 값을 그대로 돌려줌"의 표현을 조각 1에서 정하고 시험으로 닫는다.
- **[U5]** spawn 비용. 조각 2에서 측정한다.
- **[U6]** app-data-dir를 분리할지 공유할지. 기본값인 분리로 진행한다. 공유로 바꾸려면 조각 2a의 세션 store·attach 계약을 고정하기 전에 검증한다.
- **[U7]** `_meta.antigravity.systemPrompt.append` 지원 여부. 조각 1 fixture에 지원·미지원 분기를 넣고, 실제 capability는 스위치를 켜기 전에 initialize 로그로 본다.
- **[U8]** 큐에서 복원된 입력의 사람 증거. 조각 1의 자격 판정을 구현하기 전에 내구 증거와 전달 경로(큐 기록 → `queued_submission` → ACP 판정)를 정한다. 1b의 근거로 든 `queued.rs:496,583`은 `#[cfg(test)]` fixture라 근거가 아니다. 출처를 모르면 ACP 미자격이다.
- **[U9]** agy의 ACP v2 이행. initialize의 `protocolVersion`이 1이 아니면 거절하고 경보를 낸다. 조각 1 fixture에 비호환 분기를 넣는다.
- **[U10]** `agentInfo.version` 형식. steering을 버전으로 게이트하지 않으므로 기록만 한다.
- **[U11]** 대화 DB의 위치와 스키마. 조각 3 전에 읽기 전용으로 확인한다.
- **[U12]** 재시작 전 세션이 새 자식에서 resume되는가. 조각 2a의 resume 운영 확인에서 닫는다. 스위치를 켜기 전에 끝내야 한다.
- **[U13]** 실제 steering 응답 형태와 오류 형태. 공식 문서는 한 문장뿐이고, 형태는 T3 코드 주석에 근거한다. 조각 2b 운영 확인 때 프로토콜 로그로 앞 prompt 응답, 새 prompt 응답, 거절, 취소의 실제 wire 순서와 steer 거절 빈도를 기록한다. 이 기록은 스위치를 켜기 전에 한다. 거절이 잦으면 F4 판단에 쓴다. 오류 코드 분류(6.4.1)는 안내 문구 선택에만 쓰므로 스위치 전 필수가 아니다. 분류가 틀려도 문구만 틀리고 중복·유실은 없다. `-32002`는 ②로 두고, 실행 전 세션 조회에서만 나온다는 것이 로그로 보이면 ①로 올린다. 어느 응답 형태든 6.2-5 규칙으로 같은 결과가 나도록 설계했다. 답이 steer를 의미상 무시했는지 자동으로 감지하는 보장은 없다.
- **[U14]** `agy acp`가 stdin EOF에서 스스로 끝나는가. 끝나지 않아도 5.2-12의 그룹 정리가 처리하지만, 정상 종료 시간(2초 기다림)을 정하는 데 쓴다. 조각 1 운영 전 로컬 확인(prompt 없이 initialize 뒤 stdin 닫기)으로 본다.

<!-- doc-path-refs: removed agent_executor/launch.rs src/services/routines/agent_executor/launch.rs -->

<!-- doc-path-refs: removed agy_acp/turn.rs health/recovery/runtime_stop/agy_acp_stop_tests.rs src/services/agy_acp/actor.rs src/services/agy_acp/turn.rs -->
