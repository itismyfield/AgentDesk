# Record 잠금 획득 (#8626)

기준 커밋은 `de266a1f3971fbca2eeeb67e57e383f1b5a873a6`이다. 전이 좌표는 이번 변경의
[`record_lock.rs`](../../../src/services/discord/runtime_store/record_lock.rs) blob
`ad40c345733053f80ec6282869491046d5e26676`을 가리킨다.

## TLC 결과

두 호출자와 코드와 같은 최대 8회 시도로 37,734개 상태를 검사했다.

| 규칙 | 결과 |
| --- | --- |
| `OneValidGuard` | 현재 경로의 inode와 일치하는 guard는 최대 하나다. |
| `ReturnedCurrent` | guard는 획득 후 확인한 경로의 파일과 일치한다. |
| `AttemptBound` | 8회째 불일치 뒤에는 다시 열지 않는다. 상한 오류는 8회째에만 반환된다. |
| `ExhaustionEndsInError` | 8회째 확인에서 불일치하면 오류로 종결된다. |
| `NoDeadlock` | 모델에 교착 상태가 없다. |

[Mermaid 차트](record-lock.chart.mmd)는 호출자 한 명과 sidecar 경로의 상태를 보여 준다.
TLC의 자동 차트 상한을 넘는 전체 상태 그래프에서 이 두 흐름을 추려 그렸다.
두 호출자의 조합과 최종 상태의 자기 전이 `Done`을 생략했다.

경로 재열기의 파일 선택 시점을 동일성 확인의 관측점으로 모델링했다.
외부 삭제가 그 시점 뒤에 일어나면 보유 중인 guard도 현재 경로와 불일치할 수 있다.
보유 중인 파일의 삭제를 방지할 책임은 후속 정리 작업에 있다.
모델의 유한한 inode 집합은 열린 파일에 사용 중인 번호를 재사용하지 않는다.
상한은 재시도 횟수에 적용된다. 커널의 블로킹 flock 대기 시간과 스케줄링,
고아 sidecar 정리와 비 Unix 동작은 모델 범위 밖이다.

```sh
cd docs/statecharts/record-lock
JAVA=/opt/homebrew/opt/openjdk/bin/java \
TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar" \
  "$HOME/.codex/skills/statechart/scripts/statechart" RecordLock.tla \
  --config RecordLock.cfg --out "$(mktemp -d)"
```

## 전이와 코드 좌표

| 모델 전이 | 구현과 시험 |
| --- | --- |
| `Init` | `record_lock.rs:29–36`에서 잠금 경로와 부모 디렉터리를 준비한다. |
| `Open` | `record_lock.rs:46–52,64–65`에서 sidecar를 열고 없으면 만든다. |
| `Unlink` | 외부 전이. `durable_ancestors_tests.rs:16`에서 재현한다. |
| `Recreate` | 외부 전이. `durable_ancestors_tests.rs:17`에서 재현한다. |
| `Flock` | `record_lock.rs:67–70`에서 열린 파일의 배타 잠금을 획득한다. |
| `Return` | `record_lock.rs:73–75`에서 현재 경로와 비교하고 동일한 경우 guard를 반환한다. |
| `Reject` | `record_lock.rs:74–80`에서 파일이 교체되었거나 사라졌으면 기존 핸들을 닫는다. |
| `Retry` | `record_lock.rs:62–65,80`에서 제한 내 다음 시도를 시작한다. |
| `Exhaust` | `record_lock.rs:81–84,36`에서 상한 오류를 문자열로 전달한다. |
| `IoError` | `record_lock.rs:32,36,65,68–70,73,78`에서 I/O 오류를 전달한다. |
| `Drop` | `record_lock.rs:18–26`에서 guard를 해제하고 필드의 핸들을 닫는다. |
| `Done` | `record_lock.rs:26,36,44`의 호출/해제 완료를 나타내는 모델의 정지 전이다. |

`record_lock_reopens_replaced_sidecar` (범주 **①** 이슈 회귀, **②** 전달 불변식)는 파일을 열고
flock하기 사이에 sidecar를 교체한다. 수정 전에는 반환된 guard와 별개로 새 파일에 잠금을
잡을 수 있어 실패했다. 수정 후에는 별도의 새 파일 핸들이 `WouldBlock`을 받는다.

