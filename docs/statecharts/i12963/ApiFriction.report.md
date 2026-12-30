# API 불편 신고의 저장과 발행

[상태 차트](ApiFriction.chart.mmd) · [#12963](https://github.com/itismyfield/AgentDesk/issues/12963)

차트는 신고 한 줄을 따라간다. 한 답변에 잘못된 줄과 유효한 줄이 있으면 각각 판정한다. 턴과 신고 유형이 같으면 이벤트 한 건을 유지하고 다른 턴에서도 같은 경로와 불편 유형의 조합이면 이슈 주소를 공유한다.

| 전이 | 조건과 결과 | 코드 위치 |
|---|---|---|
| T1 | Claude·Codex 화면은 확정된 실행 범위에서 답과 도구 오류가 아닌 assistant 글을 읽는다. 전달 영수증 방식은 확정한 본문을 읽는다. | `src/services/chat/finish/native_completion.rs:609`, `src/services/chat/answer/agy/projection.rs:342` |
| T2 | 화면의 현재 입력이 바뀌어도 소유한 실행은 저장한다. 별도 입력으로 끝난 Claude 실행은 대화와 함께 저장한다. | `src/services/chat/finish/native_completion.rs:348,439,685` |
| T3 | 미완료 영수증 또는 기록한 전송을 복구한다. | `src/services/chat/finish/native_effects.rs:611`, `src/services/chat/answer/agy/replay.rs:486` |
| T4 | 원본 구간과 요약값이 맞으면 같은 턴으로 다시 처리한다. | `src/services/chat/finish/native_completion.rs:575`, `src/services/chat/answer/agy/projection.rs:258` |
| T5 | 원본이 바뀌거나 검증할 수 없으면 그 구간에서 새 신고를 만들지 않는다. | `src/services/chat/finish/native_completion.rs:581,589,685` |
| T6 | JSON 또는 필수 값이 틀리면 줄을 남기고 저장 단계에서 경고한다. | `src/services/api_friction/mod.rs:40,215` |
| T7 | 경로·유형·요약을 확인한다. 긴 값은 줄인다. | `src/services/api_friction/mod.rs:72,150,168` |
| T8 | 턴과 정규화한 경로·유형으로 이벤트를 넣는다. 커밋할 때 PostgreSQL이 알린다. | `src/services/api_friction/mod.rs:215,240`, `src/services/chat/answer/agy/projection.rs:483,498` |
| T9 | 같은 이벤트 키가 있으면 다시 저장하거나 알리지 않는다. | `src/services/api_friction/mod.rs:224,239`, `src/db/session_transcripts.rs:272` |
| T10 | 주소가 있으면 다시 발행하지 않는다. 결정 시각까지의 과거 신고를 기존 이슈에 연결한다. | `src/services/api_friction/issues.rs:137`, `migrations/postgres/20261230203000_reported_api_friction.sql:1` |
| T11 | 대표 서버가 알림을 받아 주소 없는 유형을 조회한다. | `src/server/maintenance_tick.rs:75`, `src/services/api_friction/issues.rs:137` |
| T12 | 공개할 내용을 가리고 같은 유형의 행을 트랜잭션에서 선점한다. | `src/services/api_friction/issues.rs:48,91,168,257` |
| T13 | 잠금 대기 중 주소가 생겼으면 발행을 건너뛴다. | `src/services/api_friction/issues.rs:66,105` |
| T14 | GitHub 오류를 남긴다. 주소 없는 신고는 다음 집계 대상이다. | `src/services/api_friction/issues.rs:75,137`, `src/server/maintenance_tick/slo.rs:6` |
| T15 | 성공한 번호와 주소를 같은 행에 저장하고 잠금을 푼다. | `src/services/api_friction/issues.rs:75,87` |
| T16 | 대표 서버 교체와 정기 집계 때 미발행 신고를 확인한다. | `src/server/maintenance_tick/slo.rs:6,26` |

GitHub가 이슈를 만든 뒤 응답이 유실되거나 주소를 기록하기 전에 서버가 중단되면 다음 집계에서 중복 발행할 수 있다. 저장된 주소로 확인할 수 있는 재전달과 동시 처리만 중복 방지 대상이다.
