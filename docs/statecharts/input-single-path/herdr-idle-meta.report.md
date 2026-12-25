# 유휴 압축 꼬리의 입력 진행성
<!-- doc-path-refs: removed src/services/discord/recovery_engine/state_extractors.rs -->

기준 코드 `984d802d9f`. 기존 `HerdrBusyReobserve`는 source 발행·writer 회복을 다루며 마지막 대화와 비대화 꼬리를 구별하지 않는다. 작은 `HerdrIdleMeta` 모델을 같은 입력 단일 경로 폴더에 추가했다. 운영 transcript를 사용하지 않고 합성된 기록 종류만 표현한다.

## 코드와 모델 값

| 모델 값·행동 | 기준 코드 좌표 | 투영 |
|---|---|---|
| `Turn="closed"`, `AppendNeutralTail` | `src/services/tui_turn_state/claude_meta.rs:6`; `src/services/tui_turn_state.rs:584` | 마지막 assistant `end_turn` 뒤 첨부·informational 알림·메타만 있다. Before는 `permission-mode`에서 Unknown이고 두 번째 walk도 Idle을 내지 않는다. |
| `Turn="tool"` | `src/services/tui_turn_state/claude_meta.rs:32` | 뒤의 메타를 넘어 tool_use를 읽으면 기존 Busy를 유지한다. |
| `Turn="streaming"`, `"compacting"`, `"new-prompt"`, `"tool-result"`, `"unknown"`, `"torn"` | `src/services/tui_turn_state/claude_meta.rs:32`; `src/services/tui_turn_state.rs:628` | 끝답변의 증명을 막는 기록이다. 구체 장벽의 Rust 재현 시험과 연결하며 이 모델은 모두 Idle이 아닌 결과로 합친다. |
| `Turn="legacy-result"` | `src/services/tui_turn_state.rs:597` | stale result 뒤 session permission marker는 기존 Unknown을 유지해야 한다. |
| `Observed` | `src/services/claude_tui/host_input/busy/herdr.rs:250` | 같은 검증 source에서 읽은 Idle/Busy 외에는 Held로 바꾼다. |
| `IdleVerified`, `ReadSource` | `src/services/claude_tui/host_input/busy/herdr.rs:237`; `:275` | readiness 증명이 성공하면 source 캡처 전 Idle 반환. source·nonce·reservation 재검증을 이미 만족하는 건강한 실행을 투영한다. |
| Before의 readiness 실패 | `src/services/claude_tui/readiness/evidence.rs:113`; `:132`; `:51` | informational은 종료 증거를 비우며 첨부 user는 activity가 되고 permission marker는 barrier다. 턴 상태와 함께 정본 분류를 써야 다음 probe가 회복한다. |
| `CheckAdmits` | `src/services/claude_tui/host_input/busy.rs:231` | 기존 busy snapshot의 source와 현재 read source가 같고 현재 Idle/Busy여야 허가한다. readiness가 먼저 성공해 source가 없으면 한 번 거절하는 실제 분기도 보존한다. |
| `ProbeReady` | `src/services/claude_tui/host_input/busy.rs:192` | Busy 또는 idle_verified만 Ready다. source가 있는 Idle만으로는 Ready가 아니다. |
| `HeldWatch` | `src/services/discord/queue_io/input_owner/held_watch.rs:62` | 같은 owner front에서 Ready면 Wake, Unknown이면 Keep. |
| `OwnerRetry`, `IdlePaste` | `src/services/claude_tui/host_input/busy/herdr.rs:274` | Wake는 제출 자체가 아니다. owner가 Idle 경로로 다시 들어가 첫 키 전에 readiness를 재검증한 뒤 전달한다. |

`Observed`의 Fixed는 claude_meta의 “도구 block 없는 assistant end_turn + 알려진 비대화 꼬리” 판정과 readiness의 같은 정본 사용을 한 계약으로 투영한다. 나머지 source/nonce/owner/pane 증명은 바꾸지 않는다. 위 좌표는 기준 SHA의 위치이며 최신 구현의 자세한 분류·진입점 전수표는 구현 보고서에 있다.

## 규칙과 실행 결과

- `IdleInputEventuallyResolves`: 쉬는 pane에 도착한 입력은 결국 전달되거나 이유를 보이고 끝난다. 이 건강한 단일 source 모델에는 오류 종료 행동이 없으므로 실제로는 반드시 전달되어야 한다.
- `NoIdlePasteOnRunningTurn`, `NoRunningIdleDelegation`: 도구 대기·스트리밍·압축 진행 중인 턴을 Idle로 위임하거나 Idle 붙여넣기하지 않는다. 기존 Busy 프레이밍은 명시적인 별도 경로이며 이 수리가 새로 허용하는 Idle 제출과 구별한다.
- `IdleNeedsClosedReply`: 새 Idle 증명에는 마지막 끝답변이 있어야 한다. stale result만으로 증명하지 않는다.
- `AtMostOneDelivery`, `WakeRequiresReady`, `TypeOK`와 deadlock도 검사한다. `ScenarioReached`는 입력을 받지 않은 상태의 거짓 PASS를 막는다.

| cfg | 실제 기대집합 |
|---|---|
| `HerdrIdleMetaBefore` | liveness `IdleInputEventuallyResolves` RED; safety 유지 |
| `HerdrIdleMetaFixed` | 모든 safety·liveness GREEN |
| `Tool`, `Streaming`, `Compacting`, `NewPrompt`, `ToolResult`, `Unknown`, `Torn`, `LegacyResult` | safety 및 입력 도착 GREEN. 진행 중·불명확 실행의 종료를 가정하지 않으므로 해당 cfg에는 idle liveness를 요구하지 않는다. |
| `AnyMetaIdle` | `NoRunningIdleDelegation`, `IdleNeedsClosedReply`, `NoIdlePasteOnRunningTurn` RED |

