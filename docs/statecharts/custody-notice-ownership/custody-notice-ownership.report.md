# Custody notice ownership: 입력 미전달 공지의 소유·발송 runtime·만료

코드 기준 SHA: base `62e8191c3c59099ef6d3105cc6e9cbb45cbedc51` + S1 `6dde4bbc02`(모델 작성), 구현 출발점 `1e446aaab91d7c2bd80f83a3f8e41737c9153c4c`(main `39842f4c0a` + S1 `ab0925c3f5`).
설계: #8530 design r4(모델은 r3 그대로).

## 모델

`CustodyNoticeOwnershipR3.tla`는 노드 A(보존본 전부)와 B(보존본 없음), 입력 공지 행, 일반 행 G를 둔다.

- leader loop(main)와 소유 drain(own)의 claim 범위: main은 소유자 NULL이거나 자기 키인 행, own은 자기 키 custody 공지만 잡는다.
- 발송 직전 판정: 보존본이 있는 소유 노드의 로컬 Ready만 보낸다. 그 밖에서 잡은 입력 공지는 다른 노드 소유면 pending으로 넘기고, NULL이거나 자기 소유면 기한 있는 held로 둔다.
- 소유 키 기록: enqueue와 reconcile Keep.
- provider gateway 역할(`aGateway`)과 부모 allowlist 스레드(`ThreadTarget`), 채널 runtime 선택(`Select`). `Select`는 custody 입력 공지 행에만 쓰인다. 다른 공지·직접 릴레이의 선택은 모델 밖이고 Rust 시험이 고정한다.
- retry 예산(`MaxRetry`) → failed → failed GC → 기한 전 부팅 재enqueue, 만료 GC(created_at + 7일, 살아 있는 lease 제외), 기한 지난 episode 재생성 금지.

INVARIANT: `NoCopylessPost` `NoImmediateReclaim` `NoDuplicatePost` `ExpiredStaysEnded` `LiveLeaseProtected` `OwnedPostByOwner`.
PROPERTY: `NoticesEnd` `GeneralSent` `OwnerAliveSends`.

## 결과

`scripts/ci/statecharts_tlc.py`의 `check_cfg` 규칙(깨진 safety 규칙을 하나씩 빼며 재실행, PROPERTY는 하나씩)을 그대로 따라 2026-11-30 05:30–05:38에 mac-mini에서 `tlc_capped.sh -workers 4`로 돌렸다. CI는 `-workers 1`이다.

| cfg | Mode | 깨지는 safety | 깨지는 liveness | 초(4 workers) |
|---|---|---|---|---|
| `R3Base` | 수정 전 | ExpiredStaysEnded, NoCopylessPost, NoImmediateReclaim | OwnerAliveSends | 17.4 |
| `R3Fix3` | fix3 | ExpiredStaysEnded, NoImmediateReclaim | GeneralSent, NoticesEnd, OwnerAliveSends | 12.4 |
| `R3D1Roles` | d1 | - | OwnerAliveSends | 12.4 |
| `R3D2RuntimeSmall` | d2(standby·스레드) | - | OwnerAliveSends | 3.8 |
| `R3D2Exact` | d2(정확한 채널) | - | - | 35.2 |
| `R3Design` | r3 | - | - | 35.5 |
| `R3DesignSmall` | r3, 입력 1 | - | - | 3.5 |
| `R3DesignGateway` | r3, A gateway 시작 | - | - | 35.1 |
| `R3DesignExact` | r3, 정확한 채널 | - | - | 34.9 |
| `R3DesignLeaderA` | r3, leader A 시작 | - | - | 31.2 |
| `R3NoRestSelectSmall` | r3 − 발송 runtime 대체 선택 | - | OwnerAliveSends | 3.8 |
| `R3NoOwnerDrain` | r3 − 소유 drain | - | OwnerAliveSends | 8.3 |
| `R3NoHandOff` | r3 − 다른 소유자 넘김 | - | OwnerAliveSends | 36.6 |
| `R3NoKeepStamp` | r3 − Keep 소유 기록 | NoImmediateReclaim | OwnerAliveSends | 20.7 |
| `R3NoFenceHold` | r3 − 발송 직전 held | NoCopylessPost, OwnedPostByOwner | - | 36.5 |
| `R3NoGcExpiry` | r3 − 만료 GC | - | NoticesEnd | 27.8 |
| `R3NoRegenGuard` | r3 − 재생성 금지 | ExpiredStaysEnded | - | 42.4 |
| `R3GcIgnoresLease` | r3 − 만료의 lease 조건 | LiveLeaseProtected | - | 38.4 |

- 입력 2개짜리 `R3D2Runtime`·`R3NoRestSelect`는 같은 방식으로 각각 130.2·130.7초에 `OwnerAliveSends`만 깨졌다. CI의 1 worker·300초 예산을 넘을 수 있어 저장소에는 입력 1개 설정(`R3D2RuntimeSmall`, `R3NoRestSelectSmall`)만 둔다.
- 넓은 설정(`R3DesignWide`, 입력 3·Limit 2)은 이 폴더에 없다. 액티브니스 전체 검사는 GCP·WSL에서 따로 돈다.
- [`custody-notice-ownership-r3-d2runtime.chart.mmd`](custody-notice-ownership-r3-d2runtime.chart.mmd)는 `R3D2RuntimeSmall`의 statechart 래퍼 출력이다(4,381 상태, 13단계 반례). standby 소유 노드가 부모만 허용된 스레드로 보낼 runtime을 고르지 못해 retry 소진 → failed → GC로 끝난다. `R3DesignSmall`은 2,408 상태로 차트 예산 500을 넘어 차트가 없다.

## 반례의 코드 대조

`R3D2RuntimeSmall`: A는 standby라 gateway context가 없다. 대상 스레드 T는 allowlist에 없고 부모 P만 있다. 기존 채널 owner 선택은 explicit·live 일치가 없고 단일 무제한 runtime 예외도 막혀 503을 낸다. retry 4회 뒤 failed, created_at + 7일에 GC. 구현은 fence를 통과한 custody 입력 공지 행에서만, 기존 선택이 진짜 미선택일 때 REST 입력 정책(T → P)으로 그 runtime을 고른다.
