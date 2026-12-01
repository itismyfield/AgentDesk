# 클러스터 리더의 대행과 반환 (#8509)

기준 코드 `8267227b0d561b34f6022aa2898156a0a74dc03d`. P는 선호 노드, A는 대행, B는 세 번째 자격 노드다. 기준판에서 A가 살아 있는 동안 복귀한 P는 계속 경합에서 진다. `Before`의 기대 RED는 `PreferredReturns`다. `After`는 조각 2·3의 설계이며, TLC는 8,822개 상태에서 안전 규칙과 두 활성 속성을 모두 통과했다. [모델](ClusterLeader.tla) · [재시작 차트](cluster-leader.chart.mmd)

## 코드 진입점과 값 범위

아래 줄 번호는 모두 기준 커밋에 고정했다. 표에서 `NR`은 `src/services/cluster/node_registry.rs`, `PG`는 `src/db/postgres/advisory_lock.rs`, `CAP`은 `src/services/cluster/intake_worker_capabilities.rs`, `REG`는 `src/server/worker_registry/registry.rs`, `SRV`는 `src/server/mod.rs`다. P·A·B, 부팅 2회, heartbeat 간격 3세대, 노드당 작업 1개는 아래 코드 입력의 유한 대표값이다.

| 변수 또는 판정 | 값을 만드는 코드 진입점 (file:line) | 모델에서 읽는 값 |
|---|---|---|
| 경쟁 노드와 자격 | `SRV:318` → `NR:124`, `NR:139`, `NR:716–735`에서 설정 ID, 환경 ID, hostname-pid 순으로 ID 결정. `NR:116–122,148–160,323–324`에서 Hub 및 토큰 있는 Auto만 시도 | 자격 있는 서로 다른 ID 셋을 P/A/B로 치환한다. Runner·토큰 없는 Auto는 시도가 없다. 클러스터가 꺼졌거나 풀이 없으면 단일 노드로 빠진다(`NR:129–136`). |
| `holder`, `active` | 부팅 `NR:150–180`, 반복 tick `NR:336–369`. 같은 lock ID `NR:14,162,351`, 전용 세션 `PG:61–66,122–146`, keepalive·명시 해제 `PG:150–164`. 플래그의 생산 쓰기는 `NR:180,341,362`, 읽기는 `NR:52–53,81,348,370` | lock은 free 또는 한 ID, 노드별 플래그는 `n ∈ active`. 획득은 소유·입장을 함께 연다. 계획 drain은 입장만 닫고 강제 상실은 세션과 입장을 내려놓는다. 기준의 성공한 보유자 tick은 `SELECT 1` 뒤 보유를 계속한다. |
| `up`, `boot`, `row.boot` | `NR:199–216,240–252,330–342` 부팅·주기 등록과 세션 소멸, `NR:521–523,543,549–553,564` 프로세스 시작 시각 upsert, `PG:52–53` 세션 종료 시 lock 해제 | P 실행/정지, 첫 부팅/재부팅 한 번. 정지는 P의 작업과 세션을 끝내지만 PG 행은 남는다. 재부팅은 같은 ID의 새 시작 시각을 만들고 다음 성공한 등록이 행에 반영한다. |
| `row.waiting`, `row.fresh` | 부팅 결과 `NR:159–172`, tick 결과 `NR:349–368`의 Some/None/Err. 등록 `NR:201–216,375–389,541–553`, offline 전환 `NR:497–502`. capability 재생성과 전체 교체 `CAP:181–209,368–387` | 기준에는 리더 대기 광고가 없다. 설계에서 자기 자신이 선호인 P만 자격 있는 직전 시도 `Ok(None)`을 광고한다. 성공·오류는 false. 설계의 fresh는 online이고 PG 시각으로 2 interval 이내다. 미등록·offline·오래된 행은 같은 비적격 관측이다. refresh의 `updated_at`은 heartbeat를 전진시키지 않는다. |
| `delta`, `samples` | `NR:321–322,331–336` 주기, `NR:543,552–553,759–760`의 `(started_at, last_heartbeat_at)` 비교. 등록 실패는 `NR:388` | PG 시각 차를 독자의 직전 표본에 상대화했다. 0은 재조회, 1·2는 같은 부팅에서 2 interval 이내 전진, 3은 첫 관측·부팅 교체·간격 초과다. 첫 유효 표본은 1, 재조회는 그대로, 다음 유효 전진에서 2가 된다. 부팅이 바뀌거나 간격이 길면 1부터, 비적격 행·조회 오류는 0부터 다시 센다. 보유자 교체도 0으로 초기화한다. |
| `unit[n]`, `Work(n)` | `REG:101–108,126,158–175,203,217,236,252,262,335,421,527–552`의 PolicyTick과 Tokio 8개(GithubSync, RateLimitSync, MaintenanceScheduler, MessageOutbox, DelegationResultCards, ScheduledMessages, DmReplyRetry, RoutineRuntime). Kakao는 클러스터에서 제외(`REG:281–295`). 별도 경로는 claim 재할당 `NR:233–238,443–478`, 보존 batch `src/services/cluster/machine_resources/store.rs:66–87,107` | 노드별 대표 단위 0/1. 입장 뒤 시작, 완료 때 0. 계획 반환에서는 새 단위를 막고 현재 단위는 끝낸다. 동일 task에서 await하는 유지보수(`NR:408–423`)는 unlock과 직렬이다. node-join·주기 wake는 SKIP LOCKED 행 작업(`NR:221`, `src/services/dispatches/outbox_queue.rs:447`, `src/services/dispatches/wait_queue.rs:31`)이다. |
| `Hook(n)`, 강제 상실 단위 | `SRV:55,69–79,689–691,738,751–758,792–802`, `src/engine/mod.rs:232–243,419,465–467`. 상실 인지 `NR:337–342`, supervisor 취소 `REG:552–570` | 평상시 idle/work/hook. 5초가 지나 호출자가 돌아와도 blocking 훅의 guard는 남을 수 있다. 같은 단위에서 work → hook → idle로 구분한다. lostWork/lostHook은 강제 상실 시점에 이미 있던 단위의 이력 표시다. 그 단위의 종료로 면제가 끝나며 다음 작업에 상속되지 않는다. |
| `phase` | `NR:337–362`의 lease 유무·active, `REG:527–552`의 실행 중 단위, `NR:321,331–336,411–413`의 tick·경과시간, `PG:158–164`의 소비형 unlock | lead(입장 가능 또는 획득 전), drain(보유·입장 닫힘), cooldown(같은 보유자 입장 재개), lost(비계획 세션 상실), returnedByA/B(자발적으로 놓은 직전 보유자). 기준에 계획 반환 분기는 없다. 설계의 60초 상한과 10분 재시도 대기는 각각 만료 사건 하나로 접었다. |

