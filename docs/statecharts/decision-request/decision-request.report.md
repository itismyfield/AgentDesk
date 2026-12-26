# Decision request 모델 초안 — design-3 최종

코드 기준 1161162a18c87a0514f53dd7ae5dac3c830149cb.
최종 설계 요지: [decision-forum.design.md](../../decision-forum.design.md).
이번 formal 변경·실행 구간: 2026-11-17 10:50~11:13 KST(UTC 01:50~02:13), 30분 이내 종료.
그 뒤에는 설계·코드 좌표·추정·보고서만 정리했다. 코드/cargo/PG/운영 쓰기 없음.

DecisionRequest.tla의 개정2 single input workflow와 DecisionForum.tla는 바꾸지 않았다.
이 모델/cfg 20개의 SHA256 바이트가 개정 2 사본과 같아 완료 결과를 재사용했다.
새 DecisionDiscussion.tla/cfg 15개가 의견/메시지 ID/선택 경합/입력 close fence/requester reply·close/
scan cursor/수명 flags를 다룬다. 저장소 기대값은 [모델별 TSV](../expected/decision-request/)에 있다.

새 정상 3개:
- DiscussionFixed: 2,318,891 생성 / 487,184 고유 상태, 안전 규칙 13+진행성 2 PASS.
- DiscussionMixed: 173,595 고유 상태, 의견+텍스트 선택+버튼 PASS.
- DiscussionForeign: 79,629 고유 상태, 두 번째 작성자 비운영자일 때 claims/writes/choice 0 PASS.

기대 반례 12개:
- DiscussionDuplicate: terminal source 재관측 때 원장을 무시하여 같은 의견 effect2.
- DiscussionClosedAdmission: 닫힘 뒤 새 message를 accepted로 기록.
- DiscussionClosedWrite: 닫힘 fence와 원본 종결을 지키지 않는 writer 재개.
- DiscussionRaw: source body를 trim/변형해 raw forwarding 불일치.
- DiscussionEarlyNotice: effect 증거 전에 “의견 전달됨”.
- DiscussionOpinionClose: 의견만으로 글 닫음.
- DiscussionScope: 다른 agent의 requester action 수락.
- DiscussionReplyState: 닫힌 글의 reply가 논리 Open을 만듦.
- DiscussionCursor: 높은 gateway ID로 cursor를 올려 낮은 source 누락.
- DiscussionClassify: opinion 상징 kind를 choice로 오분류.
- DiscussionNoArchive: ClosedEventuallyArchived 단일 PROPERTY의 temporal CE.
- DiscussionDisplay: PG lifecycle과 Discord 표시의 즉시 일치 CE.

재사용 20개: 정상4+의도한CE16. 새15: 정상3+의도한CE12.
총35: 정상7+CE28, 모두 기대 판정 일치. 미해결 제품 결함 28개라는 뜻이 아니다.
Safety exit12/temporal exit13을 구별하며 parser error와 불완전 trace를 결과로 세지 않았다.
초안 비ASCII TLA 문자열은 lexer가 거부하여 ASCII 상징 raw 값으로 바꾸고 최종 모델을 검사했다.
실제 한글/emoji/CR/LF/기존 sanitizer 문구는 구현 fixture·TUI payload 비교 대상이다.

규칙:
NoDuplicateOpinion / OperatorOnly / ChoiceOne / NoClosedAdmission / NoClosedWrites /
OpinionRawPreserved / OpinionKeepsOpen / OpinionNoticeTruth / RequesterOnly /
ReplyNoLifecycleChange / CursorCoversAll / ClassMatches / ViewTruth.
진행성은 ClosedEventuallyArchived와 OpinionEventuallyAccounted.
Spec에서 실제 WF(Boot), WF(TurnBoundary), WF(Progress), WF(Repair)를 적용한다.

범위와 추상화:
- 한 요청, 답글2개와 버튼1개, 한 번의 재시작, 제한된 requester reply/close.
- 숫자/이름 parser는 BaseKind로 추상화한다. 실제 정규식·label uniqueness는 설계 분류표와 구현 시험으로 확인.
- source 원장과 cursor는 두 synthetic message ID의 complete-prefix로 추상화한다.
  실제 Discord pagination/권한/SQL 격리는 별도 시험이다.
- requester actor는 cap 검증을 마친 추상 역할이다. 모델 PASS가 실제 token authorization 코드의 증명은 아니다.
- Close 정산은 R2 closing/finalize 프로토콜을 collapse한 것이다. PG/queue 원자 transaction을 주장하지 않는다.
- R2는 승인 event당 1 workflow로 사용하며, selection은 request당1개, opinion은 source마다1개다.
  실제 event별 다중 인스턴스/전체 FIFO 구현은 별도 통합 시험이 필요하다.
- NoClosedWrites는 닫힘 뒤 새 writer 시작 금지다. 이미 나간 원격 write의 늦은 적용을 kill/undo하지 않는다.
- terminal 실패 원본은 재스캔으로 다시 입력하지 않는다. 정상 busy original만 같은 ticket으로 이어간다.
- 원문 보존의 기존 장애 좌표(API/headless trim, human_frame newline 정규화, ai_screen sanitizer,
  non-owner sanitizer, receipt frame 재구성)는 설계 요지의 진입점 E57~E61과 P2-2 행에 있다.
