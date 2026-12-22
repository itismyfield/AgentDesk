# #7438 r8: 원장과 발사 허가, 실행 엔진 하나
<!-- doc-path-refs: removed src/server/routes/search.rs -->

Decision `fable-m2-campaign-1214 = unify_single`(12-14) 및 메인 fill-2000 ④(12-17)가 정본이다. F0~F2 및 M10~M16은 무효다. 휴면 서버 엔진, 서버 캠페인 라우트, 대시보드 서버 파이프라인 편집기는 철거한다. 이 문서는 설계이며 실행·착지 증거가 아니다.

## 책임 경계

- 서버는 원장 노드와 변경 증거를 기록하고 발사 요청을 허가 또는 거부한다. 기존 [원장 계약](../campaign-ledger.md)의 typed 상태를 사용한다. 발사 허가 API는 신설 계약이며, 노드/일감 키·역할·실행 환경·후보 식별자를 확인하고 일감 키별 미정산 실행 확인과 예약을 한 트랜잭션에서 한다. 동일 요청 재조회는 같은 허가 영수증만 반환한다. 영수증 소지는 실행권이 아니다. 발사 호스트는 허가가 현재 예약·호스트·세대와 일치하는지 확인하고 실행 ID를 원자적으로 한 번만 소비한다. 소비와 시작 의도 식별자를 내구 기록에 함께 남기고, 시작기는 같은 실행 ID에 대해 같은 세션을 반환하거나 거부하는 멱등 명령이어야 한다. 시작 직전/직후 크래시, 서버·호스트 재시작, 응답 유실은 UNKNOWN으로 닫아 두고 내구 기록과 실제 호스트 시작 증거를 대사한다. 누가 실행했는지 확정할 수 없으면 대체 발사하거나 예약을 풀지 않는다. 미정산 예약은 실제 종료/미발사 확인으로만 정산하며, 이후에도 옛 실행 ID/세대의 허가는 거절한다. 타임아웃은 재발사 허가가 아니다. 검증되지 않은 증거, 권한 없음, 서버 불통이면 발사하지 않는다.
- 실행 규칙·엔진 선택·재개·검증·착지는 저장소 밖의 코디 스크립트가 맡는다. 스크립트는 실제 시작 직전 정책과 발사 허가를 확인하고 노드에 실행/결과 증거를 남긴다. 서버에 실행 FSM·스케줄러·별도 진행 원장·대체 경로를 만들지 않는다. 서버 증거를 남긴다는 것은 서버가 실작업을 구동한다는 뜻이 아니다.
- 사람 대기/승인은 `/api/campaigns`의 typed wait와 Decision API(`src/server/routes/decisions.rs`)만 쓴다. 노드가 해당 Decision을 참조한다. 요청자 전용 ask/show 동작을 승인 권한이나 공유 조회로 넓히지 않는다(`src/server/routes/decisions.rs:1–2`, `:71–93`). 권한 있는 최종 Decision 영수증을 노드 키·대기 경계·정확한 후보 SHA·실행 시도와 결속하고, 그 증거만 기존 stale projection의 WaitSatisfied에 연결한다. 현재 `src/db/campaigns/stale.rs:99–106`, `:133–142`는 Decision/Human 충족을 false로 취급한다. 승인 후에도 due_at이 미래인 blocked 노드가 누락되는 이 경로만 고친다. 별도 FSM·원장·직접 승인 API를 만들지 않는다. 미결/거절/권한 없음/다른 후보·이전 시도·경계 불일치는 충족하지 않는다. 소유자 교체 후 낡은 권한으로 들어온 결과도 거부하며, 늦게 검증한 영수증은 현재 결속·권한을 재검증한다. 표시·알림·조회는 승인 권한을 갖지 않는다. #8249의 dashboard_operator 직접 승인, pipeline ties 저장, NodeView 완료 시각, human_waits source=server는 폐기한다. #8369의 서버 대기도 폐기한다. 다른 원장/Decision 기능을 바꾸거나 이름만 바꿔 재도입하지 않는다.

