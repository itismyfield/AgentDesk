<!-- doc-path-refs: removed src/services/discord/dispatch_policy.rs -->
# 연속 실패 N/N+1 에스컬레이션 모델 (r2c: 재로그·intake 가드)

코드 기준 `5bcbb82297f5cc3ab8897b81ddb9891459e0321b`, 사용자 결정 적용 r2b 및 마지막 리뷰 P2-B 보강 r2c, 2026-11-12 KST. 실행 단위 RoutineRun의 exact1과 별개인 **여러 terminal routine run 사이의 실패 정책**만 모델링했다. 기존 RoutineRun.tla+18cfg19파일은 HEAD와 바이트 동일이며 소스 SHA256 `1afd1bc11f42c7909d7490e1b719096c53f8eaf526309f0b1d5df26d8800b5b3`를 보존했다. Rust·cargo·운영 실행·API·키 호출은 하지 않았다.

## r2c: 사건 키와 허용 봇 가드가 실제로 막는 경로

r2b의 사건 키 가드는 같은 run의 producer 재진입을 모델링하지 않아 제거해도 GREEN이었다. r2c는 모든 cfg에 `RelogRun`을 추가했다. cursor-1의 동일 latest failed run을 한 번 더 평가하되 카운터·cursor를 증가시키지 않는다. 같은 firstFailed 사건 키를 기존 요청에서 확인하므로 outbox가 pending·sent·unknown인 동안에도 새 incident 요청이 생기지 않는다. `relogged`는 탐색을 한 번의 replay로 제한하는 모델 경계이며 runtime에 새로 저장할 권위가 아니다. 일반 알림의 TTL 재게시 횟수는 모델링하지 않는다.

`UnseenIncident(first)`는 최초 RecordRun과 RelogRun이 공유한다. 이를 제거한 `drop_event_key`는 동일 run 재진입3step에서 AtMostOneTriggerPerStreak RED다. 이것으로 주어진 사건 키의 재진입 가드가 공허하지 않음을 확인했다. **실제 SQL의 first failed UUID·snapshot N·동시 CAS·GC 정확성은 여전히 H RED**이며 이 결과로 완료했다고 세지 않는다. 현재 `FirstFailedBefore` helper도 invariant에 사용하지 않는다.

IntakeRefused는 허용되지 않은 봇의 효과0인 control이다. `bypass_intake_gate`는 그 control에서 AllowedBot 검사를 제거하며6step OnlyExistingAcceptedBotIntake RED다. 정상 ACK는 메시지 게시 증거이고 대응 효과와 다르다. owner 효과는 기존 bot intake 수용 뒤 ExistingOwnerStarts에서만 기록하며, 실제 provider key/receipt·Busy absorption 증거를 모델이 새로 만들어 주지 않는다.

r2b 모델 SHA256 `511bbb35abf2af5f943d79189cd56403a052d84e8dccc8d4ab836e1452049527`의10cfg 결과는 `i8117/sc-out-r2b/`에 보존한다. r2c의 GREEN은 이전 결과를 재사용하지 않고 동일 새 source로12cfg를 모두 실행했다. 기존 per-run RoutineRun source+18cfg19파일은 계속 byte-identical이다.

## 사용자 계약과 모델 경계