입장 대기와 종료 표시는 `src/server/worker_registry/status.rs:210–225,233–245`, PolicyTick의 시작·주기 fence는 `SRV:429–437,450–469`에 있다. Tokio 8개의 단위 사이 대기는 `SRV:1410,2358–2360,2432`, `src/server/rate_limit_sync.rs:67`, `src/server/maintenance/mod.rs:420`, `src/server/outbox_worker.rs:23,36`, `src/services/agents/delegation.rs:303`, `src/services/scheduled_messages.rs:68,80`에 대응한다. 모델은 각 워커에서 같은 입장·완료 경계를 추출한다.

`Before`에는 자발적 unlock이나 대기 광고가 도달하지 않는다. `After`는 부팅과 재시도에 같은 자제 조건을 적용하고, P 행 조회 오류면 획득을 시도한다. 반환 직전에도 P의 신선한 대기를 확인한다. P가 사라지면 A는 lock을 보존한 채 재개한다. drain 중 작업이 기한을 넘기면 재개 후 cooldown을 거친다.

## TLC가 검사한 계약

| 종류 | 규칙 | 관측하는 실패 |
|---|---|---|
| INVARIANT | `NoWorkOverlap` | 강제 상실에서 넘어온 단위를 제외하고 서로 다른 노드에 동시에 진행 작업·훅이 있다. |
| INVARIANT | `TwoBeatsBeforeDrain` | drain 진입 시점의 같은 부팅 유효 표본이 2개보다 적다. |
| INVARIANT | `UnlockAfterWork` | 자발적으로 unlock한 직전 보유자에게 작업이나 훅이 남았다. 이전 강제 상실에서 남은 단위까지 검사한다. 다음 노드의 작업 시작 전에도 검출한다. |
| PROPERTY | `PreferredReturns` | P가 계속 살아 있고 PG·표본 읽기가 안정되며 진행 단위가 기한 안에 끝나는 구간에서 P가 결국 계속 보유하는 데 실패한다. |
| PROPERTY | `StoppedFailsOver` | P가 계속 정지하고 추가 강제 상실이 끝난 구간에서 자격 노드 A/B가 결국 계속 보유하는 데 실패한다. |

