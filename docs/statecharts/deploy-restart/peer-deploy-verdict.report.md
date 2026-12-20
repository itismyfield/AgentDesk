# Peer 배포 검증 (#8522)

```mermaid
stateDiagram-v2
    state "배포 증거 수집" as Probe
    state "일반 readiness" as Ready
    state "keep-new 재판정" as Keep
    state "marker·SHA·health 확인" as Gate
    state "검증 완료" as Done
    state "재조회 대기" as Retry
    state "검증 실패" as Fail

    [*] --> Probe: 유효한 대기 설정
    [*] --> Fail: 잘못된 대기 설정
    Probe --> Ready: 현재 probe의 정책 적용
    Ready --> Gate: 통과 또는 body 부재
    Ready --> Keep: body가 일반 판정을 통과하지 못함
    Keep --> Gate: keep-new 결과 반영
    Gate --> Done: success marker와 목표 SHA 일치 및 health 통과
    Gate --> Fail: failure marker 또는 success marker와 확정 SHA 불일치
    Gate --> Fail: 기한 만료 및 해당 시 차단 사유 계산
    Gate --> Retry: 기한이 남은 미확정 판정
    Retry --> Probe: 새 증거 조회
```

- probe는 같은 배포 로그에서 marker, health port, reader 목록, smoke 목록, keep-new 기준선을 읽는다. 이어 manifest SHA와 로그에 기록된 포트의 현재 health body를 읽는다. 일반 readiness, keep-new, timeout 설명은 그 probe의 body와 검증한 두 목록을 공유한다.
- 빈 목록과 누락·잘못된 목록은 각각 면제 0개다. `too_many_readers`에는 두 목록의 합집합을, `boundary_pending`에는 smoke 목록을 적용한다. 다음 probe에서 목록과 body를 다시 얻는다.
- keep-new에는 비어 있지 않은 `kept:` 기준선과 serving degraded body가 필요하다. 남아 있는 모든 차단 사유가 기준선 항목과 정확히 일치해야 한다. 최종 통과에는 일반 readiness 또는 keep-new 통과와 함께 success marker 및 목표 SHA 일치가 필요하다.

## 전이와 코드

| 전이 | 코드 좌표 |
|---|---|
| 진입 → 수집 / 실패 | `scripts/lib/deploy_peer_verdict.sh:179`, `:190`, `:196`, `:214` |
| 수집 → 일반 readiness | `scripts/lib/deploy_peer_verdict.sh:35` 로그, `:72` manifest, `:95` HTTP, `:216` 수집 결과, `:235` 정책 적용 |
| 일반 readiness → 확인 / keep-new | `scripts/lib/deploy_peer_verdict.sh:238`, `:242` |
| keep-new → 확인 | `scripts/lib/deploy_preexisting_degraded.sh:52` 기준선, `:15` serving, `:24` 정확 일치, `scripts/lib/deploy_peer_verdict.sh:243` 결과 반영 |
| 확인 → 완료 | `scripts/lib/deploy_peer_verdict.sh:246` |
| 확인 → 실패 | `scripts/lib/deploy_peer_verdict.sh:256` failure marker, `:263` SHA 불일치, `:272` timeout, `:279` 차단 사유 |
| 확인 → 재조회 대기 → 수집 | `scripts/lib/deploy_peer_verdict.sh:289`, `:294`, `:214` |

## 운영 진입점 전수표

| 진입 | 호출 경로 |
|---|---|
| 스키마 변경 전 peer 선행 | `scripts/deploy-release.sh` → `scripts/lib/deploy_schema_order.sh`의 `_prepare_release_migrations` → `_run_schema_peers_first` → `scripts/lib/deploy_peers.sh`의 `_deploy_to_all_peers` |
| 일반 클러스터 마무리 | `scripts/deploy-release.sh` → `scripts/lib/deploy_smoke_order.sh`의 `_finish_cluster_stage_with_smoke` → `scripts/lib/deploy_schema_order.sh`의 `_finish_cluster_stage` → `scripts/lib/deploy_peers.sh`의 `_deploy_to_all_peers` |
| 두 경로의 공통 직접 호출 | `scripts/lib/deploy_peers.sh`의 `_deploy_to_all_peers` → `_deploy_to_one_peer` → `scripts/lib/deploy_peer_verdict.sh`의 `_wait_for_peer_deploy_verdict` → `_probe_peer_deploy_state` |

회귀 시험의 `old-reader` 행은 success marker와 목표 SHA가 일치하며 기준선이 `none`이다. 일반 readiness의 reader 적용이 빠지면 차단 사유가 남고 keep-new는 기준선 검사에서 거절하므로, 행의 성공 조건을 충족할 수 없다.
