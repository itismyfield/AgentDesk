# Antigravity 채널 writer 채택과 한 턴 종료 (#8274)
<!-- doc-path-refs: removed src/services/discord/inflight/store.rs src/services/discord/turn_bridge/stream_loop/content_arms.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_tick/guarded_persist.rs -->

코드 기준 `881cc5c5d5933cdffc7db87eeb35075d846064a9`. 스레드 계약 기준 `78353d7d49e94b088f5e2ee344739bdeeb0dffb8` (#8118 리뷰 head). [설계와 코드 진입점](../../design/i8274/tui-o-agy.design.md#1-진입점-전수표)

기존 `WriterAdoption.tla`에 `AgySpec`을 추가했다. 기존 `Spec`, `LateSpec`, 이를 확장하는 `WriterThreadPrep/ChildSpec`의 agy 상태는 상수다. 새 시나리오는 이전 Legacy 실행의 자체 영수증으로 채택을 해제하고, 한 채널의 durable reservation이 매 턴의 프로세스에 독립적으로 살아남게 한다. #8118에서 가져온 조건은 정확한 이전 실행의 의무, 검증된 부모의 정책, 채택과 body claim의 관찰 경계다. 이 모델은 검증된 채널부터 시작하며 Discord 부모 조회 자체는 별도 수용 시험에 있다.

## 규칙과 관찰 값

| 규칙 | 확인하는 상태 |
|---|---|
| `AgyNoDuplicate` | 채택한 원본에 대한 Legacy 본문 0, 각 O 조각의 외부 생성 효과 최대 1. |
| `AgyNoSilentLoss` | 인수부터 종료까지 spool 보존, 이전 Legacy 의무를 건너뛴 채택 금지, 종료 결과의 증거 필요. |
| `AgyExactlyOneAnswer` | 성공한 비취소 원본별 reply unit 1 및 모든 계획 조각의 생성 효과 정확히 1. `AgyAcceptedEnds`는 해당 원본의 종료를 요구한다. |
| `AgyOffsetMonotone` | 연속 receipt high-water mark에 오프셋 일치. 두 조각 뒤 Done 재읽기가 high-water mark를 보존한다. |
| `AgyEndOnce` | durable 종료 CAS 최대 1, CAS 뒤에만 종료 효과 적용, 완료 전 모든 효과 확인. |
| `AgyNoPrematureBody`, `AgyInputIdentity` | 최초 본문은 Done 후, 이전 child의 시도가 다음 원본에 적용되지 않음. |
| PROPERTY `AgyAcceptedEnds` | 인수한 각 원본이 답, 명시적 실패 또는 사용자 폐기와 함께 결국 1회 종료되고 effect들이 적용된다. 후속 턴의 입장은 이전 턴의 종료를 증명한다. |
| PROPERTY `AgySecondTurnEnds`, `AgyFailedEnds`, `AgyHeadlessKept` | 두 번째 입력도 종료, Done 없는 실패가 표시되고 종료, opt-out 루틴과 인증된 HTTP가 기존 답을 완료. |

모델의 분할 길이는 1·3개다. `AgyReceipt` 두 번 뒤 `AgyRepeatDone`이 가능하고 세 번째 조각만 남는다. `AgyPost`와 receipt 사이에 권한이 사라질 수 있으며, 재시작한 writer는 게시 시도 기록을 유지한다. `AgyFinish`는 CAS, `AgyApplyEnd`의 세 단계는 footer 처리, inflight·lease 정리, 큐 알림을 뜻한다. `AgyRejectFinish`는 CAS 앞과 projection 사이에 한 번 실패할 수 있다. child 종료·실패 관측, authority 회복과 재시도, 검증 가능한 송신 결과, 열린 이전 Legacy receipt에 약한 공정성을 둔다. 정상 Long에서도 spawn 실패와 실행 중 child 소실, 그 전후의 권한 회복을 선택할 수 있다. Clear의 처분은 기존 생성 및 receipt 증거를 보존하고 Prepared를 조사 상태에 남긴다. 후속 입력은 TTL이나 스풀 삭제에 의존하지 않는다.

## TLC 1.7.4 결과

19개 agy cfg가 모두 기대와 일치했다. 정상 6개와 위반 대조군 13개다.

| cfg (공통 접두사 `WriterAgy`) | 기대 위반 | 실제 위반 | 반례의 마지막 행동과 단계 |
|---|---|---|---|
| `Long.cfg` | 없음 | 없음 | 221개 고유 상태. 인수부터 성공·실패와 권한 회복, 세 조각, 종료 저장 거부. |
| `Clear.cfg` | 없음 | 없음 | 851개 고유 상태. Done 전과 Done 뒤 게시 중 폐기를 종료 결과로 인정. |
| `Short.cfg` | 없음 | 없음 | 1개 조각 및 종료. |
| `TwoTurns.cfg` | 없음 | 없음 | 같은 논리 채널의 연속 입력 두 건과 각각의 종료. |
| `Failed.cfg` | 없음 | 없음 | Done 없는 child 실패의 가시적 종료. |
| `Headless.cfg` | 없음 | 없음 | 같은 Ready 경계에서 루틴과 인증된 HTTP는 예약 없이 기존 답 완료. |
| `Abandon.cfg` | `AgyAcceptedEnds` | `AgyAcceptedEnds` | Done → 권한 회수 → 복원 없이 정지. |
| `BorrowOld.cfg` | `AgyNoSilentLoss` | `AgyNoSilentLoss` | 이전 Legacy 영수증보다 먼저 채택. |
| `DoubleEnd.cfg` | `AgyEndOnce` | `AgyEndOnce` | 종료 CAS와 효과 적용 뒤 같은 Done으로 종료 재확정. |
| `DualOwner.cfg` | `AgyNoDuplicate` | `AgyNoDuplicate` | O가 씰을 읽은 뒤 Legacy도 본문 송신. |
| `EarlyPurge.cfg` | `AgyNoSilentLoss` | `AgyNoSilentLoss` | terminal 커밋 뒤 담당 writer 적용 전에 삭제. |
| `Preview.cfg` | `AgyNoPrematureBody` | `AgyNoPrematureBody` | 델타 append 뒤 Done 전에 본문 송신. |
| `Repost.cfg` | `AgyNoDuplicate`, `AgyExactlyOneAnswer` | `AgyNoDuplicate`, `AgyExactlyOneAnswer` | Prepared 및 POST 뒤 권한 회수·복원·재POST. 별도 경로에서는 조각 중복 상태로 종료. |
| `Rewind.cfg` | `AgyOffsetMonotone` | `AgyOffsetMonotone` | 두 조각을 확인한 뒤 Done 재읽기에서 오프셋 초기화. |
| `StaleChild.cfg` | `AgyInputIdentity` | `AgyInputIdentity` | 새 입력으로 새 child를 시작한 뒤 옛 child의 이벤트 수용. |
| `MissingDone.cfg` | `AgyAcceptedEnds` | `AgyAcceptedEnds` | 성공 종료 관측 뒤 Done 기록 없이 정지. |
| `MissingSpawnFailure.cfg` | `AgyAcceptedEnds` | `AgyAcceptedEnds` | reservation 뒤 spawn 실패를 관측하고 실패 기록 없이 정지. |
| `MissingLostChild.cfg` | `AgyAcceptedEnds` | `AgyAcceptedEnds` | 실행 중 child 소실을 관측하고 실패 기록 없이 정지. |
| `MissingDisposition.cfg` | `AgyAcceptedEnds` | `AgyAcceptedEnds` | 명시적 폐기 신호를 받았으나 처분 없이 정지. |

## 조각 3에서 추가한 전이

- `AgyRejectReceipt`는 외부 생성 뒤 영수증 저장을 거부한다. 새 owner는 게시 시도 기록을 보존해 이미 생성된 조각을 확인하고 연속 오프셋을 진전시킨다.
- `AgyApplyEnd`는 footer·해제·큐 알림을 적용하고, `AgyAckEnd`는 해당 단계의 완료를 저장한다. 그 사이 종료 저장을 거부하거나 권한을 회수할 수 있다. 큐의 다음 durable claim은 앞선 lease 해제에 의존한다.
- `WriterAgyDoubleRelease.cfg`는 해제 적용 뒤 저장 거부에서 복원하여 같은 lease 해제를 다시 적용하는 돌연변이다. `AgyEndOnce`가 반례를 검출한다.

TLC 1.7.4의 조각 3 정상 사례는 `Long` 418개, `TwoTurns` 834개, `Clear` 2,016개 고유 상태를 확인했다.

갱신 전 모델(`5eb6a8cb65fa365d1408e21fe68363018c85c115`)의 `AgyAppendDone`을 비활성화하면 기존 Long cfg가 GREEN(고유 상태 13개)이다. 위 표의 `MissingDone.cfg`는 인수 이후 종료를 요구하므로 같은 terminal 누락을 RED로 판정한다. 정상 `Long.cfg`와 `Clear.cfg`는 GREEN이다.

`Rewind`는 기존 `content_arms.rs:335,355` → `inflight/store.rs:497,502,516` 순으로, `Abandon`은 저장 거부 뒤 `guarded_persist.rs:77` → `runtime.rs:194,221` 순으로 소스에서 대조했다. 나머지는 제안 가드의 제거 실험이다. 설계 7절이 구현 후 동일 단계를 거치는 fault injection을 정의한다.

[Mermaid 차트](agy-adoption.chart.mmd)는 인수 뒤 성공·실패 관측과 사용자 폐기 경계를 표시한다. 델타 기록, Prepared, 메시지 생성, 앞선 조각 receipt, 진행 중인 종료 단계, 권한 변화와 동일 Done 재읽기는 요약된 전이에 포함된다. 정확한 바이트 분할과 파일 내구성, wire correlation과 확인 불가능한 이력, 실제 세대 이동, 루틴 부수효과는 구현 시험으로 확인한다. 영구적으로 권한을 갖지 못하면 보류가 남으며 `Abandon`이 진행성의 경계를 보여준다.

재현은 상태 차트 디렉터리에서 실행한다. 다른 cfg의 반례는 같은 명령에서 cfg를 바꾸고 `--view`를 생략하면 개별 상태 trace를 얻는다.

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar JAVA=/opt/homebrew/opt/openjdk/bin/java
cd docs/statecharts/tui-o-writer
~/.claude/skills/statechart/scripts/statechart WriterAdoption.tla \
  --config WriterAgyLong.cfg --view agy-adoption.view.mjs --out "$(mktemp -d)/agy-long"
```

## HTTP iMessage 원본

조각 1 기준 `91151eb3b8`의 `AgySpec`에 활성 HTTP 입력의 입장과 재생을 추가했다. 기존 Discord의 예약, 자식 시작, 종료 및 권한 복원 행동을 재사용한다. 요청은 고정 tuple의 두 실행 시도, 바쁜 대기열 분기, 한 번의 재기동, 원본 증거 유무를 선택한다. 선점 뒤 큐 기록 이전의 결과 불명은 보류하고, 내구 큐에서 복원된 입력은 같은 원본으로 입장한다.

| 검사 | 결과 |
|---|---|
| 수정 전 `AgyHttpBecomesSpooled` | RED. `WriterAgyHeadless`의 인증 HTTP 입력이 `AgyHeadlessAnswer`로 끝났고 스풀이 생기지 않았다. |
| `WriterAgyHttpOn.cfg` | GREEN. 원본을 스풀에서 인수하거나 보류한다. 원본이 없거나 writer를 준비할 수 없으면 효과가 0이며 명시적으로 거절된다. |
| `WriterAgyHttpOff.cfg` | GREEN. 비활성 HTTP 입력이 기존 경로에서 완료된다. |
| `WriterAgyHttpDuplicate.cfg` | 예상 RED. 같은 원본의 후착 요청을 새 실행으로 세면 `AgyHttpOnce` 위반이다. |
| `WriterAgyHttpMissing.cfg` | 예상 RED. 원본 없는 활성 요청에 거절 응답을 내지 않으면 `AgyHttpDisposition` 위반이다. |

HTTP iMessage 조각 당시 TLC 1.7.4에서 `WriterAdoption` 관련 cfg 44개가 기대와 일치했다. 바이트·SQL 일치, 운영 watcher의 현재 wire 형식 및 writer 세대 배선은 구현·활성화 증거로 별도 확인한다. [조각 1b 설계](../../design/i8274/slice-1b.md)

## #8339 첫 ACP 출력 POST 확인

`WriterAgyHistoryFloor.cfg`는 Discord 메시지가 이미 1,000건을 넘는 대상, 확인된 빈 이력, 이력 읽기 실패에서 시작한다. `AgyHandOff`가 최신 메시지 ID나 확인된 빈 이력과 bot ID를 저장하면 `AgyPost`가 첫 요청을 보낸다. 모델은 첫 영수증을 저장한 뒤에도 검증용 기준점 사본과 POST 횟수를 보관한다. 실제 저널은 영수증을 저장할 때 시도 기록을 지운다.

| 전이 | 구현 좌표 |
|---|---|
| `AgyPrepare` | `deliver`가 시도를 `Prepared`로 저장한다. [mod.rs:211](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L211) |
| `AgyHandOff`, `AgyPost` | Discord 이력 하한을 읽고, `guarded`가 POST의 첫 poll 전에 하한과 봇 ID를 시도와 함께 저장한다. [mod.rs:212](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L212), [mod.rs:395](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L395), [agy_delivery.rs:79](../../../src/services/tui_o/store/agy_delivery.rs#L79) |
| `AgyReceipt` | `confirm`은 저장된 봇과 하한을 읽고 대상·작성자·상관 키·본문 해시가 일치하는 영수증을 찾는다. `deliver`는 영수증 추가와 시도 해제를 함께 기록한다. [mod.rs:273](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L273), [mod.rs:318](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L318), [mod.rs:261](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L261) |
| `AgyRejectReceipt` | 저널 쓰기 실패 뒤 호출자가 재개한다. `receipt_write_rejection_recovers_the_exact_post`는 Discord 생성 직후 이 쓰기에 실패를 주입한다. [agy_delivery.rs:192](../../../src/services/tui_o/store/agy_delivery.rs#L192), [agy_delivery_tests.rs:238](../../../src/services/tui_o/writer/agy_delivery/agy_delivery_tests.rs#L238) |
| `AgyLoseAuthority` | `advance`와 `guarded`가 현재 epoch를 검사한다. [mod.rs:140](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L140), [mod.rs:395](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L395) |
| `AgyRestore` | `Replay::open`과 `Replay::recover`는 같은 저널에서 저장 형식과 턴의 소유권 키를 검증한 뒤 `HandedOff` 또는 `HandedOffWithHistory`를 확인한다. [mod.rs:91](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L91), [agy_delivery.rs:108](../../../src/services/tui_o/store/agy_delivery.rs#L108), [mod.rs:243](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L243) |

| 진입점 | Discord 이력 기준점까지의 경로 |
|---|---|
| Discord 원본 요청 | `src/services/discord/router/intake_dispatch.rs:172`에서 사용자 메시지 ID를 인수한다. writer의 `Replay::advance`는 본문과 footer에 같은 게시 경로를 사용하고 Discord 어댑터는 실제 destination에서 이력을 읽고 게시한다. [mod.rs:140](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L140), [agy.rs:38](../../../src/services/discord/outbound/o_writer_io/agy.rs#L38), [agy.rs:63](../../../src/services/discord/outbound/o_writer_io/agy.rs#L63) |
| 합성 요청과 대기 복원 | `src/services/discord/queue_io/input_owner/origin.rs:68`과 `:100`에서 합성 ID를 만들고, `src/services/imsg_reply/agy_input.rs:169`에서 대기 원본을 복원한다. 게시 계획은 전체 턴 키를 사용하고 Discord 조회는 키의 destination을 사용한다. [plan.rs:54](../../../src/services/tui_o/writer/agy_delivery/plan.rs#L54), [mod.rs:206](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L206) |
| 저널 재개 | 원래 lease가 있으면 `Replay::open`을 사용하고, 저널에서 lease를 복원할 때는 `Replay::recover`를 사용한다. 두 진입점은 저장된 시도와 이력 하한을 같은 저널에서 읽는다. [mod.rs:91](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L91), [mod.rs:102](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L102) |

Discord 원본과 합성 요청에서 게시 API까지의 운영 연결 및 부팅 시 저널 열거는 후속 S4 작업이다. 모델의 이력 결과는 저장한 경계 뒤 정확한 일치, 한도 초과, 읽기 실패, 일치 없음, 상관 충돌, 식별 정보 불일치로 축약했다. 기준점 저장 뒤 HTTP 호출 전에 권한을 잃는 경우도 확인 결과가 없으므로 보류한다. 기존 cfg에는 이전 영수증 가드를 적용하고 v1 저널 해석은 구현에 남겨 둔다.

| cfg | 검증할 규칙 |
|---|---|
| `WriterAgyHistoryFloor.cfg` | `AgyNoDuplicate`, `AgyFirstPostHasHistory`, `AgyNoRepostWhenUnconfirmed`, `AgyFirstReceiptRecovers`가 유지된다. |
| `WriterAgyHistoryFloorNoAnchor.cfg` | 기준점 저장 전 POST를 허용하면 `AgyFirstPostHasHistory`가 위반된다. |
| `WriterAgyHistoryFloorRepost.cfg` | 불명 영수증에서 재POST하면 복원 직전에 기록한 POST 횟수가 증가해 `AgyNoRepostWhenUnconfirmed`가 위반된다. |
| `WriterAgyPreview.cfg` | Done 전 게시는 기존 `AgyNoPrematureBody`를 위반한다. 해당 cfg의 종료 진행성 `AgyAcceptedEnds`는 유지된다. |

위 재현 명령에서 `--config`를 바꾸면 각 구성을 검사할 수 있다. 개별 진행성 속성까지 기대값과 대조하려면 저장소의 `scripts/ci/statecharts_tlc.py`를 사용한다.

TLC 1.7.4와 저장소 검사기로 `WriterAdoption`, `WriterAgy`, `WriterThreadPrep` 구성 49개를 검사했다. 모든 결과가 `expected.tsv`와 일치했다.

## #8339 S4c agy POST 소유권

`WriterAgyOwnerPost.cfg`는 관리 채널을 모델링한다. DB 소유권 교체는 준비 직후 또는 Discord가 조각을 생성한 뒤에 일어날 수 있다. `AgyPost`는 현재 DB 소유자가 원래 접수의 소유자일 때 진행한다. `AgyRestore`는 writer 권한을 되살리고 DB 세대는 그대로 둔다. `AgyReceipt`는 이미 생성된 조각의 증거를 확정할 수 있다. 영구 교체 뒤 새 조각은 보류되므로 이 cfg는 `PostRequiresOwner`, `AgyNoDuplicate`, `AgyNoSilentLoss`를 검사한다. TLC에서 659개 고유 상태가 통과했고, 기존 `WriterAgyLong.cfg`는 진행성 검사까지 418개 고유 상태가 통과했다.

| 진입점 | 코드 좌표 | 전송 또는 읽기 |
|---|---|---|
| 원본 접수와 조각 준비 | `src/services/cluster/intake_router_hook/owner_record/input_start.rs`, `src/services/tui_o/writer/agy_delivery/plan.rs:57,92,96,120` | 원본 `Origin`으로 분할된 본문과 말미 조각의 각 payload를 봉인한다. |
| 최초 POST 및 전송 전 보류 이후 재시도 | `src/services/tui_o/writer/agy_delivery/mod.rs:91,140,171,177,212,235`, `src/services/discord/outbound/o_writer_io/agy.rs:35,58` | `Replay::open` → `advance` → `Prepared` → `Transport::post`. 같은 전송 경계를 본문과 말미가 공유한다. |
| DB 검증 및 HTTP | `src/services/discord/outbound/o_writer_io.rs:117,186,215`, `src/services/cluster/intake_router_hook/owner_record/output.rs:80,106,110,161` | `post_origin` → `owner_guarded` → `Scope::acquire`. 관리 채널은 원본 증표를 요구한다. 비관리 채널은 증표 없이 게시할 수 있다. PG scope가 있으면 POST가 끝날 때까지 custody 잠금을 유지한다. |
| DB 소유권 교체 | `src/services/cluster/intake_router_hook/owner_record/custody.rs:133,154,202`, `src/services/cluster/intake_router_hook/owner_record.rs:363,414,430` | `promote`가 같은 custody 잠금 아래 이전 세대를 supersede하고 새 세대를 만든다. PG 회귀는 동일한 transfer를 `src/services/cluster/intake_router_hook/owner_record/output_fixture_tests.rs:180`에서 호출한다. |
| 복원 후 확인 읽기 | `src/services/tui_o/writer/agy_delivery/mod.rs:102,243,273,305`, `src/services/discord/outbound/o_writer_io/agy.rs:71,81` | `Replay::recover` → `HandedOff` → `confirm` → `history_before`. Discord GET에서 채널, bot, correlation, 본문 해시를 확인한다. |
| 전송 경계 직접 호출 | `src/services/discord/outbound/o_writer_repost_io_tests/owner_tests.rs:32` | `agy_post_checks_current_db_owner_pg`가 scope를 구성하고 허용과 철회를 실제 PG와 가짜 Discord HTTP로 검사한다. 현재 `GatewayPort`의 agy `Transport` 직접 호출자는 이 시험이다. |

`Replay::recover`로 불러온 `Prepared`도 같은 POST 검사를 거친다. `Replay::open`과 `Replay::recover`의 생산 호출은 S5 연결 시 생긴다. `agy_post_checks_current_db_owner_pg`의 시험 기준은 ② 전달 보장 불변식이다.

## 게시 응답 유실 뒤 여러 묶음의 이력 확인

`WriterAgyHistoryConfirm.cfg`는 첫 POST 전에 하한을 저장하고, 응답 유실 뒤 한 번의 확인 호출 안에서 하한까지 조회하는 과정을 두 모델 전이로 표현한다. 이른 고유 일치, 늦은 고유 일치, 일치 없음, 서로 다른 두 일치, 후보를 찾은 뒤 읽기 실패를 탐색한다. `AgyFirstPostHasHistory`, `AgyNoDuplicate`, `AgyHistoryReceiptIsUnique`가 하한 저장, 중복 방지, 영수증 확정 조건을 검사한다. `AgyHistoryAdvances`는 읽기 가능한 이력에서 고유 일치가 발견되면 오프셋이 전진하는지 검사한다. 모델은 영수증 확정에 사용한 조회 결과를 검증용으로 보존한다.

```mermaid
stateDiagram-v2
    [*] --> Prepared
    Prepared --> HandedOff: 이력 하한을 저장하고 POST를 인계한 뒤 응답 유실
    HandedOff --> Scanning: 한 번의 advance에서 이력 조회 시작
    Scanning --> Scanning: 후보와 다음 조회 위치로 계속 조회
    Scanning --> Settled: 하한까지 고유 ID 한 건 확인
    Scanning --> Held: 읽기 실패 또는 일치가 0건이나 복수
    Held --> Prepared: 이력 이중 조회로 0건이 증명되면 한 번
    Scanning --> HandedOff: 소유권 상실 뒤 저널 재열기
    Held --> HandedOff: 저널 재열기 뒤 다시 조회
```

| 모델 전이 | 확인 경로 |
|---|---|
| `AgyUnknownResponse` | Discord `Uncertain` 또는 POST 제한 시간 초과가 `Unknown`으로 처리된다. 다음 `advance`가 저장된 시도의 확인을 시작한다. [agy.rs:70](../../../src/services/discord/outbound/o_writer_io/agy.rs#L70), [mod.rs:229](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L229), [mod.rs:243](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L243) |
| `AgyHistoryPage` | 한 번의 `advance`에서 각 페이지를 읽을 때 소유권을 검사하고, 하한에 닿을 때까지 후보와 `before`를 이어 쓴다. [mod.rs:305](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L305), [mod.rs:351](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L351) |
| `AgyHistoryBoundary` | 저장된 하한이나 마지막 쪽에 도달하면 고유 후보를 확정한다. 저장된 하한을 사용한 조회에서 마지막 쪽이 비어 있고 후보가 있으면 이력 접근 권한을 확인한다. [mod.rs:334](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L334) |
| `AgyHistoryReadFailed`, `AgyRestore` | 읽기 실패나 잘못된 커서는 보류하고 소유권 상실은 `Error::Authority`로 반환한다. 다시 시도하면 저장된 하한으로 최신 이력부터 조회한다. [mod.rs:305](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L305), [mod.rs:111](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L111) |

병합 뒤 TLC 1.7.4에서 `WriterAgyHistoryConfirm.cfg`, `WriterAgyHistoryFloor.cfg`, `WriterAgyLong.cfg`가 기대와 일치했다. `exact_receipt_survives_more_than_1000_later_messages`는 합성 요청의 첫 POST 뒤 메시지 1,001건이 추가돼도, 저널을 재개한 writer가 표준 완료 루프에서 원래 메시지의 영수증을 저장하고 각 조각과 footer를 한 번씩만 게시하는지 검사한다. [agy_delivery_tests.rs:368](../../../src/services/tui_o/writer/agy_delivery/agy_delivery_tests.rs#L368)

## 하한과 같은 밀리초의 역순 첫 게시

Discord snowflake는 같은 밀리초 안에서 숫자 순서가 게시 순서와 다를 수 있다. 첫 POST 직전에 저장한 최신 ID가 하한일 때, 같은 밀리초에 생성됐지만 숫자가 더 작은 첫 조각은 `id > 하한` 조회에서 빠져 `Held`로 멈췄다. 확인 조회는 이제 하한이 속한 밀리초의 시작(`id >> 22 << 22`)부터 포함하고, 가장 오래된 ID가 그 시작보다 작아질 때까지 페이지를 이어 읽는다. 같은 페이지에서 일치를 찾았더라도 하한의 밀리초 구간을 끝까지 확인한다. 대상·봇·correlation·본문 해시가 일치하는 후보가 정확히 한 건일 때만 영수증을 저장하고, 복수·조회 실패는 `Held`로 남겨 다시 POST하지 않는다. 0건은 이력 이중 조회로 부재가 증명될 때만 한 번 다시 올린다([부재 증명 재게시](agy-absence-repost.report.md)). 저널 형식은 바꾸지 않고 기존 `HandedOffWithHistory { floor, bot }`를 그대로 읽는다. 시간 비교는 `src/services/tui_o/store/ledger.rs:443`의 `>> 22` 밀리초 해석과 같다.

모델은 `AgyHistoryCases`에 `sameMs`(하한보다 숫자가 작은 같은 밀리초의 첫 조각)를 더한다. `AgyHistoryPage`가 조회 하한을 `confirmation.lower`에 기록하고, `AgyHistoryBoundary`는 하한이 `floorMillisecond`일 때만 `sameMs` 표본을 일치로 센다. `AgyReceipt`는 확정한 표본 종류를 `history.receipt`에 남긴다. `Mut = "strictFloor"`는 수정 전 `id > 하한` 조회를 표현한다.

| 설정 | 수정 전(`strictFloor`) | 수정 후 |
|---|---|---|
| `AgyNoDuplicate` | 유지 | 유지 |
| `AgyHistoryReceiptIsUnique` | 유지 | 유지 |
| `AgyHistoryAdvances` | `sameMs`에서 위반(`WriterAgyHistoryConfirmStrictFloor.cfg`) | 유지(`WriterAgyHistoryConfirm.cfg`) |

TLC 1.7.4에서 `WriterAdoption.tla`에 걸린 81개 설정이 `docs/statecharts/expected/tui-o-writer/WriterAdoption.tsv`와 일치했다.

| 모델 전이 | 코드 좌표 |
|---|---|
| `AgyHandOff` | `history_floor`가 최신 ID를 `HistoryFloor::After`로 반환하고 `State::hand_off`가 저장한다. [mod.rs:387](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L387), [agy_delivery.rs:79](../../../src/services/tui_o/store/agy_delivery.rs#L79) |
| `AgyHistoryPage` | `confirm`이 저장된 하한을 밀리초 시작으로 바꾸고 각 페이지에서 그 이상인 ID만 후보로 본다. [mod.rs:290](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L290), [mod.rs:319](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L319), [mod.rs:383](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L383) |
| `AgyHistoryBoundary` | 마지막 쪽이거나 가장 오래된 ID가 밀리초 시작보다 작을 때 고유 후보를 확정한다. [mod.rs:336](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L336) |
| `AgyReceipt` | `deliver`가 확인된 메시지 ID로 영수증을 추가하고 시도를 지운다. [mod.rs:244](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L244), [mod.rs:268](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L268) |

| 진입점 | 경로 |
|---|---|
| 원래 lease로 재개 | `Replay::open` → `advance` → `deliver` → `confirm`. [mod.rs:91](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L91), [mod.rs:140](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L140) |
| 저널에서 lease 복원 | `Replay::recover` → `advance` → `deliver` → `confirm`. [mod.rs:102](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L102) |

`restart_confirms_first_post_minted_below_floor_in_same_millisecond`는 하한보다 숫자가 작은 같은 밀리초 ID로 첫 조각을 게시한 뒤 영수증 저장 실패와 `Replay::recover`를 재현하고, 같은 메시지 ID로 영수증 1건과 추가 POST 0회를 단언한다. [agy_delivery_tests.rs:436](../../../src/services/tui_o/writer/agy_delivery/agy_delivery_tests.rs#L436)

## 직전 영수증과 같은 밀리초의 후속 조각

첫 조각 영수증이 저장된 뒤, 두 번째 이후 조각이나 footer의 POST 응답 또는 영수증 저장 결과가 불명이면 `confirm`은 직전 영수증 ID를 검색 경계로 쓴다. 이전에는 `직전 영수증 + 1`부터 찾았기 때문에 같은 밀리초에 숫자가 더 작게 발급된 후속 조각이 후보에서 빠져 `Held`로 멈췄다. 이제 직전 영수증이 속한 밀리초의 시작(`snowflake_millisecond_start`)부터 찾는다. 영수증이 없는 옛 원장(`HandedOff`, 하한 없음)은 기존 `턴 ID + 1` 경계를 그대로 쓴다. 채널·봇·조각 correlation·본문 해시 일치와 유일성 검사는 바뀌지 않는다. 앞 조각의 메시지는 correlation이 달라 후보가 되지 않고, 같은 ID가 다시 나와도 `deliver`의 기존 영수증 재사용 검사가 보류한다. 일치 복수·읽기 오류는 기존대로 `Held`이고 POST를 되풀이하지 않는다. 0건은 [부재 증명 재게시](agy-absence-repost.report.md)를 따른다.

모델은 `Fix = "historyLong"`(본문 두 조각)을 더한다. `AgyCasePiece`는 표본 종류(`historyCase`)를 마지막 조각에 적용하고 앞 조각은 고유한 늦은 일치로 둔다. `AgyLower`는 첫 조각이면 하한의 밀리초(`floorMillisecond`), 이후 조각이면 직전 영수증의 밀리초(`receiptMillisecond`)를 조회 하한으로 기록한다. `AgyReceipt`는 조각마다 확인 상태를 초기화하고 고유 확인 횟수 `history.uniques`를 센다. `AgyHistoryReceiptIsUnique`는 `uniques = offset`(모든 영수증이 유일한 일치에서 나옴)을 검사한다. `Mut = "strictReceipt"`는 수정 전 `id > 직전 영수증` 조회를 표현한다.

| 설정 | 수정 전(`strictReceipt`) | 수정 후 |
|---|---|---|
| `AgyNoDuplicate` | 유지 | 유지 |
| `AgyHistoryReceiptIsUnique` | 유지 | 유지 |
| `AgyHistoryAdvances` | `sameMs`에서 위반(`WriterAgyHistoryConfirmLongStrictReceipt.cfg`, 상태 1,446개) | 유지(`WriterAgyHistoryConfirmLong.cfg`, 상태 1,611개) |

병합 전 TLC 1.7.4에서 `WriterAdoption.tla` 변경으로 선택된 85개 설정이 당시 `expected.tsv`와 일치했다. 후속 조각 설정 두 개의 기대값은 [WriterAdoption.tsv](../expected/tui-o-writer/WriterAdoption.tsv)에 옮겼다.

| 경로 | POST | 불명 응답 | 이력 확인 하한 |
|---|---|---|---|
| 첫 조각 | `deliver`가 하한을 저장한 뒤 POST. [mod.rs:235](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L235), [mod.rs:244](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L244) | 시간 초과·`Unknown`은 `Held`. [mod.rs:250](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L250), [mod.rs:259](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L259) | 하한의 밀리초 시작. [mod.rs:311](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L311) |
| 후속 조각 | `advance`가 다음 조각으로 `deliver`. [mod.rs:176](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L176) | 첫 조각과 같음 | 직전 영수증의 밀리초 시작. [mod.rs:320](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L320) |
| footer | `Stage::Footer`에서 `deliver`. [mod.rs:184](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L184) | 첫 조각과 같음 | 마지막 본문 영수증의 밀리초 시작. [mod.rs:320](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L320) |
| 영수증 없는 옛 원장 | - | - | `턴 ID + 1`. [mod.rs:319](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L319) |

| 모델 전이 | 코드 좌표 |
|---|---|
| `AgyPost` | `deliver`의 `Attempt::Prepared` 갈래가 조각당 한 번 POST. [mod.rs:244](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L244) |
| `AgyUnknownResponse` | [mod.rs:250](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L250), [mod.rs:259](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L259) |
| `AgyHistoryPage`(`AgyLower`) | 하한 계산과 후보 필터. [mod.rs:311](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L311), [mod.rs:320](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L320), [mod.rs:341](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L341) |
| `AgyHistoryBoundary` | 유일성 검사와 경계 도달. [mod.rs:349](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L349), [mod.rs:358](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L358) |
| `AgyHistoryReadFailed` | 읽기 오류는 `Error::Unconfirmed` → `Held`. [mod.rs:267](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L267) |
| `AgyReceipt` | 앞 영수증 재사용 보류 뒤 영수증 추가. [mod.rs:276](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L276), [mod.rs:289](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L289) |
| `AgyRestore` | `Replay::open`·`Replay::recover` → `advance` → `deliver` → `confirm`. [mod.rs:98](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L98), [mod.rs:109](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L109), [mod.rs:147](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L147) |

`restart_confirms_later_piece_minted_below_prior_receipt_in_same_millisecond`는 첫 조각 영수증을 저장한 뒤, 같은 밀리초에 더 작은 ID로 게시된 둘째 조각에 `Post::Unknown`을 돌려주고 store와 replay를 다시 열어 둘째 영수증이 그 ID로 확정되며 전체 POST가 `본문 조각 수 + footer 1`회인지 단언한다. [agy_delivery_tests.rs:534](../../../src/services/tui_o/writer/agy_delivery/agy_delivery_tests.rs#L534)
