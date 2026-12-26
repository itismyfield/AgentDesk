# 정지 사유별 writer 재기동

이슈 #9307, #8325. 모델은 `WriterMissingHalt.tla`의 `CycleSpec`이고 그림은 [writer-retry-reason.chart.mmd](writer-retry-reason.chart.mmd)다.

## 반례

사유를 구별하지 않고 claim 전체에 재기동 한 번만 허용하면(`ReasonTried == cycle.retries = 1`) `OneRestart`가 깨진다.

`initial → halted(missing) → waiting → evidence → replayed → booting → halted(io) → isolated`

마지막 `io`는 한 번도 재기동하지 않은 사유인데 격리됐다.

복구된 뒤에도 통지 자리를 비우지 않으면(`CycleBefore`) `IsolationAnnounced`가 깨진다. 괄호 안은 그 사건에서 나간 안내 수다.

`initial → halted(io, 1) → waiting(1) → evidence(1) → replayed(1) → booting(1) → ready(0) → halted(io, 0) → isolated(0)`

첫 정지가 자리를 써 버려 두 번째 정지는 안내 없이 격리됐다. `missing → io → missing`도 같은 이유로 안내 없이 격리된다.

## 고친 모델

`cycle.tried`가 이 claim에서 재기동한 사유의 집합이다. `OneRestart`는 세 가지를 함께 본다.

- 재기동 수는 시도한 사유의 수와 같다. 따라서 사유마다 최대 한 번이다.
- 재기동 이력에는 `missing`과 `io`만 들어간다.
- POST 결과가 분명한 `missing`·`io` 정지는 이미 시도한 사유일 때만 격리된다.

`missing → io → missing`에서 첫 `missing` 이력이 남아 세 번째 정지는 격리된다.

`cycle.notices`는 지금 정지 사건에서 실제로 나간 안내 수다. `Announce`는 자리(`cycle.slot`)가 비었을 때만 이 수를 늘린다. `RestoreReady`에서 사건이 끝나면 자리와 수를 함께 비운다. 원본 소실은 스스로 풀릴 수 있어 멈출 때는 알리지 않고 격리할 때 알린다. 다른 사유는 멈출 때 알린다. `IsolationAnnounced`는 두 가지를 본다.

- 한 사건의 안내는 최대 한 번이다.
- 격리된 사건에는 안내가 정확히 한 번 나갔다.

## 전이와 코드

| 전이 | 코드 |
|---|---|
| 사유 분류 | `src/services/tui_o/writer/host/restart.rs` `HaltReason::of` |
| `CheckLedger` | 같은 파일 `Hosted::serve`의 `repeated`, `safe_replay` |
| `ConfirmEvidence` | `retry_io`, `retry_missing` |
| `RestartClaimed` | `Hosted::serve`의 `until_owned` 다음 `retried.extend` |
| `Announce` | `src/services/tui_o/alarm.rs` `AlarmRouter::raise_at`, `NotificationAttempt::begin` |
| `RestoreReady` | `src/services/tui_o/writer/actor/publishing.rs`의 `halt_cleared`, `src/services/tui_o/alarm.rs` `AlarmHealth::clear_halted` |
| 격리 | `Hosted::serve`의 `hold` 다음 `quarantine`, `src/services/tui_o/writer/host/first_init.rs` `quarantine_boot` |
| 명시적 clear | `await_clear` 다음 `retried.clear` |

## TLC 결과

TLC 1.7.4, `WriterMissingHalt`의 설정 17개를 모두 돌렸다. `docs/statecharts/expected/tui-o-writer/WriterMissingHalt.tsv`의 기대와 모두 같다.

| 설정 | 상태 수 | 결과 |
|---|---:|---|
| Cycle | 1500 | 위반 없음 |
| CycleProgress | 20 | 위반 없음 |
| Dormant | 349 | 위반 없음 |
| DormantRace | 950 | 위반 없음 |
| Fixed | 16 | 위반 없음 |
| Source / Presence / Nonce / Binding | 44 / 32 / 48 / 48 | 위반 없음 |
| Early / Metadata / OrphanFixed | 44 / 48 / 68 | 위반 없음 |
| Before / NoHold | 11 / 11 | 기대한 `NoUnchangedReboot` 위반 |
| NoWake / OrphanBefore | 36 / 6 | 기대한 진행 속성 위반 |
| CycleBefore | 129 | 기대한 `IsolationAnnounced` 위반. 첫 위반까지의 상태 수 |

## 모델 밖

- 모델은 임시 I/O를 `io` 하나로 본다. 코드는 `StorageFull`, `QuotaExceeded`, `Interrupted`, `WouldBlock`을 각각 다른 사유로 센다.
- 모델은 채널 하나와 claim 하나만 다룬다. 채널 사이의 격리는 채널마다 따로 도는 `Hosted::serve`가 맡고 모델은 이를 증명하지 않는다.
- 모델의 통지 자리는 사건마다 하나다. 코드의 자리는 경보 종류마다 따로여서, 한 사건에서 종류가 다른 정지가 이어지면 안내가 종류마다 나갈 수 있다.
- 모델은 운영 알림 채널이 없는 구성을 본다. 채널이 있으면 원본 소실도 멈출 때 그 채널로 알린다.
- 이전 사건의 안내가 아직 전송 중일 때 다음 사건이 시작되는 경우는 단위 시험 `a_recovered_halt_leaves_the_next_isolation_its_own_notice`가 확인한다.
- Discord 전송 실패와 파일 시스템 동작은 다루지 않는다.
