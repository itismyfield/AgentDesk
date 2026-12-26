# 서버 프로젝트의 구현과 심사를 Discord 스레드에서 시작한다

Refs #11623 · 이번 변경은 문서만 추가해 제품 순증 **0줄**이다. 후속 구현은 등록 레인(registered-lane) 삭제를 포함해 **−1,000줄**로 예상한다.
구현과 심사에 각각 확인 단계의 `tend_thread`를 쓴다. 시작 후 1분 안에 일감에서 스레드를 열고 그곳에서 질문에 답한다.
코디가 띄우는 일반 작업 조각과 상태 차트는 그대로 둔다. 화면에 로그 보기나 세션 붙이기를 추가하지 않는다.

아래 좌표는 `2dc6f86225` 기준이다. `E`는 `src/services/project_engine`, `P`는 `src/domain/pipeline`,
`D`는 `src/services/discord`, `M`은 `D/router/message_handler`, `S`는 `src/services`다.

## 어떤 실행을 옮기나

- 서버가 맡은 `work` 중 커밋을 내는 에이전트가 구현이고, 그 단계를 `judges`로 가리키는 에이전트가 심사다(`P/run.rs:355`, `P/definition.rs:417,438`). 도구 검사와 배포 뒤 확인은 그대로 둔다.
- 두 역할을 등록된 `agent + provider`로 지정한다. `E/rules.rs:17`에서 부모 채널을 검증하고 `E/planner.rs:378`에서 바로 `E/agent.rs:89`로 보낸다. 지시와 결과는 기존 `run show/submit`을 쓴다(`E/work.rs:306`).
- 부모의 스레드 상속을 켜고 새 세션은 **hc**에 배치한다. **rex**도 같은 부모 정책과 `ChildFresh` 경로를 쓴다(`D/health/routine_delivery.rs:50`, `S/session_host/thread_launch.rs:139–164`, `S/session_host/registry.rs:121,136`). 실기 미확인.
- 입력 전에 저장한 `evidence.thread_id`가 단계의 링크와 관련 세션 수에 쓰인다(`E/agent.rs:208–223`, `P/plan.rs:747`, `dashboard/src/components/projects/ProjectRunEvidence.tsx:127–139`, `src/db/projects/mod.rs:279`). 대화와 권한 질문도 그 스레드의 기존 입력과 버튼을 쓴다(스레드 식별은 `M/turn_context.rs:21–34`).

## 1. 작업 폴더의 주인

등록 레인의 준비와 검증(`scripts/lane_host_adapter.py:288,458`)을 세션을 띄우는 노드의 서버가 맡는다.

1. `runs::consume` 성공 뒤 일감별 잠금 안에서 저장소 ID와 원격이 맞는지 확인한다(`S/git/repo_resolver.rs:137–174`). 경로는 관리 폴더 아래 저장소와 일감 UID로 정한다(`S/git/worktree_resolver.rs:34`). 입력 글의 경로는 받지 않는다.
2. 구현은 일감 가지를 한 번만 만든다(`E/work.rs:185`). 기준은 이전 제출 커밋, 입력 커밋, 기본 가지 순이다(`E/lane.rs:15–26`, `scripts/lane_host_adapter.py:296`). 다시 열 때 저장소·가지·기준을 확인하고 미커밋 변경을 보존한다. 일감 잠금 아래 기존 턴과 프로세스가 끝난 것을 확인해야 다른 세션에 쓰기를 넘긴다.
3. 심사는 제출한 커밋을 별도 폴더에 가지 없이 꺼낸다. 처음에 깨끗한지 확인하고 제출을 받는 곳(`src/db/projects/runs.rs:881`)에서 HEAD와 추적·미추적 파일을 다시 확인한다. 바뀌었으면 판정을 거절한다. 다음 커밋은 새 폴더에서 본다.
4. 기존 정리 작업의 보존 목록에 진행·대기 중인 일감 경로를 더한다. 완료·취소 뒤 실행·재개할 세션이 없고 변경 사항이 모두 병합된 깨끗한 폴더만 지운다. 소유 확인 실패 시 보존한다(`S/maintenance/jobs/worktree_orphan_sweep.rs:101–116,209,228`, `S/git/worktree_resolver.rs:67`).

## 2. 모델·생각 수준·계정 전달