- 입력 실패는 정상화 뒤 사유 표시·폐기, 선택/ID/hash/결과 사실은 남긴다.
- 논리 close와 물리 archive/lock을 나눴다. requester reply는 잠시 editable이어도 gate를 재오픈하지 않는다.
- 영구 PG/Discord/권한 장애·무한 busy/무한 crash 진행성은 보장하지 않는다.
- 같은 body를 쓴 다른 message ID는 별도 의견이다. 같은 ID edit는 새 입력이 아니다.

실행 환경 Bash, Java21.0.13, TLC1.7.4, workers2, Xmx2g.
jar SHA256: 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88.
모델 폴더에서:
    java -XX:+UseParallelGC -Xmx2g -cp <jar> tlc2.TLC -workers 2 -config <Discussion*.cfg> -metadir <tmp> DecisionDiscussion.tla
CI와 같은 기대값 확인은 `python3 scripts/ci/statecharts_tlc.py --jar <tla2tools.jar> --base origin/main`이다.
.chart.mmd는 수작업 요약이며 전체 상태 공간의 자동 그림이 아니다.

## 조각 2a — event 예약·첫 시도 (코드 좌표)

DecisionRequest 모델의 아래 전이가 코드에 들어왔다. 좌표는 이 조각의 head 기준이다.
값 범위는 설계 요지의 진입점 전수표(E03·E04·E10~E14·E46·E47·E67~E70)에서만 가져왔다.
producer가 없어 운영 경로에서는 실행되지 않는다(`agentdesk::decision_input`로만 내보냄).

| 모델 전이 | 코드 | 메모 |
|---|---|---|
| Claim | `src/db/decisions.rs:130` reserve_first_attempt, 호출 `src/services/discord/health/turn_deliver/decision_target.rs:190` | not_started→resolving UPDATE 승자만 진행. 패자는 AlreadyReserved |
| ResolvePresent(busy→queued) | `decision_target.rs:103`(owner가 원본 수용), `:154`(mailbox enqueue) | normal_wait, 원본 1개 |
| ResolvePresent(idle→prepared) → BeginSend | `decision_target.rs:127` | non-owner 시작은 호출 안에서 쓰므로 may_have_sent를 먼저 기록 |
| Observe(같은 시도의 증거) | `decision_target.rs:132` | 시작이 첫 prompt로 전달 → delivered. 두 번째 deliver 없음 |
| QueueRefused → RefusalNormalize | `decision_target.rs:134`, `:182` | enqueue 거절은 미전송 확정 |
| NormalizeAbsent | `decision_target.rs:178`, `:182` | 채널을 가진 runtime 없음 → resolving→normalizing. PG가 두 번째 정상화를 거절(`src/db/decisions.rs:148`) |
| NormalizeSuccess | `decision_target.rs:192` | normalizing→resolving, 다시 현재 대상 해석 |
| NormalizeSuccess(첫 prompt 전달) | `decision_target.rs:186` | delivered로 끝, 뒤의 start 0 |
| NormalizeFailure | `decision_target.rs:197` | failed(사유) |
| AbsentAfterNormalize·RefusalFinal | `decision_target.rs:182` | 정상화를 이미 썼으면 failed |
| Uncertain(정상화 결과 불명) | `decision_target.rs:198` | may_have_sent로 남기고 재전송 0. 닫기는 2b |
| HandoffDecision(대조) | `src/services/discord/queue_io/decision_drain.rs:22`, 호출 `src/services/discord/agent_handoff.rs:541`·`agent_handoff` (`src/server/routes/agents.rs`) | service·HTTP 모두 backend 전에 거절 |
| SelfDeclared(대조, 신규) | `src/services/discord/queue_io/decision_drain.rs:7`, 호출 `src/server/routes/agents.rs:676`·`src/server/routes/agents_turn_deliver.rs:161`; 보존 planner 입구 `src/services/tui_input/human_frame.rs` | 본문이 source=decision을 자기 선언하면 400. 보존 frame은 승인 event가 그 바이트를 승인했을 때만 만들어짐 |

모델에 없는 종료(코드가 더 보수적인 곳): owner 수용의 pending/거절과 owner 시작 오류는 미전송 증거로 쓰지 않고
정상화 없이 failed로 닫는다(`decision_target.rs:116`). InvalidTarget도 정상화 없이 failed다.

새 규칙·대조:
- `PreservedNeedsApproval`(Fixed.cfg에 추가): 승인 없는 입력은 보존 planner에 들어가지 못한다. 대조 `Provenance.cfg`(Mode=BadProvenance)가 이 규칙을 깬다.
- `NoClaimCas.cfg`: 예약 UPDATE의 상태 조건을 뺀 대조. `AttemptOnce`를 깬다.

