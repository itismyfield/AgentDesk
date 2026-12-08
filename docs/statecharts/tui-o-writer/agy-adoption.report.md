# Antigravity 채널 writer 채택과 한 턴 종료 (#8274)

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

모델의 분할 길이는 1·3개다. `AgyReceipt` 두 번 뒤 `AgyRepeatDone`이 가능하고 세 번째 조각만 남는다. `AgyPost`와 receipt 사이에 권한이 사라질 수 있으며, 재시작한 writer는 Prepared를 유지한다. `AgyFinish`는 CAS, `AgyApplyEnd`의 세 단계는 footer 처리, inflight·lease 정리, 큐 알림을 뜻한다. `AgyRejectFinish`는 CAS 앞과 projection 사이에 한 번 실패할 수 있다. child 종료·실패 관측, authority 회복과 재시도, 검증 가능한 송신 결과, 열린 이전 Legacy receipt에 약한 공정성을 둔다. 정상 Long에서도 spawn 실패와 실행 중 child 소실, 그 전후의 권한 회복을 선택할 수 있다. Clear의 처분은 기존 생성 및 receipt 증거를 보존하고 Prepared를 조사 상태에 남긴다. 후속 입력은 TTL이나 스풀 삭제에 의존하지 않는다.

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

- `AgyRejectReceipt`는 외부 생성 뒤 영수증 저장을 거부한다. 새 owner는 Prepared를 보존해 이미 생성된 조각을 확인하고 연속 오프셋을 진전시킨다.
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

TLC 1.7.4에서 기존 및 신규 `WriterAdoption` cfg 44개가 기대와 일치했다. 바이트·SQL 일치, 운영 watcher의 현재 wire 형식 및 writer 세대 배선은 구현·활성화 증거로 별도 확인한다. [조각 1b 설계](../../design/i8274/slice-1b.md)

## 게시 응답 유실 뒤 이력 확인

`WriterAgyHistoryConfirm.cfg`는 한 조각의 확인 이력을 두 묶음으로 모델링한다. 두 번째 묶음에서만 하한을 확정한다. 이른 고유 일치, 늦은 고유 일치, 일치 없음, 서로 다른 두 일치, 후보를 찾은 뒤 읽기 실패를 탐색한다. `AgyNoDuplicate`와 `AgyHistoryReceiptIsUnique`는 두 번째 POST와 불확실한 영수증을 금지한다. `AgyHistoryAdvances`는 고유 일치가 있는 읽기 가능한 이력에서 영수증이 오프셋을 전진시키는지 검사한다. 지속되는 읽기 실패와 불일치는 보류로 추상화한다.

```mermaid
stateDiagram-v2
    [*] --> Prepared
    Prepared --> HandedOff: POST를 인계하고 응답 유실
    HandedOff --> LaterBatch: 후보와 다음 조회 위치 보존
    LaterBatch --> Settled: 하한까지 고유 ID 한 건 확인
    LaterBatch --> Held: 읽기 실패 또는 일치가 0건이나 복수
    LaterBatch --> HandedOff: 저널을 다시 열어 최신 이력부터 확인
    Held --> HandedOff: 저널을 다시 열어 확인
```

| 게시·복구 모델 전이 | 코드 좌표와 동작 |
|---|---|
| `AgyReadSeal`, `AgyPrepare` | [plan.rs:54](../../../src/services/tui_o/writer/agy_delivery/plan.rs#L54)에서 조각 계획을 만들고 [mod.rs:217](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L217)에서 `Prepared`를 저장한다. |
| `AgyPost`, `AgyUnknownResponse` | [mod.rs:218](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L218)에서 `HandedOff`를 저장하고 첫 POST를 진행한다. [mod.rs:233](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L233)에서 제한 시간 초과를 `Unknown`으로 처리하고 [mod.rs:240](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L240)에서 보류한다. |
| `AgyHistoryPage` | [mod.rs:292](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L292)에서 호출당 최대 10쪽을 읽고 [mod.rs:322](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L322)에서 후보와 다음 `before`를 보존한다. |
| `AgyHistoryBoundary` | [mod.rs:300](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L300)에서 대상·봇·상관 키·본문 해시를 확인하고 [mod.rs:315](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L315)에서 기존 하한 또는 마지막 페이지에 도달한 경우에만 고유 ID를 반환한다. 충돌과 일치 없음은 보류한다. |
| `AgyHistoryReadFailed` | [mod.rs:293](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L293)의 읽기 실패 또는 잘못된 커서는 [mod.rs:245](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L245)에서 보류한다. 다음 호출은 마지막으로 성공한 위치를 사용한다. |
| `AgyReceipt`, `AgyRejectReceipt` | [mod.rs:261](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L261)에서 본문 또는 footer 영수증을 커밋한다. 저장 실패가 나면 저널을 다시 연다. [agy_delivery.rs:159](../../../src/services/tui_o/store/agy_delivery.rs#L159) |
| `AgyLoseAuthority`, `AgyRestore` | [mod.rs:152](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L152)와 [mod.rs:365](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L365)에서 소유권을 검사한다. 재열기는 [mod.rs:124](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L124)의 저널과 [mod.rs:134](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L134)의 빈 조회 상태에서 시작한다. |
| `AgyFinish`, `AgyApplyEnd`, `AgyAckEnd` | [mod.rs:180](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L180)에서 footer 단계로 진입하고 [mod.rs:187](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L187)과 [mod.rs:328](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L328)에서 종료 효과를 적용하고 기록한다. |

| 진입점 | 최초 POST·응답 유실·재열기 경로 |
|---|---|
| 최초 POST | 본문과 footer 모두 `Replay::advance → deliver → guarded → Transport::post`를 사용한다. [mod.rs:172](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L172), [agy.rs:35](../../../src/services/discord/outbound/o_writer_io/agy.rs#L35) |
| 응답 유실 | Discord의 `Uncertain` 또는 writer의 POST 제한 시간 초과가 `Unknown`이 된다. 다음 `advance`는 `HandedOff`의 `confirm → history_before`로 진입한다. [agy.rs:56](../../../src/services/discord/outbound/o_writer_io/agy.rs#L56), [mod.rs:233](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L233), [mod.rs:245](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L245), [agy.rs:60](../../../src/services/discord/outbound/o_writer_io/agy.rs#L60) |
| 재열기 | lease를 가진 `Replay::open`과 저널에 의존하는 `Replay::recover`가 `open_journal`을 사용한다. 두 진입점은 `HandedOff`를 보존하고 최신 이력부터 조회한다. 현재 코드에는 운영 actor 호출자가 없으며 시험에서 이 진입점을 실행한다. [mod.rs:96](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L96), [mod.rs:107](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L107), [agy_delivery_tests.rs:260](../../../src/services/tui_o/writer/agy_delivery/agy_delivery_tests.rs#L260) |

위 차트는 직접 POST 성공, 권한 회수, 종료 효과를 생략한다. TLC 재현은 위 검증 명령의 cfg를 `WriterAgyHistoryConfirm.cfg`로 바꾸고 `--view`를 생략한다.