- N은 기본3, cfg는 양수 N1/N3을 검사한다. terminal failed만 누적한다. attempt가 실패했다가 같은 run이 재시도 성공한 결과는 terminal succeeded이므로0으로 reset한다. interrupted는 중립이고 기존 helper처럼 skipped/paused 등 나머지 nonfailed terminal도 reset한다.
- k=1..N은 notify-only, k=N+1은 명령봇 Announce incident 한 번, k>N+1은 다시 notify-only다. 다음 성공/nonfailed reset 전에는 추가 incident가 없다. 현재 사용자 답이 명시하지 않은 N+2+ 처분을 이 no-repeat 정책으로 구체화했다.
- incident는 실패했던 routine run을 다시 실행하는 것이 아니다. 별도 실제 Discord message original이 **기존 outbox→Announce→허용 bot intake→기존 owner**를 통해 사고 대응 입력이 된다. 새 큐·writer·권한·직접 handoff 주입을 만들지 않는다.
- 요청 commit, 실제 Discord 게시, bot intake, owner 효과를 별도 action/변수로 둔다. Enqueue 또는 HTTP200을 provider 실행 성공으로 올리지 않는다. channel Busy에서는 사고 대응 original이 기존 turn에 합류할 수 있으므로 nativeKeys는 이 입력에 대한 owner effect의 관측 키이며 새 CLI 세션/독립 native 턴 개수 보장은 아니다.
- 정상 ACK+허용 봇 cfg는 기존 intake/owner가 계속 진행할 수 있다는 공정성 아래 `ConfirmedIncidentsReachExistingOwner`까지 확인한다. **IntakeRefused는 native0의 안전·전송 결과 종결만 GREEN**이며 턴 발생 성공의 증거가 아니다.
- Unknown cfg는 같은 outbox row를 held 상태로 보존하고 대시보드 `completion_unconfirmed` 결과를 종결한다. blind repost하지 않는다. 실제 Discord가 받았을 수도 없을 수도 있으므로 owner effect0/1이 모두 가능하다. eventual remediation 턴을 보장하는 property는 이 cfg에 넣지 않았다. 원 routine run은 이미 failed terminal이다.


여기서 notify-only는 알림 역할·효과의 표현이다. 기존 구현의 Announce+OperationalAlert와 Notify fallback을 실제 bot=Notify 하나로 바꾸겠다는 뜻이 아니다. non-turn reason/표지 분류는 H의 RED이며 기존 Announce 정의를 보존한다.

현행 generic routine outbox는 이 Unknown 계약을 충족하지 않는다. TransientFailure를 Failed로 평탄화하고 retry할 수 있으며 routine-runtime은 headless nonce helper 대상이 아니다. 따라서 이 GREEN은 H 조각이 같은 기존 outbox row에 stable nonce/ACK/unknown 보존을 최소 확장한 **제안 모델**의 결과다. routing_notice의 다른 owner 권위를 빌리거나 새 receipt/probe를 가정하지 않는다.

## 실제 source와 변수/action 연결

