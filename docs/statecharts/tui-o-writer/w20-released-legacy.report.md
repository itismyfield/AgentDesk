# W20 Released 채널의 TUI placeholder 답 (#7651)

코드 기준 `455e46496e` + 이 수리. [상태 차트](w20-released-legacy.chart.mmd) · [TLA+ 모델](WriterAdoption.tla) · [수정 전 구성](WriterAdoptionW20Head.cfg) · [수정 후 구성](WriterAdoptionW20After.cfg)

W20 head는 작업 카드가 없는 Claude·Codex TUI placeholder 답을 O가 아직 인수하지 않은 채널에서 NotDelivered로 둔다. O가 인수를 포기한 Released 채널에서도 같은 판정이 적용되어, 본문을 게시하는 경로가 없었다. 수리 후에는 Released 채널을 main처럼 Legacy 게시 경로로 보낸다. Pending·Deferred·Committed 채널의 W20 처리는 그대로다.

| 구성 | 사양 | TLC 결과 | 도달 상태 |
|---|---|---|---|
| `WriterAdoptionW20Head.cfg` | `W20HeadSpec` (W20 head, `W21WatcherResponse` 제거) | rc=13, `W20ReleasedAnswered` 위반: Released 채널에서 running 턴이 끝나지 않는다 | 645 |
| `WriterAdoptionW20After.cfg` | `W20AfterSpec` (Released는 Legacy 게시) | rc=0 | 693 |
| `WriterAdoptionW20Before.cfg` | `W20BeforeSpec` (변경 없음) | 기존 기대값 유지 | - |

## 모델 전이와 코드 좌표

| 모델 전이 | 코드 |
|---|---|
| `W20Pending` | [task_notification_context.rs:170](../../../src/services/discord/session_relay_sink/task_notification_context.rs#L170) `o_answer`: 피크 사유가 `Released`가 아닐 때만 placeholder 답을 O 몫으로 둔다. [channel_gate.rs:203](../../../src/services/tui_o/cutover/channel_gate.rs#L203) `peek_claimed`가 같은 판정의 사유를 함께 돌려준다. |
| `W20ReleasedLegacyAnswer` | `o_answer`가 `None`을 돌려주면 [session_relay_sink.rs:551](../../../src/services/discord/session_relay_sink.rs#L551) 이후 short controller·long chunks·raw EDIT/POST 경로가 Legacy claim으로 게시한다. |
| `Reject` | [activation.rs:276](../../../src/services/tui_o/writer/activation.rs#L276): 열린 행 때문에 활성화가 거절되면 Pending이 Released가 된다. |
| `Restart` | Released는 이 프로세스 동안만 유효하다. 재시작하면 store에서 다시 seed된다. |

## 불변식과 성질

- `W20LegacyBodyOnlyReleased`: Legacy 본문은 Released 채널에서만 나간다. O가 인수할 채널에 대한 'TUI legacy POST·EDIT 0' 계약은 유지된다.
- `W20AnswerAtMostOnce`, `W20SettlementHasEvidence`, `W21PendingRetainsResponse`: 답은 한 번만 게시되고, 행과 dispatch는 게시 증거가 있을 때만 정산된다.
- `W20ReleasedAnswered`: 채널이 Released로 남아 있는 동안 running 턴은 O 또는 Legacy 게시로 끝난다.
- `W21OwnedTaskAnswered`, `D08OwnedTurnSettles`: 인수 후 같은 범위는 O를 통해 한 번 정산된다.

## 범위 밖

Deferred 채널의 열린 W20 대기는 이 모델에서 끝나지 않는다. 코드에서는 deferred host의 정체 handoff([deferred.rs:204](../../../src/services/tui_o/writer/deferred.rs#L204))가 이 대기를 끝낸다. 이 모델은 그 handoff를 공정 액션으로 두지 않으므로, Deferred의 liveness는 이 수리가 보장하는 범위에서 제외한다.