공식 checker 실제 결과 **11/11 cfg 기대집합 일치, GREEN9 / expected RED2, TLC 본검사27회, 오류·미검사0**. 독립 statechart 실행도 같은 11개 cfg에서 exit0 9개/예상 exit1 2개다. before 차트 5 states/4 arrows, fixed 차트 7 states/6 arrows다. 동작에 weak fairness를 두어 실행 가능한 재관측·owner 재개·전달이 영원히 스케줄되지 않는 실행을 제외한다. 벽시계 지연 상한을 증명하지 않는다.

## 닫힌 유휴 압축 괄호 (H1, 2026-11-30)

| 모델 값 | 코드 자리 | 계약 |
|---|---|---|
| `bracket-unlisted` | `claude_meta.rs` `IdleCompaction::step`의 `opens_turn` | 공지가 닫은 압축 괄호 안의 이름 모르는 부가 레코드는 넘어간다. 입력은 결국 전달된다. |
| `bracket-talk` | 같은 자리 | 대화를 열거나 잇는 레코드(assistant·user·progress·result·새 boundary·예약 작업 시작(scheduled_task_fire)·permission-mode·Stop additionalContext)는 괄호를 깨서 Held다. |
| `bracket-unclosed` | `idle_compaction_notice` | 공지가 없으면 괄호는 닫히지 않으며 Held다. |

`ListedOnly`는 고치기 전의 동작(목록에 없는 이름이 괄호를 깨는 것)으로 `IdleInputEventuallyResolves`가 깨진다. 4개 cfg 추가(GREEN 3, 예상 RED 1).

## 반례와 차트

[Before 차트](herdr-idle-meta.before.chart.mmd), [Fixed 차트](herdr-idle-meta.fixed.chart.mmd), [과잉 Idle mutant](herdr-idle-meta.unsafe-idle.chart.mmd).

Before의 `IdleInputEventuallyResolves` 반례: 0 마지막 대화 보존 → 1 neutral tail → 2 owner 입력 → 3 admits 거절 → 4 probe Unknown/Keep 뒤 영구 정지. Fixed는 같은 거절 뒤 Ready/Wake → owner Idle 재선택 → 한 번 전달한다.

과잉 Idle mutant의 `NoRunningIdleDelegation`과 `IdleNeedsClosedReply` 최단 반례는 0–3이며 tool_use 턴에서 Idle 증명을 만든다. `NoIdlePasteOnRunningTurn`은 그 뒤 4 Wake → 5 Idle 경로 → 6 실제 붙여넣기까지의 반례다. 모델 반례의 실제 코드 replay는 아래 합성 fixture 시험에 연결한다. Rust 실행 성공·수정 전 RED 여부는 구현 보고서의 원시 결과로 판정하며 모델 결과로 대체하지 않는다.

| 반례의 행동 | 구현 당시 Rust replay |
|---|---|
| 끝답변 → attachment/informational/메타 꼬리 | `tui_turn_state::idle_compaction_tests::idle_compaction_tail_preserves_the_completed_reply` |
| tool/streaming/compact 장벽 뒤 메타 | `tui_turn_state::idle_compaction_tests::idle_compaction_metadata_does_not_finish_running_or_compacting_turns` |
| 같은 정본을 사용한 readiness 증명 | `readiness::tests::idle_compaction_tests::idle_compaction_proves_readiness_without_a_later_stop_hook` |
| 끝답변 뒤 새 activity를 readiness로 승격 금지 | 완료 답변 뒤 새 활동이 시작되면 readiness 증명 거절 |
| 옛 terminal·unknown·torn 장벽 보존 | `tui_turn_state::idle_compaction_tests::idle_compaction_tail_does_not_cross_an_old_terminal_or_unknown_record` |
| 기존 source snapshot의 실제 admits 재독 | 캡처한 busy source가 압축 메타데이터 뒤 입력을 허용하는지 재검사 |
| 압축 꼬리의 미결 상태에서 실제 front 전달 | 현재 계약은 검증된 pane에 바로 전달한다. `idle_compaction_tests::a_verified_pane_accepts_one_front_with_an_undecided_compaction_tail_pg` |

```mermaid
stateDiagram-v2
    [*] --> Tail: 마지막 답변 end_turn
    Tail --> Queued: 비대화 꼬리 뒤 owner 입력
    Queued --> Held: 현재 read로 admits 거절
    Held --> Keep: Before probe Unknown
    Keep --> Keep: watch Keep
    Held --> Wake: Fixed idle_verified, probe Ready
    Wake --> Idle: owner 재관측
    Idle --> Delivered: readiness 재검증 후 한 번 전달
```

view에서 숨긴 action은 없다. 끝 상태의 unchanged와 Keep 반복은 같은 표시 내부로 접힌다. 한 owner front와 고정된 정상 source·pane·nonce만 다루며 modal·draft·DB 읽기 실패·pane Missing Bound·전송 불확실성·동시 입력·legacy 경로는 제외한다. 그 조건의 Keep을 이번 원인으로 간주하거나 새 fallback을 허가하지 않는다.

## 재현과 원시 증거

원시 증거는 레그 로그의 `statechart/`에 있다. `checker.log`, `results.json`, `charts-results.json` 및 `chart-*-final/tlc*.out`은 실제 실행 결과다. `expected.tsv`에는 새 cfg 11행만 추가하며 기존 기대집합을 바꾸지 않는다. README는 `index.d` 정본 한 행을 추가하고 공식 생성기로 갱신한다.

```sh
export TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar"
export JAVA="$(command -v java)"
python3 scripts/ci/statecharts_tlc.py --root <11cfg-snapshot-root> --jobs 2 --report-json <새-results.json>
~/.codex/skills/statechart/scripts/statechart <snapshot>/HerdrIdleMeta.tla \
  --config <snapshot>/HerdrIdleMetaFixed.cfg \
  --view docs/statecharts/input-single-path/herdr-idle-meta.view.mjs \
  --out <새-output-folder>
python3 scripts/ci/statechart_index.py
```

## Stop continuation의 늦은 opener 경계