| source | 변수/action 및 범위 |
|---|---|
| `routines/discord_log/failure_alert.rs:19-40` | RecordRun/count. immutable Program prefix에서 running/interrupted 제외 후 leading failed count를 별도 reference FailedBefore로 계산하여 CounterMatchesHistory 검사 |
| `failure_alert.rs:31-35`, `message_outbox.rs:230-258,287-296` | RelogRun/UnseenIncident. 동일 latest terminal run의 logger 재진입은 counter를 늘리지 않고 같은 logical incident key를 재사용. 오래된 run callback의 SQL/CAS 거절은 H RED |
| `failure_alert.rs:45-68`, `src/config/routines_config.rs`의 `RoutinesConfig::max_consecutive_failures` | 현재는 global threshold 기본3에서 정확히 한 번 알림. r2b의 per-routine N와 first-failed snapshot은 신규 설계이며 cfg의 상수N으로 축약 |
| `routines/store/recovery.rs` | 실제 저장 terminal 기준. checkpoint 오류가 겉으로 succeeded인 outcome을 failed로 바꿀 수도 있으므로 in-memory status를 정본으로 삼지 않음 |
| `message_outbox.rs:230-258,287-296` | requests/requestCounts/immutable streak key: 기존 persistent outbox enqueue transaction이 같은 event key를 재사용함. 모델의 sequence는 새 durable incident ledger가 아님 |
| `src/domain/bot_role.rs:9-14` | notices와 NotifyIntakeStarts mutant. Notify는 턴 입력 아님; Announce만 명령 역할 |
| `src/cli/run.rs`의 `Commands::SendToAgent` → `POST /api/agents/{id}/message` → `discord/agent_handoff/announce.rs`의 `send_agent_handoff` | 기존 send-to-agent의 실제 Announce 게시 선례. 새 direct turn-start를 호출하지 않음 |
| `src/server/outbox_worker.rs:75-113`, `outbox_actionable_delivery.rs:117-133`, `discord/outbound/send_gate.rs:404-433` | LoadOutbox→PostOutbox. 기존 delivery IDs와 writer/source/bot/target 권한을 유지 |
| `discord/router/intake_gate.rs:325-363,764-813`, `intake_gate/gate.rs:84-120`, `dispatch_policy.rs:226-261` | ExistingBotIntake/AllowedBot. 인증된 실제 봇 identity·메시지 ID를 사용하고 기존 gate의 실제 봇 identity와 허용 조건을 그대로 사용. 전역 author_is_bot 변경은 H 범위 밖 |
| `discord/router/intake_dispatch.rs`, `queue_io/input_owner/ingress.rs:395-468`, `provider_dispatch/owner_input.rs:831-920` | ExistingOwnerStarts. 기존 admission/claim/Busy 경로의 계속 가능한 effect를 추상화. 실제 host/current-source/key-time 증거는 별도 수용 시험 |
| `src/domain/outbound/result.rs:103-105`, `src/services/discord/outbound/manual_delivery.rs:548-550`, `src/services/discord/outbound/manual_delivery/headless_nonce.rs:71-97` | 현재 generic Unknown→Failed/retry gap. BlindUnknownRepost mutant가 이를 H의 금지 계약으로 드러냄 |
| `message_outbox.rs:292-294,766-770` | Unknown은 failed/cancelled로 바꾸면 key가 해제됨. held+NULLexpiry로 key/row를 남기는 H 계약을 row=held와 completion_unconfirmed로 추상화. GC 실제 실행은 모델 밖 |

접두사 `routines/`는 `src/services/routines/`, `discord/`는 `src/services/discord/`이며 `message_outbox.rs`는 `src/services/message_outbox.rs`다. firstFailed는 Program의 logical run index를 UUID처럼 취급한다. **실제 SQL이 first failed UUID를 정확히 읽는지, 첫 실패 snapshotN를 고정하는지, 동시 latest-terminal CAS·GC·기존 Announce admission 보존은 이 모델의 증명 범위 밖이고 H 수정 전 RED다. 전역 author_is_bot 수리는 P2-F에 따라 H에서 제외하고 별도 후속으로 둔다.** FirstFailedBefore reference helper는 현재 invariant에 사용하지 않으며 firstID 정확성 증거로 세지 않는다. 모델은 주어진 stable logical incident key의 반복 방지만 검사한다.

## 검사한 경계와 실제 결과

Program은 첫 streak의 failed N+2개→interrupted→succeeded→다음 streak failed N+1개→skipped→failed→paused다. 실패 카운터는 N+2에서 포화시켜 N+1과 그 이후를 구별한다. routine 결과 RecordRun과 outbox/owner 진행은 독립적으로 interleave할 수 있다. 별도 사고 대응 턴 실패를 routine terminal event로 되먹이는 action은 없으며, 실제 recursion/callback 차단은 H의 호출부 시험 대상이다.

