# 끝난 세션 출력 사본 정리 (#10217)

코드 SHA: 수정 전 `2c2b2332da33d0ead5070e2326eb42d0b5754d6a`, 수정 후 `234f7cfdd3f1675a181a42a61ea420d2ef7ef53d`.
7일 만료(#10394)의 코드 SHA: 수정 전 `181d01422ba627ced0bbe37ac4465af8d20d7929`, 수정 후 `b858c5811c7a5d38a2a6cc0b0de115ac87248931`.
재전송을 기다리는 글의 7일 만료(#10394)의 코드 SHA: 수정 전 `221f90710090fbb7a1a4a5318a73a627cbc0f43a`, 수정 후 `c25ec1f02f95e5fb6b7a689a1c1959a4613b1ed0`.

채널의 출력 사본(spool)은 64 MiB 조각으로 쌓이고 1 GiB에서 새 기록을 거절한다.
수정 전에는 끝난 원본도 마지막 조각을 하나씩 남겼고, 봉인되지 않은 문장이 하나라도 있으면
아무 원본도 정리하지 않았다. `WriterSpoolGc.tla`는 끝난 원본 넷과 쓰는 중인 원본 하나가
상한을 꽉 채운 상태에서 시작한다. `Expiry`가 비어 있으면 처음 7일이고, `"on"`이면 `done`과 `only`가 7일을 넘긴다.

| 원본 | 상태 |
|---|---|
| `done` | 마지막 행이나 늦게 정산된 행이 정산 증명에 없다. `held`가 참이면 게시를 보류한 입력 알림이 장부에 남아 있다. |
| `only` | 봉인 기록이나 턴 종료 행 없이 끝나, 예고된 본문이나 턴 시작 행의 유일한 사본을 갖는다. |
| `fork` | 쓰는 중인 원본과 `child`의 부모다. |
| `child` | 갈라져 나온 원본이다. `prefix`가 참일 때만 증명을 완성할 수 있다. |
| `live` | 문장 중간이다. 봉인 기록은 상한에 자리가 나야 들어온다. |

| 모델 동작 | 제품 코드 |
|---|---|
| `Collect` | `writer/actor.rs`의 `collect_settled`, `writer/rotation.rs`의 `collectable`, `store/spool.rs`의 `gc_oldest_segment` |
| `Sealed` | `writer/pieces.rs`의 `needs_rows_of`. 미봉인 본문, 열린 턴, 분류기 프롬프트, 재시작 종료 이력을 원본별로 본다. |
| `Certified` | `writer/rotation/missing_park.rs`의 `certify_ended`, `store/spool/replay.rs`의 `backfill_replay` |
| `Release` | `writer/actor/notice_work.rs`의 `prepare_notices`가 임자를 확인한 알림을 대기열에 다시 넣는다. |
| `Retire`, `Clear` | `writer/rotation/readers.rs`의 `tend`, `writer/rotation.rs`의 바인딩 적용 |
| `SpoolSeal`, `PostSeal` | `store/spool.rs`의 `append_spool`, `writer/actor.rs`의 `deliver_owed` |
| `Halt` | `writer/rotation.rs`의 `stalled` 판정을 `collect_settled`가 정리 뒤에 읽는다. |
| `Grow` | `writer/rotation/idle_reader.rs`가 자란 원본을 다시 연다. |
| `Restart` | `store/spool.rs`의 `recover_source`, `writer/rotation/readers.rs`의 `resume` |
| `Bind`, `Resolve`, `Follow` | 바인딩 로그의 커밋과 `writer/rotation.rs`의 `follow`. 아직 이름 없는 `Pending` 앞에서 멈춘다. |
| `Quiet` | `store/spool.rs`의 `retained_spools`가 주는 마지막 기록 시각에 `SPOOL_RETENTION`을 더한 시각이 지남 |
| `Postable` | `writer/rotation/spool_retention.rs`의 `expire_turns`. 적용하지 않은 바인딩이 있으면 7일이 지난 원본을 `Err`로 돌려주고, `expire_sources`가 그 원본의 글만 보류한다. |
| `Miss` | `writer/actor.rs`의 `deliver_owed`. 보낸 글이 채널에 없다고 확인되면 `writer/local_retry.rs`의 `retry_local_with_boot_hold`가 한 번 더 보낼 때까지 대기열에 그대로 둔다. `Postable`과 `Expire`는 대기열에 있는 글만 본다. |
| `Expire`, `Shut` | `writer/actor/expiry.rs`의 `expire_sources`. `retention_caught_up`과 `historical`을 모두 만족하는 원본의 알림(`Settled::Retention`), 본문(`output_expired`), 열린 턴을 닫는다. `expire_turns`가 바인딩 위치를 한 번만 읽어, 보류와 만료 가운데 정확히 하나를 고른다. |
| `Release`의 7일 조건 | `writer/input_notices/admission.rs`. 7일이 지난 행은 게시만 거절한다. |
| `Key` | `store/ledger/input_notices/settlement.rs`의 `apply`. 늦게 온 UUID도 이미 닫힌 기록을 따른다. |

[상태 차트](spool-gc.chart.mmd)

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
| `Expire` | 7일 만료 수정 후 | 없음 | 없음 |
| `ExpireBefore` | 7일 만료 수정 전. 아래 `Stale`·`Unheld`·`Keyed`·`Row`의 결함을 모두 가짐 | `LatestNeverExpires`, `QuietEndedNeverPosts` | `QuietEndedFreed` |
| `ExpireStale` | 적용하지 않은 바인딩이 있어도 만료 | `LatestNeverExpires` | 없음 |
| `ExpireUnheld` | 적용하지 않은 바인딩이 있어도 글을 보류하지 않음 | `QuietEndedNeverPosts` | 없음 |
| `ExpireKeyed` | UUID가 없는 알림은 닫지 못함 | 없음 | `QuietEndedFreed` |
| `ExpireRow` | 행의 나이만 보고 알림을 닫음 | `LatestNeverExpires` | 없음 |
| `ExpireReopen` | 늦게 온 UUID가 닫힌 알림을 되살림 | `ExpiredStaysClosed` | 없음 |
| `ExpireForget` | 재전송을 기다리는 글을 대기열에서 뺌 | `QuietEndedNeverPosts` | 없음 |

`LatestNeverExpires`는 바인딩 로그가 마지막으로 가리키는 원본을 닫지 않는지 본다. 아직 이름 없는 `Pending`이 마지막이면
어느 원본도 닫지 않아야 한다. `QuietEndedNeverPosts`는 7일이 지난 끝난 원본의 글이 게시되지 않는지, `QuietEndedFreed`는
그런 원본의 조각이 결국 모두 비는지, `ExpiredStaysClosed`는 닫힌 글이 재시작이나 UUID 보강 뒤에도 다시 게시되지 않는지 본다.

`EmptySourceOpens`는 조각이 없는 원본이 커서 위치에서 다시 열리는 조건이다. 갈래는 완전한
증명도 있어야 한다. 증명 없이 비운 갈래는 다시 증명할 수 없어 기동 때마다 부모 원본 파일을
읽어야 하고, 그 파일이 없어지면 채널이 멈춘다. `NoDuplicatePost`는 재시작을 두 번까지 넣고
각 단위가 한 번만 게시되는지 본다.

TLC 1.7.4, `scripts/ci/statecharts_tlc.py`, 이 모델의 구성만: **18/18 일치, 미완료 0, STEP_RC=0**.

모델 밖의 한계:

- `Clear`는 다른 원본이 모두 끝난 뒤에만 일어난다. 끝난 지 10초가 안 된 원본만 비울 수 있을 때
  상한에 닿은 채 문장 중간에서 전환하면 종전처럼 `RotationStalled`로 멈춘다. 기록은 남는다.
- 비울 수 있는 끝난 원본이 보류된 알림을 가진 하나뿐일 때도 같은 자리에서 `RotationStalled`로 멈춘다.
- 쓰는 중인 원본 하나가 상한을 채우고 문장이 끝내 봉인되지 않는 경우는 풀지 않는다.
- 턴을 닫지 못하고 끝난 원본은 늦은 종료 행에 시작 행이 필요하므로 7일 동안 조각을 모두 남긴다. 모델은 이 이력을
  `only`의 `open` 하나로 줄여 다루고, 늦은 종료 행의 게시는 Rust 시험이 확인한다.
- 만료 구성은 `done`과 `only`만 나이를 먹인다. 부모·후보와 증명 없는 갈래가 7일이 지나도 남는다는 규칙은 나머지 구성과
  Rust 시험이 확인한다.
- 모델은 만료 판정과 장부 기록을 한 단계로 본다. 제품은 폴마다 판정한 직후 기록하므로, 그 사이에 커밋된 바인딩은
  만료보다 나중에 일어난 일로 처리된다.
- 바인딩 기록이 손상되어 최신 원본을 알 수 없으면 제품은 만료도 회수도 하지 않고 종전처럼 게시한다. 모델은 이 상태를 다루지 않는다.
- 보류된 글이 이미 재전송을 기다리던 글이면, 바인딩이 적용될 때까지 채널의 다른 글도 함께 기다린다. 모델은 `done`의 글 사이에서만 이 순서를 다룬다.
- 다시 보낸 글도 채널에 없다고 확인되면 제품은 경보를 올리고 그 글을 끝낸다. 모델은 다시 보낸 글이 게시되는 경우만 다룬다.
- 조각 경계, 파일 지문, 정산 증명의 형식은 Rust 시험이 확인한다.

[모델](WriterSpoolGc.tla)
