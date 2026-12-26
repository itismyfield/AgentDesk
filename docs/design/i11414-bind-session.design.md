# #11414 밖에서 띄운 세션을 스레드에 붙이고 떼기 — R2

<!-- doc-path-refs: proposed src/services/session_host/bind_probe.rs src/cli/bind.rs skills/bind-agentdesk/SKILL.md skills/unbind-agentdesk/SKILL.md -->

기준 코드 6a06d83ff9. R1 문서 53c866d160(#11421 착지), R1 리뷰 rv-dsg-i11414-bind-design-53c866d/out.md. 이번 변경은 설계 문서뿐(제품 0줄). 실제 구현은 #7583 선행 및 아래 안전 증명·메인 결정 뒤 착수한다.

약어: EA=src/services/discord/external_adopt.rs, AD=src/services/session_host/adopted.rs, EP=src/services/session_host/herdr/external_probe.rs, PP=src/services/session_host/herdr/pane_probe.rs, RG=src/services/session_host/registry.rs, EX=src/db/dispatched_sessions/hosted_execution/external.rs, RT=src/server/routes/herdr_terminate.rs, O=src/services/tui_o/writer/. 좌표는 읽은 기준 코드이다. push 전 6bef6e034까지 전진한 main에서 대상 경로를 다시 대조했다. R1 실측은 과거 보고, R2 실측은 이번 격리 관측, [U]는 미확인 사항이다.

## 0. 결론과 메인 결정

- agentdesk bind [채널], agentdesk unbind [스레드], agentdesk bindings 셋. 기존 API 하나를 넓힌다. 스킬은 CLI만 부른다.
- **P0 OPEN**: 현재 hc·rex API는 특정 에이전트 실행 정체성의 원자적 제출을 지원한다고 확인되지 않았다. A(agent-root 직접 실행)도 종료 후 다른 실행에 전해지지 않는 구조를 증명해야 하고, B(shell-root 포함)는 단순 재확인으로 안전하게 열 수 없다. 메인이 선택·증명할 때까지 신규 경로를 허용하지 않는다.
- 해제는 시각뿐 아니라 실제 실행·턴·출력 범위의 영속 예약, 실제 게시 증표를 필요로 한다. 기존 O writer와 DB custody를 재사용한다.
- 임시 이름 스레드의 부팅 정리를 삭제한다. 빈 스레드가 남을 수 있다(§2.2 정책 결정). 이름은 소유권 증표가 아니다.
- Herdr 신규 bind는 hc·rex 네 실기 칸 통과 후 닫는다. 기존 외부 행 복구·해제는 유지. 해제 전에 그 Herdr로 재bind가 불가능함을 알림. Herdr Bound/Releasing 0 확인 후 은퇴.
- Codex 스킬은 이슈 원문이 이미 $bind-agentdesk로 정정됐다. 실제 스킬 후보/실행은 구현 첫 단계에서 확인한다. 이번에 Codex 호출하지 않았다. agy는 #11415 뒤에 한다.
- 규모는 R1 +180(+270 여유)보다 증가한다. §8은 +359~519 안전 계약의 재예산 제안이다. +300을 넘더라도 계약을 자르지 않는다.

메인 결정: (A) 직접 실행 루트 전제(보통 셸에서 시작하는 이용 사례 제외)부터 증명할지, (B) 셸에서 시작한 에이전트도 안전한 upstream host 계약부터 확보할지. 두 안의 채택은 유보한다. 임시 스레드를 보관할지 응답 불명에서 빈 스레드를 허용할지 및 §8 예산도 확정해야 한다.

## 1. 자기 자신을 찾는 방법

### 1.1~1.2 과거 실측·반례

R1의 과거 실측(이번 R2에서 공급자를 다시 실행하지 않았다): hc 0.1.23, rex 1.0.1, Claude 2.1.358, Codex 0.180.0을 `/tmp` 아래의 새 홈과 새 소켓으로 띄웠다. 모델 주소는 `127.0.0.1:9`로 막았다. 각 세션 안에서 `!sh who.sh`로 조상 프로세스와 환경값을 적게 했다.

| 칸 | 터미널이 준 환경값 | 서버가 답한 루트 pid | 조상 줄 | 대화 번호 |
|---|---|---|---|---|
| hc Claude | `HC_TERMINAL_ID=t7`, `HC_TERMINAL_SOCKET` | `terminal.get` 70009 | sh → zsh → claude 70009 | `sessions/70009.json`의 `sessionId`와 일치 |
| hc Codex(`--no-daemon`) | `t10` | 8803 | sh → codex 8803 | 8803이 연 rollout과 일치 |
| rex Claude | `REX_BLOCK`, `REX_SERVER` | `terminal.process` 70048 | sh → zsh → claude 70048 | 일치 |
| rex Codex(`--no-daemon`) | 같음 | 8811 | sh → codex 8811 | 일치 |
| Herdr 셸 | `HERDR_PANE_ID=w1:p1`, `HERDR_SOCKET_PATH` | `pane process-info`의 `shell_pid` 12127 | 셸 12127 | 재지 않음 |

rex의 손잡이는 `세션|블록`인데 환경에는 블록만 있다. `target.resolve`에 블록 전체 번호를 주면 세션이 하나 나오고, 없는 번호는 `not_found`가 나온다.

### 1.2 환경값이나 조상만 믿으면 틀리는 경우

| 경우 | 잰 결과 | 판정 |
|---|---|---|
| 같은 홈에서 Codex를 둘 띄움(기본 설정) | 둘째(t9)에서 친 명령의 `HC_TERMINAL_ID`가 `t8`이고 조상도 t8의 Codex다. 첫째가 띄운 `codex app-server --managed-daemon`을 둘이 함께 쓰기 때문이다 | 조상에 `app-server`가 있으면 거절하고 `codex --no-daemon resume <번호>`를 안내한다. 번호는 데몬이 도구 셸에 준 `CODEX_THREAD_ID`를 CLI가 보여 준다 |
| 공유 데몬이 하나만 돌 때 | rollout은 TUI가 아니라 데몬이 연다. 지금 PP `codex_transcript(pid)`는 못 찾는다 | 위와 같이 거절한다. AgentDesk가 띄우는 Codex는 이미 `--no-daemon`이다 |
| 셸에서 Claude를 띄운 뒤 ctrl+z(`STOP`) | 터미널은 살아 있고 앞 프로세스가 셸로 바뀐다. `tpgid`가 셸의 것이 된다 | 넣기 전에 `pgid == tpgid`를 본다. 아니면 넣지 않는다 |
| 셸에서 띄운 Claude가 끝남 | 터미널 `state`는 여전히 `live` | 루트만으로는 대상이 바뀔 수 있다. 시작 시각과 foreground 확인 역시 제출과 원자적이지 않으면 충분하지 않다 |

### 1.3 P0 — 끝까지 같은 실행에만 입력

[코드] RG:456–488,518–524의 제출/키와 liveness는 분리된다. AD:119–146의 DB custody는 bind/unbind 경합만 막고 OS foreground 정체성을 동결하지 않는다.

[R2 실측] 분리된 hc 0.1.23·rex 1.0.1(API rev31) 및 실행 기능 없는 직접 argv 문자 수신기에서 공식 설치본 스키마와 호출을 대조했다. 실제 공급자·셸 실행·운영 세션·자격 증명 사용 없음.

| API | 제약 |
|---|---|
| hc terminal.send | if는 idle/working만 비교. 예상 PID/시작 시각/foreground/실행 nonce 조건 없음. human draft 대기/quiet도 존재. herdr_core/host.rs:93–109는 force:true, if 없음 |
| rex block.event | session_id, block_id, event만 받음. 이벤트 접수이지 프로그램 처리 확인 아님. rex/host.rs:149–170은 paste와 Enter 별도 호출 |

| 정상 수신기 호출 | n | 최소/중앙/최대(ms) |
|---|---:|---:|
| hc 상태 조회 | 3 | 0.06 / 0.10 / 0.17 |
| hc 제출 | 3 | 981.45 / 1029.80 / 1030.50 |
| rex 프로세스 조회 | 3 | 23.31 / 24.02 / 32.08 |
| rex 붙여넣기 | 3 | 22.98 / 23.48 / 25.25 |
| rex Enter | 3 | 27.25 / 28.34 / 28.82 |
| rex 제출 전체 | 3 | 50.73 / 51.32 / 54.07 |

각 수신기에서 시험 글 3개가 모두 한 번씩 들어왔다. 정상 RTT이지 실제 경쟁 시간창/안전성 증명이 아니다. 격리 서버·소켓 정리 완료.

| 안 | 안전 계약 | 한계 |
|---|---|---|
| A agent-root | 호스트가 확인한 실제 에이전트 루트, 동일 제어 tty, 종료 뒤 다른 실행에 그 대상의 입력이 전달되지 않는 구조(PTY 재사용/fallback/recovery replacement 차단 또는 구별)를 증명 | 여전히 그 증명이 필요하다. 셸에서 띄운 일반 이용 사례 제외 |
| B shell-root | 정확한 실행 정체성에 조건부인 paste부터 최종 Enter까지 하나의 안전한 입력 계약. 부분 변이·불명 별도 처리 | paste 뒤 재확인·최종 Enter 역시 확인과 제출이 원자적이지 않다. 현재 API로 B가 안전하다고 할 수 없다 |

A도 확인된 보증이 없는 호스트에서는 열지 않는다. B에는 원자적 host 계약이 선행해야 한다. 시간창이 짧다는 이유로 허용하지 않는다. 결정은 메인이 한다. 기존 외부 보호를 우회하는 별도 입력 경로를 만들지 않는다.

### 1.4 공용 신원 확인

1. 로컬 운영자 권한 먼저. CLI의 ProcessStamp는 단서이며 서버가 실제 PID/시작 시각/namespace/boot witness를 확인한다. Linux PP:400–404의 start_text는 부팅 상대 tick만이므로 새 외부 정체성에 boot witness 필요. 기존 managed/Herdr 판정을 일괄 바꾸지 않는다.
2. EP provider_of, home 및 현재 대화 판정 재사용. 단순 래퍼/exec 체인임이 증명되면 하나로 인정, 중첩 독립 agent/tty, shared app-server, detached daemon, 모호한 wrapper는 거절한다. PP:264–335의 옛 resume argv fallback은 현재 대화 증거가 아니다. Claude 실제 session record, Codex 해당 프로세스가 연 rollout만 인정한다.
3. AGENTDESK_BINDING_CONTEXT 및 managed row 거절 유지. 환경은 등록된 실제 소켓/호스트/노드 후보의 탐색 단서만. InteractiveSessionHost::terminal_in(environ) 하나만 추가, 기본 None, hc·rex 구현. 기존 execution_pid/liveness/submit_input(traits.rs:27–32,58–64,119–121) 재사용.
4. 호스트 root·조상 관계 및 실제 제어 tty, foreground pgid, agent start/namespace를 같이 대조한다. 다른 tty/없는 tty는 거절. provenance.rs:179–246의 OS 근거 재사용, stdin/환경/조상만으로 대체 금지. B4 usable에서 잠금 뒤 커밋 직전 root/agent/대화 재검증. 입력 직전도 재검증하되 §1.3의 원자/구조 보증 대신으로 쓰지 않는다.
5. EX source_key 및 정확한 record/owner/nonce/host identity를 보존. pane_state.rs:14 read_host_kind_marker는 location.host 사용. RG:600–605 execution_host를 재사용한다. 호출부 host 분기 없음. self unbind는 실행이 일치하는 유일한 bound record를 찾는다. 기존 Herdr에는 기존 신원 계약과 복구를 유지한다.

## 2. 붙이는 순서와 복구

| 단계 | 하는 일 | 실패/재시작 |
|---|---|---|
| B1 | §1 안전 전제·신원 | 불명 거절, 부작용 0 |
| B2 | managed/중복/채널/권한 검사 | 스레드 생성 0 |
| B3 | 부모에 새 스레드 생성, 정확한 반환 ID | 응답 불명/죽으면 빈 스레드 가능. 이름 정리 금지 |
| B4 | EX:205–291 기존 소유·스레드·source·대화 lock/unique index, EA:299–324 usable 실행 재검증, 하나의 트랜잭션 | 실패 또는 Unknown이면 정확한 committed row 확인 전 연결/게시/정리 금지 |
| B5 | EA:486–503 connect, exact nonce/owner에 output pin | 기존 seed_external 복구 |
| B6 | 최종 이름·링크 | 이미 Bound인 정확한 행만 반환, 이름으로 재연결 금지 |

EA:86–103,144–186,213–297의 AdoptRequest.thread_id·기존 스레드 선택 제거. DB thread_refusal 최종 경합 보호는 유지.

### 2.1 하나의 입력 custody

RG:456–488 core submit/press/interrupt가 외부 AD:119–146 write_while_bound를 건너뛰는 길을 막는다. EX:73–120의 동일 source 공유 advisory lock을 계획 첫 변이 전부터 마지막 ack/indeterminate까지 잡는다. host_input.rs:176–196,221–257, herdr_gate.rs:638–654,1259–1272의 다단계 paste/Enter 실제 진입점 전체를 한 허가로 묶는다. 내부 호출에서 같은 lock을 중복 획득하거나 detached 키를 보내지 않는다. 해제는 같은 source에 배타 lock. 먼저 허가된 글의 결과를 확인한 뒤 예약하고 이후 신규 글을 막는다. 취소/불명과 lock 해제, deadlock 없는 순서를 시험한다. 이것은 §1.3 host 조건과 별개로 둘 다 필요하다.

### 2.2 임시 스레드 P1

| 안 | 계약 | 한계·비용 |
|---|---|---|
| 생성 전 durable custody | nonce/owner/parent·정확한 returned ID를 저장 | 응답 유실은 외부 API의 불변 요청/생성 상관 증거 없이는 여전히 결합 불가. custody만으로 해결 못 함, +30~55줄 이상 |
| 빈 스레드 허용(권고) | 실제 반환 ID 및 현 소유 없음이 기존 lock 아래 확인된 경우에만 EA:326–333 discard. commit_unknown/ambiguous이면 남김 | 빈 스레드 수동 정리 안내. 자동 sweep 0줄, R1 sweep 삭제 |

두 노드가 같은 이름의 스레드를 만들어도 다른 소유의 thread를 archive/lock하지 않는다. 봇 작성·이름 접두사는 권한이 아니다. 사용자가 수동으로 정리할 수 있게 알린다. 메인 정책 결정을 받는다. 이전 NoOrphanThread/T7을 NoForeignThreadCleanup으로 바꾼다.

## 3. 게시 시작점

AD pin_transcript의 complete-line offset와 prefix hash를 그대로 사용한다. bind 전 대화는 올라가지 않고, 명령 결과와 그 뒤 현재 답부터 게시. 부모/자식 source가 바뀌거나 prefix 증거가 불명이면 hold. 동일 record/owner/channel의 O writer만 게시. 외부 세션 종료/clear/restart 금지 및 모든 기존 external 보호 유지.

## 4. 해제 예약 — R2

### 4.1 저장과 전이

external_threads의 기존 행에 nullable release 구조(시각, 실행·턴 정체성, 범위)를 둔다. R1 timestamp만으로는 다음 직접 입력과 구분 못 한다. hosted_execution JSON 전체는 owner_execution.rs의 Authority.binding 비교 대상이라 거기에 가변 예약을 넣지 않는다. 구버전 owner가 새 열을 무시하면 해당 노드에서 신규 예약을 활성화하지 않는다.

None → Bound → Releasing(frozen scope) → Retired.
Releasing에서 재시작은 같은 범위; receipt/경계/DB 불명은 Releasing 유지; 정확한 Ended/Moved는 old source 범위에서 확인. 강제 offline은 별도 결과이며 정상 완료로 하지 않는다.

EA:674–694 settle_ended와 runtime_bootstrap/owner_cleanup.rs:124–133의 기존 10초 주기를 재사용(1초 축소 제거). 정상 완료 200, durable 예약 확인 202/releasing, 불확정 503/409. 202를 메모리만으로 답하지 않는다.

### 4.2 현재 턴과 최대 범위 고정

O actor.rs:71–120, host.rs:342–372의 Demand/Owing은 fresh read이지 출력 fence가 아니다. 새 actor/timer 없이 기존 writer에 typed fence/ack를 추가해야 한다.

1. exact writer generation에 다음 게시/편집/repost의 개시를 잠시 멈추도록 하고 앞 작업 확인 후 ack. DB 배타 source lock을 잡고 이 ack를 기다리지 않는다. 이미 진행 중인 불명 전송은 범위에 넣어 정산한다.
2. 전체 입력 shared custody가 끝난 뒤 동일 EX source lock 배타 획득. 기존 record/nonce/owner, authentic current binding/source 및 기존 발행 범위 재검증. writer pause와 DB 사이 양방향 lock 대기 없는지 검증한다. 실패/취소시 guard 해제, 커밋 불명이면 durable 상태 확인까지 새 publish hold.
3. coherent snapshot을 예약 선형화점으로 한다: parent SourceId, binding seq, complete-line offset/prefix hash, 현재 turn opener/turn ID, 이미 제출된 정확한 입력 membership/receipt, 확인된 child 범위, 종료 upper를 저장한다. 유휴 및 선제출 빚 없음이면 현재 끝이 upper, active A는 A의 종결 줄까지. 부분 제출/불명은 성공이나 미전송으로 추정하지 않는다.
4. 정확한 durable scope를 writer에 적용한 뒤 fence 해제. 예약 이전에 이미 발행된 것은 취소하지 않으며, coherent snapshot 전에 시작된 실제 턴을 사용한다. 이후 사용자는 CLI에서 계속 직접 입력할 수 있지만 새 턴은 옛 thread에 게시하지 않는다. 시각으로 턴을 나중에 재선정하지 않는다.

### 4.3 종결과 뒤의 직접 입력

O input_facts.rs:34–68,297–309,454–468,849–880의 동일 source/ordered opener와 closed range, shadow/identity.rs:308–311,644–658의 exact named abort 계약 재사용. tui_turn_state.rs:415–422의 일반 Idle 단독 판단은 Codex abort 뒤 streaming 상태가 남을 수 있다. 화면·문구로 종료를 대체하지 않는다.

A 종료 직후 직접 B가 시작해도 A의 첫 정확한 Closed/Abort에서 upper 고정. B가 이미 spooled/captured되어도 derivation 이전 및 replay/repost/edit를 같은 upper로 제한한다. rotation/retained_capture.rs:101–104,149–180의 capture/drain 자체는 상한 보장이 아니다. B 원본은 건드리지 않는다. 선제출된 다른 입력은 정확한 receipt/turn에 따라 범위에 포함한다. 언제 실행됐는지 불명인데 뒤 직접 턴을 임의로 포함하지 않고 보류한다.

O rotation/adopted_children.rs:9–105의 현재 부모 session 링크만으로는 per-turn child 귀속 증명이 아니다. 부모의 실제 tool/native id와 대응하는 child의 범위를 증명해야 하며 없으면 정상 은퇴 보류. 자식 최신 EOF를 전부 게시하지 않는다. 다수 선제출의 비연속 턴 경계와 child proof는 구현 선행에서 구체적으로 증명할 부분(OPEN)이다.

Ended/Moved에서도 직전 source만, 다른 실행과 합치지 않는다. 물리 종료가 확인된 정확한 source의 incomplete tail만 host/child_retirement.rs:142–170의 규칙 재사용. Moved만으로 옛 원본의 추가 쓰기가 불가능하다고 추정하지 않는다. proof/receipt 불명이면 Releasing 유지.

### 4.4 실제 게시 증표

O host/child_retirement.rs:142–185 no_debt/drained와 actor.rs:658–710 Undelivered의 count0은 충분하지 않다. ledger.rs:403–430,706–710,771–776의 Unresolved도 settled이며 deliver.rs:811–879에서 확인 실패를 unresolved로 닫을 수 있다. 고정 upper 안의 기대 게시 단위를 실제 source에서 derive하고 각 단위의 Posted receipt/공유 receipt가 정확한 source·owner·channel·bot·내용 식별과 맞는지 확인한다. 누락/Unresolved/미확인 repost/edit/footer/card/attachment는 count0으로 대체하지 않는다. 게시하지 않는 정상 정책 항목은 그 정책의 증거로만 제외. source 읽기 실패를 공집합 성공으로 하지 않는다.

기존 writer의 repost/receipt/bounded wait 및 제한시간 유지(기존 10+20초 확인), 새 poll 없음. 범위 밖 B의 새 빚을 기다리지 않는다. ChildStores::pin/retire와 host/child_retirement.rs:100–138의 writer generation/input epoch/successor 대조를 유지. 동일 reservation proof 및 현재 owner가 확인된 뒤에만 정상 은퇴 트랜잭션. 외부 process 그대로 유지.

### 4.5 예약 후 입력·재시작

| 입력/상태 | 처리 |
|---|---|
| 예약 전 정확히 전달됨 | 그 범위의 실제 결과를 올리고 정산. 불명은 성공 처리·재실행 금지 |
| 접수했으나 미전송이 확정됨 | original message ID별 거절 안내1. EX:361–371 blanket intake_outbox 실패 및 plan.rs:263–295 일반 안내만으로 부족. cluster/intake_router_hook/owner_record/plan.rs:238–259의 기존 per-delivery notice dedupe를 동일 은퇴 트랜잭션에서 사용 |
| 예약 뒤 Discord 글 | fallback_route.rs:13–30,57–68 external_home 및 공유 source lock 아래 다시 거절. 새/이전 queue worker·노드 동일. 사유와 재bind 안내 |
| 중지 요청 | 현재 예약 대상 턴이 동일하고 안전한 경우만 기존 stop; 이미 종료했거나 다음 직접 턴이면 키 전송 없음 |
| 직접 입력 | 계속 동작. upper 밖 출력은 옛 thread에 게시하지 않음 |
| 재시작 | 기존 seed_external에서 새 입력/게시 전에 durable 범위 읽고 적용. 읽기 불명 hold. 정확한 old receipt 재사용 |
| force-offline | EA:659–671 명시적 기존 운영자 절차. 미게시가 남을 수 있음을 안내, 정상 완료와 구분 |

완료 안내는 기존 retired nonce dedupe. 동일 대화 재bind는 새 prefix pin을 써서 중간 직접 대화 소급 게시 금지.

## 5. API·CLI·거절

RT:144,236–275,278–288,290–328, src/server/routes/domains/runtime.rs:294–298, src/cli/herdr.rs:41–74,104–129를 한 경로로 옮긴다.

| 동작 | 형식 |
|---|---|
| bind | POST /api/sessions/adopt-external: 자기 ProcessStamp, 선택 parent_channel_id/name. thread_id 제거. 새 thread만 |
| bindings | GET 동일 경로: host, Bound/Releasing/Retired, 예약 시각과 범위·불명 사유, binding 식별. 자기 선택은 같은 GET 경로의 선택적 process 질의로 서버가 증명한 단일 현재 row와 nonce를 반환. self 질의는 로컬 한정. 환경/비밀/원본 내용 반환 없음 |
| self unbind | DELETE /api/sessions/adopt-external/self, JSON으로 자기 process stamp와 필수 expected_execution_nonce, node/forwarded/self+force-offline 금지. 서버가 exact live identity의 유일 Bound 행을 찾고 nonce를 custody 안에서 CAS. 먼저 같은 GET bindings의 self 질의로 nonce를 확인. 재시도 시 동일 nonce 사용, successor는 거절 |
| 지정 unbind | 기존 DELETE /{thread_id}, 현재 owner node 신뢰된 전달 및 최초 확인한 expected nonce를 전달·검사. 같은 예약 함수. force-offline 명시 옵션 유지 |

숫자/literal self 외 입력, 모호한 조합/unknown field 400; proof 실패 409; DB/endpoint 불명 503. 기존 Herdr에 새 bind가 폐쇄된 때 떼기 전에 재bind 불가 안내. outside --session <번호> 편의가 필요하면 사용자의 실제 살아 있는 정확히 하나의 실행을 동일 proof로 확인한다. 이름/전체 terminal scan은 권한이 아니다. 생략 가능한 편의 기능으로 메인 결정 대상.

| 거절 | 사유 |
|---|---|
| 일반 터미널/미등록 서버/안전 증명 없는 모드 | 지원되는 등록 host에서 여는 방식 안내, 생성0 |
| managed/already bound/releasing | 기존 링크/해제 중 안내, 생성0 |
| daemon/독립 tty/중첩/boot 불명/래퍼 불명 | 실행을 고유하게 증명하지 못함, 임의 선택 금지 |
| 기존 thread 지정/채널 불명 | 새 thread를 만들 parent만, 후보 안내 |
| agy | #11415 전 미지원. 대체 경로 없음 |

## 6. 채널 선택

기존 channel_roles/workspace 조회 재사용. 명시 채널은 provider/부모/권한/현재 활성 상태 확인. 생략 시 같은 provider 활성 채널의 canonical workspace가 cwd와 같거나 조상인 것 중 최장 경로, 유일한 경우만 선택. 여러 개나 없음은 후보를 보여 주고 중단. 이름 추측이나 설정의 권한 범위를 넓히지 않는다.

## 7. 권한

RT:170–233 Caller::admit/local_operator와 현재 등록 노드·receiver fence 유지. process 조회 전에 권한, self 요청 로컬 한정. 환경 비밀은 응답/로그 금지. Discord 명령이나 별도 제어 경로 추가 없음. Codex sandbox 접속 실패는 승인된 CLI 실행이 필요하다는 안내만. R1의 network 관측은 이번 다시 측정하지 않았다.

## 8. 크기와 순서·차트

### 8.1 R1 리뷰 감축과 재예산

R1 지움516 더함696 순증180, 여유270. EP 전체303 신규 작성 대신 provider_of/home/Claude record 등59 재사용, 신규 Herdr grant·CLI 약20/71 삭제 유지. 중복 pane_processes13, execution_host5~10, channel matching10~20, 1초 주기5 제거 후보 합33~48. 추가 name sweep도 제거. 중복 감산하지 않는다.

| 제품 파일군 | 삭제 | 추가 예상 |
|---|---:|---:|
| EP→bind_probe + tty/boot/현재 대화/직전 proof | 303 | 222~242 |
| traits/herdr_core/rex terminal_in | 0 | 45 |
| RG/AD/pane_state/host_input/herdr_gate 전체 custody | 5 | 112~132 |
| EA/channel_roles, name sweep 제거·예약/채널 | 95 | 137~152 |
| EX/migration/fallback/owner_record/notice | 5 | 80~105 |
| O actor/host/ledger/input_facts/retained_capture/child_retirement, fence/receipt/범위 | 0 | 140~205 |
| owner_cleanup 기존10초 | 0 | 0 |
| RT/CLI/args/guide | 85 | 138~153 |
| Herdr 신규 grant 제거(네 칸 검증 뒤) | 22 | 0 |
| 합계 | 515 | 874~1034 |

LEAN_REPORT: +359~519 예상, R1 여유270 초과. host P0 upstream 비용/미확인 child 귀속 추가 비용 별도. 구현 착수 전에 증명과 예산 합의 필요. LEAN_PROD_NET=+439 (범위 중앙 추정), 이번 문서 제품 순증0.
LEAN_SMALLER=이미 뺀 sweep 및 1초 주기는 되살리지 않고, 선택적인 외부 --session 편의(약8~15줄)와 별도 host B 계약을 후속 결정으로 둔다. A만 허용하는 것은 일반 셸에서 띄운 이용 사례를 제외하는 범위 변경이며 승인/증명 필요. 신원·권한·scope·게시 증명은 줄수 때문에 생략하지 않는다. +300 이하를 보장하지 않는다.

### 8.2 조각·RED→GREEN

| 조각 | 파일·순증 예산 | 확인·위험 |
|---|---|---|
| 0 선행 증명 | 실제 host API/child proof, 제품0 | Codex $bind-agentdesk 후보·실제 호출, A 또는 B proof 없으면 미착수, 불명 fail-closed |
| 1 공용 신원·입력 | EP→bind_probe, traits, RG/AD/host_input; +71~111 | T1/T2/T8: tty/boot/정체성, 전체 custody, 기존 Herdr restore/stop 유지 |
| 2 붙이기·CLI | EA/EX/RT/CLI/guide/채널; +78~118 | T5/T6/T7: create/commit·self/remote·정확한 권한·새 스레드 |
| 3 예약·게시 | EA/EX/O writer/fallback/notice; +210~290 | T3/T4/T9–T12: snapshot·abort·다음 직접 턴·unresolved·출력/선제출/재시작, child proof 필요 |
| 4 문서·스킬·모델 | 제품0 | guide/api docs, targeted TLC, 실제 4칸, bound Herdr0 |

조각·파일군 합계는 분배 추정. 이번 R2 구현하지 않음.

### 8.3 상태 차트

docs/statecharts/session-lifecycle/HerdrExternalAdoption.tla, cfg, report, docs/statecharts/expected/session-lifecycle/HerdrExternalAdoption.tsv, docs/statecharts/index.d/168-session-lifecycle-herdr-external-adoption.md. 이름은 Herdr 은퇴까지 유지. 변경 제품과 함께 이 모델/cfg만 TLC. 이번 변경 없음.

| 전이 | 실제 진입점 전수 기준 | 규칙 |
|---|---|---|
| Probe/Create/Bind | RT adopt→EA adopt/place/commit→EX adopt_external_pg | identity/usable, 이름은 권한 아님 |
| Submit | RG core/adopted submit·press·interrupt, AD custody, Claude host_input/herdr_gate | NoWriteToDifferentExecution 및 NoNewWriteAfterReserve, 원자 증명 전 허용 금지 |
| Reserve | RT self/numeric→EA unbind, owner_cleanup confirmed end | durable scope·전체 입력 custody |
| Observe/Close/Publish | O capture/input_facts/derive/replay/repost/ledger/child_retirement | OnlyReservedOutput, ExactReceiptBeforeRelease |
| Restart/Retire | seed_external, settle_ended, EA unbind/offline, EX retire_external_on_tx | durable 범위 복구, owner 일치, 정상 완료 vs 강제 구분 |
| CreateUnknown | EA place/discard/commit_unknown | NoForeignThreadCleanup, 빈 thread 허용 |

ReleaseHappens는 fair 진행 및 exact 종료·게시 증표/reachable dependency가 있는 경우만. 대상이 달라지는 P0 모델, 키별 경합, 메모리만 예약, successor 오포함, unresolved=success, 이름 정리 각각 neg 설정에서 규칙 실패. host 원자 보장 없는 사건을 모델에서 빼고 안전 판정하지 않는다.

### 8.4 Herdr 기존 이용자

기존 location.host/HerdrTarget 및 seed_external 복구 보존. hc/rex × Claude/Codex 4칸 bind/입력1·정상 unbind·재bind·moshi-hook 없음 검증 이후 Herdr 신규 bind와 EP 신규 grant 폐쇄. 이미 Herdr bound된 세션에서 떼기 전에 그 Herdr에서 재bind 불가 안내. 사용자 시점에 계속/종료·새 host로 이어가기, 그 사이 옛 thread 입력 거절 안내. EA:510–534 list 호스트별 Bound/Releasing과 authoritative row 검사에서 **Herdr bound/releasing 0, unread/unknown 0** 확인 후 i7583-herdr-retire; Retired 기록 유지. 운영 조회하지 않아 지금 0인지 미확인.

문서/스킬: skills/bind-agentdesk/SKILL.md, skills/unbind-agentdesk/SKILL.md, skills/manifest.json, docs/session-binding.md, docs/operational-api-trust-boundary.md, docs/data/api-endpoints.json, docs/user-feature-map.rows.yaml. src/cli/guide.rs:14–40,64–93의 실제 guide 새 명령과 API metadata, EA/notice 옛 이름 정합.

## 9. DoD 및 시험

| # | 이슈 완료 기준 | 시험·자리 | R2 상태 |
|---:|---|---|---|
| 1 | hc·rex의 외부 Claude/Codex 스킬, 새 thread 및 답1 | T1/T2/T5, 실기4칸 | P0 및 스킬 proof 선행 |
| 2 | 자기 unbind 답 끝까지 게시 후 세션 계속 | T3/T8/T9/T10, 실기 | 미실행 |
| 3 | 답 중 API 해제, 재시작에도 예약 유지 | T3/T8/T9/T10/T11 | 미실행 |
| 4 | 해제 뒤 입력0, 새 thread 재bind | T4/T8/T12, 실기 | 미실행 |
| 5 | agy 동일 | #11415 후 실기 | 대기 |
| 6 | 일반/managed/already bound 이유 | T1/T5 | 미실행 |
| 7 | moshi-hook 없는 설정 | 실기4칸, transcript/AgentDesk 정본 | 미실행 |
| 8 | 옛 명령 없음, 새 guide·api docs | T6·Herdr 폐쇄 조건 | 미실행 |

기존 파일에 시험 추가, 삭제 EP의 기존 보호 시험은 새 실제 진입점으로 옮긴다. 아래 RED→GREEN은 예정이며 이번 Rust 시험 실행0.

| 시험 | RED → GREEN |
|---|---|
| T1 bind_exact_live_controlling_terminal | 상속·다른 tty·boot·중첩/daemon·현재 기록 불명 모두 거절. B4 전에 신원 변경 시 생성된 행/게시0, 정확히 하나만 성공 |
| T2 external_submit_rejects_unproved_execution | 기존 확인된 대상만 입력. 바뀌거나 불명 대상 변이0. 무해한 격리 수신기 사용, 실제 host 계약 전 GREEN 주장 없음 |
| T3 release_mid_answer_across_restart_pg | 답 중 409→durable202→그 범위 실제 게시 뒤 은퇴, self/숫자 API·restart |
| T4 input_after_reserve_never_reaches_session_pg | 예약 전 confirmed unsent 안내1, 이후 입력0, 재bind 새 범위 |
| T5 bind_refuses_plain_managed_already_bound_pg | 이유 정확 및 부작용0 |
| T6 bind_replaces_herdr_adoption_commands | CLI/guide/API 목록/응답, 구 Herdr 복구 보존 |
| T7 ambiguous_thread_never_archived_by_name_pg | 두 노드/동일 이름/commit_unknown 타 thread 정리0; exact known created+unused만 discard. R1 이름 sweep 단언 교체 |
| T8 whole_input_plan_and_release_share_custody_pg | paste/Enter 사이의 별도 custody→whole 계획 먼저 끝나거나 예약 후 입력0. 취소·오류·lock 교착 없음 |
| T9 release_scope_keeps_direct_successor_out_pg | A 닫힘/abort 직후 B 직접 입력 및 이미 spool된 B, restart. A 답/푸터 보존, B 혼입0. child 불명 hold |
| T10 release_requires_actual_receipts_pg | count0이나 Unresolved/repost/edit debt→정확한 receipt만 성공, 이전 turn abort 무효 |
| T11 release_recovers_only_durable_source_scope_pg | Ended/Moved·torn tail·restart·다른 owner/source, 기존 교착 없는 writer handshake, 구버전 owner 예약 거절 |
| T12 accepted_unsent_gets_one_release_notice_pg | 실제 접수 후 미전송, 두 노드 route/finalize/restart 안내1, 불명/완료 재실행0 |

후보 기존 시험: src/server/routes/herdr_terminate_tests.rs, src/server/routes/dispatched_sessions_tests.rs, O host_claude_takeover_tests.rs, always_on_repost_tests.rs, O input_facts/tests.rs, input_facts/resume_tests.rs. 실제 구현에서 파일 모듈과 entrypoint 재확인.

| provider | 시나리오 | R2 상태 |
|---|---|---|
| Claude | hc/rex bind·답1·self unbind·재bind, moshi-hook 없음 | 미실기 |
| Codex | 실제 $bind-agentdesk, hc/rex 독립 실행, named abort·다음 직접 턴 | 미실기(CLI/Cloud 호출 없음) |
| agy | #11415 뒤 동일 | 해당 없음(선행) |
| 스레드 | 새 parent-bound thread 두 노드, 옛 thread 입력 거절, exact scope/receipt, no foreign cleanup | 미실기 |

## 10. 외부 의존 실패 전수표

| 의존 | 기대 동작 / 시험 |
|---|---|
| 환경 상속·wrapper·다른 tty·boot | 단서만; 실제 tty/boot/정체성 불명 거절(T1) |
| 임시 폴더·socket alias | canonical 등록 경로 일치 확인, 다른 endpoint 거절(T1) |
| endpoint/CLI link 없음 | 신규 bind 거절, 기존 행 proof 없이 은퇴 금지(T1/T11) |
| sandbox/shared daemon | 안전한 CLI/독립 실행 방식 안내, 자동 우회 없음(T1/실기) |
| 프로세스 수명/교체/foreground | §1.3 증명 없으면 입력 불허, exact ended 범위만 정산(T2/T11) |
| bind 중 변경/응답 불명 | 소유·게시·foreign thread 정리 금지(T1/T7) |
| 두 노드/ownership 교체/옛 버전 | source lock/nonce CAS, stale writer fenced, 예약 모르는 owner 비활성(T7/T11) |
| 대상 아닌 턴/다음 직접 입력/abort | 다른 턴 게시·중지 금지(T9/T10) |
| partial paste/Enter/취소 | whole custody+host proof, indeterminate 보존, 재실행 금지(T2/T8) |
| DB/receipt 실패/POST 불명/원본 손상 | 거짓 예약·완료 금지. exact scope 기존 재게시 및 사유(T3/T10/T11) |
| torn tail/child 불명 | 정확한 ended만 제한 tail 제외, child 불명 hold(T9/T11) |
| 접수와 해제 경합 | confirmed unsent 글별 안내1, 불명 재실행 금지(T4/T12) |

## 11. R1 리뷰 대응 상태

| 지적 | 근거 | 대응·판정 |
|---|---|---|
| P0 실행 확인→제출 사이 변경 | RG:456–488,518–524; hc/rex submit | §1.3 A/B 실측, **OPEN**. 현재 API 원자 보장 없음, 메인 결정과 proof |
| P1 nested tty | PP:264–335, provenance.rs:179–246 | §1.4. 설계 CLOSED, 미구현/미시험 |
| P1 Codex abort 뒤 streaming | tui_turn_state.rs:415–422, O input_facts.rs:34–68, shadow/identity.rs:308–311 | §4.3. 설계 CLOSED, 미구현/미시험 |
| P1 pending0인데 게시 불명 | O ledger.rs:403–430, actor.rs:658–710, child_retirement.rs:142–185 | §4.4 expected set + actual receipts. 설계 CLOSED, 미구현 |
| P1 예약 범위와 다음 직접 턴 | EA:607–657, O rotation/retained_capture.rs:149–180 | §4.2–4.3 frozen scope; **OPEN**: child 및 다수 선제출 비연속 턴 proof 필요, 불명 hold |
| P1 임시 이름 cleanup | EA:213–275,326–333, EX:205–291 | §2.2 name sweep 제거, 설계 CLOSED(빈 thread 메인 정책 미결) |
| P1 전체 paste/Enter custody | AD:119–146, host_input.rs:176–196,221–257, herdr_gate.rs:638–654,1259–1272 | §2.1 DB 전체 guard 설계 CLOSED, 교착/취소 검증 미실행, host P0 OPEN |
| P2 wrapper/argv/boot/daemon/커밋 직전 확인 | PP:264–335,400–404, EA:299–324, EX:255–257 | §1.4, T1 |
| P2 예약 전 받은 입력/Ended·Moved tail | EX:361–371, plan.rs:238–259,263–295; O child_retirement.rs:142–170 | §4.3/4.5 T11/T12 |
| P2 guide/self/Herdr0/agy | RT:290–328, guide:14–40, EA:510–534 | §5/8.4/9; 운영 Herdr0 미확인, agy 선행 대기 |

P0 해결 승인 없음. P1은 경계·대응 설계를 보강했으나 exact child/선제출 proof, 임시 스레드 정책, 실제 implementation/RED→GREEN/실기 확인이 남았다. 위험한 입력 허용/불완전 출력을 완료 표시로 숨기는 방식은 제안하지 않는다.