| cfg | states / steps | 실제 결과 |
|---|---:|---|
| `RoutineFailureEscalationBlindUnknown.cfg` | 677 / — | NoBlindUnknownRepost, NoDuplicateDiscordMessage RED |
| `RoutineFailureEscalationBypassIntake.cfg` | 199 / 432 | OnlyExistingAcceptedBotIntake RED |
| `RoutineFailureEscalationDropEventKey.cfg` | 442 / 919 | AtMostOneTriggerPerStreak, AllEligibleStreaksOffered, AtMostOneRemediationPerIncident RED |
| `RoutineFailureEscalationDuplicate.cfg` | 397 / 969 | AtMostOneTriggerPerStreak, AllEligibleStreaksOffered, AtMostOneRemediationPerIncident RED |
| `RoutineFailureEscalationIntakeRefused.cfg` | 97 / 203 | GREEN |
| `RoutineFailureEscalationN1.cfg` | 117 / 248 | GREEN |
| `RoutineFailureEscalationN3.cfg` | 145 / 310 | GREEN |
| `RoutineFailureEscalationNoReset.cfg` | 115 / 245 | CounterMatchesHistory, AllEligibleStreaksOffered RED |
| `RoutineFailureEscalationNotifyTriggers.cfg` | 279 / 698 | OrdinaryNotifyDoesNotStart RED |
| `RoutineFailureEscalationOffByOne.cfg` | 165 / 360 | TriggerOnlyAtNPlusOne RED |
| `RoutineFailureEscalationUnknownN1.cfg` | 225 / 490 | GREEN |
| `RoutineFailureEscalationUnknownN3.cfg` | 265 / 582 | GREEN |

지정 statechart CLI로12cfg 동일 source를 실행했다. **5 GREEN·7 기대 RED**이며 모든 cfg가 실제 상태/전이를 탐색했다. 기본 N3는145states/310steps, N1은117/248이다. Unknown N3/N1도 각각265/582,225/490로 안전과 typed outcome 종결을 검사했다. Unknown을 전달/owner 성공으로 세지 않았다. BlindUnknown은677states로 chart budget500을 넘겨 bug path만 그렸고 tool은 전체 edge 수를 출력하지 않아 표에 —로 적었다. 규칙 검사는 끝났으며 생략/0/PASS가 아니다.

공식 checker 결과: 동일 바이트12cfg 전부 expected 집합 일치·exit0, 총45.9초(44회의 plain TLC 실행 및 각 cfg fairness precheck). 원시 증거 `/Users/itismyfield/.adk/release/lane-runs/hl-20260925/i8117/sc-out-r2c/<cfg>/`의 report.md·tlc.out·chart.mmd, `results.json`, `model-execution-summary.json`, `official-checker.stdout.log`, exact-byte 입력 `ci-root/`다. DropEventKey/BypassIntake는 라벨만 교정하여 `<cfg>-labels/`에도 실행했다(모델 전이/계수 동일).

## mutant 최단 반례와 코드 대조

- DropEventKey: 첫 N+1 요청 뒤 같은 run RelogRun에서3step AtMostOneTriggerPerStreak RED. 마지막에는 총 요청 수 오류, 두 번째 owner 처리까지12step AtMostOneRemediationPerIncident RED다. pending/sent/unknown 동안 동일 사건의 재진입을 새 요청으로 바꾸지 않아야 한다.
- BypassIntake: 정상 메시지 ACK→허용 검사 우회→기존 owner 효과까지6step OnlyExistingAcceptedBotIntake RED. ACK만 있는 IntakeRefused control은 효과0이다.
- NotifyTriggers: 첫 failed 알림→잘못된 notify intake로2step OrdinaryNotifyDoesNotStart RED. 기존 Notify/OperationalAlert는 intake가 거부해야 한다.
- OffByOne: N3에서 세 번째 failed에 요청해3step TriggerOnlyAtNPlusOne RED. 정확한 네 번째 failed이어야 한다.
- Duplicate: 같은 streak에 별도 enqueue를 허용하면3step AtMostOneTriggerPerStreak RED, 끝에서 총 요청 수가 어긋나 AllEligibleStreaksOffered RED, 두 번째 기존 owner 처리까지12step AtMostOneRemediationPerIncident RED. 실제 first-failed event key와 기존 persistent dedupe를 유지해야 한다.
- NoReset: 첫 succeeded 뒤 counter가 남아7step CounterMatchesHistory RED; 다음 streak가 N+1에 이르러도 새 incident가 없어14step AllEligibleStreaksOffered RED. 재시도 중 오류가 있었어도 저장 terminal succeeded이면 reset한다.
- BlindUnknown: N+1 요청→Unknown→다시 pending으로 올려5step NoBlindUnknownRepost RED. Discord가 첫 POST를 받았던 경로에서는6step NoDuplicateDiscordMessage RED다. Unknown terminal outcome과 held row는 새 POST 권한이 아니다.