| 현재 동작 | 바꿀 일 |
|---|---|
| 후보에 `model`, `effort`가 있지만 스레드에서는 `model_needs_lane`으로 거절한다. 계정 필드는 없다(`P/definition.rs:36–44,659–675`). | 두 역할에 모델과 생각 수준을 명시한다. 거절 조건을 지원 여부 검사로 바꾼다(`D/commands/effort_capability.rs:67`). 심사 자격 키에도 두 값을 넣어 모델별로 평가한다(`P/definition.rs:446`). |
| 시작 요청에 작업 경로·모델·계정이 없다(`S/routines/discord_port.rs:70–89`). 기본값은 부모 작업 공간과 채널 설정에서 온다(`M/provider_isolation.rs:175`, `M/intake_turn.rs:1105`). | 요청 형식은 유지한다. 서버가 `stage_runs.evidence`에 스레드·부모·작업 경로·선택한 프로필 참조를 함께 저장한다. 자동 입력과 사람 답글 모두 스레드·부모·담당자·제공사가 일치하는 열린 실행 하나에서 설정을 읽는다. |
| 두 입력은 `Selection::settle`에서 만난다(`M/headless_turn.rs:395`, `M/intake_turn.rs:420`). | 두 입구에서 일반 폴더를 만들기 전에 같은 조회를 쓴다. 지정 경로를 세션에 반영하고 자동 격리를 한 번 더 하지 않는다. 후보 값을 채널값보다 먼저 써서 `working_dir/model/effort`로 넘긴다(`M/intake_turn.rs:685,1212,1297`). |
| 부모 채널의 기본 계정과 허용 후보는 `D/org_schema.rs:183–214`에서 얻는다. 실행 문맥에는 계정이 없다(`S/provider_cli/context.rs:4`). | 단계의 담당자에게 허용된 프로필 중 첫 가용 항목을 실행 문맥에 실어 `D/org_schema.rs:221,295`에서 인증 환경을 만든다(`M/intake_turn.rs:1194,1322`). 선택한 계정 기준으로 모델 지원을 검사한다. 채널 기본값은 그대로 두고 공개 응답·프롬프트에서 계정 참조를 뺀다. |

자동 입력은 `M/headless_turn.rs:317`, 사람 글은 `M/intake_turn.rs:173`에서 작업 폴더를 정하기 전에 조회한다. 조회 실패·중복이나 기존 세션의 경로·계정 불일치 때는 시작을 보류한다. 자동 입력은 실행 ID와 턴 번호도 대조한다(`M/headless_turn.rs:453`).

## 3. 한도에 걸렸을 때

- 시작 전에는 `E/planner.rs:161–172`의 제공사 일시 정지와 사용량 기준을 지킨다. 개별 계정 소진을 제공사 전체 소진으로 보지 않는다. 실행별 차단 시각을 제공사·계정별로 모아 가장 늦은 값과 가용 자리를 확인한다(현행 `E/lane.rs:30–46`). 모두 소진되면 기본 계정으로 돌아가는 동작(`S/provider_auth_profile/fallback.rs:163–180`)을 쓰지 않는다.
- 지금 종료 기록은 성공·취소·실패·빈 응답만 구분한다(`src/db/turns.rs:257`). 해당 턴의 공급자 오류와 계정별 소진 근거를 대조해 종료 기록과 함께 실행에 차단 만료 시각을 남긴다(`src/domain/provider_error.rs:60,174`, `S/agy_acp/turn_outcome.rs:111`, `D/turn_finalizer/native_effects.rs:566`). 일반 429·인증 실패·대화 내용으로는 교체하지 않는다.
- Claude·Codex만 추가 계정을 지원한다(`S/provider_auth_profile.rs:413`). 한도 확인 시 기존 세션 닫기를 요청하고(`E/planner.rs:504`) 턴과 프로세스의 종료를 확인한 뒤 같은 권한의 다음 계정으로 바꾼다. 프로필과 다음 턴 번호를 함께 저장하고 같은 스레드에서 이어 간다. 같은 세션을 재개할 수 있는지 검증하고, 불가능하면 같은 작업 폴더와 지시·진척을 새 세션에 준다. 종료가 불분명하면 기다린다.
- agy나 남은 계정이 없는 경우 서버만 `limited=true`, `NotStarted`, `check_after`를 기록하고 자리를 돌려준다. 현재 등록 레인에만 적용되는 `P/settle.rs:119–135`를 바꾼다. 시작 이력은 남기고 업무 실패로 세지 않는다(`P/run.rs:302–311`).
- `P/plan.rs:548–571`에서 차단된 후보를 빼고 다음 모델을 고른다. 모델이 바뀌면 같은 노드의 별도 스레드에 구현 가지 또는 심사 커밋과 입력·반려 이유를 넘긴다(`E/work.rs:190–216`). 모두 막히면 `provider_limited`로 해제 시각까지 기다린다.