`Spec`은 계속 가능한 tick·획득·작업 종료·stale 판정·반환에 약한 공정성을 둔다. 제때 전진한 표본을 읽을 기회가 반복되면 독자가 그중 하나를 본다는 강한 공정성도 둔다. 잠깐씩만 비는 lock을 P에게 예약하는 공정성은 없다. 그래서 `NoDefer`의 획득 경쟁이 실제 반례로 남는다. 재시작, 네트워크 실패, drain 기한 초과를 공정성으로 강제하지 않는다.

## 결과와 반례

```text
ok   cluster-leader/ClusterLeaderAfter.cfg runs=3 5.2s broken=-
ok   cluster-leader/ClusterLeaderBefore.cfg runs=3 3.5s broken=PreferredReturns
ok   cluster-leader/ClusterLeaderHookLeak.cfg runs=5 6.5s broken=NoWorkOverlap,UnlockAfterWork
ok   cluster-leader/ClusterLeaderNoDefer.cfg runs=3 4.3s broken=PreferredReturns
ok   cluster-leader/ClusterLeaderNoDrain.cfg runs=5 7.1s broken=NoWorkOverlap,UnlockAfterWork
ok   cluster-leader/ClusterLeaderOneBeat.cfg runs=4 4.3s broken=TwoBeatsBeforeDrain
PASS: 6/6 configs; elapsed 16.6s.
```

TLC 1.7.4, 설정당 한도 300초. 같은 cfg의 각 PROPERTY를 단독 실행해 이름을 대조했다. `After`를 그대로 실행한 TLC의 결과 줄은 `65169 states generated, 8822 distinct states found, 0 states left on queue.`다. 안전 반례는 규칙별 단독 BFS의 첫 위반, 활성 반례는 TLC의 반복 경로다. 상태 1은 초기 상태다.

| cfg | 반례 경로 |
|---|---|
| Before | 2 A 획득 → 3 P가 경합 결과를 등록하나 대기 광고 없음 → 4 A 작업 시작 → 작업 종료로 상태 3 복귀. A의 keepalive가 성공하는 동안 자발적 반환이 없다. |
| NoDefer | B가 두 표본을 확보한 뒤 9 drain → 10 unlock → 11 B 재획득. 15에서 상태 5로 돌아가며 P가 계속 밀린다. 재시작 차트에 B의 선행 시도 한 번을 추가한 별도 검사에서도 12 A unlock → 13 B 획득이 가능했다. 같은 시도는 After에서 불가능했다. |
| NoDrain | 6 A 작업 시작 → 7 drain → 8 작업이 남은 채 unlock(`UnlockAfterWork`) → 9 P 획득 → 10 P 작업 시작(`NoWorkOverlap`). |
| HookLeak | 7 drain → 8 호출자 timeout, 훅 잔존 → 9 unlock(`UnlockAfterWork`) → 10 P 획득 → 11 P 작업 시작(`NoWorkOverlap`). |
| OneBeat | 2 A 획득 → 3 P의 첫 대기 등록 → 4 첫 표본만 읽고 drain(`TwoBeatsBeforeDrain`). |

