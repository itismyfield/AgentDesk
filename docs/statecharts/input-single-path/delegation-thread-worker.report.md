# 같은 정체성 스레드 워커 (#8540 묶음 2)

기준 코드: `8715b7a4ce` 위의 묶음 2 변경. 모델: `DelegationThreadWorker.tla`.

`delegation: true`이고 `from_agent_id`가 받는 agent와 같으면 자기 채널 큐 대신 자식 스레드 하나를 연다.

```mermaid
stateDiagram-v2
    [*] --> Placed: Place / 스레드 생성 → 대상 기록 커밋
    Placed --> Placed: Retry / 같은 origin, 기록된 스레드 재사용
    Placed --> Accepted: Start / 첫 입력 1회
    Accepted --> Running: Run
    Running --> Running: WorkerDelegates / 403 거절
    Running --> Done: Finish
    Accepted --> Cancelled: Stop / 자식만
    Running --> Cancelled: Stop / 자식만
    Done --> Reported: Card / 결과 카드 1장
    Cancelled --> Reported: Card / 결과 카드 1장
```

| 모델 전이 | 코드 | 진입점 |
|---|---|---|
| Place | `src/services/discord/agent_handoff/thread_worker.rs` `ThreadWorkerHandoff::start`, 기록 `src/services/agents/delegation.rs` `record_target` | `POST /api/agents/{id}/handoff` → `src/server/routes/agents.rs` `agent_handoff` |
| Retry | `src/services/agents/delegation/thread_worker.rs` `reuse_thread_worker` | 같은 `origin_id`의 같은 요청 |
| Start | `src/services/discord/agent_handoff/thread_worker.rs` `ThreadWorkerHandoff::start`의 `HttpStart::start` | 기록 커밋 뒤에만 도달 |
| Run · Finish | 기존 스레드 턴 경로 (변경 없음) | 자식 스레드의 actor |
| Stop | `src/services/discord/delegation_card.rs` `Loopback::stop`, 권한 `src/services/agents/delegation.rs` `Actor::for_card_click` | 수락 카드 `[중단]` |
| WorkerDelegates | `src/server/routes/agents_turn_target.rs` `delegation_worker` | 워커가 부른 handoff → `src/server/routes/agents.rs` `agent_handoff` |
| Card | `src/services/agents/delegation.rs` `publish_result_cards` (변경 없음) | 결과 카드 루프 |

| cfg | 바꾼 동작 | 기대 |
|---|---|---|
| DelegationThreadWorkerFixed | 없음 | 위반 없음, 수락한 워커는 결과 카드에 도달 |
| DelegationThreadWorkerStartBeforeRecord | 대상 기록 전에 시작 | `OneWorker` 반례 |
| DelegationThreadWorkerStopParent | 중단이 부모까지 끊음 | `ParentUntouched` 반례 |
| DelegationThreadWorkerRecursive | 워커의 위임을 받음 | `NoNestedDelegation` 반례 |

모델 밖: 스레드 생성과 기록 커밋 사이에 프로세스가 죽으면 빈 스레드 하나가 남고 재시도가 새 스레드를 연다. 첫 입력은 커밋 뒤에만 나가므로 두 번 실행되지 않는다.

워커의 위임은 요청 채널로 가린다. 요청 채널이 기록된 워커 스레드이거나, 요청 채널은 쉬는데 같은 agent의 워커가 실행 중이면 403이다. 요청 채널 자신의 턴이 실행 중이면 비서의 새 위임으로 보고 받는다. 부모와 워커가 함께 실행 중일 때 워커가 부모 채널을 적은 요청은 본문만으로 구별할 수 없어 받으며, 모델은 이 경우를 다루지 않는다.

## 배포 후 실물 확인 절차 (미실행)

실제 모델 턴은 Sonnet만 쓴다. `secretary_channels`에 등록한 시험용 채널에서 각각 한 번 요청한다.

1. 전문 agent가 맞는 요청 하나를 대상 지정 없이 보낸다. 다른 agent 채널로 위임되는지 본다.
2. 맞는 전문 agent가 없는 요청 하나를 보낸다. 같은 agent의 새 자식 스레드에서 실행되는지 본다.
3. 두 경우 모두 요청·수락 카드·결과 카드의 메시지 ID와 시각, 카드의 워커 링크, 워커 턴의 모델을 기록한다. 카드는 각각 한 장이어야 한다.
4. 2번을 한 번 더 보내 실행 중에 `[상태]`와 `[중단]`을 채널 소유자가 누른다. 자식 턴만 끝나고 부모 채널의 진행 턴과 대기 입력이 그대로인지 본다.
5. 워커 스레드 안에서 다시 위임하게 한다. 403 `delegation_worker_cannot_delegate`가 나와야 한다.