## 4. 서버가 재시작해도 한 번만 실행하기

| 멈춘 시점 | 다음 실행 |
|---|---|
| 예약 인수 뒤 | `E/planner.rs:231–249`가 열린 실행을 다시 읽는다. 예약 상태에서만 인수하고 기존 실행 ID와 제출 토큰을 유지한다(`E/agent.rs:187`, `src/db/projects/runs.rs:1119`). |
| 스레드 생성 뒤, ID 저장 전 | 실행별 잠금 안에서 다시 읽고 비어 있을 때만 ID를 기록한다. 저장에 성공한 스레드에만 첫 입력을 보낸다. 응답 유실로 빈 스레드가 남을 수 있고 하루 뒤 자동 보관된다(`E/agent.rs:63,208`). |
| ID 저장 뒤, 턴 ID 저장 전 | 서버 복구가 끝나면(`D/health/thread_turn.rs:197`) 같은 스레드를 열고 기존 `project-run:<실행 ID>[:턴 번호]`로 접수 여부를 찾는다. 대기·실행·종료 기록이 있으면 다시 보내지 않는다(`E/agent.rs:24,50`, `D/health/routine_delivery.rs:165`, `D/health/headless_turn.rs:221–290`). |
| 실행 중 또는 제출 직후 | 저장된 턴이 있으면 종료 기록과 제출을 확인한다. 추가 질문·재확인·계정 인계 때만 턴 번호를 올린다. 제출 토큰을 검사하고 끝난 실행은 다시 정산하지 않는다(`E/agent.rs:119–158`, `src/db/projects/runs.rs:863`, `P/settle.rs:24`). |

턴 번호를 올릴 때 열린 실행의 기존 번호와 턴 ID가 모두 같아야 한다. 입력 직전에 `E/agent.rs:73`의 실행 상태·제어 세대 검사에 스레드와 턴 번호도 넣는다. 저장한 스레드가 사라졌으면 현행 404 재생성(`E/agent.rs:59`)과 시작 오류 재예약을 막고 기존 예외 처리로 확인을 요청한다(`E/triage.rs:73`). 취소는 기존 `hush`가 맡는다(`E/agent.rs:161`).

## 5. 90분 유휴 종료

기본 90분은 마지막 활동 이후의 유휴 시간이다. Claude·Codex는 `idle`이고 연결된 세션만 종료 직전에 다시 검사한다. 실행 중인 90분은 해당하지 않는다(`src/config/session_idle.rs:21`, `S/session_host/idle_cleanup.rs:107,132`).
루틴 이력이 있어야 60분 예외가 적용된다(`src/db/dispatched_sessions/hosted_execution.rs:35–48`). agy의 동일 종료 동작은 미확인이다.
재확인 대기 중 닫혀도 실행과 폴더는 남긴다. 예정 시각에 같은 스레드에서 세션을 복원해 다음 턴을 보낸다(`E/agent.rs:121–148`, `M/intake_turn/session_preparation.rs:58–96`). 단계 기한은 별도다(`E/triage.rs:63`).

## 6. 한 채널에 쌓이는 양