후속 검토는 기존 11cfg에 실제 CLI 저장 순서의 3cfg를 더한다. `StopBefore`는 최초 구현의 넓은 hook_success 중립 목록, `StopFixed`는 **root Stop + stdout JSON의 일치 `hookEventName="Stop"` + 비어있지 않은 `additionalContext`**를 장벽으로 다루는 좁힌 판정이다. `QuietStop`은 정상 quiet Stop 성공을 중립으로 보존한다. 큐 receipt 전체를 금지하거나 새 queue 권위를 추가하지 않는다.

설치된 CLI의 정적 embedded JS만 읽었으며 운영 transcript·설정은 읽지 않았다. `hookName`은 표시 이름이어서 event 판정 근거가 아니며, 실제 event는 `attachment.hookEvent`다. 이전 설치 2.1.325 binary SHA256은 `84590fefe6338be9087f5814b61f9a54c5f21524163a4c127cb5a808e31009f2`다. 다음은 운영 내용 없는 합성 저장형이다.

```json
{"type":"attachment","attachment":{"type":"hook_success","hookEvent":"Stop","hookName":"synthetic hook","content":"","stdout":"{\"hookSpecificOutput\":{\"hookEventName\":\"Stop\",\"additionalContext\":\"continue\"}}","stderr":"","exitCode":0}}
```

| 설치 CLI·정적 source 좌표 | 확인한 실제 순서 |
|---|---|
| 2.1.326 byte296930475 `Jt` | hook output을 top-level attachment로 감싼다. |
| 2.1.326 byte297025717, byte297026917 | Stop 추가context를 해석하면서 stdout 원문을 포함한 hook_success를 만든다. decision=block은 별도 hook_blocking_error이므로 이미 장벽이다(byte297021023). |
| 2.1.326 byte303287938 → byte303290604 | Stop 소비자가 hook_success message를 먼저 yield하고 후속 hook_additional_context opener는 나중에 yield한다. |
| 2.1.326 byte293625734, byte293627734 | 저장 필터는 progress를 제외하지만 stdout이 비어 있지 않은 hook_success는 보존한다. 앞선 hook_progress가 저장 장벽이라고 가정할 수 없다. |
| 2.1.325 byte292667333, byte292668504, byte298809181, byte298811675, byte289366319 | 이전 설치 버전도 추가context 해석 → hook_success → 후속 opener, progress 저장 제외라는 같은 순서다. |
| 2.1.326 byte318957555, byte318957742 | 유휴 압축 informational 알림은 compactConversation 완료와 guard 해제 뒤 append한다. 완료 알림 자체를 진행 중 압축의 opener로 바꾸지 않는다. |
| 2.1.326 byte296978216, byte308615062 | PreCompact는 outside-REPL hook 결과를 모아 compact 결과의 표시 문자열로 반환한다. root Stop처럼 transcript hook_success를 먼저 yield하는 근거가 없어 PreCompact 전체를 새 장벽으로 좁히지 않는다. |

따라서 마지막 end_turn 뒤 **continuation을 명시한 Stop hook_success만 저장되고 다음 opener는 아직 없는 prefix**는 실제 가능한 경계다. 이전 완료를 그대로 신뢰하면 Idle 증명과 붙여넣기까지 가능하다. 이 경우만 판정을 좁힌다. 정상 UserPromptSubmit은 `readiness/mod.rs:678`의 pending floor와 `:738`의 revision 갱신이 proof를 폐기하고, `:285`의 floor 검사는 새 activity/terminal을 요구한다. AgentDesk가 요청한 Stop continuation은 `:691`의 continuation floor와 `:291`의 새 시각 검사가 막으며, 다른 hook의 출력은 그 ledger가 미리 알 수 없어 위 transcript 장벽이 필요하다.

`ContinuationOpener`는 hook_success 뒤 어느 시점에도 도착할 수 있다. `ContinuationFinishes`는 그 뒤의 새 완료다. 새 opener가 첫 키 준비 뒤 도착하면 `RevalidateIdle`/`RevalidateBusy`가 기존 source·stamp 재검증 거절을 투영한다. 두 새 행동은 기존 첫 키 보호를 모델에 표현하며 새 생산 우회가 아니다.

- `StopBefore`: `IdleNeedsClosedReply`·`NoProofBeforeStopContinuationOpener` 최단 반례0–3은 end_turn → continuation stdout 성공 → owner 입력 → opener 전 Idle 증명이다. `NoIdlePasteDuringStopContinuation` 반례0–6은 probe Wake → owner 재개 → 진행 중 continuation 위 Idle 붙여넣기까지 간다.
- `StopFixed`: opener 전에는 Idle 증명을 거절한다. 표준 observer의 Streaming/Busy와 검증 source가 있으면 기존 Busy 프레이밍은 유지하며, Idle 붙여넣기는 후속 턴의 새 완료 뒤에만 허가한다. safety와 eventual resolution 모두 GREEN이다. 실제 Idle 제출 입구의 키0은 Rust 준비 시험으로 별도 검증한다.
- `QuietStop`: 추가context가 없는 quiet 성공은 정상 Idle 전달하며 safety·liveness GREEN이다.

최종 공식 checker **14/14 cfg 기대집합 일치, GREEN11 / expected RED3, 본검사39회·fairness14회, 오류·미검사0**. 기존 11cfg의 위반집합은 그대로다. 새 3cfg의 독립 statechart도 예상 exit1/exit0/exit0이다. Before 40states/59steps(차트12states/18arrows), Fixed21/29(차트9/9), Quiet7/7(차트7/6)이다. [Stop Before](herdr-idle-meta.stop-before.chart.mmd), [Stop Fixed](herdr-idle-meta.stop-fixed.chart.mmd), [Quiet Stop](herdr-idle-meta.quiet-stop.chart.mmd). 새 view도 null로 숨긴 action이 없으며 같은 표시 안의 opener 도착·완료·대기 변화는 내부로 접힌다. 구현 당시 Rust 재현은 user 레코드가 오기 전 Stop context가 준비를 보류하는 경로를 다뤘다. 큐 영수증 뒤 UserPromptSubmit, 후속 턴까지 유지되는 Stop fence, 완료된 답변만 보존하는 압축 attachment와 notice도 별도로 확인했다. 해당 Rust 실행과 바뀐 Stop 분기 mutant RED는 구현 시험 증거로 별도 판정한다.