2a 리뷰 반영: Observe 좌표는 2b에서 바뀌었다. 시작 응답(`Started`/`Accepted`)은 전달 증거가 아니라
`may_have_sent`에 turn만 기록한다(`decision_target.rs:107`, `:125`, `:205`). Observe는 아래 2b 절의 receipt 정산이다.

## 조각 2b — 정산·실패 폐기·부팅 복구 (코드 좌표)

좌표는 조각 2b head 기준이다. 정산은 `src/services/discord/queue_io/decision_drain.rs`의 `settle`(:157) 한 함수가 맡고,
owner의 쓰기·drain 안내·재시작 requeue·부팅이 모두 그 함수를 부른다. 여전히 producer는 없다.

| 모델 전이·변수 | 코드 | 메모 |
|---|---|---|
| Journal(신규, `journal`) | `src/db/decisions.rs:199` begin_write, 호출 `decision_drain.rs` `hand_front` | owner의 idle·busy 쓰기 직전 resolving·normal_wait→may_have_sent. 닫혔거나 이미 journal이 있으면 쓰기 0 |
| DrainCurrent → BeginSend | `owner_input.rs:244`, `:291` → `decision_drain.rs:212` hand_front | owner drive가 그 시점 현재 세션에 쓴다. 같은 실행의 턴이 돌고 있으면 그 턴에 합류하고(`hand_front`, #8818), busy 프레임이 줄바꿈 바이트를 바꿀 의견만 합류하지 않고 턴 경계의 idle 시작을 기다린다(`owner_input.rs` `can_join`) |
| ReleaseHeld(신규, `holds`) | `decision_drain.rs:187` | 입력창 사용 중(NotSent 증명) → may_have_sent→normal_wait, 같은 원본·ticket이 queue에 남음 |
| Observe | `decision_drain.rs:178`(쓰기 Ok, owner settled, completed receipt) | 같은 origin의 receipt만 전달 증거. 시작 응답은 아님 |
| CloseUnknown | `decision_drain.rs:197` | 미확인 쓰기·이전 process의 journal·미완료 receipt → unknown_closed, 원본 안내 0 |
| CloseAbandoned / Crash+Boot(resolving·normalizing) | `decision_drain.rs:177`, 부팅 `:278` recover_before·`:298` recover_boot·`:310` spawn, 호출 `runtime_bootstrap/spawns.rs:216` | 이전 process가 남긴 resolving·normalizing → `interrupted_before_delivery` |
| RefusalFinal·NormalizeFailure·AbsentAfterNormalize의 실행권 종결 → Finalize | `decision_drain.rs:118` fail: `src/db/decisions.rs:212` close(fence) → `queued_head/v2/decision.rs:56` discard_decision → closing→failed | fence 먼저, 정확한 원본만 제거, 그 원본의 안내 의무를 지움. fence 뒤 crash는 `decision_drain.rs:176`(Closing)이 부팅에서 마무리 |
| OwnerPending(신규) | `decision_target.rs:103` close_admitted(:133, :135) → `decision_drain.rs:138` | owner 수용 응답이 pending/거절이면 fence 후 그 원본 제거. 2a의 "failed만 기록"을 대체 |
| NoFailureQueue 유지(재시작 requeue·안내) | `input_owner/recovery.rs:21`, `input_owner/notice.rs:15`, `:116` → settle_channel `decision_drain.rs:264` | requeue_known_not_sent·안내 drain 전에 실패 원본 제거 |
| WakeFailed(대조) | `decision_drain.rs:236` begin_write 거절 → 원본 제거, 쓰기 0 | 닫힌 event는 wake·재시작 뒤에도 쓰지 않음 |
| CancelClear | 기존 owner cancel·clear 경로(`v2/control.rs:192`, `:365`) | 원본 제거는 기존 경로. 그 뒤 settle이 `Held::Gone`으로 normal_wait를 `original_removed` failed로 닫음(`decision_drain.rs:184`) |
| PreserveApproved(신규, P2-4) | `src/services/tui_input/human_frame.rs` preserved_decision_body | 승인된 opinion의 같은 바이트일 때만 보존 frame |

P2-4 수정(정상 보존 경로):
- `preserved`를 `"none" | "approved" | "unapproved" | "altered"`로 바꾸고 정상 행동 `PreserveApproved`를 더했다.
  `PreservedNeedsApproval`은 `preserved # "none" => accepted /\ preserved = "approved"`.
- 도달성 대조 `PreservedReach.cfg`(Mode=Fixed, `NeverPreserved == preserved = "none"`)는 정상 경로가 있을 때만 깨진다.
- 승인·본문 검사 제거 대조 `PreserveCheck.cfg`(Mode=BadPreserveCheck)는 `PreservedNeedsApproval`을 깬다.

| cfg | 수정 전(2a 모델 + `NeverPreserved == ~preserved`) | 수정 후 |
|---|---|---|
| PreservedReach | **반례 없음(rc=0, 24,546 상태)** — 정상 보존 경로가 없어 Fixed PASS가 공허했음 | `NeverPreserved` 반례(rc=12) — 정상 보존 도달 |
| PreserveCheck | (2a에 없음) | `PreservedNeedsApproval` 반례(rc=12) |
| Provenance | `PreservedNeedsApproval` 반례 | 같음 |
| Fixed | PASS | PASS(`PreservedNeedsApproval`·`JournalBeforeWrite` 포함, 119,114 고유 상태) |

2b 신규 대조: `NoJournal.cfg`(journal 없이 BeginSend → `JournalBeforeWrite`), `PendingLeft.cfg`(owner pending을
원본 제거 없이 failed로 닫음 → `NoFailureQueue`). TLC: `PASS: 22/22 configs`.

모델과 코드가 다른 곳: 코드는 시작 응답을 Observe로 쓰지 않으므로 non-owner·정상화 시작은 receipt가 올 때까지
`may_have_sent`다(producer 활성 전까지 이 receipt 조회는 owner drain·부팅 때만 돈다). 원본 식별은 event의 안정
message id와 source origin_id로 하며, 그 밖의 id로 들어간 원본은 찾지 못해 `Gone`으로 읽는다(운영 진입은 `start::original`의 안정 id만 씀).

## 조각 2c — 실행권 holder·종결 뒤 정리·non-owner 큐 (코드 좌표)

좌표는 조각 2c head 기준이다. producer는 여전히 없다.

| 모델 전이·변수 | 코드 | 메모 |
|---|---|---|
| PeerRecover(신규, `tookLive`) · CloseUnknown · CloseAbandoned의 종결 조건 | `src/db/decisions.rs` `end_abandoned`(:265), 판정 `unsettled`(:319), holder 기록 `holder`(:158)·`Run`(:164). 호출 `src/services/discord/queue_io/decision_drain.rs` `settle_as`(:239)의 `row.stale` 분기 | 행을 옮길 때마다 holder(worker_nodes instance id)를 적는다. 종결 UPDATE가 "같은 노드가 이번 실행 시작 전에 옮긴 행" 또는 "holder 노드가 online이 아님"을 다시 확인한다. 시각만으로는 닫지 않는다 |
| Crash/Boot의 실행 경계 | `decision_drain.rs` `run`(:54). 묻는 곳: `recover_boot`(:450), `hand_front`(:307), `decision_target.rs:182`(예약 전), `decision_drain/queued.rs` (삭제됨, #9307) `begin`(:35) | 실행 시작 시각은 먼저 묻는 쪽이 한 번 고정한다. 이 process가 옮긴 행은 그 뒤 시각이라 자기 부팅 복구가 닫지 않는다 |
| `kept`(신규) · CloseUnknown·Finalize의 `done` 선택 | `decision_drain.rs` `discard`(:136) — owner가 없거나 snapshot commit이 실패하면 원본이 남는다 | PG 종결(실행권)과 owner 원본 제거(정리)는 두 단계다 |
| Sweep(신규) | `decision_drain.rs` `settle_channel`(:386) → `queued_head/v2/decision.rs` `decision_tickets`(:56) → `src/db/decisions.rs` `closed_under`(:358) → `discard_decision`(:70) | owner가 아직 든 Decision ticket을 종결 event와 대조해 requeue·안내 전에 그 원본만 지운다. ticket이 없고 승인 event도 만난 적 없으면 PG를 읽지 않는다 |
| Notice(대조) · OtherNotice | `input_owner/notice.rs` `owed`의 `withheld`(:44), 호출 `:16`·`:128` | 정리가 실패한 Decision 원본의 안내만 보류한다. 다른 입력의 안내는 그대로 나간다 |
| Finalize의 원본 제거(P2-3) | `queued_head/v2/decision.rs` `discard_decision`(:70)의 `gone`(:85) | Unconfirmed·시작 거부·영구 거부로 보관된 Decision 원본을 본문째 지우고 그 시도의 bind를 닫는다. 다른 입력이 섞인 unit과 물리 작업 중인 head는 그대로 둔다 |
| Journal의 승인 대조(P2-4) · SelfDeclared 대조 | `decision_drain.rs` `claim_of`(:89), `hand_front`의 `load_event` 대조(:329), `refuse_unapproved`(:108) | origin·channel·actor·본문이 승인 event와 같을 때만 journal. 근거 없는 Decision 주장은 쓰기 0, event 상태 불변 |
| DrainCurrent(non-owner) → Journal | `router/intake_dispatch/queued.rs:109` (삭제됨, #9307) → `decision_drain/queued.rs` (삭제됨, #9307) `begin`(:35) | 수용 경계에서 대조하고 journal을 잡는다. 닫힌·미승인 원본은 실행하지 않고 큐에 돌려놓지 않는다(`ClosedDecision`). 재시작 drain도 같은 경계를 지난다 |
| ReleaseHeld(non-owner) | `queued.rs:138` (삭제됨, #9307; 당시 138·201·252·428행)(수용 단계 복귀, 시작 뒤 큐 복귀) → `decision_drain/queued.rs` (삭제됨, #9307) `end`(:85) | 아무것도 쓰지 않고 큐로 돌아간 원본만 may_have_sent→normal_wait |
| CancelClear · CloseUnknown(non-owner) | `queued.rs:429` (삭제됨, #9307; 당시 429·430행) → `end`(:85). kickoff의 재투입 생략 `queue_dispatch/kickoff.rs:288` (삭제됨, #9307) | clear는 failed(`cleared`), journal 뒤 오류는 unknown_closed(`queue_start_failed`). 실패한 Decision 시작은 큐에 다시 넣지 않는다 |
| Observe(non-owner) | `queue_dispatch/kickoff.rs:131` (삭제됨, #9307) → `decision_drain/queued.rs` (삭제됨, #9307) `settle_started`(:107) | owner 없는 채널은 kickoff의 턴 경계에서 그 턴의 receipt로 정산한다 |
| ResolvePresent(busy) 유지 | `queue_io/queued_head_inject.rs:124` | Decision head는 busy pane 붙여넣기 대상에서 빠진다 |

수정 전 RED / 후 GREEN(2c 모델, TLC 1.7.4):

| cfg | Mode(수정 전 동작) | 수정 전 | 수정 후(Fixed) |
|---|---|---|---|
| TimeOnlyRecovery | 시각만으로 부팅 복구(P2-1) | `LiveHolderKeeps` 반례: holder가 살아 있는데 다른 노드가 종결 | PASS |
| NoSweepNotice | 종결 뒤 남은 원본을 다시 찾지 않음(P2-2) | `NoDecisionNotice` 반례: 종결된 Decision의 안내가 나감 | PASS |
| NoSweep | 같은 Mode의 liveness | `ClosedLeavesNothing` 반례: 종결 뒤 원본이 끝내 남음 | PASS |
| WideSweep | 정리를 채널 전체로 넓힘(대조) | `OthersKept` 반례: 다른 사용자 원본이 지워짐 | PASS |

Fixed는 `LiveHolderKeeps`·`NoDecisionNotice`·`OthersKept`와 liveness `ClosedLeavesNothing`·`OthersTold`를 더해 통과한다.

모델과 코드가 다른 곳: 모델의 PeerRecover는 holder가 죽은 뒤에만 켜지지만, 코드는 holder 노드가 `worker_nodes`에서
online이 아닐 때를 "죽음"으로 읽는다(leader의 heartbeat 정리가 offline으로 바꾼다). 클러스터를 끈 단일 노드는 instance id가
하나라서 같은 노드 규칙만 쓴다. Closing 행의 마무리(Finalize)는 holder를 확인하지 않는다 — 원본 제거가 빠져도 Sweep이 다시 찾는다.

## 조각 3 — 게시·회수·비활성 버튼·intake 차단, 2c 리뷰 P2 ①②⑤ 대조 (모델 먼저)

조각 3의 코드는 아직 없다. 아래 행동은 설계 진입점 전수표의 N행(신규 예정 지점)에 대응하고, P2 대조는 2c head의 코드 좌표에 대응한다.

| 모델 전이·변수 | 대응 | 메모 |
|---|---|---|
| PostBegin → PostFinish(`posts`) | 설계 N01(ask)·N08(provider 최초 글) | intent를 먼저 저장하고 starter를 한 번 게시한다. 응답을 들으면 `disabled`, 못 들으면 `posting`에 남는다 |
| Reconcile | 설계 N08(reconcile) | 응답 유실 뒤에는 request marker로 같은 글을 찾는다. 새 POST를 하지 않는다 |
| PostRejected | 설계 §5의 확정 4xx | 게시 확정 거절은 `post_failed`, 자동 재POST 없음 |
| `disabled` phase · Activate | 설계 §13 P2-3 표의 조각 3·4 행 | 조각 3은 비활성 버튼과 "아직 선택을 받지 않음"만 노출한다. Activate는 조각 4의 배선이다 |
| ThreadMessage(대조, `leaked`) | 설계 E49·N22 | decision 글의 메시지는 일반 agent intake로 가지 않는다. guard는 포럼을 기준으로 해야 thread id 저장 전(`posting`)에도 성립한다 |
| Bootstrap · `tempHeld` (P2 ①) | `src/services/discord/queue_io/decision_drain.rs` `run`(:54)·`node`(:63), `src/db/decisions.rs` `HOLDER`(:155) | 2c head는 cluster 등록 전에 물으면 임시 이름(hostname-pid)을 holder로 고정한다 = `TempHolderId` |
| MarkOffline · OfflineSettle · `gone` (P2 ②) | `decision_drain.rs` `recover_before`(:429), `src/services/cluster/node_registry.rs` `mark_stale_worker_nodes_offline`(:490) | 2c head에는 offline 전환에서 정산을 다시 부르는 배선이 없다 = `NoOfflineSettle` |
| RefuseKept · `bound` (P2 ⑤) | `src/services/turn_orchestrator/queued_head/v2/decision.rs` `decision_tickets`(:56), `v2/refused.rs` `refuse_not_sent`(:12) | 2c head의 sweep은 bind에서만 후보를 모은다 = `BindOnlySweep` |

수정 전 RED / 후 GREEN(TLC 1.7.4, `PASS: 34/34 configs`):

| cfg | Mode | 수정 전(RED) | Fixed(GREEN) |
|---|---|---|---|
| RePost | 응답 유실 뒤 새 글 POST | `OnePost` 반례 | PASS |
| EarlyButtons | 비활성 단계에서 선택 수신 | `NoEarlyChoice` 반례 | PASS |
| NoIntakeGuard | intake 차단 없음 | `NoIntakeLeak` 반례 | PASS |
| GuardByThread | 저장된 thread id로만 차단 | `NoIntakeLeak` 반례(게시 응답 유실 구간) | PASS |
| TempHolderId | P2 ①: 등록 전 임시 이름으로 시도를 옮김 | `LiveHolderKeeps` 반례 | PASS |
| NoOfflineSettle | P2 ②: offline 전환 뒤 재정산 없음 | liveness `AbandonedEnds` 반례 | PASS(`Gone.cfg`) |
| BindOnlySweep | P2 ⑤: bind에서만 후보 수집 | `NoDecisionNotice` 반례 | PASS |

**P2 ①②⑤는 2c head 코드가 대조 Mode 쪽이다.** Fixed·Gone의 PASS는 조각 4 착수 조건으로 넘긴 목표 계약이고, 현재 코드의 증명이 아니다(producer가 없어 지금은 도달하지 않는다).

모델의 한계: 돌아오지 않는 노드는 `Gone.cfg`에서만 본다(Fixed의 crash는 항상 재부팅한다). 그 노드의 큐 파일·화면은 그 노드만 고칠 수 있어서 `ClosedLeavesNothing`·`OthersTold`·`EventuallySettled`는 `gone`이면 면제한다. 상태 수를 2c 수준으로 묶으려고 `disabled` 단계의 자동 archive, `unknown`이 아닌 동안의 offline 표시, Fixed에서의 RefuseKept는 뺐다.

### 조각 3a 코드 좌표 (요청 저장·API·CLI·cap·intake 차단, 게시 없음)

좌표는 조각 3a head 기준이다. 3a는 게시하지 않으므로 모델에서는 `new` → `posting`(PostBegin, intent 저장)까지만 코드가 있다. PostFinish·Reconcile·`disabled`는 3b다.

| 모델 전이·변수 | 코드 | 메모 |
|---|---|---|
| PostBegin(intent 저장) | `src/server/routes/decisions.rs` `ask`(:24) → `src/services/discord/decisions/mod.rs` `store`(:105) → `src/db/decisions/requests.rs` `create_once`(:40) | 질문·선택지·cap hash를 한 transaction으로 저장한다. idempotency key 하나가 요청 하나다. 응답은 202 `publication: pending` |
| (읽기, 전이 없음) | `src/server/routes/decisions.rs` `show`(:66) → `requests.rs` `load_owned`(:125) | 그 요청을 물은 cap에게만 읽힌다. cap과 cap hash는 읽기에 없다 |
| requester cap | CLI `src/cli/decision.rs` `ask`(:71)·`get`(:92) → `src/cli/decision/owner_cache.rs` `prepare`(:55)·`of_request`(:75), 서버 `src/services/discord/decisions/requester.rs` `hash`(:18) | cap은 요청을 보내기 전에 사설 cache에 쓰이고, 서버는 hash만 저장한다 |
| ThreadMessage 대조(`NoIntakeGuard`·`GuardByThread`) | `src/services/discord/router/intake_gate.rs:235` → `src/services/discord/decisions/ingress.rs` `consumes`(:92) → `contains`(:46) → `load_forums`(:24) | 부모가 Decision 포럼(ready 행 + 설정 덮어쓰기)인 thread의 메시지는 dedup 전에 intake에서 빠진다. thread id를 보지 않으므로 게시 응답 유실 구간(`posting` ∧ `posts`=1)에도 성립한다 |

모델과 코드가 다른 곳(3a): 차단은 포럼 집합을 30초마다 다시 읽는다(`ingress.rs` `REFRESH`:14). 방금 기록된 포럼은 다음 판독까지 최대 30초 동안 모른다. 모델의 `GuardByForum`은 포럼을 항상 아는 것으로 둔다. 3b가 게시 전에 그 포럼을 이 process의 집합에 넣어 이 창을 닫아야 한다. thread의 부모는 intake가 이미 읽은 값과 gateway cache에서만 얻는다. 둘 다 없으면(채널 조회 실패 + cache 없음) 판정하지 못하고 기존 intake로 간다.

### 게시 원장과 요청 상태

구현 기준은 `b2ff3623a9` 이후의 게시 원장 변경이다. [Publication.cfg](Publication.cfg)는 포럼 해석 뒤부터 비활성 starter 확인까지를 모델링하고 재시작을 포함한다. `OnePost`는 starter가 한 개 이하인지, `PublicationReceipt`는 확정 거절과 비활성 게시가 각각 그 결과와 일치하는지 확인한다. PostBegin이 부여한 프로세스 로컬 권한은 POST에 쓰이거나 재시작으로 소멸한다. Boot는 원장을 유지하며 권한을 복구하지 않는다. TLC 1.7.4에서 21개 생성, 16개 고유 상태로 `OnePost`, `PublicationPermit`, `PublicationReceipt`가 통과했다. `NoPostJournal.cfg`는 게시 권한을 우회하면 `OnePost`가 깨지는 대조 설정이다.

| 모델 전이·상태 | 구현 대응 |
|---|---|
| Forum Lookup/Reserve/Reply | 기존 `decision_forums::resolve_or_create`가 포럼을 해석하고 생성한다. Decision ask에서 부르는 배선은 게시 조각에 들어간다. |
| `new` | `requests::create_once`가 질문과 선택지를 저장한다. 원장 행이 없으면 API는 `pending`을 반환한다. |
| PostBegin → `posting` | `requests::begin_publication`이 요청당 원장 한 행을 INSERT하고 포럼·provider 작성자를 고정한다. INSERT가 성공한 호출만 최초 POST 권한을 받는다. |
| PostFinish / Reconcile → `disabled` | `requests::settle_publication`이 확인된 thread·starter ID를 함께 기록한다. provider POST와 포럼 조회는 게시 조각에서 연결한다. |
| PostRejected → `post_failed` | `requests::settle_publication`이 확정 거절 사유를 보존한다. 응답 유실은 `posting`으로 남는다. |
| Activate → `open` | 선택 처리 조각에서 같은 starter의 버튼을 활성화한다. |

요청 상태는 같은 멱등 키(기본값은 ref)로 재호출한 ask와 소유자의 GET 모두에 노출된다. 게시 원장만 있는 이 시점에는 일반 ask가 `pending`을 반환한다.

`NoPostJournal.cfg`의 `ContrastBound`는 두 번째 starter까지 허용한다. CI가 `OnePost` 위반을 확인한 뒤 해당 불변식을 빼고 다시 탐색해도 상태 공간은 유한하다.

원장을 커밋하고 POST 전에 재시작하면 `posting`이 남을 수 있다. 후속 게시 조각에서 확정 미게시 증거가 있을 때만 POST 권한을 다시 부여하는 전이와, 확정 증거를 얻는 경우의 정산 진행성을 모델링한다. 조회 결과가 비어 있거나 권한이 부족하면 결과는 계속 불명이다.

## 조각 3b~6 — 게시·선택·의견·종료 배선 (코드 좌표)

producer가 이 조각부터 있다. 위 절들의 "producer 없음", "비활성 버튼", "게시 조각에 들어간다"는 그 시점의 기록이다. 최초 글은 비활성 버튼("게시 준비 중")으로 올리고, 게시 영수증이 저장된 뒤 같은 글을 고쳐 활성화한다(Activate, `publication.rs` `project`). Open이 아니면 다시 비활성으로 바꾼다.

| 모델 전이·상태 | 코드 | 메모 |
|---|---|---|
| PostBegin → PostFinish / PostRejected | `src/services/discord/decisions/publication.rs` `publish` | INSERT에 이긴 호출만 POST한다. 응답 유실은 `posting`으로 남는다 |
| Reconcile | `publication.rs` `reconcile` | 포럼의 활성·보관 글에서 request marker와 작성 봇이 같은 starter만 편입한다. 새 POST는 없다 |
| WithdrawUnposted → `new` | `publication.rs` `reconcile` → `requests::withdraw_unposted` | 활성·보관 글을 질문 시각까지 모두 읽었는데 marker가 없고 앞서 끝까지 읽은 대조에서도 없었을 때만 게시 원장 행을 지운다. 닫힌 질문과 다 읽지 못한 회차는 `posting`에 남는다. 다음 점검이 PostBegin으로 다시 게시한다 |
| ChoiceCommit · ChoiceOne | `decisions/discussion.rs` `select`, `src/db/decisions/discussion.rs` `admit` | 요청 행을 잠그고 event를 INSERT한다. 첫 선택만 남는다 |
| Opinion · NoDuplicateOpinion · NoClosedAdmission | `decisions/discussion.rs` `record`·`classify`·`admit` | source message ID의 UNIQUE가 재관측을 한 입력으로 묶는다 |
| Scan · CursorCoversAll | `decisions/discussion.rs` `catch_up`, `src/db/decisions/discussion.rs` `scanned` | 읽은 글을 모두 기록한 뒤에만 cursor를 올린다 |
| Claim → Observe | `decisions/worker.rs` `deliver` → `health/turn_deliver/decision_target.rs` `deliver_once` | 시작할 수 없는 대상은 예약 전에 돌아가 `not_started`로 남고, 사유는 worker 경고에 남는다. 유휴 정리로 저장소가 닫힌 스레드는 `health/turn_deliver/prepared.rs` `live_ports`가 권한 확인 뒤 입력 도착을 알려(`claimed_child_input`) 다시 연다 |
| Reply · ReplyNoLifecycleChange | `decisions/followup.rs` `reply`·`send` | 공용 outbox 행 하나로 게시한다 |
| Close · NoClosedWrites · NoRunnableAfterClose | `decisions/followup.rs` `close`, `src/db/decisions.rs` `advance` | 닫힌 뒤의 늦은 NotSent는 되돌리지 않고 `closing`으로 끝낸다 |
| OpinionNotice · OpinionNoticeAtMostOnce | `decisions/followup.rs` `notify_settled`·`unconfirmed`·`confirm` | 응답이 유실된 안내는 footer로 찾고 다시 올리지 않는다 |
| Archive · ClosedEventuallyArchived | `decisions/worker.rs` `process_locked`, `src/db/decisions/discussion.rs` `moderated` | 닫힌 글을 archive+lock한다 |
| moderationFailed · NoStarterRepatchAfterMod403 | `decisions/publication.rs` `project`, `src/db/decisions/discussion.rs` `rendered`·`moderated` | 표시와 조정을 따로 기록해 403 뒤 starter를 다시 고치지 않는다 |

수정 전 RED / 후 GREEN(TLC 1.7.4):

| cfg | Mode(수정 전 동작) | 수정 전 | 수정 후 |
|---|---|---|---|
| DiscussionNotSentOwner | 닫힌 뒤 owner의 늦은 NotSent가 `normal_wait`로 복귀 | `NoRunnableAfterClose` 반례 | DiscussionFixed PASS |
| DiscussionNotSentNonOwnerStart | 같은 일을 non-owner 시작이 함 | `NoRunnableAfterClose` 반례 | DiscussionFixed PASS |
| DiscussionNotSentNonOwnerQueued | 같은 일을 non-owner 큐 복귀가 함 | `NoRunnableAfterClose` 반례 | DiscussionFixed PASS |
| DiscussionNoticeDoublePost | 안내 응답 유실 뒤 다시 게시 | `OpinionNoticeAtMostOnce` 반례 | DiscussionFixed PASS |
| Moderation403Repatch | 조정 403 뒤 starter를 다시 수정 | `NoStarterRepatchAfterMod403` 반례 | Fixed PASS |
| DiscussionRestartClickReach | (도달성 대조) | `RestartClickNeverDelivered` 반례: 재시작 뒤 누른 버튼이 전달까지 간다 | — |

늦은 NotSent와 안내의 두 단계는 DiscussionFixed·DiscussionForeign과 위 대조에서만 켠다. 정상 모델의 고유 상태: Fixed 98,656 / DiscussionFixed 111,095 / DiscussionMixed 187384 / DiscussionForeign 206,141.
`ChoiceEventuallySettled`는 선택이 생긴 뒤에만 그 진행을 묻는다(`choice # 0`).

모델과 코드가 다른 곳: non-owner 큐의 원본은 늦은 NotSent가 닫힌 요청을 만나면 event가 먼저 `closing`이 되고, 원본은 다음 dequeue에서 실행 없이 버려진다.

## 기한 만료 닫힘 (#9020)

루틴이 만든 요청만 `expires_at`을 갖는다. 만료 닫힘과 선택의 경합은 [루틴 결정 대기 모델](../routine-run/routine-decision-wait.report.md)이 다룬다. 이 폴더의 모델은 바꾸지 않았다.

## 답 없는 질문 1회 재표시 (#8540 묶음 2)

기준 코드: `8715b7a4ce` 위의 묶음 2 변경. 게시한 지 60분이 지나고 24시간이 넘지 않은 열린 질문에 입력 event가 하나도 없으면 안내 하나를 올린다. 의견도 답으로 본다.

| 모델 전이·규칙 | 코드 | 진입점 |
|---|---|---|
| RemindQueue · ReminderAtMostOnce | `src/services/discord/decisions/followup.rs:250` `remind_unanswered`. 요청 행을 잠그고 `("notice","unanswered-1")` 한 행만 넣는다 | `src/services/discord/decisions/worker.rs:151` 답글 스캔이 성공한 sweep |
| RemindSend · NoReminderAfterAnswer | `src/services/discord/decisions/followup.rs` `lock_unanswered`. 게시 직전에 요청 행을 잠그고 다시 확인해 답이 있으면 올리지 않는다 | 공용 outbox → `src/services/discord/decisions/followup.rs:301` `send` |
| ReminderIsNoInput | 안내는 followup 행이고 입력 event를 만들지 않는다 | — |

| cfg | 바꾼 동작 | 기대 |
|---|---|---|
| DiscussionRemind | 없음 | 위반 없음 |
| DiscussionRemindTwice | 게시 뒤 다시 예약 | `ReminderAtMostOnce` 반례 |
| DiscussionRemindAnswered | 게시 직전 재확인 없음 | `NoReminderAfterAnswer` 반례 |

확인을 마친 뒤 POST가 나가는 사이에 온 답은 막지 못한다. 이때도 안내는 한 번뿐이고 입력은 만들어지지 않는다.

<!-- doc-path-refs: removed src/services/discord/queue_io/queued_head_inject.rs -->
