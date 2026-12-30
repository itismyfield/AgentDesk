# API 불편 신고의 저장과 발행

[상태 차트](ApiFriction.chart.mmd) · [#12573](https://github.com/itismyfield/AgentDesk/issues/12573) · [#12963](https://github.com/itismyfield/AgentDesk/issues/12963)

[신고 명령](../../source-of-truth.md#api-friction-reports)을 한 번 실행할 때마다 아래 순서로 처리한다. 답변과 복구 기록은 신고를 만들지 않는다. 같은 턴에서 경로와 불편 유형이 같으면 한 건으로 남고, 다른 턴에서 같은 조합으로 신고하면 이슈 주소를 공유한다.

| 전이 | 조건과 결과 | 코드 위치 |
|---|---|---|
| T1 | CLI가 상속받은 실행 식별자를 붙여 신고를 보낸다. | `src/cli/client/transport.rs:79`, `src/server/routes/domains/runtime.rs:95` |
| T2 | 잘못된 JSON, 누락되거나 빈 필수 값, 허용하지 않은 칸은 이유와 함께 거절한다. | `src/server/routes/api_friction.rs:38`, `src/services/api_friction/mod.rs:21,38` |
| T3 | 경로·유형·요약을 확인하고 긴 값을 줄인다. | `src/services/api_friction/mod.rs:31,52` |
| T4 | 현재 실행과 일치하는 열린 세션과 진행 중인 대화 턴이 있어야 한다. | `src/server/routes/api_friction.rs:41,48,86,120–125` |
| T5 | 실제 채널과 현재 입력으로 턴을 식별한다. 결정 카드·iMessage·API 입력으로 시작한 대화도 포함한다. | `src/server/routes/api_friction.rs:118,130` |
| T6 | 연결된 에이전트가 없으면 400, 연결 조회 중 DB 오류가 나면 503을 돌려준다. | `src/server/routes/api_friction.rs:61,71–72` |
| T7 | 부모 채널은 에이전트를 찾을 때 쓰고, 스레드에서 받은 신고에는 그 스레드를 기록한다. | `src/server/routes/api_friction.rs:60,73–76` |
| T8 | 턴과 정규화한 경로·유형으로 이벤트를 넣는다. 커밋할 때 PostgreSQL이 알린다. | `src/services/api_friction/mod.rs:80,87,96,117` |
| T9 | 같은 이벤트 키가 있으면 다시 저장하거나 알리지 않는다. | `src/services/api_friction/mod.rs:95,112` |
| T10 | 주소가 있으면 다시 발행하지 않는다. 결정 시각까지의 과거 신고를 기존 이슈에 연결한다. | `src/services/api_friction/issues.rs:137`, `migrations/postgres/20261230203000_reported_api_friction.sql:1` |
| T11 | 대표 서버가 알림을 받아 주소 없는 유형을 조회한다. | `src/server/maintenance_tick.rs:75`, `src/services/api_friction/issues.rs:137` |
| T12 | 공개할 내용을 가리고 같은 유형의 행을 트랜잭션에서 선점한다. | `src/services/api_friction/issues.rs:48,91,168,257` |
| T13 | 잠금 대기 중 주소가 생겼으면 발행을 건너뛴다. | `src/services/api_friction/issues.rs:66,105` |
| T14 | GitHub 오류를 남긴다. 주소 없는 신고는 다음 집계 대상이다. | `src/services/api_friction/issues.rs:75,137`, `src/server/maintenance_tick/slo.rs:6` |
| T15 | 성공한 번호와 주소를 같은 행에 저장하고 잠금을 푼다. | `src/services/api_friction/issues.rs:75,87` |
| T16 | 대표 서버 교체와 정기 집계 때 미발행 신고를 확인한다. | `src/server/maintenance_tick/slo.rs:6,26` |

GitHub가 이슈를 만든 뒤 응답이 유실되거나 주소를 기록하기 전에 서버가 중단되면 다음 집계에서 중복 발행할 수 있다. 저장된 주소로 확인할 수 있는 재전달과 동시 처리만 중복 방지 대상이다.