```mermaid
stateDiagram-v2
    [*] --> Reply: end_turn
    Reply --> StopOutput: Stop stdout에 additionalContext
    StopOutput --> Held: Fixed, opener 전 Idle 증명 거절
    Held --> Held: Idle 증명 거절
    Held --> Busy: 기존 검증 Busy 프레임 경로
    Busy --> Delivered: 기존 Busy 프레임 전달
    Held --> NextTurn: 후속 opener 도착
    NextTurn --> Complete: 새 턴 완료
    Complete --> Delivered: Ready·Wake·첫 키 재검증
    StopOutput --> EarlyIdle: Before, 이전 답변을 Idle 증명으로 사용
    EarlyIdle --> UnsafePaste: 후속 opener 도착 전 붙여넣기
```

새 원시 증거는 레그 로그 `statechart-stop/`의 checker.log/results.json 및 최종 `chart-*-r2/` 세 디렉터리다. 재현 명령은 앞 절과 같고 root에는 최종14cfg snapshot을 쓰며, Stop 차트의 view는 `herdr-idle-meta-stop.view.mjs`로 지정한다. expected.tsv 새3행을 추가하고 index.d 한 행을 수정한 뒤 공식 statechart_index.py를 다시 실행했다.

## #8512 P2-1 첫 판정 창 밖의 완료 응답

기준 `6ed2f5e760f6b5785c6c6f7bd992696e71ffb42a`. 256 KiB 창의 `permission-mode`가 표준 관측을 `Unknown`으로 확정할 때, 이제 창의 잘린 앞쪽까지 메타데이터만 이어졌으면 기존 `widen`으로 완료 행을 찾는다. 확장은 4 MiB까지이며 `completed_reply`와 `idle_metadata`로 유휴를 증명한다. 새 대화 행, 미완료 압축, 파싱할 수 없는 행, 상한은 완료 증명을 중단시킨다.

`closed-beyond-window`는 표준 `Observed`만 `Held`에서 `Idle`로 바뀐다. `WriterObserved`는 `Held`(Rust `Unknown`)를 유지한다. 같은 메타데이터를 정상 개행으로 저장해도 Herdr readiness의 별도 256 KiB 판독에는 terminal이 없다. 모델은 이 경우에 `IdleVerified`와 첫 키를 보류한다. `CompletedTailEventuallyObserved`는 표준 관측의 진행성을 검증하고, `IdleInputEventuallyResolves`는 기존 시나리오에서 계속 검증한다. 운영 전달과 retained notice의 배포 후 실측은 이 모델의 범위 밖이다.

### 모델 전이의 코드 좌표

아래 상대 경로의 기준은 `src/services/`다. 기존 모델처럼 정상 source·pane·nonce와 같은 owner front를 가정한다.

| 전이 | 코드 좌표와 투영 |
|---|---|
| `Init` | `claude_tui/host_input/busy/herdr/observation.rs:54`, `:59`, `:63`에서 동일 source를 읽을 수 있는 초기 조건을 잡는다. |
| `AppendNeutralTail` | `tui_turn_state/claude_meta.rs:375`, `:382`의 완료 행과 메타데이터다. 긴 꼬리의 실제 배치는 `tui_turn_state/claude_meta_tests.rs:270`에 있다. |
| `CompactOutput` | `tui_turn_state/claude_meta.rs:234`, `:294`의 `/compact` stdout이 수동 압축을 닫는다. |
| `SessionStateBlock` | `tui_turn_state/claude_meta.rs:305`, `claude_tui/readiness/evidence.rs:220`의 mode와 뒤따르는 permission marker다. |
| `AppendStopOutput` | `tui_turn_state/claude_meta.rs:410`에서 Stop stdout의 `additionalContext`를 판독한다. |
| `ContinuationOpener` | `tui_turn_state/claude_meta.rs:346`의 `hook_additional_context`가 다음 턴을 연다. |
| `ContinuationFinishes` | `tui_turn_state/claude_meta.rs:375`, `claude_tui/readiness/evidence.rs:197`에서 다음 완료 응답을 증명한다. |
| `OwnerInput` | `discord/queue_io/input_owner/drive.rs:126`, `:146`에서 front를 handoff한다. |
| `CheckAdmits` | 표준 관측은 `tui_turn_state/claude_meta.rs:9`, `:25`, `:128`과 `tool_open.rs`의 `widen`를 거친다. Herdr는 `claude_tui/host_input/busy/herdr/observation.rs:9`, `:61`에서 readiness와 running 관측을 읽고 `claude_tui/host_input/busy.rs:309`에서 source와 admission을 재검사한다. |
| `HeldWatch` | `claude_tui/host_input/busy.rs:270`의 probe와 `discord/queue_io/input_owner/held_watch.rs:119`, `:214`의 동일 front `Keep`/`Wake`다. |
| `OwnerRetry` | `discord/queue_io/input_owner/held_watch.rs:227`에서 drive를 깨우고 `discord/router/message_handler/intake_turn/owned_busy.rs:123`, `:135`에서 재관측 후 Idle 경로를 선택한다. |
| `IdlePaste` | `claude/herdr_turn/composer.rs`의 `when_idle`이 proof를 예약하고 `submit_reserved`가 현재성 검사 뒤 보낸다. |
| `BusyFrame` | `claude_tui/host_input/busy/herdr.rs:137`, `:148`, `:152`의 기존 프레임 전달이다. |
| `RevalidateIdle` | `claude/herdr_turn/composer.rs`의 `submit_reserved`에서 첫 키 전 `reservation.current()` 검사가 실패한 경우다. |
| `RevalidateBusy` | `claude_tui/host_input/busy/herdr.rs:96`, `:137`의 source 재검사 실패다. |
| `Done` | `discord/queue_io/input_owner/effect.rs:182`의 정산 뒤 상태를 유지한다. |