`StoppedFailsOver`는 여섯 cfg에서 모두 통과했다. 별도로 정지한 P 행의 stale 전이만 끈 사본에서는 B 획득 → P 대기 광고 → P 정지 → B 세션 강제 상실 뒤 A/B가 계속 자제해 TLC가 exit 13을 냈다.

기준판의 DB 경로도 임시 PostgreSQL에서 확인했다. 전용 세션으로 P가 lock 7801100을 잡고 종료하자 A의 다음 시도가 성공했다. A의 `SELECT 1` 세 번이 모두 성공했고, 사이에 끼운 P의 세 차례 획득은 모두 false였다. A 세션 종료 직후에는 P가 획득했다. 이 실측은 `PG:131,151`의 SQL 재생이다. 설계안과 변형의 반례는 모델에서 실행했다. 모델은 permit의 메모리 순서, 세션 단절부터 keepalive 감지까지의 겹침, heartbeat task panic, 실제 벽시계 지연을 검증하지 않는다.

## 배포 후 운영 관측

1. P·A·B를 포함한 **모든 자격 노드**를 새 판으로 올린 뒤 같은 `cluster.preferred_leader`에 재부팅해도 유지되는 P의 ID를 적용한다. 혼합 배포에서도 PG lock은 하나다. 옛 P는 대기를 광고하지 않고 옛 A는 반환하지 않는다. 옛 B는 반환 순간에 가로채고 계속 보유할 수 있다.
2. P가 리더이고 waiting이 꺼진 상태에서 P를 한 번 재시작한다. P 세션이 해제된 뒤 A의 다음 성공 tick에서 기존 `[cluster] acquired leader advisory lock via failover` 로그와 `instance_id=A`, 설계의 `preferred=false`를 확인한다.
3. 복귀한 P의 같은 `started_at`에서 `last_heartbeat_at`이 전진하는 대기 표본 두 개를 대조한다. 같은 heartbeat 재조회나 capability refresh는 한 표본이다. A의 **양보 시작** 후 새 입장이 닫히고, 남은 단위와 잔존 훅이 끝난 후 **양보 완료**가 한 번 기록되는지 확인한다.
4. 같은 반환에 대해 **A 대행 획득 → A 양보 시작 → A 양보 완료 → P 획득** 순서와 최종 `instance_id=P, preferred=true`를 대조한다. B의 중간 획득은 실패 판정이다. P가 중간에 사라진 시도는 A의 lock 유지·입장 재개로 식별한다. 이 절은 조각 1–3 배포 후의 관측 절차이며 이번 실행에는 운영 재시작이 포함되지 않았다.

## 재현

저장소 루트에서 모델 커밋만 선택해 전체 계약을 다시 돌릴 수 있다.

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar JAVA=/opt/homebrew/opt/openjdk/bin/java
python3 scripts/ci/statecharts_tlc.py --base 8267227b0d561b34f6022aa2898156a0a74dc03d --head HEAD --jobs 2
```

차트는 같은 모델의 `RestartDrill` 경로를 출력한다. 28개 상태와 53개 전이를 운영자가 구분할 13개 상태와 13개 화살표로 묶었다. 같은 표시 안에서의 재조회·획득 자제·중간 heartbeat는 생략된다. 전체 cfg에서는 B 경쟁, 실패, drain 취소도 탐색한다.

```sh
cd docs/statecharts/cluster-leader
chart_tmp=$(mktemp -d)
cat > "$chart_tmp/restart.cfg" <<'CFG'
INIT Init
NEXT RestartDrill
CONSTANT Variant = "After"
INVARIANT TypeOK NoWorkOverlap TwoBeatsBeforeDrain UnlockAfterWork
CFG
~/.claude/skills/statechart/scripts/statechart ClusterLeader.tla \
  --config "$chart_tmp/restart.cfg" --view cluster-leader.view.mjs --out "$chart_tmp/chart"
```
