# 정지 사유별 writer 재기동

이슈 #9307, #8325. 모델은 `WriterMissingHalt.tla`의 `CycleSpec`이고 그림은 [writer-retry-reason.chart.mmd](writer-retry-reason.chart.mmd)다.

## 반례

사유를 구별하지 않고 claim 전체에 재기동 한 번만 허용하면(`ReasonTried == cycle.retries = 1`) `OneRestart`가 깨진다.

`initial → halted(missing) → waiting → evidence → replayed → booting → halted(io) → isolated`

마지막 `io`는 한 번도 재기동하지 않은 사유인데 격리됐다.

## 고친 모델

`cycle.tried`가 이 claim에서 재기동한 사유의 집합이다. `OneRestart`는 네 가지를 함께 본다.

- 재기동 수는 시도한 사유의 수와 같다. 따라서 사유마다 최대 한 번이다.
- 재기동 이력에는 `missing`과 `io`만 들어간다.
- 정지 안내는 최대 한 번이다.
- POST 결과가 분명한 `missing`·`io` 정지는 이미 시도한 사유일 때만 격리된다.

`missing → io → missing`에서 첫 `missing` 이력이 남아 세 번째 정지는 격리된다.

## 전이와 코드

| 전이 | 코드 |
|---|---|
| 사유 분류 | `src/services/tui_o/writer/host/restart.rs` `HaltReason::of` |
| `CheckLedger` | 같은 파일 `Hosted::serve`의 `repeated`, `safe_replay` |
| `ConfirmEvidence` | `retry_io`, `retry_missing` |
| `RestartClaimed` | `Hosted::serve`의 `until_owned` 다음 `retried.extend` |
| 격리 | `quarantine`, `src/services/tui_o/writer/host/first_init.rs` `quarantine_boot` |
| 명시적 clear | `await_clear` 다음 `retried.clear` |

## TLC 결과

TLC 1.7.4, `WriterMissingHalt`의 설정 16개를 모두 돌렸다. `docs/statecharts/expected/tui-o-writer/WriterMissingHalt.tsv`의 기대와 모두 같다.

| 설정 | 상태 수 | 결과 |
|---|---:|---|
| Cycle | 1320 | 위반 없음 |
| CycleProgress | 20 | 위반 없음 |
| Dormant | 349 | 위반 없음 |
| DormantRace | 950 | 위반 없음 |
| Fixed | 16 | 위반 없음 |
| Source / Presence / Nonce / Binding | 44 / 32 / 48 / 48 | 위반 없음 |
| Early / Metadata / OrphanFixed | 44 / 48 / 68 | 위반 없음 |
| Before / NoHold | 11 / 11 | 기대한 `NoUnchangedReboot` 위반 |
| NoWake / OrphanBefore | 36 / 6 | 기대한 진행 속성 위반 |

## 모델 밖

- 모델은 임시 I/O를 `io` 하나로 본다. 코드는 `StorageFull`, `QuotaExceeded`, `Interrupted`, `WouldBlock`을 각각 다른 사유로 센다.
- 모델은 채널 하나와 claim 하나만 다룬다. 채널 사이의 격리는 채널마다 따로 도는 `Hosted::serve`가 맡고 모델은 이를 증명하지 않는다.
- Discord 전송 실패와 파일 시스템 동작은 다루지 않는다.