C19 첫 선별은 [승인된 다섯 건](https://github.com/itismyfield/AgentDesk/issues/7438#issuecomment-7500443977)만 적용한다.

| 규칙 | 관측·검증 |
|---|---|
| L40 CLEAN이면 landing | P0/P1=0인 독립 리뷰는 P2만 고치거나 델타 리뷰로 돌리지 않는다. brief 검증의 기존 강제를 보존한다. |
| L293 NOT_RUN | 슬롯 미획득·시간 초과로 결과가 없으면 구현→리뷰/리뷰→착지 검증에서 미실행이다. 통과·실패·품질 수리 횟수로 계산하지 않는다. |
| L358 single_live_work_dispatch | 동일 일감 키에 미정산 실행이 있으면 동시 요청과 응답 유실 재시도에서도 두 번째 발사를 거부한다. RED: 같은 실행 ID의 영수증을 쥔 두 코디, 서로 다른 ID의 경쟁, 발사 직전/직후 크래시, 정산 후 옛 영수증 재생에서 중복 시작 가능. GREEN: 호스트 시작은 최대 1회, UNKNOWN 동안 0회 추가, 정산 후 옛 ID 거부. |
| L169 generated_data_cap_evidence | 등록된 생성 데이터만 크기 산정에서 제외하고 그 근거를 남긴다. 상한 숫자는 이관하지 않는다. |
| L274 unacknowledged_result_deadline | 리뷰·수리·착지·머지 결과가 15분 넘게 미처리면 알림만 한다. 자동 판정이나 재발사 금지. |

## 삭제 절단표

기준 `b5c5290e81`: 서버 라우트 8, DB 12(테스트 계열 8), 실행 서비스 90(테스트 계열 41), 도메인 23개 추적 파일. 아래 예산은 수정되는 접점도 포함하여 조각당 최대 30파일·제품 순증 ≤0이다. 파일 수는 기준 인벤토리이며, 착수 시 변경 파일 수·참조를 다시 센다. 새 소비처가 보이면 같은 조각에 무리하게 끼우지 않는다. 접점과 해당 소비처를 먼저 끊고 나서 삭제한다.

| 조각·순서 | 삭제·접점 | 남길 것 및 확인 |
|---|---|---|
| S1a 대시보드(25) | `dashboard/src/api`의 서버 파이프라인 API 및 `dashboard/src/components/campaigns`의 PipelineEditor·전용 훅·상태 선택·캔버스·편집 모델·템플릿과 소비처/시험 제거. | 원장 관계도 편집·원장 파이프라인·읽기 전용 승인 증거·배치 추적 유지. 대시보드 타입/단위시험 및 대체 경로 없음 확인. |
| S1b-1 대시보드(13) | `dashboard/src/components/home` 및 `CommandPalette.tsx`에서 서버 캠페인 소비 제거. URL·편집 범위는 `relationsEditorModel.ts`로 분리. | 원장·Decision의 홈/검색 표시 유지. |
| S1b-2 대시보드(30) | 서버 캠페인 패널·폼·명령·전용 조회·API 클라이언트·시험 제거. `CampaignsPanel.tsx`·`CampaignBoard.tsx`·`CampaignOverview.tsx`의 서버 분기, 서버 전용 승인 제출을 제거. | `CampaignBatchTracker.tsx`에 원장 배치·승인 대기 표시 유지. 서버 캠페인 조회 없이 원장 화면·홈이 390/1440에서 열려야 한다. |
| S1b-3 대시보드(5) | 서버 캠페인 검색 의존성 제거 뒤 명령 팔레트의 누락된 훅 의존성을 명시하고 낡은 기준행 삭제. 관계도 `ViewScope`에서 서버 모드 제거. | 기존 원장 저장 키·편집 격리 유지. S1a 및 S1b 전체가 끝나고 구 API 호출 0을 확인한 뒤에만 2a. |
| 2a 서버 진입점(12) | [구 서버 라우트](https://github.com/itismyfield/AgentDesk/tree/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/server/routes/server_campaigns) 8개, [구 서버 전용 human-waits](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/server/routes/domains/admin/human_waits.rs) 1개 삭제. `src/server/routes/domains/admin.rs`에 등록된 서버 캠페인과 그 전용 human-waits 경로, `src/server/routes/mod.rs:60` 모듈 및 `src/server/routes/search.rs`의 서버 조회/결과를 함께 제거. | 기존 원장 검색/조회와 Decision API 지속. 승인된 시험에서 구 경로 없음, 원장 검색·대기·Decision 회귀 확인. |
| 2b DB 테스트·재수출 접점(기본 15) | DB 전용 테스트/지원 8개와 `src/ke_auto_queue_test_host.rs`, [구 저장소 시험 호스트](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/services/krx_db_tests.rs), `src/adk_engine_lib.rs`의 해당 테스트 등록, `src/lib.rs:318`의 campaign_adapter 전체(특히 319~326행의 재수출), `scripts/ci/rust_test_relocations.txt` 해당 행, `scripts/audit_maintainability/layers.toml:193` campaign_adapter 항목, [기존 O0 시험 핀](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/scripts/test_only_module_skip_pin.d/wsl-8588-o0.txt)의 삭제 대상 핀. | DB 생산 4개와 `src/db/mod.rs:44`는 서비스를 제거하기 전까지 유지. 실행 서비스의 DB 소비자 때문에 이 단계에서 DB 모듈을 통째로 삭제하면 빌드가 깨진다. |
| 3a 서비스 테스트 절단(3개의 ≤29 조각) | [구 실행 서비스](https://github.com/itismyfield/AgentDesk/tree/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/services/campaign_execution)의 테스트 37개를 경로순 13/12/12 파일로 나누고 각 부모 등록을 함께 제거(각 ≤26/24/24). 각 테스트가 참조하는 공용 시험 지원 4개는 유지. 도메인 pipeline 테스트는 기준 커밋에서 실행 서비스/재수출을 참조하지 않아 3i까지 유지한다. | 생산 모듈 유지. 철거 전용 시험만 제거하고 원장/Decision 회귀는 유지. 기존 삭제 정당화 기준을 만족하지 않으면 착지하지 않는다. |
| 3b 시험 지원(≤10) | control, evidence_gate, stage_fsm, verification_run의 시험 지원 4개와 부모 등록, [기존 MKE9a 시험 핀](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/scripts/test_only_module_skip_pin.d/mac-mini-7353-mke9a.txt) 및 [기존 MKE9b 시험 핀](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/scripts/test_only_module_skip_pin.d/mac-mini-7353-mke9b.txt)의 삭제 대상 핀. | 2a/2b/3a 이후 소비 0 확인. |
| 3c 서비스 상위(8) | 최상위 모듈 deploy_executor, verification_driver, view(하위 dashboard_wait 포함), 다음 adk_adapter, deploy_observe, runtime_profile. 두 묶음을 같은 조각에서 절단하고 서비스 모듈 선언 갱신. | 생산에서 하위에 대한 역참조 0 확인. |
| 3d 편집 의존(3) | adk_profile, pipeline_rules와 서비스 모듈 선언. | 해당 모듈만 사용하는 템플릿/유효성 검사 역참조 0 확인. |
| 3e 서비스 실행 핵심(17) | commands, control, deploy_policy, effect_envelope, final_acceptance, host_gate(하위 authority 포함), host_worker, landing_effects, landing_merge, lifecycle, pipeline_editor, review_wait, scheduler, stage_fsm, verification_commands와 서비스 모듈 선언. 상호 의존 때문에 한 조각으로 끊는다. | DB 원장 및 배포 관측 보존. 승인된 빌드에서 테스트 기능 플래그 포함 모듈 해석 확인. |
| 3f 후속 서비스(13) | candidate_seal, ci_exception, decision_commands, evidence, evidence_gate, failure_budget, host_identity, host_journal, landing_prepare, main_integration, review_gate, verification_runner와 서비스 모듈 선언. | 남은 서비스·DB가 이 모듈들을 참조하지 않는지 확인. |
| 3g 관측/모델과 서비스 루트(기본 18) | adk_observe(하위 ci 포함), adk_resources, verification_spec → adk_workspace, execution_pin, resource_admission → definition, model, profile, verification_run 및 서비스 모듈 루트. `src/adk_engine_lib.rs:138`, `src/services/mod.rs:4`, crate 분할·계층 규칙·CI 필터의 해당 등록을 정리한다. | **같은 조각에서 먼저** `src/server/campaign_deploy_checks.rs`가 쓰는 GhCli/GhExec/ExecFuture만 기존 GitHub 실행부 또는 소비처로 옮긴다. 원장 배포 관측은 휴면 서비스가 아니다. 가짜 Gh 주입·시간 초과·증거 매핑 회귀를 유지한다. |
| 3h DB 생산(5) | [구 서버 저장소](https://github.com/itismyfield/AgentDesk/tree/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/db/server_campaigns) 생산 4개와 `src/db/mod.rs:44` 모듈 선언 삭제. | 기존 적용 마이그레이션 및 DB 테이블은 이 절단에서 건드리지 않는다. 원장 DB와 Decision 저장 경로를 회귀 검증한다. |
| 3i 도메인(최대 25) | [구 실행 도메인](https://github.com/itismyfield/AgentDesk/tree/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/domain/campaign) 추적 23개 일괄, `src/domain/mod.rs` 선언과 지금까지 유지한 `scripts/audit_maintainability/layers.toml:39`의 도메인 등록 제거. 이전 조각에서 이미 지운 파일은 다시 세지 않는다. | 도메인 내부는 명시적 의존이 있어 같은 조각에서 정리한다. 외부 소비 0 및 같은 이름의 원장 타입 유지 확인. |

삭제 전부터 구 엔진은 휴면이어야 한다. 2a 전 클라이언트가 사라지고, 2a 이후에는 구 서버 엔드포인트를 되살릴 전환 장치가 없다. 상태·접근 권한을 바꾸는 복구 대신 각 조각을 범위 단위로 되돌릴 수 있다. 모든 단계에서 실제 RED→GREEN과 컴파일은 해당 조각의 승인된 환경에서 확인한다. 이번 문서 작업에서는 실행하지 않았다.

### 상태도 절단

기준 [구 실행 상태 차트](https://github.com/itismyfield/AgentDesk/tree/7e624e755b5598d0bd655e7cf900d57435e2d70a/docs/statecharts/campaign-execution) 173개(휴면 엔진 159개 삭제, 현행 원장 배포 검증 14개 이동), [구 실행 기대 결과](https://github.com/itismyfield/AgentDesk/tree/7e624e755b5598d0bd655e7cf900d57435e2d70a/docs/statecharts/expected/campaign-execution) 11개, 바깥 인덱스 조각 14개와 TLC 특례 1개. TLC는 디스크 cfg와 expected의 차집합 양방향을 실패로 판정한다. 따라서 **cfg와 대응 expected 행은 같은 조각에서** 지우고 인덱스는 참조하는 파일을 삭제할 때 함께 지운다. 활성 #9061 원장 배포 검증 가족은 모델 1·cfg 11·차트/보고서 2·expected 1·인덱스 1 모두 보존한다. 4d에서 원장 쪽으로 옮겨 최종적으로 구 실행 상태 차트 디렉터리와 대응 expected에는 파일을 남기지 않는다. 원장 Rust 회귀시험과 README의 원장 배포 확인 링크도 보존한다.

| 조각 | 가족별 절단 (파일 상한, 순증 ≤0) |
|---|---|
| 4a | ApprovalGate: 모델·cfg 14, approval-gate 산출물 5, expected·인덱스 2(21). |
| 4b | DeployPermit + Deployment: 모델·cfg 16, expected·인덱스 각 2와 원장 보고서 1(21). 유지한 원장 보고서 3행의 구 CampaignDeployment 모델 링크를 기준 커밋의 역사 링크로 같은 조각에서 고정한다. |
| 4c | Landing + Merge: 모델·cfg 13, expected·인덱스 각 2(17). |
| 4d | **삭제가 아닌 현행 원장 모델 이관.** CampaignLedgerDeployCheck 모델과 cfg 11, 차트·보고서를 `campaign-ledger` 디렉터리로 함께 옮긴다. expected의 동명 TSV도 대응 디렉터리로 옮겨 11개 경로 접두어만 바꾸고 `index.d/campaign-ledger-deploy-check.md`의 모델 경로·링크도 함께 교체(이동 15+수정 1). README의 색인 키는 불변. 4b 역사 링크를 유지하고 모델·cfg 바이트 동일, TLC 선택 전후 11개 동일·각 정상 및 반례 결과 동일을 확인한다. |
| 4e | NodeLifecycle + HostWorker: 모델·cfg 15, node-lifecycle 및 host-worker 산출물 3, NodeLifecycle expected 1과 인덱스 2(21). |
| 4f | ProfilePin + Runtime + Review: 모델·cfg 19, profile-pin 산출물 4, expected·인덱스 각 2(27). |
| 4g | Pipeline 29 cfg 중 파일명순 첫 15개와 동일 expected 행(16). 모델과 인덱스 유지. |
| 4h | Pipeline 남은 모델·cfg 15, 산출물 4, expected·인덱스 3(22). |
| 4i | Verification 21 cfg와 expected, TLC 전용 특례(23). 모델·보고서·인덱스 유지. |
| 4j | Verification 모델과 verification-/receipt- 계열 산출물, verification-run 및 command-receipt 인덱스(≤20). |

각 조각에서 cfg/expected 일치, 보고서·인덱스 경로, 남은 상태도 선택과 문서 경로를 확인한다. 경로 검사 예외는 새로 넣지 않는다. 예전 계약에 파일 근거가 남는 경우 실파일 삭제와 같이 고정 리비전의 역사적 링크로 바꾼다. 이 접점까지 30파일에 넣을 수 없으면 선행 정리 조각으로 분리한다.

## 저장소 밖 잔여 완료 기준

- **#9061:** 서버 typed wait/due_at/checks/stale/priority 기적용분을 재구현하지 않는다. 모든 코디 작성 주체가 노드 상태만 변경하는지 대조한다. 열린 이슈 × 활성 노드로 교차 검증하여 누락/기한 초과/충족된 대기가 서버 stale과 같아야 한다. RED: 미래 due_at의 blocked Decision을 유효 승인해도 WaitSatisfied 없음. GREEN: 해당 노드만 WaitSatisfied, 미결·거절·잘못된 승인·다른 후보/이전 시도·owner 교체·지연 검증 사례는 음성 시험. 노드 priority(`0` / `0'` / `1` / `2`)가 발사 대기열과 priority_stall의 유일한 입력이다. RED: 구 파일과 노드 priority를 다르게 했을 때 발사 순서/정체 판정이 노드와 다름. GREEN: 두 결과가 노드 priority만 따르고 구 파일을 제거한다. 조사된 47건(배포됐지만 열린 40건 포함)을 원장으로 옮겨 stale을 0으로 만든다. 머지 때 phase=deploy_check·head_sha=머지 SHA·checks를 기록하고, DEPLOY_COMPLETE가 verify_runner를 즉시 깨워 증거 검증 후 성공 시 종결, 실패 시 repair로 보낸다. verify.md·close-or-verify.txt·issue_orphans 휴리스틱·HOLD 자유문 파서·별도 verify-queue.tsv/merge-queue.tsv·MERGED_VERIFY·priority-issues.txt를 없애고 코디 도구 총 줄 수가 줄어야 한다. verify_runner는 남으면 노드만 읽고 쓴다. 착지 장부는 조각 단위 이력만 남긴다.
- **#9287:** 기존 engine_policy.json 보존. 45개 스크립트를 발사/읽기 전용으로 전수 분류하고 미분류 0. 신규·재개·대기열·WSL/mini/GCP 원격 실행과 전송은 실제 호출 직전 engine.sh allow 및 서버 허가를 통과한다. pick은 off 엔진 제외. policy 조회와 set 전환 결과가 다음 발사에 반영되고 계정 차단도 관문이 적용한다. 엔진×경로 off 거부 행렬, 관문 우회 직접 호출 pre-commit 음성 시험, 구 플래그/분기 참조 0을 증명한다. 실행 중 스크립트 제자리 변경 없이 세대 단위로 교체하여 진행 중 레인/관문 중단 0. 새 엔진 기본값이나 승인 범위를 바꾸지 않는다.

## 실제 CookingHeart 무개입 착지

실제 열린 일감 1건의 원장 키와 후보 SHA를 기록한다. 사람과 코디가 중간에 개입하지 않아도 저장소 밖 단일 엔진이 끝까지 진행하고, 서버에 남은 증거만으로 각 전이를 재구성할 수 있어야 한다. 같은 키의 조사→구현→독립 리뷰→required CI→main 머지→필요한 최종 검증을 각 단계 서버 노드 기록, 허가/실행 식별자, 역할별 TUI 세션, 독립 리뷰 판정, CI 실행과 결론, 머지 SHA, 최종 증거로 연결한다. CookingHeart의 편집 worktree와 공유 빌드 checkout, UE 에디터/PIE·엔진·자산 조건을 구분한다. 승인·재발사·수동 상태 고침·머지·확인 등 사람 개입이 있거나 증거가 빠졌으면 실증 실패/미완료다. 테스트 픽스처, 로컬 산출물, 기록 없이 종료된 실행은 실제 완주가 아니다.

별도 운영 지표인 최근 2주 착지 장부의 따라잡기 수리(-mm·-sfx) 행 비율은 전체 착지 행 기준 10% 이하여야 한다. 이번 설계나 단일 실증만으로 이 지표가 충족됐다고 보지 않는다.

## 기존 완료 조건의 승계

[#7438](https://github.com/itismyfield/AgentDesk/issues/7438)의 기존 DoD를 다음처럼 판정한다. 삭제와 무관한 제품 계약은 삭제 조각으로 변경하지 않는다.

| 기존 관측 | r8 판정 |
|---|---|
| ADK·CookingHeart 실 DAG, 역할별 TUI·독립 검증·자원 격리 | **유지.** 배포 후 두 저장소를 각각 증명한다. CookingHeart 무개입 완주는 추가 조건이며 실증을 완료했다고 주장하지 않는다. 각 저장소의 등록 단계/도구로 같은 스크립트 엔진을 사용한다. |
| 자동 리뷰/판정/수리, 승인 옵션, Herdr 진행 | **이관.** 단순 전이는 추가 LLM 판단 없이 스크립트가 처리한다. Decision 게이트를 켜면 정확히 결속한 승인 전에는 대기하고, 끄면 승인 없이 진행한다. Herdr는 세션 생존이 아니라 명시적 완료/실패 신호로 정산한다. 같은 에이전트 작업은 기존 실행 대기열에 순서대로 붙일 수 있지만 미정산 같은 일감의 중복 발사는 금지한다. |
| 잘못된 증거, 독립성, 복수 노드 | **유지/이관.** 자기보고 PASS, 선택 0개, 필수 skip, 구현자가 가장한 리뷰, 옛 후보/시도는 거부. 독립 리뷰 주체와 정확한 reviewed head/승인 base에 CI 증거를 결속하고, 교체 후보/이동 base는 재검증한다. 편집 worktree 후보와 빌드 checkout의 식별·검증 환경, 최종 main merge SHA, 승인된 필수 최종 검사 증거를 따로 검증한다. 같은 이슈의 복수 노드는 노드별로 격리한다. |
| A→B와 독립 C, 작업 슬롯 2 | **이관.** 코디가 꺼진 단절을 주입하고, 복구 후 CLEAN/CI PASS만으로는 B가 발사되지 않으며 A의 main 반영 증거 뒤 정확히 한번 열린다. C는 독립 진행한다. A/C가 리뷰로 넘어가면 둘 다 리뷰 TUI를 시작할 수 있어야 하며 유휴 구현 세션은 슬롯을 중복 점유하지 않는다. |
| 실패 한도·중단·재개 | **이관.** 반복 실패 한도에서 A failed, B 선행 실패 blocked, C 계속; 자동 수리는 멈추고 판단 필요로 남으며 성공으로 표시하지 않는다. 원장/스크립트 통합 시험에서 claim·시작 전후 두 중단 모드: 확정 뒤 새 발사/배정/단계/머지/배포 없음, 즉시는 진행 TUI 중단 요청, 마무리는 기존 할당 결과만 수용. 마무리→즉시 강화, 옛 동일 실행 스냅샷 중단, 재시작 뒤 의도·이미 발생한 효과 보존 및 대사, 품질 회차 제외를 확인한다. 관련 작업/리뷰 세션 및 미대사 효과가 남으면 stopping과 원장 편집 거부를 유지한다. 0 및 대사 완료 뒤 stopped, 명시적 재시도 준비 뒤에만 새 실행. 재개만으로 실패 예산을 초기화하지 않는다. |
| 크래시·중복·재생/충돌·원장 무결성 | **유지/이관.** 발사 직전/직후, ADK 자기 배포 재시작, 중복 응답/메시지, 옛 시도 지연, revision 충돌을 주입해 작업과 증거를 보존하고 이중 소유/외부 효과 반복/잘못된 편집을 거부한다. 원장 DAG는 순환·잘못된 참조를 거부한다. |
| 휴면 정의 PUT, revision prune, 서버 UI/런타임 API | **폐기.** 구 서버 정의 PUT/전용 revision prune·pipeline ties·편집기·실행/중단 API 자체는 승계하지 않는다. 서버 정의 편집 거부 시험 대신 현 원장 편집과 실행 증거의 쓰기 경계·이력 보존을 검증한다. |