이는 읽기 전용 code-step 대조이며 Rust/Discord 실재현·production call-site mutant는 NOT_RUN이다. 모델 반례가 H의 RED/GREEN·실제 actor 호출 시험을 대신하지 않는다.

## 공정성·가시성·제외

WF(RecordRun)은 이 고정된 terminal event history를 결국 읽는다는 가정, WF(Delivery)는 계속 가능한 기존 outbox/intake/owner 단계가 진행한다는 가정이다. Unknown에는 자동 probe/recovery 공정성을 추가하지 않았다. 결과를 completion_unconfirmed로 기록하면 attempt는 종결되지만 durable held row/key는 남는다. 정상 ACK+허용 봇의 owner 효과 속성은 위 명시된 가용성 가정 아래만 적용하며 native process 실행 관측의 대체가 아니다.

view는 Done self-loop만 숨긴다. guarded RelogRun처럼 화면 내용이 바뀌지 않는 전이는 CLI가 같은 라벨 안에서 합친다. 같은 화면의 세부 전이를 CLI가 합쳤으며 broken rule 조합은 서로 다른 라벨로 남겼다. 기본 N3/N1 차트9상태14화살표, Unknown N3/N1 차트9상태15화살표다. TTL 경과·nonce/ACK CAS·N PATCH·outbox worker 경쟁·실제 Discord rate limit·GC·기존 Announce admission 보존·provider 실패 재귀·동일 native turn 합류는 H 시험 범위다.

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar JAVA=/opt/homebrew/opt/openjdk/bin/java
~/.claude/skills/statechart/scripts/statechart docs/statecharts/routine-run/RoutineFailureEscalation.tla \
  --config docs/statecharts/routine-run/RoutineFailureEscalationN3.cfg \
  --view docs/statecharts/routine-run/routine-failure-escalation.view.mjs \
  --out /tmp/i8117-r2c-new
