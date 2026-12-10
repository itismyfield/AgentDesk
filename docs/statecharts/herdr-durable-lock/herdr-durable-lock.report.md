# Herdr durable sidecar 잠금

Refs #8626 · 구현 SHA `d72e19e11ac2faa8696ba53a25ef13971e90ced2`

[상태 차트](herdr-durable-lock.chart.mmd) · [TLA+ 모델](HerdrDurableLock.tla)

## 검증 결과

[재확인 모델](HerdrDurableLock.cfg)은 읽기 1개와 배타 쓰기 2개를 탐색했다.
TLC가 서로 다른 상태 6,704개를 확인했고, 옛 inode로 스냅숏에 접근한 상태
(`CurrentInodeAccess`)와 현재 inode의 쓰기 중 다른 읽기 또는 쓰기가 진입한 상태
(`ExclusiveUpdate`)는 각각 0개였다. 모델은 교체 2회와 호출당 시도 2회로
범위를 제한해 소진까지 탐색한다. 구현은 호출당 최대 8회 시도한다.

[재확인 생략 모델](HerdrDurableLockBefore.cfg)에서는 두 불변식이 모두 깨졌다.

1. `CurrentInodeAccess`, 깊이 6. 읽기 대기자가 inode 1을 연다. 경로가 inode 2로
   교체된다. 대기자가 inode 1의 공유 잠금을 얻고 비교를 생략해 Read에 진입한다.
2. `ExclusiveUpdate`, 깊이 10. 위 Read가 진행 중일 때 쓰기 호출이 inode 2를 열고
   배타 잠금을 얻어 Update에 진입한다. 두 fd의 잠금은 커널에서 서로 충돌하지 않는다.

교체 전이는 이미 확인을 끝낸 현재 inode의 소유자를 교체자가 존중한다는 전제에서
대기 중 경로 교체를 추상화한다. 구현의 비교는 잠금을 얻은 직후의 경로만 확인한다.
비교 이후 외부가 잠긴 파일을 강제로 unlink하면 새 inode에 독립적인 잠금을 잡을 수
있다. 공유 읽기의 sidecar 부재 분기는 모델 밖이다. 이때 파일을 만들지 않고 기존
`read`로 내려가 `.pending`을 확인한다.

## 모델과 코드

좌표의 기준 경로는 `src/services/session_host/herdr/policy/`이다.

| 전이 | 코드 좌표 | 동작 |
| --- | --- | --- |
| Init | `durable.rs:71–73` | 파일을 열기 전 잠금 시도를 시작한다. |
| Open | `durable.rs:50–59,72–78` | sidecar를 열고 일반 파일·0600을 검사한다. 쓰기만 생성한다. |
| Lock (공유·배타) | `durable.rs:79–83` | fd에 대해 커널 잠금을 얻는다. |
| Verify | `durable.rs:86–90` | fd의 메타데이터와 경로의 `(dev, ino)`를 비교한다. |
| Retry | `durable.rs:72,91–99,239,262,307` | 비교 실패 또는 경로 부재면 fd를 닫고 다시 연다. 시도를 소진하면 `Directory::failure`로 반환한다. |
| Read | `durable.rs:200–224,239–240` | 공유 잠금을 유지하며 `.pending`과 스냅숏을 읽는다. |
| Update | `durable.rs:262–305` | 배타 잠금 아래 기존 스냅숏을 읽고 업데이트를 게시한다. |
| Release | `durable.rs:241,306` | 읽기 또는 쓰기 스코프가 끝나면서 fd가 닫힌다. |
| Replace | `durable_tests.rs:50–55` | 시험에서 옛 fd가 열린 상태로 경로를 교체하고 새 inode를 잠근다. |

## 스냅숏 읽기·쓰기 진입점

| 호출 위치 | 동작 | 진입점 |
| --- | --- | --- |
| `consent.rs:278` | `ConsentStore::load` | `read_stable` |
| `consent/settlement.rs:188` | `inventory_keys`의 pending 후보 확인 | `read_stable` |
| `consent/settlement.rs:201` | `load_each`의 스냅숏 읽기 | `read_stable` |
| `consent.rs:337` | `question`의 생성·갱신 | `change` |
| `consent.rs:574` | `update`의 갱신 | `change` |
| `grant_store.rs:170` | `FileGrantStore::save` | `change` |
| `grant_store.rs:86` | `FileGrantStore::load_all` | `read`, 기존 직접 읽기 |
| `grant_store.rs:150` | `FileGrantStore::load` | `read`, 기존 직접 읽기 |
| `durable.rs:240,263` | 공유 잠금 경로 및 배타 잠금 안의 기존 값 읽기 | `read` |

## 시험 증거

- 범주 ① `durable_sidecar_replaced_while_waiting_serializes_snapshot_access`. 채널로
  대기자가 연 fd와 교체 순서를 맞춘다. 같은 시험에서 읽기와 쓰기가 새 inode에서
  게시된 값을 사용하는지 검사한다. 수정 전 `660d502ecebed00719a4aeebb88835252cc4b1d4`
  GCP 시험이 rc=101로 종료됐고, 공유 읽기가 `current` 대신 `old`를 반환했다.
- 범주 ⑥ `HerdrDurableLock.cfg`, `HerdrDurableLockBefore.cfg`. TLC 안전성 검증과
  재확인 생략 반례를 위에 기록했다.
