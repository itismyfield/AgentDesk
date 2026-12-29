# 프로젝트의 숫자 목표 점검

한 목표의 시작부터 완료 네 번까지 추적한다. 다른 목표는 사용자 답을 기다리다가 삭제될 수 있다. 그 선택은 첫 목표의 버전과 열린 글에 영향을 주지 않는다. 단계 정의 저장과 목표 변경을 한 번씩 허용한다. 정의를 저장하면 앞서 잰 값과 더 한 횟수를 유지한다. 사용자가 목표를 바꾸면 두 값을 초기화한다.

시작은 완료 번호 0이다. 모델의 측정 입력 0은 측정 실패를 나타내며 이때 앞서 잰 값이 있어도 완료로 넘어가지 않는다. 답을 기다리는 동안 새 일감이 끝나면 새 완료가 남아 있다가 글이 닫힌 후 다시 측정된다. 멈춘 동안 이미 시작한 턴의 답은 받을 수 있다. 다음 측정과 글 게시에는 재개가 필요하다.

| 전이 | 구현 |
|---|---|
| Init, Recheck | src/db/projects/events.rs:125, src/services/project_engine/rules.rs:340 |
| Measure | src/db/projects/evals.rs:604, src/db/projects/evals.rs:507 |
| Review | src/services/project_engine/rules.rs:429, src/services/project_engine/rules.rs:504 |
| Accept, More | src/services/chat/decisions/project.rs:630, src/db/projects/evals.rs:510 |
| Cancel | src/services/project_engine/rules.rs:348 |
| Other | src/services/chat/decisions/project.rs:660, src/services/project_engine/rules.rs:384 |
| Disagree, Propose | src/services/chat/decisions/project.rs:625, src/services/chat/decisions/project.rs:576 |
| Reject, Ask | src/services/chat/decisions/project.rs:798, src/services/chat/decisions/project.rs:814 |
| Close, Keep | src/services/project_engine/rules.rs:265, src/services/project_engine/rules.rs:244 |
| SiblingChoice | src/db/projects/mod.rs:205, src/services/project_engine/rules.rs:235 |
| Reset, Change | src/db/projects/mod.rs:198, src/db/projects/mod.rs:614 |
| Save | src/db/projects/pipelines.rs:140, src/db/projects/events.rs:151 |
| Late | src/services/chat/decisions/project.rs:119, src/services/chat/decisions/project.rs:792, src/services/project_engine/rules.rs:235 |
| Finish, ReMeasure | src/db/projects/runs.rs:475, src/services/project_engine/rules.rs:306, src/services/project_engine/rules.rs:340 |
| Complete | src/services/project_engine/planner.rs:352 |
| StopResume | src/db/projects/control.rs:30, src/db/projects/control.rs:66, src/services/chat/decisions/project.rs:104, src/services/project_engine/rules.rs:226 |
| Restart | src/db/projects/events.rs:125, src/services/project_engine/rules.rs:285, src/services/chat/decisions/project.rs:792 |

TLC 2.19가 상태 108,731개를 생성하고 서로 다른 상태 27,048개를 확인했다. 최대 깊이는 38이며 미탐색 상태는 0개다. NoFalseDone, Once, UserOnly, Bound 위반은 없었다. Once는 같은 목표와 단계 정의, 완료 번호에서 담당자의 첫 점검과 결정 글을 각각 한 번으로 제한한다. 반대 의견과 문구 심사 거절 뒤의 재검토는 별도 전이다. 여러 목표의 묶음 제출과 실제 채널 전달, 토큰과 트랜잭션은 이 유한 모델에서 확인할 수 없다.