### 표준 관측·running 관측·readiness·busy 주입 진입점

테스트 호출을 제외한 직접 호출과 표준 관측으로 이어지는 readiness/주입 어댑터를 포함한다. 표 안의 상대 경로 기준은 `src/services/`다.

| 흐름 | 호출 위치 | 완료 판정의 사용 |
|---|---|---|
| 표준 관측 진입점 | `tui_turn_state.rs:356`, `:157`, `:153`, `:341`; `claude_tui/transcript_tail.rs:403` | Claude 직접·provider·probe·binding·transcript 래퍼가 표준 `observe()`로 이어진다. |
| provider 표준 관측 소비자 | `dispatched_sessions.rs:561`; [T3 이전 tmux turn liveness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/tmux_turn_liveness.rs#L145); `discord/turn_presence/activity.rs:443`; `discord/tui_prompt_relay/rehydration.rs`; `discord/router/message_handler/tui_followup.rs` (T3 이전 295행) | 세션 상태, 턴 활성, rehydration, follow-up probe에서 사용한다. |
| Claude 표준 직접 소비자 | [T3 이전 warm followup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/warm_followup.rs#L239); [당시 claude fold L648](https://github.com/itismyfield/AgentDesk/blob/2488d5e507cb5c9f498a9a9dab14f029a43d576c/src/services/tui_prompt_dedupe/binding_events/claude_fold.rs#L648); `discord/turn_stop/claude_stop_delivery.rs` (T3 이전 320행) | warm follow-up, binding 복구, Stop 전달 판정이다. Stop의 binding 경로는 같은 파일 T3 이전 284행, T3 이전 537행에 있다. |
| Claude transcript 래퍼 소비자 | `claude.rs`; [당시 후속 입력 사전 확인](https://github.com/itismyfield/AgentDesk/blob/6ed2f5e760f6b5785c6c6f7bd992696e71ffb42a/src/services/claude_tui/hosting/followup_support.rs#L80-L89), [당시 초안 복구](https://github.com/itismyfield/AgentDesk/blob/6ed2f5e760f6b5785c6c6f7bd992696e71ffb42a/src/services/claude_tui/hosting/followup_support.rs#L156-L166); [T3 이전 native stop](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_stop/native_stop.rs#L358); `src/server/routes/agents.rs:557` | CLI 턴 상태·follow-up 사전 확인·draft 복구·Stop·세션 표시다. |
| 공용 JSONL readiness | `tui_turn_state.rs:270`, `:320`; `provider/session_probe.rs`; [T3 이전 host gate](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/host_gate.rs#L161); [T3 이전 tmux turn liveness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/tmux_turn_liveness.rs#L391); `session_activity.rs:85`; `discord/turn_stop/mod.rs:80`; [T3 이전 idle tmux readiness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/destructive_cancel_gate/idle_tmux_readiness.rs#L85); `discord/recovery_engine/state_extractors.rs:70`; [T3 이전 terminal readiness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_readiness.rs#L577) | 소비 offset이 따라왔으면 표준 `Idle`을 `Ready`로 변환한다. 뒤처진 offset은 `tui_turn_state.rs:308`의 strict terminator 판독을 쓴다. Codex 전용 호출은 `codex/followup_reader.rs` (removed), 전용 Stop은 `discord/turn_stop/codex_stop_delivery.rs:760`다. |
| Claude readiness proof | `claude_tui/readiness/mod.rs:135`, `:140`, `:145`, `:151`, `:179`, `:316`, `:404`; `claude_tui/readiness/evidence.rs:79`; `claude_tui/readiness/watched.rs` `WaitCause`·`Watched::expired` | 표준 판정으로 `native_idle`과 만료 결과를 읽고, terminal·floor·stamp로 제출 증명을 확인한다. |
| Claude readiness의 제출 소비자 | `claude_tui/input.rs`; [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L171), `:175`; `claude/herdr_turn/composer.rs`의 `when_idle`, `submit_reserved`; `claude/herdr_turn/first_input.rs:344`, `:389` | 일반 제출과 Herdr composer의 예약·재확인 경로다. |
| 표준 관측의 owner 준비와 wake | `discord/router/message_handler/provider_dispatch/owner_input.rs:910`, `:1335`, [당시 `wake_hint_observed`](https://github.com/itismyfield/AgentDesk/blob/2488d5e507cb5c9f498a9a9dab14f029a43d576c/src/services/claude_tui/input/submission.rs#L257-L290) | native를 `Ready`/`ActiveTurn`/`Unknown`으로 읽는다. #9791에서 초안 해제 감시를 제거했다. #9284 이후 `claude_tui/readiness/mod.rs`의 `watch_current`는 후속 입력에서 현재 대상과 모달을 확인한다. |
| 표준 관측의 busy 주입 | `claude_tui/busy_inject.rs`의 `inject_locked`; `discord/health/turn_deliver/inject.rs:309`; `discord/health/turn_deliver/inject/herdr.rs`의 `judge` | `BusyOnly`와 진단 주입은 표준 판정의 `is_busy()`를 조건으로 쓴다. |
| Herdr running 관측과 재검사 | `tui_turn_state.rs:361`; `tui_turn_state/claude_meta.rs:446`; `claude_tui/host_input/busy/herdr/observation.rs:54`, `:62`, `:99`; `claude_tui/host_input/busy.rs:270`, `:309` | running 경로의 `Unknown`은 `jsonl_unknown` Held다. readiness 예약이 먼저 성공하면 Idle 위임, 실패하면 source와 running 관측으로 admission을 결정한다. |
| Herdr busy 진입점 | `discord/queue_io/input_owner/claude_handoff.rs`; `discord/router/message_handler/intake_turn/owned_busy.rs:42`, `:123`, `:289`, `:335`; `discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:151` | intake와 시작 대기에서 공용 busy 관측을 부르고, 기존 watch와 writer가 같은 관측을 재사용한다. |

### 시험 결과

| 시험 | 범주 | 결과 |
|---|---|---|
| `a_completed_reply_survives_metadata_across_the_deciding_window` | ① | 로컬 수정 전 `Unknown != Idle`로 실패. 수정 후 `Idle`, running `Unknown`. Claude 메타 관측 시험 9개 통과. 64 KiB 창이 비지 않도록 긴 mode 뒤에 짧은 mode를 두고 256 KiB 창의 기록을 직접 검사했다. |
| `HerdrIdleMetaWideBefore.cfg` | ⑥ | `CompletedTailEventuallyObserved`만 RED. 완료 → 메타데이터 추가 → owner 입력 → 표준 `Unknown` → 같은 front 재관측 `Keep`이 최단 반례다. |
| `HerdrIdleMetaWideFixed.cfg` | ⑥ | 진행성과 모든 안전 조건 GREEN. 표준 `Idle`을 확인한 뒤 독립 제출 증명을 기다린다. |
| `HerdrIdleMetaWideLimit.cfg` | ⑥ | 4 MiB 밖 완료를 보류하며 모든 안전 조건 GREEN. |

TLC 1.7.4 checker에서 31/31 cfg 기대집합 일치, 미완료 0건. `IdleNeedsClosedReply`와 `NoIdlePasteOnRunningTurn`은 새 세 cfg에서 모두 유지됐다. 별도 statechart에서 Before와 Fixed 각각 5상태·5전이를 탐색했다. 같은 표시 안에서 반복하는 관측은 아래 차트의 보류 상태로 접었다.

```mermaid
stateDiagram-v2
    [*] --> Reply: Claude 답변 완료
    Reply --> Tail: 메타데이터가 첫 판정 창을 채움
    Tail --> Queued: owner가 입력을 받음
    Queued --> Held: 수정 전 표준 Unknown
    Held --> Held: 같은 front 다시 보류
    Queued --> Observed: 수정 후 확장 창에서 표준 Idle
    Observed --> Observed: writer Unknown, 제출 증명 대기
```

레그 `statechart/`의 `checker.log`, `results.json`, `wide-before/`, `wide-fixed/`에 실행 결과를 보관했다. 위의 checker 재현 명령에서 `--root`에 `HerdrIdleMeta*.cfg`, 모듈, 해당 `expected.tsv` 행을 모은 snapshot을 지정한다. statechart를 다시 그릴 때는 각각 `HerdrIdleMetaWideBefore.cfg`와 `HerdrIdleMetaWideFixed.cfg`, 레그의 `wide.view.mjs`, 새 `--out` 디렉터리를 지정한다.

## Monitor 부모 lease의 후속 입력

[#8691 RCA A군](https://github.com/itismyfield/AgentDesk/issues/8691#issuecomment-7571193566)은 Monitor 턴 세 건을 분류한다. 로컬 Claude 2.1.331–2.1.333 전사에서 성공한 Monitor는 root assistant의 `tool_use.id`와 root user의 `tool_result.tool_use_id`가 일치한다. 그 결과의 `toolUseResult`에는 `taskId`, `timeoutMs`, `persistent`가 들어 있다. 운영 세 건의 전사 원본은 이 비교에 포함되지 않았다.

모델의 Monitor 사례는 앞 턴의 lease가 남은 첫 owner pass를 표현한다. `ReadSource`는 현재 턴과 native source에 속한 호출·성공 결과 쌍과 부모 종료 증거를 요구한다. `Admitted`가 source를 얻으면 후속 원본을 기존 receipt 프레임으로 전달한다. 부모의 native 정산은 이 pass와 독립적으로 writer가 처리하며, Rust 시험이 writer의 `Executed` 결과와 cleanup 및 응답 게시를 확인한다.

| 전이 | 코드 좌표와 진입점 |
|---|---|
| `Init` | `src/services/claude_tui/host_input/busy/herdr.rs:332` `observe`가 고정된 실행의 첫 관측을 시작한다. |
| `AppendNeutralTail` | `src/services/tui_turn_state/claude_meta.rs:135` `completed_tail`이 마지막 답 뒤 메타를 읽는다. |
| `CompactOutput` | `src/services/tui_turn_state/claude_meta.rs:221` `scan_compactions`가 압축 완료를 인식한다. |
| `SessionStateBlock` | `src/services/claude_tui/readiness/evidence.rs:141` `read_window`가 압축 뒤 세션 상태를 분류한다. |
| `AppendStopOutput` | `src/services/claude_tui/readiness/mod.rs:560` `note_hook`와 `src/services/tui_turn_state/claude_meta.rs:187` `quiet_stop_summary`가 Stop 증거를 받는다. |
| `ContinuationOpener` | `src/services/tui_turn_state/claude_meta.rs:388` `opens_turn`이 Stop의 추가 문맥을 인식한다. |
| `ContinuationFinishes` | `src/services/tui_turn_state/claude_meta.rs:441` `completed_reply`와 `src/services/claude_tui/readiness/mod.rs:141` `observe_terminal_completion`으로 후속 답을 확인한다. |
| `AppendMonitorCall` | 모델은 현재 source에 바인딩된 root assistant의 Monitor 호출을 기록한다. |
| `AppendMonitorResult` | 모델은 root user의 도구 결과가 같은 Monitor 호출 ID에 속하고 실행을 확인할 때만 인정한다. |
| `AppendMonitorClose` | [당시 `background_parent_completed`](https://github.com/itismyfield/AgentDesk/blob/a5bf29aa2e230d01fbcb590b78aebb0af72c68fb/src/services/claude_tui/host_input/busy/herdr.rs#L369-L377)가 현재 source의 `observe_terminal_completion`을 요구한다. |
| `OwnerInput` | `src/services/discord/queue_io/input_owner/admission.rs:47` `admit`이 원본을 받고 `src/services/discord/queue_io/input_owner/drive.rs:443` `run_pass`가 front를 처리한다. |
| `CheckAdmits` | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:435` `hand_busy` → `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:38` `running` → `src/services/discord/queue_io/input_owner/claude_handoff.rs` `observe_busy` → `src/services/claude_tui/host_input/busy/herdr.rs:332` `observe`. 유휴·source 없음이면 `turn_completion_pending`을 반환한다. |
| `HeldWatch` | `src/services/discord/queue_io/input_owner/held_watch.rs:112` `watch_observed`의 Keep/Wake를 모델링한다. Monitor lease의 직접 보류는 `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:57`의 `hold_start`로 표현한다. |
| `OwnerRetry` | `src/services/discord/queue_io/input_owner/drive.rs:145` `wake`가 owner를 재호출한다. |
| `IdlePaste` | `src/services/claude/herdr_turn/composer.rs` `run_ready`가 `when_idle`과 Herdr 키 전달을 호출한다. |
| `BusyFrame` | `src/services/claude_tui/host_input/busy/herdr.rs` `submit` → `prepare` → `send`가 영수증 프레임을 전달한다. |
| `RevalidateIdle` | `src/services/claude/herdr_turn/composer.rs` `when_idle`이 예약하고 `submit_reserved`가 키 전에 예약을 확인한다. |
| `RevalidateBusy` | `src/services/claude_tui/host_input/busy.rs` `admits` → `src/services/claude_tui/host_input/busy/herdr.rs` `source_matches_before_key`가 현재 파일·source와 writer를 재확인한다. |
| `Done` | `src/services/discord/queue_io/input_owner/drive.rs:443` `run_pass`가 상태가 반영된 뒤 현재 front의 처리를 끝낸다. |

`observe_busy`의 다른 caller는 `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:143`의 early 재관측, `:313`의 legacy 진단, `:359`의 late 재관측, `src/services/discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:255`의 시작 보류 재관측이다. 기존 host 선택과 nonce 검증은 `src/services/discord/queue_io/input_owner/claude_handoff.rs`, 현재 source 바인딩 확인은 `src/services/claude_tui/host_input/busy/herdr.rs`의 `Context::current_source`, native writer의 terminal·영수증 정산은 `src/services/tui_o/writer/rotation/owe.rs:714`에서 진입한다.

| 시험 | 범주 | TLC 1.7.4 |
|---|---|---|
| `HerdrIdleMetaMonitorBefore.cfg` | ⑥ | 예상 RED `IdleInputEventuallyResolves`. 올바른 호출·결과와 부모 종료가 있어도 front가 보류된다. |
| `HerdrIdleMetaMonitorFixed.cfg` | ⑥ | GREEN. 첫 읽기 범위 밖의 현재 턴 증거를 찾아 같은 front를 한 번 전달한다. |
| `HerdrIdleMetaMonitorNarrow.cfg` | ⑥ | 예상 RED `IdleInputEventuallyResolves`. 64 KiB에서 읽기를 끝내면 긴 현재 턴의 증거를 놓친다. |
| `HerdrIdleMetaMonitorForeign.cfg` | ⑥ | GREEN. 이전 턴, 다른 source, 다른 도구 ID, 결과 누락 분기에서 모두 보류된다. |
| `monitor_parent_settles_before_followup_pg` | ①·② | Herdr 캡처 실패 중 Stop 직후부터 첫 owner pass의 전달 결과, 원본별 paste·Enter, native `Executed`와 응답 게시 횟수를 확인한다. |

Monitor 판독은 [claude_meta (Monitor 구현 당시 L573-586)](https://github.com/itismyfield/AgentDesk/blob/7d373887f520bcf166c118d5c49b51cc7cd104bd/src/services/tui_turn_state/claude_meta.rs#L573-L586)에서 첫 64 KiB를 읽고 증거가 미결이면 [tool_open (Monitor 구현 당시 L69)](https://github.com/itismyfield/AgentDesk/blob/7d373887f520bcf166c118d5c49b51cc7cd104bd/src/services/tui_turn_state/tool_open.rs#L69)의 `widen`으로 최대 4 MiB까지 다시 읽는다. 턴 또는 source 경계에 닿으면 판독을 끝낸다. Rust 회귀는 Monitor 결과 뒤 같은 턴에 64 KiB보다 큰 Read 결과를 추가한다. #3277 경고는 watcher reconciler의 terminal probe 경로에서 발생한다. 이 회귀는 native writer 정산을 실행하므로, 운영 watcher의 경고 미발생은 배포 검증 항목이다.

## #8512 재개 꼬리와 유휴 입력의 전달

[12월 7일 원창-cc 기록](https://github.com/itismyfield/AgentDesk/issues/8512#issuecomment-7471761696)의 여섯 줄을 [재개 차트](herdr-idle-meta.resume.chart.mmd)의 `AppendResumeTail` 한 단계로 묶었다. 순서는 `ai-title` → `mode` → `permission-mode` → `session-owner` → `atis-latch` → `api-request-route`다. 당시 기록은 이 꼬리 아래의 답변 형식까지 특정하지 않는다. Rust 시험은 `stop_reason: null`인 답변 뒤에 같은 세션의 측정된 `turn_duration`이 있는 경우를 재구성했다.

`4fd27898eb`에서 출발한 시험 커밋 `199369f2cc`의 GCP 공통 컴파일은 성공했다. 범주 ① `a_resumed_herdr_turn_stays_idle_and_delivers_the_next_input_once_pg` 단독 실행은 1건 중 1건 실패했다(exit 101). 실제 소유자 경로에서 원본 한 번 전달과 정산은 성공했다. 입력 직전에 저장한 표준·running 판독이 둘 다 `Idle`이어야 하는 마지막 단언에서 둘 다 `Unknown`이었다. `c9fda79f00`에서 검증된 소스의 미결 판정을 Busy로 바꿨으므로 이번 Rust RED는 당시의 영구 보류까지 재현하지 않는다.

| 전이 | 코드 및 범위 |
|---|---|
| `ResumeTerminal`, `InterveningPrompt`, `AppendResumeTail` | `src/services/tui_turn_state/claude_meta.rs`의 `completed_tail`이 정리 기록을 역순으로 읽는다. 세션 ID가 일치하는 마커와 마지막 종결 기록 사이에 새 입력이 없어야 한다. `confirmed_terminal`이 측정된 duration과 후속 문맥 없는 quiet Stop을 확인한다. `claude_tui/readiness/evidence.rs`도 이 함수를 써서 완료된 답변 뒤의 종결을 판별한다. 다른 세션, 계속되는 Stop, 이전 `result`와 중간 사용자 입력은 이 근거를 제공하지 않는다. 범주 ② `a_resumed_stop_must_be_quiet_and_still_close_the_current_session`에서 이 중 Stop과 세션·입력 경계를 확인한다. |
| `Observed`, `WriterObserved` | `tui_turn_state.rs`의 `claude_envelope_turn_state`는 마커만으로는 여전히 Unknown이다. `claude_meta.rs`의 `observe`와 `observe_running`이 공통 꼬리 근거를 읽는다. 모델은 새 입력이 있으면 running의 UserSubmitted를 Busy로 표시한다. `claude_tui/host_input/busy/herdr/observation.rs`의 `Context::read`가 `idle_ready`로 제출 예약을 확인한다. 실패하면 `Context::transcript`는 같은 `direct_state` 판독에서 마커를 넘어가기 전의 결과를 사용한다. 재개 마커로 미결인 소스는 앞뒤로 동일한 바인딩이 확인돼야 Busy 프레임을 쓸 수 있다. |
| `OwnerInput`, `CheckAdmits`, `HeldWatch` | `discord/router/message_handler/intake_turn/owned_busy.rs`의 `early`와 `late`, `discord/queue_io/input_owner/held_watch.rs`의 재관측이다. 과거 판정은 `c9fda79f00^`의 `HeldReason::JsonlUnknown`에 대응한다. 현재 생성되지 않는 이 사유의 보류 예외는 제거했다. |
| `IdlePaste`, `BusyFrame` | `claude/herdr_turn/composer.rs`의 `when_idle`과 `claude_tui/host_input/busy/herdr.rs`의 `submit` 경로다. 모델은 유효한 소스, 정상 출력, 모달 없는 실행, 약한 공정성을 가정한다. `LoseSubmitProof`는 원본 수락 전에 제출 증명만 사라지는 경우를 추가한다. 화면 판독이나 전송 시한을 모델로 보장하지 않는다. |

### P1-1 재시작 뒤 quiet Stop

`5e7c27d695`에서 빠진 경우를 시험 커밋 `4ecc866c8d`로 재현했다. 범주 ① `a_resumed_quiet_stop_without_a_live_proof_delivers_once_after_restart_pg`는 `turn_duration` 없이 quiet Stop과 재개 기록을 붙이고 기존 재시작 fixture로 휘발성 준비 증명을 잃는다. 이 답변에는 마지막 Stop을 인증하는 훅 증거가 없다. GCP 공통 컴파일 성공 후 단독 1건이 `NotSent`로 실패했다(exit 101). 첫 키 전에 `herdr_composer_not_ready`와 `Unproven(Retained)`가 관측됐다. `front_delivers_once`가 원본 정산, 거절·보관 없음, paste와 Enter 각 1회를 검사한다.

`readiness/mod.rs`의 `End::Summary`에는 현재 턴을 덮는 final Stop이 필요하다. 재시작 뒤에도 현재 실행의 고정된 완료 답변과 quiet relay 출력·요약 ID가 맞으면 기존 `RestoredReply`로 예약할 수 있다. 범주 ② `a_pinned_reply_with_matching_quiet_stop_reserves_once_after_resume`가 이를 확인한다. 재개 꼬리의 Idle만으로 예약을 발급하지 않는다. 제출 증명이 없으면 기존 Busy 경로에서 소스를 첫 키 전에 다시 검증한다. `idle_reading`의 별도 Hard 판정은 세션 ID와 측정값이 없는 과거 형식에서도 표준 Unknown과 제출 준비를 구분하는 기존 `tmux_owned_start_delivers_after_permission_mode` 계약에 필요하다.

`IdleInputEventuallyDelivered`는 유휴 입력 수락 뒤 실제 전달을 요구한다. 거절이나 사유 통지로는 만족할 수 없다. `ResumeIdleEventuallyObserved`는 판독 자체도 Idle에 도달하는지 확인한다. `ResumeNeedsTerminal`과 `AtMostOneDelivery`는 잘못된 유휴 위임과 중복 전달을 검사한다.

| 범주 ⑥ TLC 1.7.4 설정 | 관측한 위반과 경로 |
|---|---|
| `HerdrIdleMetaResumeBefore.cfg` | `IdleInputEventuallyDelivered` 위반. 종결 → 재개 → 입력 → Unknown → Held → Keep 반복. |
| `HerdrIdleMetaResumeVerified.cfg` | `ResumeIdleEventuallyObserved`만 위반. #8691 이후 검증된 소스에서는 Unknown이어도 Busy 프레임으로 전달한다. |
| `HerdrIdleMetaResumeTranscriptOnly.cfg` | `IdleInputEventuallyDelivered` 위반. 리뷰 전 동작에서 제출 증명 소실 → Idle 위임 → 예약 실패 → 미전송으로 끝난다. |
| `HerdrIdleMetaResumeFixed.cfg` | 위반 없음. `ResumeRouteNeedsProof`는 독립적인 제출 증명이 있으면 Idle로, 사라지면 검증된 소스의 Busy 프레임으로 한 번 전달하는지 확인한다. |

`scripts/ci/statecharts_tlc.py`에 이 모델과 재개 cfg 네 개 및 해당 기대 행만 담은 임시 root를 지정했다. 4/4 기대집합 일치, TLC 15회, 미완료 0건, STEP_RC=0.

<!-- doc-path-refs: removed src/services/discord/health/turn_deliver/inject.rs src/services/discord/health/turn_deliver/inject/herdr.rs -->