## `lock_record_path` 호출 진입점

`src/services/discord/` 기준 직접 호출 21곳이다. 정의, import, re-export는 호출 수에서 제외했다.

| 파일과 줄 | 호출하는 경계 |
| --- | --- |
| [`health/reachability/ledger.rs:310`](../../../src/services/discord/health/reachability/ledger.rs#L310) | `write_ledger_at` |
| [`health/reachability/ledger.rs:336`](../../../src/services/discord/health/reachability/ledger.rs#L336) | `bootstrap_ledger_at` |
| [`health/reachability/ledger.rs:367`](../../../src/services/discord/health/reachability/ledger.rs#L367) | `rebootstrap_ledger_at_if_snapshot_current` |
| [`health/reachability/ledger.rs:397`](../../../src/services/discord/health/reachability/ledger.rs#L397) | `append_ledger_at` |
| [`health/reachability/ledger.rs:434`](../../../src/services/discord/health/reachability/ledger.rs#L434) | `record_observation_at` |
| [`health/reachability/ledger.rs:486`](../../../src/services/discord/health/reachability/ledger.rs#L486) | `retire_ledger_at` |
| [`inject_disposition.rs:367`](../../../src/services/discord/inject_disposition.rs#L367) | `record_terminal` |
| [`outbound/completed_turn_ledger.rs:215`](../../../src/services/discord/outbound/completed_turn_ledger.rs#L215) | `mutate_at_with_sync` |
| [`outbound/completed_turn_ledger/o_pending.rs:188`](../../../src/services/discord/outbound/completed_turn_ledger/o_pending.rs#L188) | `capture_blocking` |
| [`outbound/completed_turn_ledger/o_pending.rs:251`](../../../src/services/discord/outbound/completed_turn_ledger/o_pending.rs#L251) | `project`의 스냅샷 읽기 |
| [`outbound/completed_turn_ledger/o_pending.rs:292`](../../../src/services/discord/outbound/completed_turn_ledger/o_pending.rs#L292) | `project`의 결과 기록 |
| [`outbound/delivery_record.rs:1831`](../../../src/services/discord/outbound/delivery_record.rs#L1831) | `proven_gone_reanchor_blocked_writer_preserves_concurrent_anchor_swap_4911` 시험 |
| [`outbound/delivery_record/frontier.rs:166`](../../../src/services/discord/outbound/delivery_record/frontier.rs#L166) | `reanchor_current_generation_frontier_at` |
| [`outbound/delivery_record/frontier.rs:315`](../../../src/services/discord/outbound/delivery_record/frontier.rs#L315) | `stable_edit_failure_frontier_at` |
| [`outbound/delivery_record/owner_context.rs:31`](../../../src/services/discord/outbound/delivery_record/owner_context.rs#L31) | `record_historical_pinned_delivery` |
| [`outbound/delivery_record/owner_context.rs:112`](../../../src/services/discord/outbound/delivery_record/owner_context.rs#L112) | `write_watcher_owner_context_at` |
| [`outbound/delivery_record/store.rs:237`](../../../src/services/discord/outbound/delivery_record/store.rs#L237) | `mutate_record_at` |
| [`outbound/delivery_record/store.rs:412`](../../../src/services/discord/outbound/delivery_record/store.rs#L412) | `write_confirmed_frontier_guarded_at_with_lock_authority` |
| [`restart_report.rs:81`](../../../src/services/discord/restart_report.rs#L81) | `lock_restart_report_path` |
| [`terminal_delivery_custody.rs:315`](../../../src/services/discord/terminal_delivery_custody.rs#L315) | `lock`의 블로킹 작업 |
| [`rowless_receipt_tests.rs:351`](../../../src/services/discord/turn_bridge/terminal_outcome_delivery/delivery_epilogue_tests/rowless_receipt_tests.rs#L351) | `exact_receipt_rowless_terminal_uncovered_or_stale_still_publishes_5521` 시험 |