- 2026-12-26 20시 36분 06초(한국 시각)까지 24시간 동안 `2dc6f86225`의 첫 부모 기록에서 `project/` 가지의 병합 PR 7건, 중복을 뺀 일감 가지 6개를 셌다(`E/work.rs:185`). 일감마다 한 번씩이면 **구현 6회 + 심사 6회 = 하루 12회**다.
- 이는 병합량으로 본 추정이다. 심사 생략·재작업·미병합·날짜 차이가 있어 실제 실행 수는 **미확인**이다(`tests/fixtures/pipeline/code.yaml:45,71,76`). 로컬 조회 API에 연결되지 않았다.
- 실측은 `GET /api/project-runs`에서 단계별로 같은 24시간에 시작한 서버 `work`의 고유 실행 ID를 센다. `since`는 예약 시각이므로 전날 예약도 포함하고 200건에서 잘리면 확정하지 않는다(`src/server/routes/projects/runs.rs:48`, `src/db/projects/runs.rs:1148`).
- 제공사별 부모로 나누고 같은 일감·단계·항목 키·담당자의 재시도는 기존 스레드를 연다(`E/agent.rs:35,196–206`, `P/run.rs:260`). 재사용 조건에 모델·생각 수준과 심사 대상 커밋도 추가한다. 하루 동안 글이 없으면 자동 보관된다. 동시 실행 기본 8개는 누적 상한이 아니다(`src/config/workspaces.rs:53`, `E/planner.rs:242`). 부모별 집중도는 미확인이다.

## 7. 다른 회사의 독립 심사

지금은 담당자와 제공사가 모두 같아야 제외하고 같은 제공사는 순위만 낮춘다(`P/definition.rs:304`, `P/plan.rs:553–566`).
등록할 때 제공사와 모델의 조합을 제작사에 대응시킨다. 같은 모델을 다른 제공사를 통해 써도 한 회사로 센다. 제작사 미상은 제외하고 난이도마다 다른 회사 심사 후보가 있는지 검사한다(`P/definition.rs:830`).
실행 때는 도중에 한도로 물러난 구현자까지 포함해 같은 회사 후보를 먼저 뺀다(`P/plan.rs:534–541`). 남는 회사가 없으면 `only_makers_left`로 기다린다. 심사 계정·모델을 교체할 때도 다시 검사한다.
심사 단계는 구현 스레드나 세션을 물려받지 않는다. 제출 커밋·기준·이전 판정을 별도 스레드에 준다(`E/work.rs:256–278`, `E/agent.rs:196–204`).

## 8. 없애는 것과 후속 구현 예상 순증

등록 레인 세션을 모두 종료한다. 배포 때 레인을 참조하는 정의와 저장된 실행의 담당자 표기를 한 번 변환하고 새 정의를 고정한 뒤 hc에서 시작한다. 옛 형식을 읽는 분기는 남기지 않는다.
역할의 `lane`, 전용 도구의 등록 명령·계정 스냅샷 설정·호스트 인자와 전용 `projects.resources` 항목을 지운다. 공용 도구와 자원은 유지한다(`P/definition.rs:205`, `src/config/workspaces.rs:12–36`, `tests/fixtures/pipeline/workspaces.yaml:4,15–17`). 운영 등록 내역은 미확인이다.

| 위치 | 파일별 제품 순증 예상(줄) | 합계 |
|---|---|---:|
| `scripts` | `lane_run.sh` −3, `lane_session.py` −470, `lane_host_adapter.py` −609, `lane_accounts.py` −120, `lane_quota.py` −150 | −1,352 |
| `E` | `lane.rs` −265, `mod.rs` −3, `tool.rs` −25, `triage.rs` −8, `planner.rs` −6, `agent.rs` +95, `work.rs` +20 | −192 |
| 단계와 실행 | `P/definition.rs` +22, `P/plan.rs` +20, `P/run.rs` −2, `P/settle.rs` +8, `src/config/workspaces.rs` −6, `src/db/projects/runs.rs` +117 | +159 |
| `S` | `git/worktree_resolver.rs` +198, `maintenance/jobs/worktree_orphan_sweep.rs` +20 | +218 |
| 입력과 계정 | `M/headless_turn.rs` +12, `M/intake_turn.rs` +40, `M/provider_isolation.rs` +8, `S/provider_cli/context.rs` +6, `D/org_schema.rs` +28, `D/commands/effort_capability.rs` +14, `S/provider_auth_profile/fallback.rs` +8 | +116 |
| 종료와 화면 | `D/turn_finalizer/native_effects.rs` +32, `D/receipt_settle.rs` +23, `S/tui_o/writer/agy_delivery/producer.rs` +10, `dashboard/src/components/projects/ProjectRunEvidence.tsx` −14 | +51 |
| 합계 | 시험·생성 파일 제외. 레인 호출과 응답 처리(`E/tool.rs:392,407`)도 삭제한다. | **−1,000** |

