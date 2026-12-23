# 끝난 세션 출력 사본 정리 (#10217)

코드 SHA: 원본 재독 전 `5a2f5263357d88125f13fc495bc17bddb6cbb836`, 시험만 추가한 커밋 `23c0353b5ad890fc321f239edd718cdf030d8551`, 수정 후 `de35e411af04a34e264d1f66cefa40d878e735a8`.
선행 `i10217-spool-gc-remaining-fx`(`b9b2d76340`)가 착지한 뒤의 변경이다. 이하 제품 좌표는 `src/services/tui_o/` 기준이다.

채널의 출력 사본(spool)은 64 MiB 조각으로 쌓이고 1 GiB에서 새 기록을 거절한다.
수정 전에는 끝난 원본도 마지막 조각을 하나씩 남겼고, 봉인되지 않은 문장이 하나라도 있으면
아무 원본도 정리하지 않았다. `WriterSpoolGc.tla`는 끝난 원본 넷과 쓰는 중인 원본 하나가
상한을 꽉 채운 상태에서 시작한다.

| 원본 | 상태 |
|---|---|
| `done` | 마지막 행이나 늦게 정산된 행이 정산 증명에 없다. 정리 후 늦은 행이 오면 `original`이 참인 동안 원본에서 열린 턴을 되찾을 수 있다. `held`가 참이면 게시를 보류한 입력 알림이 장부에 남아 있다. |
| `only` | 봉인 기록 없이 끝나 예고된 본문의 유일한 사본을 갖는다. 이 미봉인 의무는 재독 가능한 열린 턴과 다르다. |
| `fork` | 쓰는 중인 원본과 `child`의 부모다. |
| `child` | 갈라져 나온 원본이다. `prefix`가 참일 때만 증명을 완성할 수 있다. |
| `live` | 문장 중간이다. 봉인 기록은 상한에 자리가 나야 들어온다. |

| 모델 동작 | 제품 코드 |
|---|---|
| `Collect` | `writer/actor.rs`의 `collect_settled`, `writer/rotation.rs`의 `collectable`, `store/spool.rs`의 `gc_oldest_segment` |
| `Sealed` | `writer/pieces.rs`의 `needs_rows_of`. 미봉인 본문과 물리적 재시작 종료 이력은 계속 남긴다. 열린 턴과 분류기 프롬프트는 정산 증명의 생략 보호 조건으로만 남기고, 끝난 조각의 영구 보유 조건에서는 뺀다. |
| `Certified` | `writer/rotation/missing_park.rs`의 `certify_ended`, `store/spool/replay.rs`의 `backfill_replay` |
| `Release` | `writer/actor/notice_work.rs`의 `prepare_notices`가 임자를 확인한 알림을 대기열에 다시 넣는다. |
| `Retire`, `Clear` | `writer/rotation/readers.rs`의 `tend`, `writer/rotation.rs`의 바인딩 적용 |
| `SpoolSeal`, `PostSeal` | `store/spool.rs`의 `append_spool`, `writer/actor.rs`의 `deliver_owed` |
| `Halt` | `writer/rotation.rs`의 `stalled` 판정을 `collect_settled`가 정리 뒤에 읽는다. |
| `Grow` | `writer/rotation/idle_reader.rs:63`에서 커서를 되살리고, `writer/rotation/turn_prefix.rs:42`에서 검증된 원본을 읽는다. |
| `Restart` | `writer/rotation/readers.rs:65` → `writer/rotation/missing_park.rs:58`. 스풀의 나머지 행 앞에 GC 구간의 열린 턴을 복원한다. 원본 소실이면 그 턴에 의존하는 오류만 게시하지 않는다. |

[상태 차트](spool-gc.chart.mmd)

| 진입점 | 입력과 판정 | 결과 |
|---|---|---|
| `writer/actor.rs:630` → `writer/rotation.rs:824`, `writer/pieces.rs:859` | 끝난 원본, 미봉인·물리적 종료 이력 없음, 기존 부모·후보·정산 가드 통과 | `store/spool.rs:938`에서 스풀 조각만 회수한다. 원본·게시 원장에는 삭제가 없다. |
| `shadow/capture.rs:339,455` → `writer/rotation/turn_prefix.rs:42` | 같은 열린 파일에서 커서 해시와 파일 정체를 검증 | 권한 있는 행을 세그먼트·정산 증명에 기록된 식별 버전으로 접는다. 이전 버전을 알 수 없는 옛 구간은 가장 오래된 읽기 버전을 써 새 규칙을 소급하지 않는다. 검증 전에는 결과를 사용하지 않는다. |
| `writer/pieces.rs:161,208` → `writer/rotation/turn_prefix.rs:189` | 정확한 `SourceId`, 마지막으로 열려 있는 턴과 분류기 입력 | 현재 원장의 게시·폐기 여부를 유지하고 옛 본문을 게시 큐에 넣지 않는다. |
| `writer/rotation/turn_prefix.rs:153` | 갈래의 부모 판정이 아직 없음 | 원래 소유권을 확인하기 전에는 시작 행을 적용하지 않는다. |
| `writer/rotation/missing_park.rs:58` | 기동 시 원본 없음이 확인되고 보존 조각의 오류에 맞는 시작이 없음 | 경고 한 줄, 해당 오류 미게시. 다른 입력은 계속 처리한다. 해시 변경·원본 교체·읽기 오류는 이 예외가 아니다. |

