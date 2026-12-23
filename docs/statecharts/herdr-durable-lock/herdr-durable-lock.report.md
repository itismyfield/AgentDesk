# Herdr durable sidecar 잠금

Refs #8626 · 구현 SHA `d72e19e11ac2faa8696ba53a25ef13971e90ced2`(inode 재확인), 부팅 고아 정리는 이 조각

[상태 차트](herdr-durable-lock.chart.mmd) · [TLA+ 모델](HerdrDurableLock.tla)

## 검증 결과

[재확인 모델](HerdrDurableLock.cfg)은 읽기 1개, 배타 쓰기 2개, 부팅 정리 1개를 탐색했다.
TLC가 서로 다른 상태 61,492개를 깊이 30까지 확인했다. 다음 세 불변식을 어긴 상태는 0개였다.

- `CurrentInodeAccess`: 옛 inode로 스냅숏에 접근한 상태.
- `ExclusiveUpdate`: 현재 inode의 쓰기 중 다른 읽기 또는 쓰기가 진입한 상태.
- `RecordedSidecarKept`: 스냅숏이나 pending이 있는데 sidecar를 unlink한 상태.

모델은 교체·unlink 합계 2회와 호출당 시도 2회로 범위를 제한해 소진까지 탐색한다.
구현은 호출당 최대 8회 시도한다.

두 반례 모델은 세 불변식을 모두 깬다. 깊이는 불변식 하나만 검사했을 때 반례의 상태 수다.

| 모델 | `CurrentInodeAccess` | `ExclusiveUpdate` | `RecordedSidecarKept` |
| --- | ---: | ---: | ---: |
| [재확인 생략](HerdrDurableLockBefore.cfg) | 6 | 10 | 10 |
| [정리 잠금 생략](HerdrDurableLockReapUnlocked.cfg) | 9 | 13 | 9 |

재확인 생략 모델의 `CurrentInodeAccess` 반례에서는 읽기 대기자가 inode 1을 연다. 경로가
inode 2로 교체된다. 대기자가 inode 1의 공유 잠금을 얻고 비교를 생략해 Read에 진입한다.
`RecordedSidecarKept` 반례에서는 쓰기가 옛 inode의 잠금으로 pending을 만든다. 그동안
정리는 새 inode를 잠그고 sidecar를 unlink한다. 정리의 잠금만으로는 부족하고 잠금 뒤 inode
재확인이 함께 있어야 기록이 지켜진다.

정리 잠금 생략 모델은 정리가 비차단 배타 잠금 없이 고아를 확인하고 unlink하는 경우다.
`RecordedSidecarKept` 반례에서는 정리가 inode 1에서 고아를 확인한다. 쓰기가 같은 inode를
열고 잠근 뒤 Update에 진입해 pending을 만든다. 이어 정리가 sidecar를 unlink한다.

기대 결과는 `docs/statecharts/expected/herdr-durable-lock/HerdrDurableLock.tsv`에 같은 목록으로 적었다.

교체 전이는 이미 확인을 끝낸 현재 inode의 소유자를 교체자가 존중한다는 전제에서
대기 중 경로 교체를 추상화한다. 부팅 정리는 이 전제를 코드로 지킨다. 잠금을 얻지
못하면 정리하지 않는다. 정리가 잠금을 쥔 동안에는 대기자도 잠금을 얻지 못한다. 정리가
unlink하고 잠금을 놓으면 대기자는 옛 inode를 잠근다. 이어 Verify가 경로 부재를 보고
Retry로 새 inode를 만든다. 공유 읽기의 sidecar 부재 분기는 모델 밖이다. 이때 파일을
만들지 않고 기존 `read`로 내려가 `.pending`을 확인한다.

## 모델과 코드

좌표의 기준 경로는 `src/services/session_host/herdr/policy/`이다.