등록 레인 전용 시험과 준비 코드는 기존 스레드 재시작 시험을 바탕으로 바꾼다(`src/server/routes/projects/tests/loops.rs:267,939`, 같은 폴더 `world.rs:446`). 생성 응답 타입도 갱신한다(`dashboard/src/api/generated/dashboardResponses.ts:174`).

## 후속 구현에서 확인할 환경과 실패 경로

| 조건 | 기대 동작 | 시험 |
|---|---|---|
| 실제 스레드 | 시작 1분 내 링크와 관련 세션 표시 | 구현·심사 각각 링크를 열고 글과 권한 질문에 답한 뒤 재시작해 같은 스레드인지 확인 |
| 환경 변수 상속 | 고른 계정 환경만 자식에 전달 | 부모의 다른 계정 설정을 넣고 두 동시 실행의 선택 확인 |
| 임시 폴더 없음 | 영속 작업 폴더 유지, 준비 실패 시 시작 보류 | 임시 폴더를 비우고 재시작해 커밋과 수정 파일 대조 |
| 호스트 접속 설정 없음 | 다른 호스트로 우회하지 않음 | hc 연결을 끊었다 복원해 같은 입력 한 번만 접수 |
| CLI 링크 끊김 | 실행·제출 성공으로 처리하지 않음 | 공급자 실행 파일과 제출 명령을 각각 누락시켜 확인 |
| 프로세스 생존·종료·불명 | 생존 시 재사용, 종료 확인 뒤에만 교체, 불명 시 대기 | 세 상태에서 한도와 재시작을 겹쳐 동시 실행 수 확인 |
| Discord 생성·재개 거절 | 부모에 대신 쓰지 않고 중단 | 권한 거절과 삭제를 나눠 대체 입력 0건 확인 |
| 작업 폴더와 저장소 | 다른 일감과 격리하고 수정본 보존 | 구현 두 건 동시 시작, 심사 중 파일 변경, 정리 후 보존 여부 확인 |
| 계정 소진 | 계정 교체 뒤 모델 교체, 모두 소진되면 대기 | 개별 한도·일반 429·공통 장애를 나눠 재시작 전후 선택 비교 |
| 심사 독립성 | 인계 전후 제작사를 모두 제외 | 다른 담당자의 같은 회사 모델만 남으면 대기 확인 |
| 입력 접수 전후 장애 | 한 스레드에서 한 번만 처리 | ID 저장·접수·제출 직후 각각 재시작해 원본 입력과 정산 수 확인 |
| 90분 경계 | 작업 중 유지, 유휴 종료 뒤 같은 스레드에서 재개 | 실행 중과 재확인 대기를 나눠 경계 전후 비교 |
| 대상 밖 턴 | 일반 글·루틴·확인·결정은 기존 설정 유지 | 같은 부모에서 나란히 실행해 폴더와 모델 비교 |

## 이번 문서의 검증 범위

| 대상 | 시나리오 | 기대 결과 |
|---|---|---|
| Claude | 해당 없음(문서만) | - |
| Codex | 해당 없음(문서만) | - |
| agy | 해당 없음(문서만) | - |
| 스레드 | 해당 없음(문서만) | - |

<!-- doc-path-refs: removed D/commands/effort_capability.rs D/health/headless_turn.rs D/health/routine_delivery.rs D/health/thread_turn.rs D/org_schema.rs D/receipt_settle.rs D/turn_finalizer/native_effects.rs E/agent.rs E/lane.rs E/planner.rs E/rules.rs E/tool.rs E/triage.rs E/work.rs M/headless_turn.rs M/intake_turn.rs M/intake_turn/session_preparation.rs M/provider_isolation.rs M/turn_context.rs P/definition.rs P/plan.rs P/run.rs P/settle.rs S/agy_acp/turn_outcome.rs S/git/repo_resolver.rs S/git/worktree_resolver.rs S/maintenance/jobs/worktree_orphan_sweep.rs S/provider_auth_profile.rs S/provider_auth_profile/fallback.rs S/provider_cli/context.rs S/routines/discord_port.rs S/session_host/idle_cleanup.rs S/session_host/registry.rs S/session_host/thread_launch.rs S/tui_o/writer/agy_delivery/producer.rs -->