```

[기본 N3](routine-failure-escalation.chart.mmd)·[일반 알림 오동작](routine-failure-escalation-notify.chart.mmd)·[경계 오류](routine-failure-escalation-boundary.chart.mmd)·[중복 요청](routine-failure-escalation-duplicate.chart.mmd)·[reset 누락](routine-failure-escalation-reset.chart.mmd)·[Unknown 재게시](routine-failure-escalation-blind-unknown.chart.mmd)·[사건 키 제거](routine-failure-escalation-event-key.chart.mmd)·[intake 우회](routine-failure-escalation-intake-gate.chart.mmd).

H1 시점 escalation 모델 SHA256 `90af6e1d8903701c869f1aad2dcf71069405b6583fd33c317425eaee96cc7f22`.

## H1 구현 좌표 (PR2b 1조각)

모델 source(SHA256 `90af6e1d…`)와 12cfg는 바꾸지 않았다. PR2 A head `850ca459`에서 다시 실행한 결과도 5 GREEN·7 기대 RED로 같다. 아래는 모델 action과 구현 좌표의 대응이다. 전송 계층(Unknown 보존·nonce/ACK·held activation 제외)은 H2 몫이다.

| 모델 action / 불변식 | 구현 좌표 | 상태 |
|---|---|---|
| RecordRun: terminal failed → count·firstFailed | `src/services/routines/store/recovery.rs`의 `close_run_guarded`가 `reserve_headless_failure_event` 호출(실패 run 저장과 같은 트랜잭션), streak SQL은 `store/failure_escalation.rs`의 `reserve_headless_failure_event` | H1 |
| reset: nonfailed terminal, interrupted 중립 | 같은 SQL의 `NOT EXISTS` 경계(`status NOT IN ('running','interrupted','failed')`) | H1 |
| TriggerOnlyAtNPlusOne / notify 1..N / N+1 초과 notify | `headless_failure_event` | H1 |
| N pin | streak 첫 failed run 의 `run_spec.headless_failure_notice_limit` | H1 |
| UnseenIncident(first) 사건 키 | `routine:{id}:failure_incident:{first_failed}` persistent dedupe, N+1 초과는 `after_incident:{first_failed}` 24h TTL | H1 |
| RelogRun | close_run 은 running run 만 닫는다(두 번째 close 는 false). 로거 재진입(`log_run_outcome`·`alert_consecutive_failures`)은 headless 에서 아무것도 넣지 않는다 | H1 |
| OrdinaryNotifyDoesNotStart | `routine_headless_failure` 를 actionable/non-turn 목록에 등록(`domain/outbound/outbox/identity.rs`), `routine_failure_incident` 는 두 목록 모두 제외 | H1 |
| LoadOutbox / PostOutbox / ExistingBotIntake | 기존 outbox worker → Announce → intake, 대상 `agent:<id>`(primary) | 기존 경로 |
| NoBlindUnknownRepost / NoDuplicateDiscordMessage / completion_unconfirmed | 아래 H2 절 | H2 |
| headless 모드 노출 | `execution_mode.rs` `is_available` 이 아직 false 라 headless run 을 API로 만들 수 없다 | 휴면 |

## H2 전송 계층 (PR2b 2조각)

H1 의 `PostOutbox` 한 걸음을 같은 outbox row 의 전송 단계로 나눴다. 모델 SHA256 `f1c34b6db81febbd1a52e5a97ca34901a4da769a1d7be8a07b8ab27ce2041153`(이전 `90af6e1d…`).

| 이전(H1) | 이후(H2) | 대응 구현 |
|---|---|---|
| `PostOutbox`: pending → posted 한 걸음, Unknown 이면 바로 held+completion_unconfirmed | `BeginPosting`(post 전에 row=posting 저장) → `DiscordAttempt`(같은 row nonce, 결과 ack·not_sent·may_have_sent·ack_lost·crash) → `SettleAttempt` | `message_outbox/routine_incident.rs` `begin_posting`, `server/outbox_actionable_delivery/routine_incident.rs` `deliver`·`outcome` |
| 정상 ACK = `Delivered` | ACK = `posted_turn_unconfirmed`, `turn_linked` 는 `ExistingOwnerStarts` 에서만 | run API `failure_incident` 투영(`store/failure_escalation.rs` `failure_incident_projection!`) |
| post 뒤 재시작 없음 | crash → `abandoned` → `SweepAbandoned` 가 posting 을 unknown 으로 종결 | `close_abandoned_posting`(outbox worker 의 시간당 GC 단계) |
| positive NotSent 없음 | not_sent → 같은 row pending 재시도(모델은 1회로 제한) | `release_not_sent` + 기존 `failure_action` |
| 불변식 8개 + 2 속성 | `MayHaveSentKeepsFence`(게시 가능 row 는 failed 로 내려 dedupe 를 풀지 않음), `TurnLinkedOnlyAfterOwnerStart` 추가 | migration 0192 트리거·CHECK |
| 뮤턴트 정책 7개 | `drop_ack_retry`·`held_activation`·`unknown_to_failed`·`ack_turn_linked` 추가 | 같은 이름의 구현 뮤턴트(PG 시험) |

16cfg 실행(같은 source, `statechart` CLI): **5 GREEN·11 기대 RED**. 원시 출력 `/Users/itismyfield/.adk/release/lane-runs/hl-20260925/i8117/sc-out-h2/<cfg>/`.

| cfg | states / steps | 결과 |
|---|---|---|
| N1 / N3 | 157 / 338, 193 / 420 | GREEN(ConfirmedIncidentsReachExistingOwner 포함) |
| IntakeRefused | 137 / 293 | GREEN — ACK 뒤 owner 효과 0, 결과는 posted_turn_unconfirmed |
| UnknownN1 / UnknownN3 | 1,707 / —, 1,975 / — | GREEN(안전·EveryAttemptTerminates만; chart 예산 500 초과로 chart 없음) |
| BlindUnknown | 6,209 / — | NoBlindUnknownRepost, NoDuplicateDiscordMessage RED |
| DropAckRetry | 217 / 473 | NoDuplicateDiscordMessage RED |
| HeldActivation | 5,429 / — | NoDuplicateDiscordMessage RED |
| UnknownToFailed | 1,707 / — | MayHaveSentKeepsFence RED |
| AckTurnLinked | 137 / 293 | TurnLinkedOnlyAfterOwnerStart RED |
| BypassIntake·DropEventKey·Duplicate·NoReset·NotifyTriggers·OffByOne | 251·604·541·151·375·221 | H1 과 같은 불변식 RED |

[ACK 뒤 intake 거절](routine-failure-escalation-intake-refused.chart.mmd)·[ACK 버리고 재시도](routine-failure-escalation-drop-ack.chart.mmd)·[held 재활성화](routine-failure-escalation-held-activation.chart.mmd)·[unknown→failed](routine-failure-escalation-unknown-to-failed.chart.mmd)·[ACK=턴 연결](routine-failure-escalation-ack-turn-linked.chart.mmd).

### 진입점과 가드

| 진입점 | 좌표 | 사건 row 에 대한 동작 |
|---|---|---|
| outbox drain | `src/server/mod.rs` `is_incident` 분기 → `server/outbox_actionable_delivery/routine_incident.rs:50` `deliver` | circuit fence 뒤 posting CAS, post, ACK/unknown/NotSent 정산. 일반 settle(`mark_message_outbox_sent_pg`·retry) 을 타지 않는다 |
| Discord nonce | `outbound/manual_delivery/routine_incident_nonce.rs`, `headless_nonce.rs:15`, `resolved.rs:161`, `manual_delivery.rs:613` `with_create_nonce` | trusted outbox + `routine-runtime` + incident correlation 일 때만 row id 로 고정 nonce. headless_turn 제한은 그대로 |
| staging activation·activate_or_confirm·cancel | `src/services/message_outbox.rs:707,723,740` | 0192 트리거가 transport_state 가 있는 row 의 status 변경·삭제를 건너뛴다(rows_affected 0) |
| circuit activation·revoke | `src/services/message_outbox_circuit_authority.rs:416,533,573` | circuit 좌표가 NULL 이라 대상이 아니고, 트리거가 한 번 더 막는다 |
| 운영자 redrive | `src/services/message_outbox_recovery.rs:170` `reset_failed_row` | failed 만 되살린다. unknown 은 held, ack 는 sent 라 대상 아님 |
| GC·보존 | `src/services/message_outbox.rs:759` `gc_stale_outbox_rows`, `src/services/maintenance/jobs/db_retention.rs:204` | NULL expiry 는 held/sent 정리에서 빠지고, 트리거가 DELETE 를 건너뛴다 |
| 재시작 뒤 posting | `src/server/outbox_worker.rs:63` `close_abandoned_posting` | claimed_at 10분 경과 posting 을 unknown 으로 종결. 같은 lease 의 늦은 ACK 는 unknown→acked 만 허용 |

모델은 Discord nonce 창(수 분)이 재게시를 막아 준다고 가정하지 않는다. 실제 Discord 도착·native 대응 턴은 이 모델과 PG 시험의 증명 범위 밖이다.