| 전이 | 코드 좌표 | 동작 |
| --- | --- | --- |
| Init | `durable.rs:74–76` | 파일을 열기 전 잠금 시도를 시작한다. |
| Open | `durable.rs:53–62,75–81` | sidecar를 열고 일반 파일·0600을 검사한다. 쓰기만 생성한다. |
| Lock (공유·배타) | `durable.rs:82–86` | fd에 대해 커널 잠금을 얻는다. 정리가 쥔 잠금과 충돌한다. |
| Verify | `durable.rs:89–93` | fd의 메타데이터와 경로의 `(dev, ino)`를 비교한다. |
| Retry | `durable.rs:75,94–102,292,315,360` | 비교 실패 또는 경로 부재면 fd를 닫고 다시 연다. 시도를 소진하면 `Directory::failure`로 반환한다. |
| Read | `durable.rs:253–277,292–293` | 공유 잠금을 유지하며 `.pending`과 스냅숏을 읽는다. |
| Snapshot (쓰기) | `durable.rs:315–333` | 배타 잠금 아래 `.pending`을 만든다. |
| Release (쓰기) | `durable.rs:334–359` | 스냅숏을 게시하고 `.pending`을 지운 뒤 fd를 닫는다. |
| Release (읽기) | `durable.rs:294` | 읽기 스코프가 끝나면서 fd가 닫힌다. |
| Replace | `durable_tests.rs:50–55` | 시험에서 옛 fd가 열린 상태로 경로를 교체하고 새 inode를 잠근다. |
| ReapOpen | `durable.rs:203–220,232–234` | `<64hex>.lock`만 고른다. 기존 파일만 열고 생성하지 않는다. `O_NOFOLLOW`라 심볼릭 링크는 열지 않는다. |
| ReapTryLock | `durable.rs:235–237` | 대기 없이 배타 잠금을 시도한다. 바쁘면 보존한다. |
| ReapCheck | `durable.rs:238–249` | 잠금 안에서 같은 inode, 7일 초과 mtime, 같은 키의 `.json`·`.pending` 부재를 확인한다. 읽기 오류는 보존한다. |
| ReapUnlink | `durable.rs:250,225–227` | unlink한 뒤 부모 디렉터리를 fsync한다. 함수가 끝나면 fd가 닫힌다. |

## 진입점 전수

| 호출 위치 | 동작 | 진입점 |
| --- | --- | --- |
| `grant_store.rs:83` | `FileGrantStore::load_all` 부팅 복원 직전 1회 | `reap_orphan_sidecars` (부팅 정리) |
| `boot_grants.rs:40` | 부팅 `prepare` → `load` → `load_all` | 부팅 정리의 유일한 호출 경로 |
| `consent.rs:278` | `ConsentStore::load` | `read_stable` (공유 읽기) |
| `consent/settlement.rs:188` | `inventory_keys`의 pending 후보 확인 | `read_stable` (공유 읽기) |
| `consent/settlement.rs:201` | `load_each`의 스냅숏 읽기 | `read_stable` (공유 읽기) |
| `consent.rs:337` | `question`의 생성·갱신 | `change` (배타 갱신) |
| `consent.rs:574` | `update`의 갱신 | `change` (배타 갱신) |
| `grant_store.rs:175` | `FileGrantStore::save` | `change` (배타 갱신) |
| `grant_store.rs:91` | `FileGrantStore::load_all` | `read`, 잠금 없는 기존 직접 읽기 |
| `grant_store.rs:155` | `FileGrantStore::load` | `read`, 잠금 없는 기존 직접 읽기 |
| `durable.rs:293,316` | 공유 잠금 경로 및 배타 잠금 안의 기존 값 읽기 | `read` |

## 시험 증거

- 범주 ① `durable_sidecar_replaced_while_waiting_serializes_snapshot_access`. 채널로
  대기자가 연 fd와 교체 순서를 맞춘다. 같은 시험에서 읽기와 쓰기가 새 inode에서
  게시된 값을 사용하는지 검사한다. 수정 전 `660d502ecebed00719a4aeebb88835252cc4b1d4`
  GCP 시험이 rc=101로 종료됐고, 공유 읽기가 `current` 대신 `old`를 반환했다.
- 범주 ① `grant_boot_restoration_reaps_only_stale_unlocked_orphan_lock_sidecars`.
  부팅 복원 한 번에 8일 지난 고아 sidecar 하나만 사라진다. 같은 시각의 잠긴 sidecar,
  JSON 짝, pending 짝과 최근 sidecar는 남는다. 수정 전에는 고아가 남아 실패한다.
- 범주 ⑥ `HerdrDurableLock.cfg`, `HerdrDurableLockBefore.cfg`,
  `HerdrDurableLockReapUnlocked.cfg`. TLC 안전성 검증과 두 반례를 위에 기록했다.

<!-- doc-path-refs: removed src/services/session_host/herdr/policy/consent.rs src/services/session_host/herdr/policy/consent/settlement.rs -->
