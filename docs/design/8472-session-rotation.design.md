<!-- doc-path-refs: removed src/server/routes/transcript_rotation.rs src/services/turn_orchestrator/queued_head/v2/rotation.rs src/db/transcript_rotation_requests.rs -->
<!-- doc-path-refs: removed src/db/dispatched_sessions/rebind_override.rs -->
<!-- doc-path-refs: removed src/engine/ops/exec_ops.rs -->
<!-- doc-path-refs: removed src/services/claude/tui_session_launch/prepared.rs src/services/claude_compact_trigger.rs -->
# #8472 설계 4판 — Claude 전사 크기에 따른 협조적 세션 회전
<!-- doc-path-refs: removed src/services/claude_tui/tui_relay.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/mod.rs -->

- 폐기(#9747): 이 설계의 접수 코드·설정·표는 쓰이지 않아 삭제했다. 회전은 `turn/start`의 `new_session`이 진행 중 턴이 끝난 뒤 클리어하고 인수인계 글로 시작한다.
- 상태: 설계 4판 확정(독립 리뷰 rv-i8472-d4 P0 0·P1 0·P2 5). 구현 전. 제품 코드·상태 차트 모형은 이 문서로 바뀌지 않았다.
- 관련 이슈: [#8472](https://github.com/itismyfield/AgentDesk/issues/8472). 코드 기준 `59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2`.
- 상태 차트: [docs/statecharts/session-rotation/](../statecharts/session-rotation/) — 현재 파일은 구판 모형이다. 4판 모형·cfg·차트는 §12의 명세대로 구현 레인이 갱신한다.
- 원문 메모: 설계 답변의 커넥터 근거 링크는 복사 과정에서 링크가 사라져, 본문에 "(근거: …)" 표지로만 남겼다.

## 0. 기준과 이번 판의 결정

A안, 인수인계 제출 뒤 유휴 시점의 자동 회전을 유지한다. Old의 종료를 확인하고, Old 전사의 최종 출력까지 정산한 다음 New를 기동한다. 소프트 상한 하나, 빈 대기열, native UUID당 요청 기회 한 번이라는 범위를 유지한다.

기준은 itismyfield/AgentDesk의 **`59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2`**다. 아래의 현행 코드 좌표는 이 커밋을 커넥터로 읽어 확인했다. 새 파일·메서드·필드는 [설계], 실물 확인이 필요한 능력은 **[활성화 조건]**으로 구분한다.

현재 main에는 PG 래치, 인수인계 본문·영수증 저장, GET/POST API가 있다. 반면 transcript_rotation 서비스 모듈은 cfg(test)이고, `Owner::reserve_rotation`도 test/test-support 조건부다. 현재 `RotationIntent`에는 실행 장벽·Old/New 실행 신원·효과 정산 상태가 없다. 따라서 아래 실행 계약을 이미 구현된 기능으로 취급하지 않는다. (근거: 현행 모듈 배선 · 예약·저장 코드 · 현재 영속 형식)

### 0.1 3판에서 바꾸는 계약

| 항목 | 4판의 결정 |
|---|---|
| 요청의 원자적 추상화 | `AskConsume` → `AskOwnerCommit` → `AskSend`로 분리한다. PG 소진 뒤 송신 0으로 끝나는 실행을 정상적으로 표현한다. |
| `/exit` 불명 | `Alive && composer empty`를 미발송 증거로 사용하지 않는다. 효과 ID에 묶인 미적용·늦은 적용 차단 증거, CLI의 종료 명령 수락 증거, 정확한 실행의 종료 증거로만 정산한다. |
| 부분 `/exit` | 분리된 Literal → Enter 경로를 회전에 사용하지 않는다. 부분 적용과 수락 불명을 자동 정산할 수 없는 호스트는 배리어 진입 전 자격에서 제외한다. |
| seed hold | seed를 FreshExact의 첫 user prompt로 전달한다. 기동 후 PasteBuffer → Enter로 전달하는 fallback을 두지 않는다. |
| seed 실패 후 해제 | 안내만으로 불명 효과를 해소하지 않는다. seed 수락 전 New에 일반 입력을 허용하지 않는다. 확정 실패는 New의 효과·실행을 정리한 뒤 Old 또는 외부 선택으로 해제한다. |
| 사용자 Old 재선택 | UUID 값에 더해 선택 사건 revision을 비교한다. 같은 UUID를 다시 고른 것도 새 선택이다. |
| selector `Ok(false)` | canonical row를 다시 읽어 자기 게시의 재확인, 외부 선택, clear·삭제, 읽기 불명을 구분한다. DB 판정 전에 캐시를 New로 바꾸지 않는다. |
| 출력 중복 | 회전 안내와 별도로 tui_o의 원문 구간·piece별 실제 게시 횟수를 센다. 재시도·ACK 유실·종료·부팅을 같은 출력 신원으로 검사한다. |
| 출력 자격 | 부채 카운터 0뿐 아니라 같은 Old source의 captured 범위와 관측 신선성을 요구한다. |
| clear·부팅 | Owner 취소, 진행 중 효과의 정산, 실제 teardown을 분리한다. 프로세스 내부 epoch 값을 영속 취소 증거로 사용하지 않는다. |
| 직접 입력 | KE `session.sendCommand`를 포함해 실제 mutation 직전에 동일한 장벽 검사를 적용한다. |
| 완료 트리거 | 특정 mailbox arm 대신, 정상 완료의 신원·출처를 보존하는 공통 완료 경계에서 후보를 만들고 Owner가 다시 자격을 확인한다. |

이 문서의 DESIGN_READY는 4판의 계약·모형 수정 명세·구현 계획이 준비됐다는 뜻이다. 새 모형의 TLC 통과, 실제 호스트의 지원 확인, 독립 설계 리뷰 P1 0은 별도 검증 항목이다.

### 0.2 범위

포함한다.

- 전사 크기 기반 유휴 회전.
- 한 번의 요청, 저장 전용 인수인계 API, New의 첫 입력.
- 요청·효과·출력·선택의 재시작 복구.
- 같은 상태를 소비하는 입력·제어 경계의 배선.
- 기존 Owner, InteractiveSessionHost, tui_o, 영구 dedupe outbox의 재사용.

하드 상한 강제 회전, 기계 요약, 예약 작업 운반·재등록, 끝난 전사 파일 삭제는 포함하지 않는다. 새 수동 회전·복구 명령, 운영자의 본문 복사·붙여넣기 절차, 전역 host lease, 별도 전달 시스템도 만들지 않는다.

## 1. A·B 비교와 선택

| 안 | 동작 | 이번 계약과의 관계 |
|---|---|---|
| A. 제출 뒤 유휴 회전 — 선택 | 요청 턴이 끝나고, 전체 대기 입력과 출력 의무가 비었을 때 장벽을 세운다. | 이미 접수한 일반 입력을 회전 개시의 예외로 다루지 않아도 된다. 장벽 전 새 입력이 오면 이번 회전을 접고 Old에서 처리한다. |
| B. 다음 입력 직전 회전 | 다음 일반 입력을 접수한 뒤 그 입력을 보류하고 회전한다. | "대기열이 비었을 때만"의 의미를 바꾸며, 실제 사용자 입력의 지연에 회전 시간을 직접 더한다. 이번 범위에서 선택하지 않는다. |

회전 요청과 seed의 완료는 다음 회전의 트리거가 아니다. New의 래치가 아직 비어 있어도 seed 턴만으로 연쇄 회전하지 않는다.

Old 종료 전 New를 미리 기동하는 방식도 채택하지 않는다. 이번 수리는 Old/New 동시 실행을 허용하는 수명 정책 변경으로 해결하지 않는다.

## 2. 정확성 계약과 영속 상태

### 2.1 지켜야 하는 계약

1. 진행 중 턴 절단 0. 관리 입력과 사람이 pane에서 시작한 native 턴을 모두 포함한다.
2. 요청 기회는 (provider, native UUID)당 한 번. 소진 뒤 요청이 실제 송신되지 않을 수 있다.
3. New의 첫 user prompt는 저장한 seed. seed 수락 증거 전 일반 입력 송신은 0이다.
4. 회전이 만든 입력의 재송신 0. 요청·seed는 같은 시도 신원을 유지한다.
5. Old 종료 확인 전 New 기동 0. 실행 신원은 UUID만이 아니라 (native UUID, execution nonce)다.
6. 사용자의 새 선택 보존. Old·New·제3 UUID 중 무엇을 선택하든 최신 선택 사건을 늦은 회전 완료가 덮지 않는다.
7. 출력 의무 보존. 회전·종료·부팅 때문에 기존 원문 구간에 새 게시 권한을 만들거나 미게시 구간을 버리지 않는다.
8. 불명은 성공·미발송·종료로 바꾸지 않는다. 시간 경과와 화면의 빈 상태는 효과 부재 증거가 아니다.
9. 취소는 미래 효과 허가와 이미 시작한 효과의 정산을 구분한다. 취소했다고 실행 신원·효과 ID를 지우지 않는다.
10. 빈 큐에서도 복구가 진행된다. 활성 회전 자체가 복구 목록·wake·deadline의 대상이다.

### 2.2 Owner의 영속 형식 [설계]

현재 `SnapshotV2.rotation`을 확장한다. 기존 요청·본문·receipt 형식은 유지하고, 실행 부분은 선택 필드로 추가한다.

| 묶음 | 저장할 내용 | 용도 |
|---|---|---|
| 요청 | op_id, provider, canonical session row, channel, requested_at, 고정 expires_at, ticket digest | 요청·API 동일성 |
| Old | native UUID, execution nonce, 정확한 host locator·실행 증거 참조, O SourceId·binding 참조 | 종료 대상과 원문 고정 |
| New | 기동 전에 정한 native UUID, execution nonce, 준비된 launch manifest 참조 | 재부팅 뒤 다른 UUID·nonce 생성 방지 |
| 선택 | 예약 시 selector_revision, 자기 게시의 effect ID·반환 revision·receipt | 자기 게시와 외부 선택 구분 |
| 제어 | 영속 control_revision, 취소 원인, 취소된 시점의 phase | clear·stop 뒤 부활 방지 |
| 효과 | 요청 attempt, Old 종료, New 기동·초기 seed, 필요시 실패한 New 정리의 effect ID와 상태 | 효과별 정산 |
| 출력 | 장벽 전 관측 경계, Old 종료 뒤 최종 경계, 해당 경계의 drain 증거 | 같은 원문·최종 지점 확인 |
| 배리어 | phase, 일반 입력 보류 여부, cleanup 의무 | 입력 grant 차단 |
| 안내 | NoticeIntent, 영구 dedupe 키, enqueue receipt | 실패 안내의 영속성 |
| 재개 | next_due, watch_seq | 입력 없는 상태의 자동 재개 |

효과 ID는 (op_id, effect kind, ordinal)로 결정한다. 부팅·재조회·ACK 유실 때문에 새 ID를 만들지 않는다.

효과 상태는 최소한 다음을 구별한다.

```text
NotStarted
ArmedMayHaveStarted
Pending(reason)
Settled(receipt)
```

`ArmedMayHaveStarted`는 실행됐다는 뜻이 아니다. 실행 전에 영속해야 하는 불명 복구 경계다. `Settled`의 receipt에는 효과 종류에 맞는 증거가 들어간다.

기존 형식에 실행 필드가 없는 요청은 배리어가 없는 요청 기록으로 읽는다. 기존 `rotation: Some(...)`만으로 Old 종료나 New 기동을 시작하지 않는다.

### 2.3 PG의 역할 [설계]

PG 래치의 기본 키는 현행대로 (provider, native_session_id)다. 소진 행은 회전 실패·clear·재선택으로 삭제하지 않는다. 현행 insert도 PG 커밋 자체를 소진으로 정의한다. (근거: 래치 구현)

canonical session row에는 다음의 작은 상태를 둔다.

- `selector_revision`: 선택 사건의 단조 증가 번호.
- `selector_event`: 마지막 선택 사건 또는 자기 게시 효과의 ID.
- `active_rotation_op`, `rotation_owner_instance`: 진행 중 장벽의 라우팅 표식.

마지막 두 필드는 다른 노드가 장벽을 잊고 입력을 시작하지 않게 하는 포인터다. 본문과 phase의 정본은 Owner다. 새 lease나 만료 기반 소유권 이전은 만들지 않는다.

장벽 설치 순서는 다음과 같다.

1. 기존 전환·composer 권한 아래 direct catalog를 Installing으로 둔다.
2. Old/New 신원·효과 ID를 포함한 Owner 장벽을 영속한다.
3. 기대 selector revision과 소유 노드가 같은 PG row에 `active_rotation_op`를 조건부 기록한다.
4. 확인 결과를 Owner에 기록한다.
5. 그 뒤에만 종료 효과를 허가한다.

PG 표식 설치에 실패하면 효과는 0이다. Owner 장벽만 남은 재부팅도 같은 조건을 다시 판정한다. PG 표식만 보고 본문·효과 상태를 새로 만들어 진행하지 않는다.

### 2.4 영속 상태와 휘발 권한

다음은 부팅 때 재생성하지 않는다.

- 요청을 실제 송신할 일회용 permit.
- 진행 중 함수의 composer·transition guard.
- 이전 프로세스의 clear epoch 허가.
- 이전 mailbox incarnation에 발급한 입력 grant.

부팅은 저장된 효과를 조회·정산할 권한을 복원한다. 저장된 MayHaveStarted를 새 송신 허가로 바꾸지 않는다.

## 3. 요청·제출·배리어

### 3.1 자격

`src/services/transcript_rotation/eligibility.rs:26` (removed)의 `eligible`은 다음 모두를 요구한다.

- 설정된 소프트 상한 이상.
- Claude native 세션과 소유 노드·실행 신원이 확인됨.
- 정상적인 Ordinary 턴이 정확히 종료됨.
- Owner가 실제 유휴임.
- queued·claimed·attempted·retained delivery 의무, intervention, effort/restart 의무를 포함해 전체 입력 의무가 비어 있음.
- O adoption이 Committed.
- §6의 fresh output drain·captured 조건 충족.
- 미발화 CLI 예약, background child, Monitor 등 blocker 없음.
- 기존 입력 hold 없음.
- §4의 호스트 capabilities 충족.
- 해당 native UUID의 PG 래치 없음.
- 진행 중 다른 회전·인계·재시작 없음.

`front() == None`만으로 큐가 비었다고 보지 않는다. 현재 `front()`는 injection·closing·effort 상태 때문에도 None을 반환한다. (근거: Owner front·grant)

예약 inventory는 현재 `pending_schedule`의 보수적 의미를 유지한다. 읽기 실패·판독 불명은 자격 탈락이다. 예약 운반·재등록은 하지 않는다. (근거: 예약 판정)

### 3.2 AskDispatch를 세 동작으로 분리

현재 모델은 PG 소진·Owner 커밋·송신을 한 동작으로 합친다고 명시하고 있다. 4판에서는 이 추상화를 제거한다. (근거: 현재 AskDispatch)

| 행동 | 전제 | 영속 변화 | 송신 |
|---|---|---|---|
| AskConsume | 최신 자격 충족, 유효한 op, PG 래치 없음 | PG insert로 요청 기회 소진 | 0 |
| AskOwnerCommit | 이 실행이 받은 같은 op의 insert 성공, 선택·취소·마감 재확인 | Old에 고정한 요청 attempt를 MayHaveSent로 커밋 | 0 |
| AskSend | 직전 커밋에 대응하는 일회용 permit, 같은 Old 실행·입력 권한 | 기존 Owner attempt의 결과 정산 | 최대 1회 |

`AskOwnerCommit` 성공 뒤 발급되는 송신 permit은 휘발 상태다. `AskSend`는 실제 효과 경계를 넘기 전에 이를 소비한다.

실패 처분은 다음과 같다.

| 실패 지점 | 처분 |
|---|---|
| PG 오류·충돌 | 요청 attempt·송신 0. 충돌한 래치를 재사용해 송신하지 않는다. |
| PG 성공 뒤 Owner 저장 실패 | 소진됨·송신 0으로 끝난다. |
| PG 성공 뒤 clear·선택 변경·마감 | 소진 유지, 송신 0. |
| PG 성공 뒤 Owner 커밋 전 crash | 부팅 뒤 래치는 남지만 송신 권한은 없다. |
| Owner MayHaveSent 뒤 송신 전 crash | 송신 0일 수 있다. 부팅은 permit을 다시 만들지 않는다. |
| 송신 뒤 ACK 유실·crash | 기존 attempt만 정산한다. 요청을 다시 보내지 않는다. |

이 정책은 "한 번은 반드시 묻는다"보다 "두 번 묻지 않는다"를 우선한다. PG와 Owner 저장을 분산 트랜잭션으로 묶지 않는다.

### 3.3 인수인계 API

기존 경로를 유지한다.

```text
POST /api/sessions/{key}/rotation-handoff
GET  /api/sessions/{key}/rotation-handoff
```

POST는 본문과 receipt를 저장할 뿐 종료·기동을 허가하지 않는다.

검사 순서는 다음과 같다.

1. canonical session row, op, native UUID, ticket 신원 확인.
2. 저장된 동일 본문이면 최초 receipt 반환.
3. 저장된 다른 본문·다른 신원이면 409.
4. 저장 기록 없이 닫힌 ticket이면 410.
5. 최초 저장에 필요한 Owner가 복구되지 않았으면 503.
6. 성공하면 본문과 receipt를 같은 Owner 커밋으로 저장.

동일 receipt 재생이 closed 검사보다 먼저라는 현행 동작을 유지한다. (근거: API · receipt 판정)

저장 성공 뒤 실행 자격을 잃어도 receipt를 부정하지 않는다. 저장된 본문을 조회하는 것은 회전 재개 허가가 아니다.

### 3.4 배리어 진입

본문 저장 뒤 다음 순서를 따른다.

1. RotationRequest 턴의 정상 종료를 확인한다.
2. 같은 Old 실행·selector revision인지 확인한다.
3. 일반 입력·직접 입력·예약·blocker가 추가됐는지 확인한다.
4. 최신 Old source 경계를 읽고 fresh O drain을 확인한다.
5. seed의 기동 표현을 미리 준비한다. 본문 크기·인자 인코딩·파일 준비·지원 capability 실패는 이때 발견한다.
6. §2.3의 순서로 장벽과 Old/New 신원을 영속한다.

장벽 전 새 일반 입력은 이번 회전을 닫고 Old에서 처리한다. 이미 소진한 래치는 유지한다.

장벽 뒤 새 일반 입력은 기존 원문·출처·ticket 그대로 Owner에 보관한다. source ID나 message ID를 회전용으로 다시 발급하지 않는다.

## 4. 호스트 계약과 자동 정산

### 4.1 공통 인터페이스

회전 상태 기계 모듈(transcript_rotation 아래 machine, 예정)과 `recovery.rs`는 `InteractiveSessionHost`와 capabilities만 사용한다. HostKind, tmux 이름 규칙, Herdr pane 종류를 검사하지 않는다.

| 계약 | 의미 | 분류 |
|---|---|---|
| `capabilities()` | 아래 회전 계약의 지원 여부 | 읽기 |
| `prepare_fresh_exact(...)` | 고정 UUID·nonce·초기 seed의 launch manifest 준비 | 준비, provider 효과 없음 |
| `cooperative_exit(effect, authority)` | 정확한 실행에 협조적 종료 효과 요청 | 효과 |
| `settle_exit(effect, authority)` | 종료 효과의 수락·철회·종료 판정 | 조회·필요한 정산 mutation |
| `create(FreshExact)` | 준비한 New와 첫 user prompt를 한 기동으로 시작 | 효과 |
| `recover(execution)` | 저장된 실행과 같은 실행이 존재하는지 확인 | 읽기 |
| `settle_launch(effect, authority)` | 위치·실행 증거·자기 시작·attach·초기 seed 정산 | mutation 포함 |
| `observe_hold(execution)` | 기존 입력 hold의 존재·요약 | 읽기 |
| `settle_hold(target, composer_guard, notice_sink)` | 기존 hold resolver 실행 | mutation 포함 |
| `liveness`, `presence` | 기존 정확한 실행 관측 | 읽기 |

회전 자격에는 다음 능력이 필요하다.

- exact UUID·nonce로 fresh 기동.
- 초기 seed를 첫 user prompt로 전달.
- 기동 불명을 같은 효과·실행 신원으로 정산.
- 협조적 종료의 수락·미적용·종료 판정.
- native 입력과 경합해도 진행 중 턴을 자르지 않는 종료.
- New의 초기 seed보다 일반 입력이 앞서지 않는 기동 순서.

미검증 능력은 false다. 같은 CLI를 사용한다는 이유로 다른 호스트의 결과를 복사하지 않는다.

### 4.2 P1-1: 부분 `/exit`와 수락 불명

현행 종료 계획은 `Literal("/exit")`와 `Enter`를 분리한다. Herdr에는 한 요청으로 line과 Enter를 보내는 `send_line`이 있지만, 쓰기 뒤 오류는 여전히 Indeterminate다. 한 RPC라는 사실만으로 CLI의 명령 수락이나 늦은 적용 부재가 증명되지는 않는다. (근거: 분리된 종료 계획 · Herdr send_line · 불명 결과 계약)

4판의 종료 효과 키는 다음과 같다.

```text
(provider, old_native_uuid, old_execution_nonce, exit_effect_id)
```

지원 호스트의 종료 정산은 다음 상태를 구분해야 한다.

| 실제 효과 상태 | 허용되는 자동 행동 | Owner가 사용할 증거 |
|---|---|---|
| Unseen | 같은 effect ID에 취소 표식 기록 가능 | 앞으로 도착하는 같은 효과도 거절한다는 NotSentClosed |
| Queued | 적용 시작과 원자적으로 경쟁해 취소하거나 적용 | 취소 receipt 또는 적용 진행 상태 |
| Issuing | 같은 효과를 조회·정산 | 아직 취소 성공이나 CLI 수락으로 보지 않음 |
| ExitAccepted | 진행 턴 종료 뒤 협조적 종료를 관측 | CLI가 종료 명령을 수락한 receipt |
| Ended | 정확한 Old 종료를 확정 | 실행 신원에 묶인 종료 증거 |
| Cancelled | 같은 effect ID의 늦은 요청 거절 | 미적용·늦은 적용 차단 증거 |
| Ambiguous | 지원된 증거 경로로만 정산 | 시간·빈 화면으로 해소하지 않음 |

공통 결과는 다음 네 가지다.

```text
NotSentClosed(proof)
ExitAccepted(receipt)
Ended(execution_proof)
Pending(reason)
```

처분은 명확하다.

- NotSentClosed: Old로 해제할 수 있다.
- ExitAccepted: 실제 Old 종료까지 기다린다.
- Ended: Old 최종 출력 정산으로 간다.
- Pending: 효과 신원과 입력 custody를 보존한다.

`Alive && composer empty`는 어느 성공 결과도 만들지 않는다. `/exit`가 접수돼 composer가 비었지만 아직 실행되지 않았을 수 있기 때문이다.

#### 취소 표식의 의미

NotSentClosed는 단순한 "조회 결과 없음"이 아니다.

> 이 효과가 적용되지 않았으며, 이미 이동 중인 같은 effect ID의 요청도 이후 적용되지 않는다.

따라서 취소가 송신보다 먼저 수신자에 도착해도 같은 ID의 늦은 송신을 막아야 한다. 이미 Issuing이면 취소 성공을 반환해서는 안 된다.

#### 부분 전송의 처분

회전은 기존 Literal → Enter를 사용하지 않는다. 이미 부분 전송이 가능한 transport를 이름만 새 메서드로 감싸서 지원한다고 선언하지 않는다.

지원 adapter는 다음을 입증해야 한다.

- cooperative command admission이 native draft와도 안전하게 경합한다.
- `/exit`가 일반 prompt 문자열에 붙은 것을 종료 수락으로 오인하지 않는다.
- 수신자 crash가 효과 적용과 receipt 사이에 발생해도 같은 효과의 결과를 조회할 수 있거나, 그 crash로 exact 실행이 종료됐음을 확인할 수 있다.
- 취소 뒤 늦은 효과가 실행되지 않는다.

현재 raw PTY·socket ACK만으로 이 계약을 제공하지 못하는 조합은 활성화 대상이 아니다. 임의 Backspace, Enter 재전송, `/exit` 전체 재전송으로 대체하지 않는다.

이 효과 기록은 한 회전의 해당 실행에 한정한다. 새 전역 lease나 운영 명령으로 확장하지 않는다. 실제 수신자 지원이 필요한 조합은 구현 조각의 선행 검증에서 확인하며, 지원이 없으면 capability를 false로 유지한다.

### 4.3 기동 불명은 상태별로 정산

`recover()`의 SameExecution은 "같은 실행을 찾았다"는 뜻이다. 입력 준비 완료나 seed 수락을 뜻하지 않는다.

| Pending 상태 | 사용할 현행 경로 | 회전용 처분 |
|---|---|---|
| 위치·실행 증거 없음 | `herdr_turn/pending.rs:15–17,99–116`의 unplaced 정산 | 같은 launch effect를 찾아 판정한다. 새 nonce의 재기동으로 넘어가지 않는다. |
| 위치 있음, process evidence 없음 | 같은 파일 `:29–35`의 `never_attached::probe_again` 후 재조회 | 증거를 생성하는 기존 단계를 권한과 함께 호출한다. |
| 실행 증거 있음, 자기 SessionStart 없음 | 같은 파일 `:40–67` | New UUID·nonce·fresh launch의 자기 시작을 확인한다. |
| 자기 시작 있음 | 같은 파일 `:69` | 같은 실행에 attach한다. |
| recover의 사전 증거 부족 | `session_host/recover.rs:283–286` | `Unknown(NoStoredEvidence)` 반복만으로 정산했다고 하지 않는다. |

현행 unplaced 정산에는 retirement 뒤 `launched_source()`로 다시 기동하는 분기가 있다. 회전 adapter는 이 분기를 사용하지 않고, 기동 없음이 확정됐는지 또는 아직 불명인지를 공통 상태기계에 돌려준다. (근거: Pending 복구 · 읽기 recover의 전제)

NotStartedClosed는 New가 없다는 순간 관측에 더해 같은 launch effect가 뒤늦게 실행될 가능성도 닫혔다는 뜻이다. 이 증거가 없으면 Old 자동 복귀나 두 번째 create를 하지 않는다.

### 4.4 P1-3: seed를 최초 기동 입력으로 옮긴다

현재 hold resolver는 nonexact 본문에서 정상 관측이 계속돼도 Kept를 반환할 수 있다. 이를 "언젠가 Clear가 된다"는 회전의 전제로 사용하지 않는다. (근거: 본문 exact 판정 · Kept 처분)

[설계] FreshExact launch manifest

```text
new_native_uuid
new_execution_nonce
launch_effect_id
seed_owner_attempt_id
seed_body_digest
durable_seed_body_reference
```

순서는 다음과 같다.

1. 본문 원문과 launch manifest를 준비한다.
2. startup prompt 표현 가능 여부를 Old 종료 전에 확인한다.
3. Owner에 seed attempt와 launch effect를 영속한다.
4. Old 종료와 최종 출력 정산을 확인한다.
5. New를 seed가 첫 user prompt인 상태로 한 번 기동한다.
6. 자기 SessionStart·attach와 seed의 첫 user record 또는 동등한 receipt를 확인한다.
7. selector 게시 권한을 확인하고 일반 입력을 해제한다.

현재 launch config에는 최초 user prompt 필드가 없다. 이는 새 옵션이며, 기존 `system_prompt`로 대체하지 않는다. 기존 준비 함수가 전사 없는 UUID를 다른 UUID로 치환하는 동작도 FreshExact에서는 허용하지 않는다. (근거: 현재 launch config·인자 · 준비·UUID 선택)

세부 계약은 다음과 같다.

- 탭·행말 공백·끝 개행을 포함한 본문을 그대로 보존한다.
- 검증된 startup 입력 방식으로 표현할 수 없는 본문은 배리어 전 회전을 닫는다.
- 기동 후 paste/Enter fallback은 없다.
- seed 수락 증거는 New UUID·nonce·Owner attempt·digest에 묶인다.
- Created, SameExecution, 빈 composer만으로 seed 수락을 선언하지 않는다.
- ACK 유실·부팅 뒤 create나 seed를 다시 보내지 않는다.
- New의 첫 seed 기록 전 관리 입력과 native 입력의 순서를 보장할 수 없는 host/CLI 조합은 capability가 false다.

이 방식에서 회전 seed는 composer hold를 만들지 않는다. 기존 일반 입력의 hold resolver는 그대로 유지한다.

### 4.5 seed 실패와 안전한 해제

3판의 `seed Unknown + 안내 → New 해제`는 사용하지 않는다. 안내는 효과 정산의 증거가 아니다.

| 상태 | 처분 |
|---|---|
| New 기동이 확정 미실행이고 늦은 기동도 차단됨 | 외부 선택이 없다면 Old 경로로 해제한다. Old 실행이 이미 종료됐으면 다음 일반 입력이 기존 정확한 resume 경로를 사용한다. |
| New가 있고 seed 수락 확인 | New로 정상 완료한다. |
| New가 있고 seed가 확정 거절·미수락, 늦은 seed 적용도 없음 | 같은 host 계약으로 그 New만 협조적으로 정리한다. 종료·출력 정산 뒤 Old 또는 외부 선택으로 해제한다. |
| seed 수락 여부 불명 | 같은 attempt를 정산한다. 일반 입력·재송신·Old 재기동을 허가하지 않는다. |
| 사용자 clear·stop·Terminate가 이미 승리 | 사용자 제어의 정산으로 간다. 회전이 Old/New를 다시 만들지 않는다. |

실패한 New 정리에도 고정 effect ID를 쓴다. 별도 강제 kill 복구를 추가하지 않는다.

결과 안내가 필요하면 기존 순서인 NoticeIntent → persistent-dedupe enqueue → Owner receipt를 사용한다. 같은 op의 부팅·재시도는 같은 dedupe 키를 사용한다. 안내를 보냈다는 이유로 미정산 효과나 기존 hold를 무시하지 않는다.

## 5. selector 선택 사건과 CAS

### 5.1 UUID 값만으로는 충분하지 않다

현재 `move_provider_selector_pg`는 `claude_session_id = ANY(left)`만 비교한다. 호출부는 캐시를 먼저 바꾸며 `Ok(false)`도 Done으로 처리한다. 4판에서는 둘 다 수정 대상으로 명시한다. (근거: 현행 CAS · cache-first·false 처리)

`recorded_at`도 revision으로 쓰지 않는다. 현행 rebind는 같은 UUID이면 그 시각을 유지할 수 있다. (근거: rebind 저장 · manual rebind transaction)

### 5.2 revision 증가 규칙 [설계]

선택 revision은 작은 DB trigger 하나가 소유한다.

> 실제 selector 값이 바뀌거나 `selector_event`가 바뀌면 한 UPDATE당 한 번 증가한다.

- 명시적 같은 UUID 재선택은 새 `selector_event`를 전달한다.
- heartbeat·반복 관측은 값과 event를 유지한다.
- event를 모르는 기존 setter가 실제 값을 바꾸면 과거의 자기 게시 event를 지운다.
- semantic helper가 revision을 따로 올려 trigger와 이중 증가시키지 않는다.
- 자기 게시 결과는 trigger가 반영된 revision/event를 RETURNING으로 받는다.

같은 값 선택 사건을 기록해야 하는 경계는 다음이다.

- `/resume`.
- manual rebind.
- 명시적 clear·provider reset.
- 회전의 exact New가 아닌 native 실행 교체·선택.
- 회전 자신의 selector 게시·안전한 rollback.

모든 setter에 회전 전용 fence를 흩뿌리지 않는다. 실제 값 변경은 DB 경계가 포착하고, 값이 같아도 의미가 있는 사용자 선택 경계만 명시적 event를 추가한다.

### 5.3 자기 SessionStart

다음을 모두 만족해야 자기 시작이다.

```text
same op_id
same fixed New native UUID
same New execution nonce
same prepared launch identity
same canonical channel/session row
```

UUID가 New와 같다는 이유만으로 자기 사건으로 보지 않는다. 같은 UUID의 새 실행도 구분한다.

자기 SessionStart가 selector를 먼저 게시하더라도 반환된 게시 receipt를 Owner에 남긴다. 이후 SeedDone은 그 receipt와 최신 revision을 확인한다. 지연된 SeedDone이 {Old, New} 집합 CAS를 다시 수행하지 않는다.

### 5.4 CAS 결과 처분

| 결과 | 처분 |
|---|---|
| 성공 | 반환 revision·event·실행 신원을 Owner에 기록한 뒤 캐시를 반영한다. |
| `Ok(false)` | canonical row를 다시 읽는다. |
| 재조회에서 같은 자기 publish_effect_id·New 실행 확인 | 이전 CAS 성공 뒤 ACK·Owner 기록이 유실된 것으로 복구한다. |
| 더 최신 외부 revision/event | Superseded. 그 선택을 보존하고 미래 회전 효과를 중단한다. |
| row 삭제·clear·provider 변경 | 취소·정리 경로로 간다. |
| 재조회 실패·신원 불명 | 장벽과 정산 의무를 유지한다. 성공·Old·New를 추측하지 않는다. |

재조회에서 자기 게시가 확인돼도 Owner에 durable cancellation이 있으면 Done으로 가지 않는다. cleanup 증거로만 사용한다.

### 5.5 선택·release·grant의 관계

manual rebind도 선택 commit와 캐시 반영의 짧은 구간에서 기존 transition lock에 참여한다. Pending 전체 동안 잠금을 잡지 않는다.

최종 일반 입력 grant에는 다음을 묶는다.

```text
current selector revision
current exact execution
current Owner control revision
current mailbox incarnation
```

실제 mutation 직전에 다시 유효성을 확인한다. 최신 캐시를 만들었더라도 이미 발급한 오래된 grant가 발사돼서는 안 된다.

외부 선택은 미래 회전 효과와 게시 권한을 취소한다. 이미 시작한 `/exit`·create의 정산 의무는 남는다. 살아 있는 pane를 채택한 사실을 그 pane의 종료 증거로 보지 않는다.

## 6. tui_o 원문 범위·게시·최종 drain

### 6.1 eligible의 captured 계약

현재 Undelivered에는 8개 부채 카운터 외에 `asked`와 `captured`가 있다. `eligible()`은 현재 `captured`를 검사하지 않는다. (근거: 현재 자격 검사 · Undelivered)

4판의 자격 증거는 다음 순서로 만든다.

1. 정확한 Old native UUID·nonce·binding·`SourceId`를 확인한다.
2. 해당 원문의 필요한 경계 `required_through`를 읽는다.
3. 그 뒤 `undelivered_after`로 새 O poll을 요청한다.
4. 다음을 모두 검사한다.

```text
owed == 0
notice_owed == 0
prepared == 0
unsealed == 0
uncaptured == 0
binding_pending == 0
posting == 0

exact Old source의 captured 항목 존재
captured_through >= required_through
관측이 required_through를 읽은 뒤 시작한 O poll의 결과
binding/source identity가 여전히 동일
```

actor 없음, fresh 응답 없음, captured 항목 없음, source 불일치, 원문 읽기 실패는 부적격이다.

현재 `carried_turn_close::o_delivered_through`가 경계 뒤 fresh 관측과 captured 비교의 선례다. 다만 그 함수의 `owed == notice_owed`는 입력 안내를 제외하는 전용 조건이므로 회전에 복사하지 않는다. 회전은 두 값 모두 0을 요구한다. (근거: fresh 관측과 captured 선례)

### 6.2 세 번 검사한다

| 시점 | 필요한 경계 |
|---|---|
| 요청 자격 | 직전 정상 Ordinary 턴의 동일 source 경계 |
| 배리어 직전 | RotationRequest 턴 종료 뒤 새로 읽은 경계 |
| Old 실제 종료 뒤 | 종료 뒤 다시 읽은 최종 경계 |

Old 종료 전 관측한 파일 길이를 최종 지점으로 재사용하지 않는다. 종료 처리·native 턴·마지막 기록 때문에 tail이 늘어날 수 있다.

Old 종료 직후 O 의무가 남아 있을 수 있다. 이때 source·reader·spool·ledger를 유지하고 drain한다. New 기동과 Old source 은퇴는 최종 경계 정산 뒤에만 가능하다.

### 6.3 게시 신원을 유지한다

회전은 기존 tui_o actor/store를 초기화하지 않는다. 기존 출력 identity를 그대로 사용한다.

```text
원문 발생 신원:
  SourceId + native record range + unit occurrence + piece index

기존 전달 키:
  UnitKey + piece index
```

원문 발생 신원과 전달 키를 모형에서 분리한다. 잘못된 새 키를 발급해 같은 원문을 다시 게시한 경우도 중복으로 세기 위해서다.

같은 문자열을 다른 턴이 출력한 것은 별개다. 반대로 같은 Old 구간을 다음 상황에서 다시 읽은 것은 같은 출력이다.

- ACK 유실 뒤 history 확인.
- 허용된 local retry.
- dcserver 부팅.
- Old 종료 전후의 마지막 파생.
- New binding 적용.
- 동일 binding의 재적용.

현행 O는 원문 SourceId·range를 보관하고, Prepared 뒤 POST를 시작하며, 불명 결과를 history로 정산한다. local retry도 원래 piece 정보를 재사용한다. 회전은 이 경로를 호출한다. (근거: 원문 구간 · Prepared·POST · local retry)

### 6.4 NoDuplicatePost의 의미

4판에서는 다음 두 항목을 모두 검사한다.

```text
같은 회전 안내의 외부 생성 수 <= 1

모든 원문 piece p에 대해:
  p를 나타내는 모든 전달 키로 생성된 외부 메시지 수의 합 <= 1
```

POST 시도 횟수와 실제 외부 생성 횟수를 분리한다. 첫 시도가 실제로 생성하지 않았으면 같은 piece의 재시도가 가능하다.

함께 필요한 불변식은 다음이다.

- OutputIdentityStable
- NoOutputWithoutPrepared
- OObligationPreserved
- FinalCaptureCovered
- NoStaleDrain
- NoDuplicateNotice

NoDuplicatePost만 검사하면 잘못된 재키잉으로 중복을 숨길 수 있으므로 위 규칙을 함께 둔다.

### 6.5 기존 O와의 합성 경계

이 설계는 회전 때문에 중복 게시 권한이 생기지 않음을 증명한다. 외부 서비스가 게시를 수락한 뒤 history에서 숨기거나, 미게시 판정 뒤 이전 요청을 늦게 수락하는 모든 환경까지 로컬 기록만으로 무조건 exactly-once라고 주장하지 않는다.

모형에서 다음을 분리한다.

- 기존 O의 수락·조회·재시도 계약을 합성하는 지원 환경.
- 그 계약을 약화한 LateRemoteCommit·불완전한 history 환경.

후자는 별도 탐침으로 남긴다. timeout을 미게시 증거로 바꾸거나, 공정성으로 history의 정확성을 강제해 GREEN을 만들지 않는다.

## 7. 입력 게이트와 정상 완료 트리거

### 7.1 직접 입력 게이트

게이트는 다음 순서로 실제 mutation과 같은 임계 구간에 둔다.

1. canonical channel·row·host target·execution을 resolve한다.
2. 기존 composer mutation lock을 잡는다.
3. target identity와 회전·clear·boot 상태를 다시 확인한다.
4. DirectOrigin permit을 얻는다.
5. permit이 여전히 유효할 때만 키를 보낸다.

장벽 중에는 기존 실패 구조의 NotSent 또는 HTTP 409로 반환하고 키 0을 보장한다.

Owner 요청·seed의 예외는 임의 문자열 origin으로 얻을 수 없다. Owner가 발급한 정확한 ticket·effect 권한만 예외다.

### 7.2 KE `session.sendCommand`

현재 KE 경로는 `session_command_target` 뒤 `tmux_send.send_keys`를 직접 호출한다. 임의 String을 받으며 기존 submission 게이트를 지나지 않는다. (근거: 등록·송신 경계)

따라서 `exec_ops.rs:513`의 실제 송신을 앞 절의 공통 direct admission으로 감싼다.

- target 조회 때 한 번 검사하는 것으로 끝내지 않는다.
- New target은 create 전에 장벽 catalog에 포함한다.
- 크레이트 의존 방향 때문에 직접 호출이 불가능하면 기존 installed callback 방식의 작은 admission port를 사용한다.
- `session.kill`은 직접 입력이 아닌 명시적 종료 제어로 분류한다.

### 7.3 공통 완료 경계

`FinishTurnIfMatches` 한 arm만 후킹하지 않는다. 현재 공통 finalize는 정상 완료뿐 아니라 cancellation 경로에서도 호출된다. 일부 경로는 finalize 전에 episode를 detach한다. (근거: 공통 finalize · episode 완료 · policy close)

[설계] detach 전에 `CompletionEvidence`를 만든다.

```text
exact turn/episode identity
input origin
completion cause
실제로 해당 episode를 release했는지
```

공통 완료 뒤 다음 조건일 때만 회전 후보 wake를 만든다.

```text
Ordinary
AND NormalCompletion
AND exact episode release 성공
AND Owner가 실제 idle
```

실제 Reserve는 Owner에서 전체 자격을 다시 검사한다. RotationRequest·RotationSeed·cancel·clear·kill·행정적 recovery release는 후보가 아니다.

## 8. clear·인접 제어·부팅·incarnation

### 8.1 clear는 세 단계다

현재 clear는 epoch 시작, 전환 잠금 대기, Owner clear, selector 처리, 실제 teardown을 나눠 수행한다. `clear_teardown::wait_idle`도 현재 모든 host 경로의 공통 동작이 아니다. (근거: clear 순서 · teardown 분기)

4판의 단계는 다음과 같다.

| 단계 | 책임 |
|---|---|
| ClearBegin | 새 회전 효과와 일반 grant를 막는 현재 프로세스의 control gate를 세운다. |
| OwnerClearCommit | 회전 취소·control revision 증가·기존 clear의 입력 처분을 같은 Owner 커밋으로 저장한다. 효과 ID·Old/New 신원은 cleanup을 위해 남긴다. |
| ClearEffectsSettled / ClearTeardownDone | 이미 시작한 효과를 정확한 실행에 대해 정산하고 기존 clear teardown을 완료한다. 그 뒤 control gate와 PG 장벽 표식을 정리한다. |

회전 장벽을 내리는 것과 입력을 허가하는 것은 같지 않다. clear가 진행 중이면 control gate가 계속 입력을 막는다.

scratch Owner adopt도 같은 `clear_all` 경로를 사용한다. 현행 `clear_all`의 durable commit과 front revoke 경계에 회전 취소를 함께 넣는다. (근거: scratch adopt·clear · clear_all commit)

### 8.2 epoch 확인과 Owner 커밋을 실제로 선형화한다

`Epoch::unchanged()`를 읽고 잠금을 놓은 뒤 Owner를 커밋하는 것을 원자적이라고 설명하지 않는다.

[설계] 기존 clear epoch cell에 짧은 `commit_if_current` 경계를 둔다. 그 경계 안에서 다음을 함께 판정한다.

- clearing 여부.
- 현재 process epoch.
- Owner의 op/effect/control revision.
- 해당 Owner release 또는 grant 커밋.

이 구간에서는 네트워크 IO나 host 대기를 하지 않는다. clear의 begin도 같은 cell을 통해 선형화한다. Pending 전체를 잠그지 않는다.

PG CAS와 Owner 파일은 하나의 트랜잭션이 아니다. clear와 겹쳐 늦은 PG CAS가 성공할 수 있다는 중간 상태를 모형에 남긴다. 그러나 그 성공은 durable cancellation 뒤에는 다음을 허가하지 못한다.

- 캐시의 실행 가능한 게시.
- Owner release.
- 일반 입력 grant.
- 새로운 회전 효과.

부팅도 Owner의 durable cancellation을 먼저 읽고 PG 결과를 cleanup 증거로 처리한다.

### 8.3 인접 제어의 의미

| 제어 | 회전 처분 |
|---|---|
| 개별 대기 입력 Cancel | 해당 입력만 기존 계약대로 취소한다. 요청·seed 자체가 대상이면 op도 닫는다. |
| `/cancel-queued` | 대기 입력을 취소한다. 별도의 active 회전 효과를 성공·종료로 바꾸지 않는다. |
| active Cancel·`/stop`·agent stop | active turn 유무와 별개로 회전에 UserStop을 전달하고 미래 효과를 막는다. 이미 시작한 효과는 정산한다. |
| Terminate·force-kill·KE kill | 기존 명시적 종료를 수행한다. exact 종료 증거가 회전 정산을 해소할 수 있다. |
| channel clear | 위 세 단계. 과거 seed 재주입·Old 자동 부활 금지. |
| `/resume`·manual rebind·provider reset | 새 선택 사건을 기록한다. 미래 회전 효과·게시 권한 취소. 이미 시작한 효과의 부채는 유지한다. |
| `/restart` | 회전 취소 → 기존 reset/kill 정산 → 기존 restart seed의 권한 순서를 따른다. 회전 seed와 합치지 않는다. |
| idle-kill·lease 상실·prompt-too-long | exact 실행 변경·종료 관측으로 처리한다. 새로운 회전 create의 허가가 아니다. |
| compact | 입력을 막는 active 회전 동안 억제한다. Done·Closed 이력이 남아 있다는 이유로 계속 억제하지 않는다. |

외부 선택이 미정산 `/exit`를 가진 같은 exact 실행을 고르면, 선택은 보존하되 그 효과가 닫히기 전 ordinary grant를 열지 않는다. 사용자에게 새 복구 명령을 요구하지 않고 같은 정산을 계속한다.

### 8.4 빈 큐 wake

현행 drive의 실제 handoff loop는 front에 결합돼 있다. front loop 뒤 settled callback과 기존 deadline scheduler를 회전에도 연결한다. (근거: drive·idle callback · deadline)

- `settle_due`는 기존 head/readiness/notice due와 회전의 due 중 가장 이른 것을 반환한다.
- 회전 watch는 op_id/effect_id/watch_seq로 구분한다.
- front가 없어도 회전의 정산 pass를 수행한다.
- host evidence, SessionStart, O poll, 선택 변경, due 도달이 wake 원인이다.
- 회전을 깨우려고 가짜 queue front나 사람 message ID를 만들지 않는다.
- 오래된 watch는 새 incarnation의 권한이 되지 않는다.

### 8.5 재시작·부팅 순서

1. 기존 queue catalog를 읽는다.
2. 입력 없는 active rotation, unresolved effect, cleanup, notice 의무가 있는 채널도 복구 대상으로 고른다.
3. Owner 파일을 채택하고 미확정 저장을 복구한다.
4. Old/New 신원·효과 ID·장벽·취소를 복원한다.
5. direct catalog를 복원한다. 이때까지 해당 채널은 Loading이다.
6. PG의 active marker·selector revision·게시 receipt를 대조한다.
7. Started/MayHaveStarted 효과를 Pending으로 정산한다.
8. 회전 watch·due를 재등록한다.
9. 기존 native input 준비가 완료된 뒤 일반 wake를 연다.

현재 부팅 catalog는 held input·unfinished handoff·source ack를 중심으로 고른다. 여기에 회전 의무를 추가해야 한다. 일반 wake 앞의 실제 삽입점도 확인했다. (근거: catalog · Owner 복구 후 wake)

### 8.6 crash 지점별 처분

| crash 지점 | 부팅 처분 |
|---|---|
| PG 소진 전 | 최신 자격으로 새 후보를 판정할 수 있다. |
| PG 소진 뒤 Owner 없음 | 소진 유지, 요청 송신 0으로 종결 가능. |
| Owner 요청 커밋 뒤 | 송신 permit을 복원하지 않는다. 기존 attempt·마감만 정산한다. |
| 본문 저장 뒤 배리어 전 | receipt 재생 가능. 선택·입력·마감·출력을 다시 검사한다. |
| Owner 장벽 뒤 PG marker 확인 전 | 효과 0을 유지하고 marker 설치 결과를 대조한다. |
| stop Armed/Pending | 같은 exit effect를 조회·취소·종료 판정한다. |
| Old 종료 뒤 final drain 전 | 같은 Old source의 종료 뒤 최종 경계를 다시 확인한다. |
| launch Armed/Pending | 같은 UUID·nonce·effect를 찾는다. 두 번째 create 없음. |
| New 실행 확인 뒤 seed 증거 전 | 자기 시작·attach·첫 user record를 정산한다. |
| PG 게시 성공 뒤 Owner receipt 전 | 같은 publish effect·실행·revision을 재조회한다. |
| CAS false 뒤 재조회 전 | 재조회를 다시 한다. stale cache로 완료하지 않는다. |
| clear Owner 커밋 뒤 teardown 전 | 취소를 우선하고 저장된 정확한 실행·효과 cleanup을 계속한다. |
| 안내 enqueue 뒤 Owner receipt 전 | 같은 persistent dedupe 키로 재조회·enqueue한다. |
| Done 뒤 | 출력·정리 의무가 남았으면 그것만 계속한다. |

### 8.7 incarnation과 두 노드

- 프로세스 내부 epoch 숫자가 부팅 전후 같다는 이유로 허가를 이어받지 않는다.
- callback은 요청을 보낸 원래 mailbox handle에 묶는다. channel로 새 handle을 찾아 오래된 권한을 전달하지 않는다.
- 같은 native UUID라도 execution nonce가 바뀌면 다른 실행이다.
- PG 래치는 두 노드의 중복 요청 기회를 막는다.
- 진행 중 회전은 시작한 소유 노드가 정산한다. 다른 노드는 PG active marker를 보고 새 회전이나 일반 전달을 시작하지 않는다.
- 본문·Owner 상태가 없는 노드가 PG 래치만으로 회전을 이어 만들지 않는다.
- 소유권 변경은 회전의 미래 효과를 중단시키는 사건이다. 기존 cluster/host 권한 검사를 계속 사용하며 새 자동 상태 이전 체계를 추가하지 않는다.

기존 mailbox incarnation도 follow-up을 원래 handle에 묶도록 정의한다. (근거: incarnation 계약)

## 9. 진입점 전수표

아래는 회전이 생성·소비하는 의미 경계의 전수표다. 같은 경계 아래의 단순 helper는 묶었다. 좌표는 기준 SHA의 현재 위치이며, [신규]는 구현할 접점이다.

### 9.1 요청·출력·호스트·복구

| ID | 현행 file:line | 4판 연결 |
|---|---|---|
| R01 | `src/services/transcript_rotation/eligibility.rs:26–44` (removed) | fresh captured 범위·source 동일성 추가 |
| R02 | `src/services/transcript_rotation/schedules.rs:6–8` (removed) | 미발화·불명 예약이면 부적격 |
| R03 | `src/db/transcript_rotation_requests.rs:12–33` | AskConsume, 소진 유지 |
| R04 | `src/services/turn_orchestrator/queued_head/v2/rotation.rs:176–217` | 시험용 reserve를 생산용 세 단계 요청으로 확장 |
| R05 | `src/services/turn_orchestrator/queued_head/v2/rotation.rs:142–169,221–249` | 본문·receipt 저장과 replay 우선순위 유지 |
| R06 | `src/server/routes/transcript_rotation.rs:20–61,71–126` | API gate·canonical target·소유 노드 유지 |
| R07 | `src/services/turn_orchestrator/queued_head/v2.rs:433–441,481–495` | active rotation/control barrier의 front·grant 차단 |
| R08 | `src/services/turn_orchestrator/queued_head/compat.rs:28–49` | 회전 의무와 입력 의무의 구분; 복구 대상 판정 연결 |
| R09 | `src/services/tui_o/writer/host.rs:296–320` | 경계 관측 뒤 fresh Undelivered 요청 |
| R10 | `src/services/tui_o/writer/actor.rs:58–80,573–625` | 부채·asked·captured 증거 |
| R11 | `src/services/tui_o/writer/pieces.rs:46–50,121–132` | 원문 구간별 출력 identity |
| R12 | `src/services/tui_o/writer/deliver.rs:565–611,753–844` | 기존 Prepared·POST·불명 정산 |
| R13 | `src/services/tui_o/writer/local_retry.rs:22–49,83–120` | 같은 원문 piece의 제한된 재시도 |
| R14 | `src/services/tui_o/writer/restart_end.rs:23–45,235–259,454–467` | exact Old 종료·최종 cutoff |
| R15 | `src/services/claude/session_handoff.rs` (T3 이전 53–107행) | 기존 분리 exit 계획을 회전에 사용하지 않음 |
| R16 | `src/services/session_host/herdr_gate.rs:630–643` | 단일 line 기반은 재사용 가능; 의미적 정산 능력은 별도 검증 |
| R17 | `src/services/session_host/create.rs:30–76,173–195` | `FreshExact(initial_seed)`·효과 결과 연결 |
| R18 | `src/services/session_host/recover.rs:249–286` | 읽기 recover와 mutable settlement 구분 |
| R19 | `src/services/claude/herdr_turn/pending.rs:15–69,99–116` | unplaced·evidence·start·attach; 자동 재기동 금지 |
| R20 | `src/services/claude_tui/session.rs:297–310,444–473` | 최초 user prompt launch 옵션 |
| R21 | `src/services/claude/tui_session_launch/prepared.rs,119–151` | 사전 준비, FreshExact의 UUID 치환 금지 |
| R22 | `src/services/claude/herdr_turn/hold_record.rs:93–98` 및 `hold_resolve.rs:154–227` | 기존 hold는 자격·정산에 사용; seed liveness 의존 제거 |
| R23 | `src/services/discord/queue_io/input_owner/drive.rs:117–146,164–206` | 빈 큐 정산·due 재등록 |
| R24 | `src/services/discord/queue_io/input_owner/recovery.rs:8–44,51–63` | 복구·settle_due에 회전 의무 포함 |
| R25 | `src/services/turn_orchestrator/pending_queue_persistence/queued_recovery.rs:91–99` | 입력 없는 active rotation 복구 |
| R26 | `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:188–214` | 일반 wake 전 회전 복원 |
| R27 | `src/services/discord/runtime_bootstrap/queued_recovery.rs:54–58,335–343` | Gateway·worker 복구와 intake 개방 |
| R28 | `src/services/discord/queue_io/input_owner/notice.rs:8–35,90–112` 및 `retained_notice.rs:47` | 회전 NoticeIntent·persistent dedupe·receipt |
| R29 | 회전 상태 기계 모듈(transcript_rotation 아래 machine, 예정), `recovery.rs`, `drain.rs` (삭제됨) [신규] | host 종류를 모르는 공통 상태기계 |

### 9.2 직접 입력과 완료 경계

| ID | 현행 file:line | 4판 연결 |
|---|---|---|
| I01 | `src/services/discord/queue_io/input_owner/ingress.rs:398–417,536` | 사람·봇 live/worker 입력의 기존 custody |
| I02 | `src/services/discord/queue_io/input_owner/origin.rs:5–17,156–160` | 출처·실행 분류, RotationRequest/Seed 추가 |
| I03 | `src/services/discord/queue_io/input_owner/routine.rs,318,362–366` | TUI routine·synthetic ticket 유지 |
| I04 | `src/services/claude_tui/tui_relay.rs:249,279` | `/tui/send` mutation lock 안 gate |
| I05 | [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L142-L152) | DirectOrigin gate |
| I06 | `src/services/discord/commands/tui_passthrough.rs:274,308` | passthrough가 공통 gate를 통과 |
| I07 | `src/services/discord/commands/tui_passthrough/herdr_settings.rs:186,205–216` | 설정 키 적용 직전 gate |
| I08 | `src/services/discord/health/turn_deliver/inject.rs:475,603–645,810–839` | health 직접 주입 gate |
| I09 | `src/services/discord/health/turn_deliver/inject/herdr.rs:79–114` | Herdr 주입 mutation 직전 gate |
| I10 | `src/engine/ops/exec_ops.rs:464–513` | KE sendCommand gate 추가 |
| I11 | `src/services/claude_compact_trigger.rs:237–279,382–434` | active rotation 동안 compact 억제 |
| I12 | `src/services/turn_orchestrator.rs:1569–1623,2338–2393` | 공통 완료 evidence·후보 wake |
| I13 | `src/services/turn_orchestrator/episode_identity.rs:249–322,410–444,664–693` | 정상·token·cancel 완료 구분 |
| I14 | `src/services/turn_orchestrator/episode_identity.rs` | 같은 완료 seam |
| I15 | [policy_close (묶음 A 기록 L378–411)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/turn_orchestrator/policy_close.rs#L378-L411) | detach 전 origin·identity 보존 |
| I16 | 사람 pane 직접 입력 — AgentDesk mutation 진입점 없음 | host capability와 native 사건으로 모형화 |

### 9.3 선택·제어

| ID | 현행 file:line | 4판 연결 |
|---|---|---|
| C01 | `src/services/discord/commands/control.rs:549–664` | clear 세 단계 |
| C02 | `src/services/turn_orchestrator/queued_head/v2/clear.rs:20–88,171–255` | scratch 포함 durable 취소·입력 처분 |
| C03 | `src/services/discord/commands/control/clear_teardown.rs:75–79,119` | host 공통이라고 가정하지 않고 exact cleanup 연결 |
| C04 | `src/services/herdr_launch/clear_epoch.rs:46,57,152,204` | 현재 process 허가와 짧은 commit 경계 |
| C05 | `src/services/discord/commands/control.rs`의 `cmd_stop` 및 `commands/stop.rs:87,101,119` | slash·HTTP·agent stop |
| C06 | `src/services/discord/commands/control.rs`의 `cmd_cancel_queued` 및 `queued_head/v2/control.rs:387` | 대기 입력 취소 |
| C07 | `src/server/routes/herdr_terminate.rs:39,92–94` 및 `discord/herdr_terminate.rs:354,394,447` | 명시적 exact 종료 |
| C08 | 현재 `src/services/dispatched_sessions/termination.rs` | force-kill 결과 정산 |
| C09 | `src/engine/ops/exec_ops.rs:530–550` | KE kill을 제어 사건으로 연결 |
| C10 | `src/services/session_resume.rs:291–321,500–529` | 같은 UUID 포함 새 선택 event |
| C11 | `src/services/discord/recovery_engine/manual_rebind/mod.rs:334` 및 `src/db/dispatched_sessions/rebind_override.rs:14–21,54–70` | live adoption·선택 event·짧은 transition 참여 |
| C12 | `src/services/discord/adk_session_selector.rs:20–28` 및 `src/db/dispatched_sessions.rs` | selector clear/reset |
| C13 | `src/services/discord/tui_prompt_relay/session_rotation_settle/selector.rs:89–143` | exact 자기 게시, DB-first, false 재조회 |
| C14 | `src/db/dispatched_sessions/rotation_selector.rs:5–24` | revision·event 조건부 게시 |
| C15 | `src/services/discord/commands/restart.rs:214–264,302–334` | reset과 restart seed를 분리해 연결 |
| C16 | `src/services/discord/commands/restart/herdr.rs:30,257,375,435` | 현재 Herdr restart 경로 포함 |
| C17 | `src/services/discord/queue_io/input_owner/restart_seed.rs:42–76,79–138,159–165` | 기존 restart seed 신원·철회 유지 |
| C18 | [T3 이전 terminal abort exits](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_abort_exits.rs#L117-L153) | prompt-too-long의 실행 종료 관측 |

현재 main에는 Herdr `/restart` 경로가 있다. `/resume`의 host 제한과 `/restart` 지원을 하나로 취급하지 않는다.

## 10. 입력 출처 분류표

| 출처 | 소유권·신원 | 배리어 전 | 배리어 중·복구 중 |
|---|---|---|---|
| Discord 사람 입력 | 기존 Owner 원문·ticket | 회전을 닫고 Old로 | 같은 원문·ticket 보관 |
| iMessage | GUID 기반 기존 신원 | 동일 | 동일 |
| Decision | 승인된 event origin | 동일 | 동일; event settlement 유지 |
| 봇·agent message | 기존 출처·취소 권한 유지 | 동일 | 동일 |
| HTTP turn / TUI routine | 실제 실행 대상이 TUI일 때 Owner | 동일 | 동일 |
| Process routine·비TUI provider | 기존 실행 경로 | 회전 대상 아님 | 회전 대상 아님 |
| Remote TUI 입력 | 대상 노드의 Owner | 대상 노드에서 판정 | active marker·소유권에 따라 보관·거절 |
| RotationRequest | Old 고정 Owner attempt | 최대 한 번 요청 | 새 요청 생성 없음 |
| RotationSeed | New 고정 launch attempt | 본문·manifest 준비 | New 최초 기동 입력, 재송신 없음 |
| 인수인계 API | op·ticket·본문 digest | 저장만 | receipt replay 또는 닫힌 ticket 응답 |
| `/tui/send` | DirectOrigin | 회전 포기 후 정상 처리 | mutation 직전 NotSent |
| slash passthrough | DirectOrigin | 동일 | 동일 |
| Herdr 설정 키 | DirectOrigin | 동일 | 동일 |
| health inject | 기존 직접 입력 권한 | 동일 | 동일 |
| KE `session.sendCommand` | DirectOrigin | 동일 | 동일 |
| CLI 예약 발화 | CLI 내부 상태 | 미발화 예약이면 자격 없음; 새 발화면 회전 포기 | 종료 capability·native 사건으로 관측 |
| 사람 pane 직접 입력 | 사람의 native 입력 | 새 턴·draft·작업을 관측하면 배리어 진입 취소 | AgentDesk lock으로 차단했다고 주장하지 않음 |
| in-pane `/clear`·새 SessionStart | native 선택 사건 | 회전 포기 | exact 자기 New 외에는 외부 선택 |
| tool_result·child 완료 | 해당 턴·source의 일부 | blocker·출력 경계에 반영 | 기존 source custody 유지 |
| effort continuation | 기존 op | 상호 배타 | 회전 취소 뒤 기존 권한 |
| restart seed | 기존 restart op | 상호 배타 | reset 정산 뒤 별도 기존 seed |

### native 입력과 인수인계 신선성

NoTurnCut과 인수인계 내용의 신선성은 별개다.

- 배리어·종료 허가 전에 관측한 새 native 작업은 이번 회전을 취소한다.
- 종료 명령 수락 뒤 native 턴이 시작되는 경우에는 검증된 cooperative-exit 계약으로 턴 절단을 막는다.
- 그 턴의 출력은 Old 최종 drain에 포함한다.
- 이미 제출한 인수인계 본문에 그 후의 native 작업 내용이 자동 반영되지는 않는다.
- 그 창에서 사람이 만든 세션 전용 예약·background 작업도 자동 운반하지 않는다.

이 제한에 "최대 30초" 같은 증명되지 않은 상한을 붙이지 않는다.

## 11. 3판 P1 네 건의 해소 대조표

아래의 "닫는 방식"은 4판의 지원 영역에서 해당 반례를 허용하지 않는 설계다. 실제 adapter 구현·TLC·독립 리뷰의 완료 판정은 §14의 검증을 따른다.

| 3판 P1 | 어떻게 닫는가 | 설계 절 | 모형 행동·불변식 | 필수 판별 검증 |
|---|---|---|---|---|
| P1-1 부분 `/exit` 뒤 영구 Pending | 분리 Literal/Enter 경로 제거. 효과 ID별 수락·취소·종료 증거를 요구한다. raw 전송만 가능한 host는 배리어 전 제외. 빈 큐 정산을 실제 due/wake에 연결한다. | §4.2–4.3, §8.4 | ExitQueue, ExitCancel, ExitIssue, ExitAccepted, ProbeExit, ObserveEnded; ExitCancellationFinal, NoStrayEffect, UnsupportedHasNoEffects, RotationWakeRestored | partial literal, native draft 경합, 수신자 crash, 취소 뒤 늦은 RPC. 관측 정상인 잔류 상태를 가용성 장애로 숨기지 않음 |
| P1-2 Old 재선택을 마지막 CAS가 덮음 | 같은 값 선택도 revision/event 증가. 자기 게시 receipt를 기록하고 final SeedDone은 최신 권한을 확인. false CAS 뒤 재조회. | §5, §8.1–8.2 | ExternalChoose(Old/New/Other), SelfPublish, ReadAfterCASFalse, PublishReceiptRecord; RespectExternalSelection, NoFalseCasCompletion, NoStaleGrant | New 자기 게시 → seed 턴 종료 → Old 재선택 → 늦은 SeedDone. Old 선택 유지 |
| P1-3 nonexact seed hold의 영구 Kept | seed를 New의 최초 기동 입력으로 이동. composer fallback 없음. 기존 hold resolver의 의미는 유지하고 unsupported startup 조합은 사전 제외. | §4.4–4.5 | PrepareSeed, LaunchWithInitialSeed, SeedReceipt, CleanupUnseeded; NoComposerSeed, SeedAttemptOnce, SeedFirst, NoHoldBypass | 탭·행말 공백·끝 개행·여러 줄, create ACK 유실, 부팅. paste/Enter 0 |
| P1-4 KE sendCommand의 우회 | 실제 키 mutation을 같은 composer gate 안에 넣는다. New를 create 전에 catalog에 등록한다. | §7.1–7.2, §9 I10 | DirectInput(KE), InstallBarrier, RestoreGates; SeedFirst, BarrierBeforeGrant, NoStaleGrant | New 생성 직후 seed 증거 전 정상 KE 호출. NotSent·키 0 |

## 12. 0단계 — 상태 차트와 TLA+ 수정 명세

### 12.1 현행 모형과 산출물

현재 main의 `docs/statecharts/session-rotation/`에는 다음 네 파일이 있다.

- `SessionRotation.tla`
- `FixedCore.cfg`
- `LatchKeyFixed.cfg`
- `session-rotation.report.md`

과거 3판에 기록된 24개 cfg와 실행 결과를 현재 main의 산출물로 간주하지 않는다. 4판에서는 모델·cfg·Mermaid·보고서·`expected.tsv`를 함께 갱신한다. (근거: 현재 모형 폴더)

### 12.2 상태 차트

설계 답변은 이 절의 차트를 `session-rotation.chart.mmd`의 기준으로 삼는다고 적었으나, 차트 본문은 답변 복사본에 포함되지 않았다. 차트는 0단계 구현 레인이 이 문서 §2–§8의 상태와 §12.4의 행동으로 작성한다. Pending은 성공이 아니라 저장된 같은 효과의 정산 상태다.

### 12.3 모델 상태

모델은 영속·휘발·외부 상태를 분리한다.

| 구분 | 변수 |
|---|---|
| PG | UUID별 소진 op, 선택 revision/event, active rotation marker |
| Owner 영속 | phase, Old/New UUID·nonce, control revision, 효과 ID·상태, body/receipt, output 경계, notice, due/watch |
| 휘발 | ask permit, effect call 권한, gate catalog, process epoch, mailbox incarnation, 등록된 watch |
| host 실제 상태 | 실행 집합, 종료 효과의 queue/issuing/accepted/cancelled, launch 위치·증거·attach, native turn/draft |
| O 영속 | source·원문 구간, captured frontier, Prepared·receipt·retry budget, final boundary |
| 외부 관측 | POST 수락·ACK 유실·history 결과 |
| 검사 이력 | 실제 ask 횟수, seed 수락 횟수, 원문별 외부 생성 수, 선택 사건, witness 플래그 |

`alive`를 UUID별 Boolean에서 (UUID, execution_nonce) 실행 집합으로 바꾼다.

### 12.4 행동 목록

| 묶음 | 행동 |
|---|---|
| 자격·요청 | Reserve, AskConsume, AskOwnerCommit, AskSend, Stage, Tick, AbortPre |
| 준비·장벽 | PrepareSeed, InstallBarrier, ClaimRotationRow, RecordBarrierClaim |
| 종료 | StopArm, ExitQueue, ExitCancel, ExitIssue, ExitAccepted, ExitReplyLost, ProbeExit, ObserveEnded |
| 최종 출력 | AppendOld, ObserveBoundary, CaptureSource, DerivePiece, FreezeOldFinal, DrainFinal, RetireOldSource |
| 게시 | OPrepare, OPostAccept, OPostReject, OAck, OAckLost, OConfirm, ORetrySamePiece, OBootReplay |
| 기동·seed | LaunchArm, LaunchWithInitialSeed, LaunchReplyLost, RecoverUnplaced, ProbeExecutionEvidence, ObserveOwnStart, Attach, SeedReceipt, SeedRejectedClosed, CleanupUnseeded |
| 선택·완료 | SelfPublish, PublishReplyLost, ReadAfterCASFalse, PublishReceiptRecord, Release, ExternalChoose(g), Supersede |
| 안내 | DeclareNotice, NoticeEnqueue, NoticeRecord |
| 제어 | ClearBegin, OwnerClearCommit, EffectCleanup, ClearTeardownDone, CancelQueued, UserStop, ExternalTerminate, RestartReset, RestartSeed |
| 환경 입력 | Arrive, DirectInput(origin), NativeInput, EndTurn, FireSchedule, AddBlocker, RemoveBlocker |
| 재시작 | Crash, BootLoad, RestoreGates, RearmRotationWake, BootReady |

`ExternalChoose(g)`는 Old, New, Other 모두를 허용한다. 같은 값 선택도 revision을 증가시킨다. 선택 사건이 실행을 자동으로 죽이는 행동으로 합쳐지지 않게 한다.

### 12.5 요청 불변식

모형의 history 변수는 제품 저장 필드와 구분한다.

```tla
LatchOnlyForEligibleRequest ==
  \A g \in Gens:
    pgRequest[g] # None => consumedWhileEligible[g]

LatchOnlyIfAsked == LatchOnlyForEligibleRequest

NoRepeatedRequest ==
  \A g \in Gens: wireAskCount[g] <= 1

AskRequiresCommittedOwner ==
  \A g \in Gens:
    wireAskCount[g] > 0 =>
      pgRequest[g] # None
      /\ ownerAskCommittedEver[pgRequest[g]]
```

`LatchOnlyIfAsked`는 cfg 호환용 이름으로 남기되 의미를 보고서에 명시한다. 기존 `Spent ⇒ 실제 송신 > 0`는 삭제한다.

`LatchDurable`은 한 번 소진한 UUID의 PG 행과 op가 crash·clear·reselect 뒤에도 보존되는지 검사한다.

### 12.6 불변식 목록

| 불변식 | 검사 내용 |
|---|---|
| TypeOK | 상태·신원·횟수의 형식 |
| NoTurnCut | 관리·native 진행 턴을 회전 종료가 자르지 않음 |
| SingleExecution | 회전이 기동·관리하는 실행을 nonce까지 구분하며 Old 종료 전 New 없음 |
| ExactEffectIdentity | 효과가 저장된 UUID·nonce·effect ID에서 이탈하지 않음 |
| NoStrayEffect | 해제 뒤 늦은 회전 효과가 허가받은 목적지 실행에 적용되지 않음 |
| ExitCancellationFinal | 취소 receipt 뒤 같은 종료 효과가 적용되지 않음 |
| ExitEffectAtMostOnce | 같은 종료 effect의 적용 최대 한 번 |
| UnsupportedHasNoEffects | 미지원 조합에서 래치·장벽·종료·기동 효과 없음 |
| LatchOnlyIfAsked | 적격 요청 기회의 PG 소진만 허용 |
| LatchDurable | 소진 유지 |
| NoRepeatedRequest | UUID당 요청 송신 최대 한 번 |
| AskRequiresCommittedOwner | 송신 전에 PG·Owner 커밋 이력 존재 |
| InputExactlyOneSession | 같은 입력의 전달 대상·전달 횟수 모두 최대 한 번 |
| ManagedCustodyPreserved | 미전달 원문이 queue·attempt·retained custody 또는 명시적 사용자 취소에 남음 |
| SeedFirst | New의 일반 입력 전에 seed 수락 |
| SeedAttemptOnce | 같은 op의 seed 재생성·재기동 전달 없음 |
| NoComposerSeed | 지원 경로의 seed가 paste/Enter hold를 만들지 않음 |
| NoHoldBypass | 기존 host hold를 무시한 grant 없음 |
| ReadyRequiresOwnStart | 실행 발견만으로 ready·seed 수락을 선언하지 않음 |
| RespectExternalSelection | 최신 외부 선택을 늦은 회전이 덮지 않음 |
| NoSelfCancel | exact 자기 시작을 외부 선택으로 오인하지 않음 |
| NoFalseCasCompletion | false CAS를 재조회 없이 완료로 취급하지 않음 |
| NoStaleGrant | 오래된 revision·execution·incarnation의 grant 발사 없음 |
| BarrierBeforeGrant | 장벽·control cleanup·boot Loading 중 일반 송신 없음 |
| ClearedNotDelivered | clear가 폐기한 입력을 뒤늦게 전달하지 않음 |
| NoResurrectionAfterControl | 사용자 종료·clear 뒤 회전의 새 create·seed 없음 |
| NoDuplicatePost | 안내 및 원문 piece별 외부 생성 수 최대 한 번 |
| OutputIdentityStable | 종료·부팅·binding·retry 뒤에도 같은 원문 identity 유지 |
| NoOutputWithoutPrepared | POST 전 기존 O Prepared 존재 |
| OObligationPreserved | 증거 없는 출력 의무를 회전이 폐기하지 않음 |
| FinalCaptureCovered | New 기동·Old source 은퇴 전 같은 source의 최종 경계 capture·정산 |
| NoStaleDrain | 이전 O poll을 새 경계의 drain 증거로 사용하지 않음 |
| RotationWakeRestored | 입력 없는 active intent의 due/watch 복원 |
| NoScheduleLoss | 진입 때 존재한 예약은 회전 자격에서 제외; native exit 창의 제한은 별도 명시 |

SingleExecution은 외부에서 임의로 띄운 모든 프로세스의 수를 보장하는 이름이 아니다. 회전의 Old/New 및 회전이 시작한 효과를 검사한다. 외부 선택이 진행 중이면 늦은 자기 효과를 정산할 때까지 해당 효과와 충돌하는 일반 grant를 열지 않는다.

### 12.7 PROPERTY와 공정성

지원 환경에서 다음 PROPERTY를 검사한다.

| PROPERTY | 의미 |
|---|---|
| ReservationResolved | 요청 기회가 Done·Released·Cancelled·SpentUnsent 중 하나로 종결 |
| BarrierReleases | 지원 효과 정산과 저장·관측이 가능한 환경에서 배리어 해제 |
| QueuedLeaves | 일반 입력이 실제 수락, 명시적 취소, 또는 원문·안내를 보존한 기존 terminal custody로 진행 |
| RotationDueRuns | 등록한 회전 due/watch가 같은 op의 정산 pass로 이어짐 |
| OutputDebtSettles | 유한한 출력과 지원 O 환경에서 최종 출력 의무 정산 |

다음 행동의 시도에 공정성을 적용할 수 있다.

- Owner 전이·마감 처리.
- 복원된 wake.
- 종료·기동 상태 조회.
- O capture·history 확인.
- 유한 crash 뒤 boot.

다음 결론을 공정성으로 강제하지 않는다.

- Pending이면 결국 미발송 또는 종료.
- Kept이면 결국 Clear.
- Issuing이면 무조건 CLI가 `/exit`를 수락.
- CAS가 실패하면 다음에는 성공.
- 읽을 수 없는 원문이 결국 읽힘.
- ACK가 없으면 실제 게시도 없음.

수신자 crash 뒤 provider만 살아남는 Issuing/Ambiguous 상태와 nonexact composer 상태를 실제로 생성한다. 지원하지 못하는 조합은 자격 검사에서 막혀야 하며, 정상 관측 가능한 잔류 상태를 단순한 서비스 불가용성으로 제외하지 않는다.

### 12.8 TLC cfg 목록

모든 항목은 구현 레인이 작성·실행할 계획이다. 아래 기대 결과를 실제 결과로 보고하지 않는다.

공통 작은 상태공간은 ordinary 입력 1개, Old/New/Other, nonce 교체 1회, crash 1회, 출력 구간 1–2개, retry 1회부터 시작한다.

| cfg | 범위 | 검사 |
|---|---|---|
| FixedCore.cfg 갱신 | 기본 회전·요청 세 단계·영속 장벽 | 공통 safety, 주요 PROPERTY |
| LatchKeyFixed.cfg 갱신 | A→B→A, PG-only crash | 래치·요청 횟수 |
| AskCrashFixed.cfg | PG/Owner/송신 사이 실패·clear·crash | 소진·송신 0 종결과 무재송신 |
| ExitSettlementFixed.cfg | queue/cancel/issue/accepted, ACK 유실, native 경합 | 종료 safety·지원 영역 liveness |
| StartupSeedFixed.cfg | 초기 seed·기동 ACK 유실·자기 시작·attach | 첫 입력·seed 한 번·hold 없음 |
| OutputReplayFixed.cfg | ACK 유실·retry·부팅·종료 전후 tail | 게시·identity·최종 capture |
| RecoveryCasFixed.cfg | epoch 초기화·장벽 복원·false CAS | 복구·선택·grant |
| ControlBypassFixed.cfg | KE 포함 direct, clear·stop·restart·Old 재선택 | 입력·제어 연결 |
| CombinedSmall.cfg | control+direct+출력+crash 동시 | 분리 cfg 사이 연결 누락 |
| UnavailableSafety.cfg | 지속 Unknown·PG/O 읽기 실패 | safety·custody·wake, 무조건 해제 PROPERTY 제외 |
| Witness.cfg | 아래 도달성 이력 | 비공허성 |

대조 cfg는 다음 수리를 하나씩 끈다.

| cfg | 기대하는 판별 대상 |
|---|---|
| AskPermitRecreated.cfg | Boot가 요청 permit을 재생성하면 NoRepeatedRequest |
| LatchAtReserve.cfg | 적격 PG consume 전 소진하면 LatchOnlyIfAsked |
| RawPartialExit.cfg | 정상 관측 가능한 잔류 `/exit`에서 BarrierReleases 실패 |
| ExitCancelWithoutTombstone.cfg | 취소 뒤 늦은 적용으로 ExitCancellationFinal·NoStrayEffect |
| ExitPtyAckAsAccepted.cfg | native draft에 문자열이 붙었는데 수락으로 오인 |
| ComposerSeedFallback.cfg | nonexact seed가 Kept로 고정 |
| SameUuidAba.cfg | UUID 집합 CAS의 RespectExternalSelection 위반 |
| CasFalseAsDone.cfg | false를 완료로 처리한 NoFalseCasCompletion 위반 |
| KeDirectUngated.cfg | seed 전 KE 입력의 SeedFirst 위반 |
| BarrierVolatile.cfg | 부팅 장벽 소실의 BarrierBeforeGrant 위반 |
| OutputRekeyOnBind.cfg | 같은 원문의 새 키 발급·중복 게시 |
| OutputRetryUnknown.cfg | Unknown의 무근거 재게시 |
| CapturedIgnored.cfg | 카운터 0만으로 조기 완료 |
| RotationWakeMissing.cfg | 입력 없는 Pending의 진행 실패 |

기존 O의 외부 정산 가정을 약화한 탐침은 `OutputLateRemoteCommit.cfg`로 별도 기록한다. 그 결과를 회전 수리의 GREEN과 섞지 않는다.

필수 witness는 다음이다.

1. PG 소진·Owner 없음·송신 0으로 종결.
2. Owner 커밋·송신 0·부팅 뒤 무재송신.
3. 같은 Old 원문 POST 수락·ACK 유실·부팅 뒤 게시 총 1.
4. 같은 원문 구간이 종료 전후 다시 파생돼도 게시 총 1.
5. 종료 뒤 tail이 늘어 final drain이 실제로 기다림.
6. New 자기 게시 뒤 Old 재선택, 늦은 SeedDone 뒤에도 Old 유지.
7. 자기 CAS 커밋 뒤 Owner 기록 전 crash, 부팅에서 자기 receipt 복구.
8. 입력 0인 Pending intent가 부팅 뒤 스스로 재개.
9. New seed 전 KE 입력 거절.
10. clear 뒤 늦은 효과 결과가 cleanup에만 사용됨.

### 12.9 구현 레인의 실행·기록

```bash
python3 scripts/ci/statecharts_tlc.py \
  --java "$TASK_JAVA" \
  --jar "$TASK_TLA2TOOLS" \
  --base 59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2 \
  --head HEAD \
  --jobs 2 \
  --report-json /tmp/i8472-v4-tlc.json
```

레인은 실제 Java·jar 경로를 넣는다. 각 cfg에 대해 모델 SHA, 정확한 불변식·PROPERTY 목록, 상태 수, 깊이, 시간, 기대·실제 위반, witness를 기록한다.

`session-rotation.report.md`, 상태 차트 색인, `expected.tsv`를 같은 변경으로 갱신한다. timeout·NOT_RUN·의도된 RED를 PASS로 바꾸지 않는다.

## 13. 구현 조각과 크기 추정

현재 main의 휴면 API·본문 저장·PG 래치는 재사용한다. 아래는 이 기준에서 추가할 제품 코드 순증 추정이며 시험·문서·모형·단순 이동은 제외한다.

| 조각 | 내용 | 예상 제품 파일 | 순증 추정 | 핵심 수용 증거 |
|---|---|---|---|---|
| P0 | 4판 모델·cfg·Mermaid·보고서·독립 설계 리뷰 | 제품 0 | 제품 0 | 요청 0송신 witness, 출력·선택·부팅·P1 대조 cfg |
| P1 | 영속 cutover 상태, 요청 세 단계, 장벽·PG marker, off 경계 | 5–8 | +300–450 | PG-only crash, permit 재생성 0, Old/New/effect 복원 |
| P2 | captured 자격·예약·최종 drain | 3–5 | +150–230 | 카운터 0/capture 부족 거절, 종료 뒤 tail 보존 |
| P3 | 공통 host 계약·FreshExact 초기 seed·사전 준비 | 5–9 | +350–550 | 원문 seed 보존, 첫 user record, paste/Enter 0 |
| P4 | 협조적 종료·기동의 효과별 정산 adapter | 4–8 | +250–450 | partial·ACK 유실·receiver crash·늦은 효과 취소 |
| P5 | 선택 revision/event·DB-first CAS·인접 선택 경계 | 5–9 | +280–430 | Old 재선택, false 재조회, 자기 CAS 복구 |
| P6 | 직접 입력 gate와 KE port | 5–8 | +130–210 | 모든 direct mutation 경계에서 키 0 |
| P7 | clear·stop·restart·부팅·빈 큐 wake | 6–10 | +250–380 | 입력 없는 복구, incarnation 교체, clear cleanup |
| P8 | 공통 완료 seam·상태 API 연결·통합 활성화 | 4–7 | +120–180 | 정상 Ordinary만 트리거, 양 호스트 capability 실증 |
| 합계 | P1–P8 | 조각별 상한 적용 | +1,830–2,880 | 추정 |

P4의 수치는 AgentDesk 측 adapter·기록·정산 배선 추정이다. 외부 host 수신자나 provider의 새 프로토콜 구현이 필요하면 그 변경량은 별도로 산정해야 한다. 현행 raw transport에 메서드만 추가해 계약이 완성됐다고 계산하지 않는다. 그 조합은 지원 증거가 생길 때까지 비활성이다.

### 순서

1. P0에서 모형과 지원 계약을 고정한다.
2. P3/P4의 capability 검증을 먼저 수행해 실제 지원 가능한 조합을 확인한다.
3. P1의 영속 형식·off 경계를 착지한다.
4. P2·P5·P6를 진행한다.
5. P7 복구·제어를 연결한다.
6. P8 통합 검증 뒤 검증된 capability 조합만 활성화한다.

같은 Owner·schema를 바꾸는 조각을 병렬 수정하지 않는다. #7353의 관련 이동 결과를 기준으로 호출 위치를 재대조한다.

### 비활성 계약

- 설정 None은 새 요청·새 회전의 시작을 막는다.
- active intent가 없는 비활성 경로는 회전용 잠금·추가 IO·PG 소진을 하지 않는다.
- 이전 실행의 active intent가 복원됐으면 설정 None이어도 그 효과·장벽은 정산한다.
- 비활성 기반 착지는 자동 회전 기능의 완료가 아니다.
- 수동 `/clear`·본문 붙여넣기를 중간 제품으로 제공하지 않는다.

## 14. 시간·남은 제한·완료 조건

### 14.1 시간 계약

| 상황 | 계약 |
|---|---|
| 요청 전·본문 제출 대기 | 최초 예약 시점 기준 10분. 재시작으로 연장하지 않는다. |
| 기존 composer·종료 대기 | 현행 10초 준비·20초 종료 대기를 재사용할 수 있다. 초과는 Pending이며 미발송 판정이 아니다. |
| 자기 SessionStart 대기 | 현행 30초 창을 사용할 수 있다. 초과는 같은 기동 효과 정산으로 간다. |
| Pending | 실제 evidence 이벤트와 기존 due scheduler로 재개한다. 가짜 queue front·새 반복 재촉을 만들지 않는다. |
| direct 입력 | 장벽·Loading 중 즉시 NotSent/409. |
| clear 전환 잠금 | 기존 3초 정책과 효과 cleanup 책임을 구분한다. |
| 전체 회전 시간 | 정상 경로 목표와 불명 정산 시간을 구분한다. "1–2분이면 반드시 해제"라는 상한은 두지 않는다. |

### 14.2 남는 제한

| 제한 | 처분 |
|---|---|
| PG 소진 뒤 송신 0 | 의도된 at-most-once 정책. 그 UUID에 다시 묻지 않는다. |
| 지원된 종료·초기 seed 계약이 없는 host | 자격 false. 운영자 우회 절차를 추가하지 않는다. |
| 실제 저장소·host·O 관측 장애의 지속 | 입력·출력 custody와 장벽을 유지한다. 성공을 추정하지 않는다. |
| 제출 뒤 native 작업의 인수인계 신선성 | §10의 제한을 명시한다. 턴 절단·출력 유실과 구분한다. |
| 외부 POST의 지연 수락·불완전한 조회 | 기존 O 합성 계약과 별도 탐침으로 표시한다. |
| 진행 중 회전을 모르는 구 바이너리로 rollback | active effect·장벽 정산 뒤에만 가능하다. optional 필드가 무시된다는 사실을 안전한 rollback으로 보지 않는다. |
| 소유 노드의 본문·Owner 상태 부재 | PG 래치로 재구성하지 않는다. 새 자동 노드 이전 기능을 만들지 않는다. |

### 14.3 필수 수용 검증

구현 레인은 최소한 다음의 실제 경계를 검증한다.

- PG insert 뒤 Owner 실패·crash에서 요청 0, 래치 유지.
- Owner 커밋 뒤 송신 전·후 crash에서 재송신 0.
- captured가 없거나 부족한데 부채 카운터만 0인 상태의 자격 거절.
- Old 종료 전후 동일 원문·최종 tail·ACK 유실·local retry·부팅에서 동일 출력 identity.
- 부분 exit·native draft·수신자 crash·취소 뒤 늦은 요청.
- 탭·개행·행말 공백 seed의 최초 기동 전달과 composer mutation 0.
- create ACK 유실 뒤 같은 New를 찾아 attach하고 재기동하지 않음.
- New 자기 게시 뒤 Old 재선택을 늦은 완료가 덮지 않음.
- CAS false와 PG 성공/Owner 기록 유실을 서로 구분.
- 입력 없는 active intent의 부팅 복원·wake.
- clear의 Owner 커밋과 늦은 효과·selector 결과의 교차.
- KE를 포함한 각 실제 direct mutation 경계.
- tmux·Herdr adapter 각각의 capability 실증. 공통 machine에는 host 종류 분기 없음.

### 14.4 이번 문서의 검증 상태

| 항목 | 상태 |
|---|---|
| 기준 커밋 코드·현행 모형 직접 조회 | 완료 |
| 3판 P1 네 건의 수정 계약·모형 연결 | 이 문서에 반영 |
| verify-8472의 요청 세 단계·tui_o 게시·captured·영속 장벽·CAS false 재조회 | 이 문서에 반영 |
| 새 TLA·cfg 구현과 TLC 실행 | 구현 레인 수행 대상 |
| 실물 host capability 검증 | 구현 레인 수행 대상 |
| 독립 설계 리뷰 P1 0 | 새 4판에 대한 독립 검증 필요 (→ 아래 '독립 리뷰' 절) |
| 저장소 변경·Rust 빌드·제품 시험 | 이번 작성에서는 수행하지 않음 |

#8472의 DoD ②는 이 문서 작성만으로 닫지 않는다. 수정한 4판 모형의 실제 TLC 결과와, 이 전문을 대상으로 한 독립 설계 리뷰 P1 0이 있어야 닫는다.

## 독립 리뷰

rv-i8472-d4(Opus, 기준 `59a4a5d657`, 읽기 전용 적대 리뷰): **P0 0 · P1 0 · P2 5**. 3판 리뷰 P1 네 건은 설계상 닫힘으로 판정됐다(P1-1은 지원 범위에서 제외하는 방식). P2는 차단하지 않으며 아래에 요약만 남긴다.

- **P2-1** 진입점 전수표에 `src/services/discord/turn_finalizer/native_completion.rs:141–177`의 `record_selector`(native 턴 종료 시 `store_provider_selector_pg`로 selector 저장, revision 미확인)가 빠졌다. 종료 창의 native 턴 finalize가 New 자기 게시보다 늦으면 Old로 되돌리고 외부 선택으로 오판할 수 있다. §9.3 C표에 추가하고 실행 nonce·활성 회전 확인 또는 회전 중 억제를 권고.
- **P2-2** P1-1을 닫는 방식은 효과 ID·취소 tombstone을 지원하는 호스트가 있어야 성립하지만, 현재 Herdr `send_line`(`herdr_gate.rs:632–644`)에는 효과 ID·조회·취소가 없고 Claude CLI도 ExitAccepted receipt를 내지 않는다. Herdr 먼저는 외부 프로토콜 작업 없이는 활성화가 어려울 수 있다. P3/P4 capability spike를 P1 착지 전 관문으로 두고, 지원 호스트가 없으면 기능 보류라는 중단 조건을 Decision에 명시하도록 권고.
- **P2-3** KE 게이트(`exec_ops.rs:494–513`)는 동기 rquickjs `Function` 안에 있어, §7.1의 "lock → 재확인 → permit → 송신" 임계 구간을 두려면 admission port가 동기·블로킹이어야 한다. async 락·Owner 조회의 블로킹 호출은 교착 위험. I10 수용 시험에 실행 문맥을 명시하도록 권고.
- **P2-4** PG `active_rotation_op` 표식의 해제 행동이 §2.3·§12.4에 없다(`ClaimRotationRow`만 있음). Done·Release 뒤 해제 순서와 crash 처분이 §8.6에 없고, 소유 노드가 Owner 상태를 잃으면 다른 노드 입력이 계속 막힌다. 해제 행동을 넣고 `BarrierReleases`가 표식까지 포함하는지 확인하도록 권고.
- **P2-5** §0의 "transcript_rotation 서비스 모듈은 cfg(test)" 서술이 부정확하다. `eligibility`·`schedules`는 운영 빌드에 컴파일되고 cfg(test)는 `rotation_tests`뿐이다(운영 호출처는 없음). 결론에는 영향 없음.

<!-- doc-path-refs: removed src/services/discord/health/turn_deliver/inject.rs src/services/discord/health/turn_deliver/inject/herdr.rs -->
