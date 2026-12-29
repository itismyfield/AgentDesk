# 프로젝트의 숫자 목표 점검

한 목표의 시작과 일감 완료 네 번, 목표 변경 한 번을 탐색한다. 시작은 완료 번호 0이고, 측정값 0은 측정 실패를 나타내는 모델 전용 기호다. 제품은 측정 실패를 빈 값과 이유로 남긴다. 한 완료와 목표 버전 안에서 담당자의 첫 판단과 결정 글의 수를 센다. 다른 회사의 반대 뒤 재검토는 별도 전이다.

| 전이 | 구현 |
|---|---|
| Init, Recheck | src/db/projects/events.rs:125, src/services/project_engine/rules.rs:309 |
| Measure | src/db/projects/evals.rs:603, src/db/projects/evals.rs:507 |
| Review | src/services/project_engine/rules.rs:415, src/services/project_engine/rules.rs:488 |
| Accept, More | src/services/chat/decisions/project.rs:622, src/db/projects/evals.rs:510 |
| Other | src/services/chat/decisions/project.rs:652, src/services/project_engine/rules.rs:368 |
| Disagree | src/services/chat/decisions/project.rs:615 |
| Ask | src/services/chat/decisions/project.rs:758, src/services/chat/decisions/project.rs:787 |
| Close, Keep | src/services/project_engine/rules.rs:265, src/services/project_engine/rules.rs:245 |
| Change | src/db/projects/mod.rs:209, src/db/projects/mod.rs:617 |
| Late | src/services/chat/decisions/project.rs:118, src/services/project_engine/rules.rs:235 |
| Finish | src/db/projects/runs.rs:475, src/services/project_engine/rules.rs:309 |
| Complete | src/services/project_engine/planner.rs:352 |
| StopResume | src/db/projects/control.rs:30, src/db/projects/control.rs:66, src/services/project_engine/rules.rs:226 |
| Restart | src/db/projects/events.rs:125, src/services/project_engine/rules.rs:292, src/services/chat/decisions/project.rs:778 |

TLC 2.19가 상태 3,218개를 생성하고 서로 다른 상태 952개를 확인했다. 최대 깊이 23에서 남은 상태는 0개였다. NoFalseDone, Once, UserOnly, Bound 위반은 없었다. 중단은 동작을 막고 재시작은 기록을 보존한다. 저장소와 외부 채널 사이의 실제 전달, 여러 목표를 묶는 방식과 토큰 검사는 이 유한 모델이 다루지 않는다.