| 구성 | 바꾼 것 | 깨진 안전 규칙 | 깨진 진행 규칙 |
|---|---|---|---|
| `After` | 수정 후 | 없음 | 없음 |
| `Before` | 수정 전 | 없음 | `EndedSpoolFreed`, `SentenceContinues` |
| `KeepOnly` | 남길 조각 수만 0으로 변경 | 없음 | `EndedSpoolFreed`, `SentenceContinues` |
| `NoExtend` | 정산 증명을 이어 주지 않음 | 없음 | `EndedSpoolFreed`, `SentenceContinues` |
| `EarlyHalt` | 정리하기 전에 정지를 판정 | 없음 | `EndedSpoolFreed`, `SentenceContinues` |
| `DropOwed` | 대기열에 남은 미게시 원본도 정리 | `UnpublishedKept` | `LateRowPosts` |
| `DropNotice` | 게시를 보류한 알림이 있는 원본도 정리 | `UnpublishedKept` | 없음 |
| `DropUnsealed` | 봉인 안 된 본문의 사본도 정리 | `UnpublishedKept` | 없음 |
| `DropParent` | 부모 원본도 정리 | `ParentKept` | 없음 |
| `DropProof` | 증명 없는 갈래도 정리 | `EmptySourceOpens` | `EndedSpoolFreed`, `LateRowPosts`, `SentenceContinues` |
| `NoReread` | 원본이 남아 있지만 늦은 행의 시작을 재독하지 않음 | `UnpublishedKept` | `LateRowPosts` |

`LateRowPosts`는 늦은 행이 왔고 원본이 남아 있으면 결국 게시되거나 그 전에 원본이 소실된다는 진행 규칙이다. 원본이 그대로인 실행에서는 반드시 게시되고, `NoDuplicatePost`는 소실 여부와 관계없이 계속 적용된다.

`EmptySourceOpens`는 조각이 없는 원본이 커서 위치에서 다시 열리는 조건이다. 갈래는 완전한
증명도 있어야 한다. 증명 없이 비운 갈래는 다시 증명할 수 없어 기동 때마다 부모 원본 파일을
읽어야 하고, 그 파일이 없어지면 채널이 멈춘다. `NoDuplicatePost`는 재시작을 두 번까지 넣고
각 단위가 한 번만 게시되는지 본다.

TLC 1.7.4, `scripts/ci/statecharts_tlc.py`, 이 모델의 구성만: **11/11 일치, 미완료 0, STEP_RC=0** (31.3초). `After` GREEN, 나머지 10개는 각 구성의 예상 위반과 일치했다. 원본 소실이 있는 같은 모델·`After` 구성에 이전 무조건 `LateRowPosts`를 대입하면 반례(RED, TLC 종료 코드 13, 서로 다른 상태 4,260개)가 난다. 원본 잔존 조건을 적용하면 이 반례는 사라지고 `NoReread`의 실제 누락 반례는 남는다.

Rust 시험은 여기서 실행하지 않았다. 풀의 RED 대상은 시험 전용 커밋, GREEN 대상은 게시한 브랜치 끝이다.

| 회귀 시험 | RED → GREEN 판정 기준 |
|---|---|
| `a_late_codex_error_posts_from_an_ended_source_whose_turn_was_still_open` | 열린 턴 때문에 조각이 남음 → 늦은 오류 도착 전 0개, 도착 후 정확히 1회 게시 |
| `a_late_codex_error_spooled_after_collection_survives_a_crash` | 시작 행 없는 재생 → 원본 재독으로 1회 게시, 다음 재시작에도 1회 |
| `a_late_codex_error_with_a_missing_collected_prefix_skips_only_that_row` | 복원 불가 → 해당 오류 미게시, 경고 1줄, 다른 원본 출력 정상 |
| `collected_turn_cannot_close_a_replacement_inode_or_another_turn` | 같은 경로의 다른 inode 또는 다른 턴으로 복원하지 않고 일치하는 턴만 종료 |

모델 밖의 한계:

- `Clear`는 다른 원본이 모두 끝난 뒤에만 일어난다. 끝난 지 10초가 안 된 원본만 비울 수 있을 때
  상한에 닿은 채 문장 중간에서 전환하면 종전처럼 `RotationStalled`로 멈춘다. 기록은 남는다.
- 비울 수 있는 끝난 원본이 보류된 알림을 가진 하나뿐일 때도 같은 자리에서 `RotationStalled`로 멈춘다.
- 쓰는 중인 원본 하나가 상한을 채우고 문장이 끝내 봉인되지 않는 경우는 풀지 않는다.
- 모델은 파일·해시·갈래별 행을 `original`과 `prefix`로 추상화한다. 바이트 단위 원본 검증과 채널별 전달은 Rust 회귀 시험의 확인 대상이다.
- 네 원본 109.47 MiB와 운영 합계 100 MiB 미만은 배포 전후 측정 대상이다. 이 모델 실행으로 실제 회수량을 증명하지는 않는다.

[모델](WriterSpoolGc.tla)
