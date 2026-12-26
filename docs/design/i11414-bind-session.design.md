# #11414 외부 세션 붙이기·떼기 — R3, 대화를 이어 받는 길

<!-- doc-path-refs: proposed src/services/session_host/bind_probe.rs src/cli/bind.rs skills/bind-agentdesk/SKILL.md skills/unbind-agentdesk/SKILL.md -->

메인 결정 bindresume-1022. R2 0ebdd9052324c9c55e844c892d9279fe4ec9f011, 조사 기준 9a21c54fd(#11432로 R2 착지), push 전 origin/main 28b689d32 대조(관련 코드 변화 없음). 이슈 #11414 본문 및 rv-dsg-i11414-bind-design-r2-0ebdd90/out.md 리뷰 전문을 읽었다. 이번은 문서만(제품 0줄). 실제 공급자·운영 세션/설정/DB 접근·시험 없음.

약어 EA=src/services/discord/external_adopt.rs, EX=src/db/dispatched_sessions/hosted_execution/external.rs, AD=src/services/session_host/adopted.rs, EP=src/services/session_host/herdr/external_probe.rs, PP=src/services/session_host/herdr/pane_probe.rs, RG=src/services/session_host/registry.rs, TS=src/services/session_host/terminal_switch.rs, HL=src/services/session_host/hosted_turn_launch.rs, O=src/services/tui_o/writer/. 좌표는 위 기준.

## 0. 결론

외부에서 시작한 원래 터미널에는 AgentDesk의 글·키·중지·종료 명령을 **전송하지 않는다.** 대화 번호, cwd, 정확한 소유·종료·원본 증거를 새 스레드에 등록한다. 사용자가 원래 창을 직접 닫고 정확한 종료가 확인된 뒤, 다음 입력부터 AgentDesk가 hc/rex에 새 관리 실행을 만들어 **동일 대화**를 이어 연다. 모르면 이어 열지 않으며 입력은 기존 영속 대기열에 남긴다.

Claude·Codex는 native ID resume 옵션과 /terminal의 관리 세션 재개 경로가 있다. 그러나 관리 predecessor, O cursor, binding, 계정 증거가 필요하다. 외부 등록을 가짜 퇴역 관리행으로 만들어 기존 검사를 통과시키면 안 된다. 실제 등록·원본 종료 증표를 동일 공용 resume 준비·관리 launch에 연결해야 한다(§2~3). agy는 ACP 제한 resume와 #11415 뒤 TUI를 구별한다.

R2의 외부 키에 대한 A/B 비교, foreground·셸·중첩 tty 입력 판정, live adopter standing, paste/Enter 전용 DB 잠금, hc 지연 입력 경합은 폐기한다. 읽기 전용 자기 대화/원래 창 종료 증거 및 정상 managed custody는 남긴다. 현재 붙어 있는 Herdr 사용자의 자발적 이관 전에는 구 실행을 끊거나 복구 길을 삭제하지 않는다(§6).

## 1. 등록에서 전달까지

### 1.1 문서 상태도

    미등록 → Registered(원래 창: 사용자 소유)
               │  ↘ 취소/해제(실행 전) → Released
               └─ 정확한 종료+동일 대화 증거 → OriginalEnded
                        ↑                         │
                        └── 불명/실패: 보존       │ 다음 입력: 공용 관리 launch/restart
                                                  ▼
                      Resumed(관리 실행) → Releasing → Released(창 계속 실행)
                           기존 복구          ↑           └─ 새 bind는 새 등록
                                     현재 턴 정산+범위 게시 종료

Registered/OriginalEnded는 외부 터미널 제어권이 없는 상태로 실제 관리 Pending/Bound와 구별. OriginalEnded에서 시작한 관리 launch가 불명이라면 기존 attempt identity 유지, 두 번째 실행을 만들지 않는다. Releasing은 현재 턴/권한/저장 불명은 보류하되 단순 미게시 조각은 terminal 결과와 개수를 알리고 푼다.

| 전이 | 구현 진입점 및 durable 조건 |
|---|---|
| Register | RT POST→EA place/commit→EX custody/thread_claim/provider lock; 실제 외부 대화 및 승인된 새 thread |
| OriginalEnded | 기존 owner_cleanup 10초 주기 또는 V2 preclaim에서 정확한 원래 창/프로세스 종료, 계정/cwd/source 재검증 |
| Resume | TS host 선택/terminal_move/복원→thread_host→HL::claude/codex→reserve_alone→create→실제 start/bind. 동일 native ID/owner 등록 proof |
| Reserve release | RT self/numeric→EA unbind; 범위 저장/신규 입력 차단, 현재 턴 계속 |
| Release | mailbox/native settlement 및 O scoped completion→release transaction, 기존 권한 revoke/fence 및 Released tombstone; 창 종료 없음 |
| Restart | registered/ended/managed attempt/release durable 상태와 owner/queue/cursor 복원 후에만 grant |

원래 창 mutation0, native 대화 활성 관리 실행≤1, 종료 불명 launch0, input custody1회, Released thread 새 입력/게시/launch0, physical end 위조0. User 창 종료·권한·필요 provider capability 및 정상 의존성 조건에서만 진행 보장. 이번 문서 안의 차트이며 코드 TLA는 고치지 않는다.

### 1.2 자기 대화/채널 등록

RT:170–233의 Caller::admit/local_operator 및 등록 노드/receiver fence 유지. 자기 프로세스 조회는 로컬 운영자 한정, node/forwarded와 함께 자기 선택 금지. process stamp와 provider ID/cwd/환경은 단서다. 서버가 실제 호출자와 유일한 살아 있는 조상의 provider 실행·소유를 확인한다. 활성 관리 nonce/record는 거절. 정확한 Released 증거로 사용자에게 양도된 창은 새 등록 가능(§4.5).

EP:260–301 provider_of/Home, PP:264–296 Claude 현재 PID record, PP:318–336 실제 독립 Codex 프로세스가 연 유일한 parent rollout, PP:338–385 실제 cwd/파일 조회, AD:198–287 pin/child discovery를 재사용한다. PP:289의 current_conversation absent→argv fallback은 현재 대화 증표로 쓰지 않는다. 중복 독립 agent 조상, shared daemon, 모호한 wrapper나 현재 실행/대화 불명은 거절. 이름/옛 resume argv로 대화 소유를 추정하지 않는다. 이는 읽기 전용 자기 대화 보호이고 R2의 키 제출용 controlling tty/foreground 검사는 제거한다.

명시 부모 채널은 provider·권한·활성 및 같은 node의 구성된 hc/rex endpoint 확인. 생략하면 기존 channel_roles/workspace 조회 재사용, canonical cwd와 같거나 조상인 가장 깊은 구성 경로의 유일한 부모만 선택. 없거나 다수면 후보 안내. provider/account/workspace/node 임의 대체 없음. 일반 터미널에서도 정확한 원래 창 종료 관측을 증명할 수 있다면 이 등록/이어받기 방식은 가능하지만, 현재 미등록 일반 터미널의 창 닫힘을 증명하는 host 계약이 없다. 모르면 사유 안내하고 거절한다.

### 1.3 영속 등록·대기열

기존 external_threads(migrations/postgres/20261222192526_sessions_external_adoption.sql:48–62)에 등록 상태, registration ID, provider/native ID/parent/new thread/owner generation/node, actual original window/서버/boot/root+provider PID, cwd 및 확인된 account/profile/root, parent/child source pin, release 범위·결과를 저장한다. sessions의 실제 canonical discord_channel row(정상 native ID 예약, 아직 HostedExecution 미생성), intake owner를 같은 트랜잭션으로 묶는다. 원래 사용자 실행을 관리 Bound/Retired로 위조하지 않는다.

EX:123–134,176–203,229–257의 thread_claim/중복/usable와 provider_session_claim.rs:20–54의 normalized ID·공용 lock 재사용. Registered/OriginalEnded의 native ID도 다른 bind/관리 /resume과 충돌하도록 sessions의 ID 예약을 실제 유지하며 clear/fresh/deletion이 무단으로 지우지 못하게 한다. 생성된 실제 thread ID만 저장. 응답 불명/commit_unknown이면 이름 스캔·다른 노드 정리 없음; 정확히 생성하고 아직 다른 소유가 없는 것이 기존 custody 아래 입증된 경우만 discard(EA:326–333). 모호하면 빈 thread 남음 안내.

등록 뒤 원래 창이 살아 있으면 정상 V2 수락으로 입력을 영속 FIFO에 넣는다. 현재 fallback_route.rs:13–30,57–81의 external_home에서 Blocked하면 수락 자체가 안 될 수 있으므로 registration 상태로 정확한 parent/home node를 선택한다. owner_record.rs:81–91,215 및 owner_record/adoption.rs:34 external 거절을 전부 완화하지 않고 등록의 정확한 owner만 기존 관리 queue에 수락; Released/불명 차단, 일반 thread fallback 금지.

실행 경계는 src/services/discord/router/message_handler/provider_dispatch/owner_input/preclaim_wait.rs:11–44 및 queue_io/input_owner/drive.rs:123–149,206–208의 기존 before-key hold/wake를 사용한다. 아직 source/종료가 불명인 것은 launch 시도 아닌 pre-effect 대기이며 재시도 오류 budget 소진으로 글을 버리지 않는다. 재시작에서도 영속 등록+queue 먼저, 종료 확인 뒤 같은 drive wake. 기존 next-intake/recheck 및 owner_cleanup 10초 주기 사용, 새 loop/actor/queue 없음. 기존 1/2/5/10초 recheck와 120초 held 경보 보존. 종료했으나 입력 없으면 OriginalEnded에서 다음 입력을 기다린다.

## 2. 원래 창 종료 판정(②)

등록 시 실제 node, registered endpoint/immutable server incarnation, original window handle, root와 agent PID/start, OS boot witness, provider/native/source identity/prefix 저장. 실제 root와 해당 provider 조상 관계를 확인한다(제출 대상 선택이 아닌 자기 창 종료 증명). 환경 ID만으로 판단하지 않는다.

실제 InteractiveSessionHost의 launch 역할 메서드는 create이다(traits.rs:27–29,43–45,115–117). 원래 창에는 기존 읽기 전용 liveness/execution_pid, 새 관리 창은 기존 create 사용. RG:341–357 live_process는 root 상태일 뿐 예전 서버/PID generation이나 외부 agent 종료의 보증은 아님. hc herdr_core/host.rs:54–57,183–190,226–229, rex rex/host.rs:48–51,209–214,272–275 대조. 호출부 host 분기 없이 기존 registry adapter를 쓰고 read-only immutable endpoint proof는 adapter 경계에 한정한다.

| 관측 | 처리 |
|---|---|
| 동일 창/agent live, agent만 끝났으나 shell/root 남음 | Registered, 입력 및 중지/종료0 |
| 같은 host/server incarnation에서 정확한 original window의 최종 종료를 확인, 대응 root/agent 및 해당 대화의 live 실행 없음 | OriginalEnded 후보. source/profile/cwd/claim과 시작 직전 검증 성공 때만 resume |
| PID 재사용, handle 재사용/keep/replacement | PID 불일치·liveness false만으로 종료 판단 금지. 독립 exact 종료 증거 없으면 hold |
| endpoint/OS/기록 불명, server 바뀜 | hold. 추정 종료 금지 |
| reboot, node/namespace/boot witness 변화 | 자동 재개 금지. 현재 정확한 종료 증거를 승인된 방식에서 다시 확인해야 함. 다른 node가 대신 열지 않음 |
| 같은 native ID의 다른 실행 확인 또는 관측 범위 불명 | 새 등록/재개 거절 또는 보류 |

provenance.rs:120–161 macOS boot/start, :179–203 Linux tick start, PP:400–404 Linux start_text 부팅 간 충돌 가능. binding_context.rs:62–70 stable_host_identity는 node ID이지 boot identity가 아님. Linux에서는 별도 boot witness가 필요하며 미확인 platform은 OFF. 파일 시각/같은 ID/프로세스 조회 실패를 종료로 간주하지 않는다. 기존 provider_session_claim은 AgentDesk의 중복을 막지만 사용자가 다른 컴퓨터에서 같은 대화를 수동으로 다시 여는 것까지 막지 못한다. 확인된 중복/권한 있는 관측이 불가한 다른 node는 자동 이관하지 않는다. 원래 창 종료 후 다른 곳에서 같은 대화를 별도 재개하지 않도록 안내한다.

R2의 hc keep/지연 전송 및 rex paste/Enter 경쟁 측정은 원래 창에 입력하지 않는 R3에서는 안전 조건이 아니다. 실제 원래 창 닫힘·교체·불명 케이스의 종료 proof는 코디 실기로 검증한다.

## 3. provider별 실제 이어 열기(①,⑤)

### 3.1 공용 /terminal 재사용과 경계

TS:115–166 Switch::admit은 Claude/Codex만, 구성 host와 parent policy/같은 node/현재 대화 일치 및 host answers 확인, same-host 관리 전환 거절. commands/restart.rs:409–445의 관리 restart는 현재 관리 창 종료를 전제하므로 외부 원본에 호출하지 않는다.

TS:103–112 Moving::settle(ended), :170–179 begin, :28–45 restore_choices, thread_host.rs:60–79 begin_switch/switch_resume/end_switch, runtime_store/channel_prefs.rs의 `TerminalMove`·`begin_terminal_move`·`end_terminal_move`를 사용한다. R3는 확정 OriginalEnded 증거로 이미 있는 영속 move/host 선택을 시작하는 진입점만 보탠다. 기존 EffortResume(domain/host_observation.rs:27–32)의 retired_nonce에 registration ID를 꾸며 넣지 않는다. 관리 retired predecessor와 실제 등록/확정 종료의 authority를 typed 구분하고 필수 동일대화 resume의 실패는 hold/안내로 한다. 같은 hc/rex라도 원래 사용자 창→새 AgentDesk 실행이므로 관리 same-host 거절을 그대로 호출하지 않는다.

HL:56–114 Claude와 :116–157 Codex → :240–251 Place::starter → :286–363 Place::create. 같은 host.create(CreateSpec)의 owner/cwd/argv/env/nonce 및 :466–485 make/live_process, 실제 Pending→launch evidence→Bound 경로 사용. herdr_launch.rs:505–558 open/vacant, :604–621 reserve_alone, :643–700 resume/prepare/install, :717–763 clear/owner/child 재검증과 launch_command_eligible(:341,672) 유지. ChildLaunchPlan(herdr_launch.rs:1305–1385, claude/herdr_turn/dispatch.rs:9–19)은 일반 Legacy child에 fresh 권한을 준다. 외부 등록을 fresh child로 열지 말고 actual registered resume proof를 거치며 기존 parent/clear/nonce 확인을 유지한다.

새 관리 create 응답 불명은 기존 make/find_by_idempotency_key와 nonce를 쓴다. 특히 rex/host.rs:123–152는 현재 label 조회라 mutable label만으로 실제 새 생성 실패/일치 증명 불가. exact host/owner launch proof 없이 다시 만들거나 모르는 실행을 종료하지 않는다.

### 3.2 외부 등록의 source 초기화

외부 사용자의 대화에는 해당 thread의 기존 O cursor, 과거 managed binding/attempt auth/Retired predecessor가 없다. 이것을 위조하거나 SessionStart/Posted receipt를 수동 삽입하지 않는다. 실제 원래 창 종료 뒤 AD:198–234의 file identity/완전 줄 offset/prefix hash를 재사용해서 기존 등록의 prefix가 맞고 마지막 EOF까지 같은 대화인지 검증한다. 등록 후 원래 창에서 작성한 마지막 글은 대화에 남되 Discord로 소급 게시하지 않는다.

O host/first_init.rs:301–337의 기존 InitSource 및 activation::activate_takeover를 실제 registered end/owner 확인 아래 초기화하도록 좁혀 재사용. store/mod.rs:60–77와 spool.rs:52–60의 진짜 최초 delivery_start/hash에 parent와 기존 자식 source 끝을 pin. 이는 과거 답 게시 증표가 아니라 게시 시작점이다. 원본 수정/다른 계정으로 복사 금지. Codex의 ResumeStart는 완전한 EOF를 요구(herdr_resume.rs:81–99)하므로 torn 마지막 줄을 잘라 재개하지 않는다. 외부 종료와 현재 유효한 원본이 증명되지 않으면 대기한다.

db/dispatched_sessions/hosted_execution/resume_plan.rs:22–43 OperatorTarget, :130–222 save/load_operator_target, :225–315 start/complete는 동일 managed Retired record, 기존 binding source, clear token 및 profile을 요구한다. 신규 등록에 그대로 쓸 수 없다. 외부 등록+확정 종료 proof를 동일 resume-plan/clear/claim 권한 경계의 typed 입력으로 연결, 실제 관리 실행이 확인한 새 native ID 및 binding/account/source가 일치할 때 소비한다. 등록 generation·권한·parent·앞 source/EOF/hash가 바뀌거나 불명이면 hold. 기존 managed/operator resume 검사는 그대로. 동일 등록이 이미 소비되었으면 두 번 시작하지 않는다. 구체 type 및 initial cursor의 연결 위치는 실제 implementation fixture에서 RED 확인 후 확정한다.

### 3.3 Claude — native ID 지원, 외부 신규 proof 필요

| 코드 좌표 | 실제 함수·인자/검사 |
|---|---|
| src/services/claude/herdr_turn/handoff.rs:153–199 | resumed_session: selected.session, logical_key, auth overlay.profile_id, cwd/home, transcript_file/resume_offset. 다른 계정/원본 없음/O cursor 없음은 현재 lost/fresh 후보 |
| 같은 파일 :210–288,415–455 | operator resume는 exact source/cwd/unique O cursor·binding seq/nonce/owner/profile/provider_root 확인. T::moved.native_session과 최종 session_id 다르면 거절 |
| 같은 파일 :456–495,512–570 | prepare_claude_herdr_launch(prepared,cwd,(session_id,resumed source),system prompt,model/effort/fast,hook endpoint,auth env+home), source/pin/owner/profile recheck 및 ResumePreparation |
| src/services/claude/tui_session_launch.rs:78–156 | resume mode와 expected_native_session_id 일치, Claude bin/cwd, 기존 관리 hook, transcript code_mode, model/effort/fast, workspace trust |
| src/services/claude_tui/session.rs:347–376,392–439 | 실제 --resume <ID>(fresh --session-id 아님), existing managed permission mode 및 AgentDesk settings/hooks, model/system/effort, escaped cwd/argv |
| src/services/claude/herdr_turn.rs:638–685, src/services/claude/session_handoff.rs:47–61 | 실제 새 nonce SessionStart(source=resume, expected ID 일치), 입력 전 start/attach 확인 |

외부 기록의 최초 관리 binding log·Claude auth marker는 없다(session_markers.rs:58–67의 marker/default fallback은 외부 account proof 부족). session_handoff.rs:6–44의 transcript/unique O cursor, handoff/resume.rs:43–78의 source-recorded cwd 검증을 §3.2의 실제 신규 등록 증표로 제공한다. 기존 lost/fresh fallback을 등록에 적용하지 않는다.

권한: 기존 session.rs:351의 관리 launcher는 permission 완화 모드다. 원래 더 제한적인 사용자 세션을 자동으로 권한 확대하지 않는다. 승인된 현재 채널 profile/account/root/모델·설정·permission과 원래 범위를 대조해 명시하며 필요한 사용자 승인 없이는 launch 거절. raw 원본 args/env 복사 금지. 실제 선택된 원래 계정/effective permission을 확인할 수 없는 경우 OFF. 이번에는 계정·실제 Claude 재개 관측 없음.

### 3.4 Codex — native ID 지원, 첫 key 전 actual proof 추가

| 코드 좌표 | 실제 함수·인자/검사 |
|---|---|
| src/services/codex/herdr_turn/restart_intent.rs:46–100,181–218,238–256 | resume_of/capture: switch_resume 또는 EffortResume retired_nonce,operation,required,native_session; 정확한 managed retired predecessor+binding/O source |
| src/services/codex/herdr_turn.rs:354–407,428–495 | fresh_launch: child authority, retired row CAS, overlay/home, operator target 또는 moved resume_of, expected_native_session_id/resume/provider_root/resume_start |
| src/services/herdr_launch/codex_resume.rs:10–79,81–165 | prepare: managed Retired predecessor 필수, exact native CLI source/file identity, sessions root, ResumeStart cursor/EOF/hash, historical end |
| src/services/tui_prompt_dedupe/binding_context/herdr_resume.rs:30–44,56–119 | complete-line 종료, nonzero offset, dev/ino/path 동일, unique O cursor=EOF/prefix hash |
| src/services/codex/herdr_turn.rs:307–319,498–540 | launch_options/pane_command: current channel model/effort/compact/fast/cwd, developer instructions/tool policy, prepare_codex_herdr_launch(with_resume_session_id) 및 launch snapshot |
| src/services/codex/tui_session_launch/launch_policy.rs:45–69,102–168,182–231 | 실제 독립 --no-daemon, resume <정확한 UUID>, CODEX_HOME, AgentDesk hooks, model/cwd/권한, argv 검증 |
| src/services/codex/herdr_turn/first_input.rs:141–169,195–218, src/services/codex/herdr_turn.rs:602–635, runtime_binding/codex_hook.rs:301–348 | pending_start 확인 뒤 key, 이후 actual source 관측 및 attach. Resume SessionStart와 exact source offset 검증 |

현재 첫 key 전에 pending_start를 검사하지만 실제 source 확인은 첫 입력 이후일 수 있다. R3는 새 관리 실행이 실제 registered native ID를 연 증거가 첫 key 전에 있어야 한다. 기존 verified_start의 Resume SessionStart/정확한 source·nonce 관측을 prekey로 연결하여 확인한다. 해당 독립 process가 바로 그 rollout을 실제 열었다는 동등한 증거는 provider에서 확인해야 한다. first input 이후에만 그것을 알 수 있다면 안전한 사전 증명 전까지 입력 보류. 새 대화/다른 ID로 fallback 금지. 코디 선행 실기 필요.

신규 외부 등록에는 managed retired/historical end가 없다. 초기 O pin으로 ResumeStart cursor 조건을 실제 만족할 수 있지만 codex_resume.rs:33–35의 predecessor 검사를 단순 삭제하지 않는다. verified registered authority를 같은 공용 reserve 준비에 연결하고 native ID/owner/clear/hash 모두 보존한다.

권한/환경: codex.rs:259–297은 model, effort, compact, fast, -C, add-dir 및 readonly vs 광범위 실행 정책 렌더링. 원본의 더 제한적인 권한을 승인 없이 올리지 않고 대조한다. provider_auth_profile/profile_root.rs:27–44의 global/named profile root 및 codex/tui_session_launch.rs:77–90 home/overlay 검사 보존. 공유 daemon에서 실제 현재 대화 소유 증표가 없으면 거절. 실제 Codex 스킬/CLI/실물 이번 호출0.

### 3.5 공통 인자/계정 검사 전수표

| 항목 | 코드 / R3 |
|---|---|
| 계정·profile | domain/provider_auth_profile.rs:24–45 overlay, org_schema.rs:261–315 preview/실제 launch 및 :250–258 fallback. 원본 실제 계정과 허용된 profile/root의 일치 증명. 기본 profile명·경로만으로 계정 일치 단정 금지. 비밀 아닌 provider 계정 증표 범용 계약은 미확인; 없으면 거절. 자동 account fallback 없음 |
| config/home | EP:283–299 실제 process home, provider별 configured root 다름. 임의 원본 credential/env/settings 복사·출력 없음. 재로그인으로 account가 바뀌면 시작 직전 재검증 |
| cwd/격리 | 실제 process cwd/원본 기록 canonical path, parent 권한, launch eligibility. provider_isolation.rs:216–246의 old live adopted 예외를 새 managed에 그대로 확장하지 않음. 기존 격리로 cwd가 달라지면 hold·안내 |
| model/effort/fast 및 권한 | 위 두 launcher의 인자와 현재 채널의 승인된 설정, 원래보다 넓은 권한 자동 부여 없음. 달라지는 설정 사용자에게 안내, 외부 argv 재실행 금지 |
| CLI/hook | 실제 binary/version/capability, 기존 AgentDesk hooks/clear/approval/claim fence. resume 거절은 Fresh로 대체하지 않음 |
| 실행/소스 | actual current provider source 파일, pin과 정확한 old end, new nonce/정체성/actual same ID. 다른 account의 같은 번호/옛 argv 불가 |

### 3.6 agy — managed ACP와 미래 TUI 구분

TS:121–124 agy 명시 거절. src/services/discord/commands/restart/herdr.rs:385–426,536–615,630–646의 /resume은 기존 AgentDesk row, actual native ID, canonical cwd, 만료 및 clear epoch에 따라 resume_plan.rs:98–127 rebind_recorded_pg. agy_acp/session_files.rs:40–98의 profile 파일 ID/cwd 확인은 외부 원래 실행과 계정/권한 증표가 아님.

O agy_delivery/producer.rs:366–389,415–478,523–573에서 기존 owned row/initial source/resident Same·Ended·Unknown 및 configured endpoint/overlay. router/message_handler/intake_turn/agy_recorded.rs:313–334 channel model/effort/cwd/tools, agy_acp/mod.rs:91–147 실제 ACP executable/args/env/tool policy. agy_acp/relay/recorded_turn.rs:335–388와 protocol.rs:63–79는 resume capability 및 exact sessionId+cwd, :389–420 resume 거절 후 Fresh 가능, :422–463 model/effort 설정, :1403–1434 exact session/권한 확인, dialect.rs:136–149는 기존 TUI 권한 보존 proof 아님.

#11415 뒤 TUI가 실제 native ID로 resume 가능한지·어떤 인자/계정/root/권한/정체성이 필요한지 확인해야 한다. 지금 ACP row rebind로 처음 외부 사용자 TUI를 가져올 수 있다고 하지 않는다. native resume 불가능한 provider만 direct-root 대안 검토: host가 직접 실행한 agent root, 불변 대상과 종료 후 다른 프로그램에 입력되지 않는 구조, exact identity/permission 모두 입증되어야 하며 shell-root 불가. 현재 agy TUI의 그 계약도 미확인. R3에서는 live-adopt 신규 경로 추가 안 함/미지원. Fresh fallback으로 기존 대화 이어받기를 대신하지 않음.

| provider | 동일 native ID | 기존 길 그대로? | direct-root 예외 |
|---|---|---|---|
| Claude | CLI 지원/실물 미확인 | 공용 launch/argv, 명시 등록 proof 및 계정 증명 필요 | 필요 없음 |
| Codex | CLI 지원/실물 미확인 | 공용 launch/argv, 등록 boundary 및 actual prekey proof 필요 | 필요 없음 |
| agy | 현재 관리 ACP 제한 resume; 외부 TUI 미확인 | TS 미지원/#11415 선행 | resume 불가능 및 안전한 agent-root proof 이후 검토, 현재 미허용 |
| 스레드 | 기존 parent 권한 | 등록의 exact owner/queue/출력 범위 보강 | 같은 계약 |

## 4. 해제 — 관리 창과 대화를 사용자에게 반환(④)

### 4.1 요청·영속 예약

EA:607–657는 cancel_token 있으면 409하고 전체 drained 후 ChildStores retire. R3는 self/numeric의 동일 API에서 exact registration/owner/nonce/current managed record를 확인한다. 답 중 먼저 durable release scope를 기록한 뒤 202를 응답(tool이 자기 답 끝을 기다리며 교착하지 않도록). 두 요청은 동일 범위, 새 Discord grant 금지. 등록만 된 상태의 취소는 launch0으로 Released, confirmed unsent 글별 안내. 관리 Pending/indeterminate는 실제 결과와 기존 custody 확인 전 원래/새 실행에 키를 보내지 않는다.

R2 paste/Enter 전용 DB source lock 제거. R3는 기존 managed input owner/grant 및 CoreExecution::fence(RG:452–515, herdr_gate.rs:176–218)를 최종 양도에 재사용한다. durable reservation이 모든 새 input/launch 경로에 적용되고, 이미 시작된 effect는 기존 정산 증거로 처리; 모르는 것을 미전송으로 만들지 않는다.

### 4.2 부모 하한·상한, child 요청 순간 cutoff

부모 lower는 현재 요청한 managed turn 시작, idle이면 마지막 턴 시작. exact native turn/Closed upper를 InputFacts open_window(:456–467), last_closed_range(:297–299), ordered Closed/aborted(:52–68), shadow/identity.rs:308–311의 named abort에서 가져온다. 현재 전체 파일 Idle/EOF를 기다리지 않고 동일 턴의 첫 close에서 상한 고정. 직접 후속 B가 시작되어도 옛 thread에 섞이지 않음. 이미 전달된 AgentDesk input membership의 실제 정산은 §4.4를 기다린다.

R2의 per-turn child attribution 증명은 제거한다. 현재 부모의 실제 child membership(AD:241–287 parent link)에서 **해제 요청 순간**의 각 complete-line 끝 offset, file identity/prefix hash를 같이 기록. 뒤 생성·뒤 추가된 child 기록은 옛 thread 범위 밖. 요청 턴 이전 child 출력은 해당 예약의 빚으로 세지 않음. 기존 reader의 source record 시각과 범위로 부모 lower의 이전 기록을 제외하고 그 시점부터 child upper 이하의 실제 파생 단위를 확인한다. 다른 source/channel 권한을 시각만으로 부여하지 않는다. child 귀속/과거 실패의 exact lower가 불명이라고 무기한 해제 보류하지 않으며, 확인 못한 범위는 정직하게 안내한다. 모호한 조각을 새로 게시하거나 타 턴 미게시 개수로 세지 않는다. 기존 child pin은 부모와 동일 source 계약을 가진 것만 쓴다. 별도의 턴마다 child 증명 저장은 넣지 않는다.

O 기존 writer의 실제 일관된 snapshot/ack와 source pin으로 upper 이후의 capture/derive/replay/repost/edit를 old thread에 적용하지 않는다. actor.rs:71–120 Demand/Owing은 fresh read만 보장하므로 실제 범위 기록을 같은 writer에 연결한다. DB lock을 쥔 채 writer ack를 기다리는 교착 금지. 이미 요청 전 게시된 것은 취소하지 않는다. 이미 spooled된 B도 새 범위 밖이면 이후 게시0. 새 actor/타이머 없음.

### 4.3 실제 게시 결과와 미게시 개수

O store/ledger/piece.rs:8–25의 UnitKey 및 piece index, ledger.rs:403–430의 Unresolved, actor.rs:658–710 및 host/child_retirement.rs:142–185의 count0을 게시로 착각하지 않는다. 지정 lower~upper의 실제 derive 단위 집합에서 정책상 게시할 조각의 current Posted/공유 receipt(source/owner/channel/bot/content 일치)를 대조. 이전 날짜의 실패나 범위 밖 B는 제외한다.

repost/admission.rs:59–108의 eligible/Backlog/Settled, db/o_piece_attempts.rs:10,152–154 최대3 slot, repost/runner.rs:66–78 CapReached/CapUnknown→Done 기존 재확인·제한을 사용하고 기간 늘리지 않는다. 해당 요청에서 실제 terminal 실패/확인 기간 끝인 조각이 N이면 **"답 N조각을 올리지 못했습니다"**를 안내하고 release. 예: 대상5 중 Posted3, 최종 미게시2→"답 2조각을 올리지 못했습니다". 확인 불명은 성공/확정 미전송으로 만들지 않고 불명인 개수/사유도 알린다. 원본/범위가 안 읽혀 정확한 N을 셀 수 없으면 N=0으로 꾸미지 않고 일부 게시 여부 미확인 안내. 이전 답의 실패나 단순 output 실패 때문에 영구 Releasing하지 않는다. DB·ownership/actual native settlement 불명 또는 현재 턴 수행 중은 사유를 기록해 보류; 성공 거짓 표시 금지.

### 4.4 AgentDesk 정산 뒤 release

mailbox_probe.rs:120–158의 stored settlement·observed_channel_turn, EA:619–631 cancel_token 및 mailbox actual state. 단순 source 종료/게시만으로 풀지 않고 이미 AgentDesk가 보낸 해당 membership의 native settlement/receipt와 해당 mailbox 종료를 확인한다. 미전송 확정 queued 글은 original message 단위 거절(기존 plan.rs:238–259 per-delivery dedupe). 불명은 재실행/미전송 취소로 추측하지 않는다.

기존 channel transition/custody, exact nonce/generation/owner/fence를 대조한다. ChildStores::pin/retire(host/child_retirement.rs:100–138)의 writer 정지 및 successor check를 재사용하되 전체 source no_debt를 이 예약의 범위 증표로 좁혀야 한다. 범위 밖 direct turn 빚을 기다리지 않는다. 실제 실패 개수/정상 해제 안내는 기존 nonce 기반 durable outbox(plan.rs:263–295)를 동일 release transaction에서 기록. DB 불명은 완료라 하지 않는다.

### 4.5 관리 창 양도·재등록

EX:294–373는 external Bound만 retire하므로 관리 실행에 그대로 호출 불가. exact managed record, actual live window, registration/owner/nonce, scope와 settlement 증표를 확인하고 **thread/입력/게시/host mutation 권한만** 양도한다. physical ended나 관리 retired predecessor를 위조하지 않는다.

기존 HostedState::Retired + ExternalOwned를 사용자 소유 **권한 은퇴**로 재사용하는 안: 실제 양도한 관리 창의 location/expected/source/nonce proof, registration의 Released tombstone을 함께 commit. live-adopter 등록으로 되살리지 않는다. physical ended와 구별하여 구 retired에 대한 자동 launch/kill 판단을 적용하지 않는다. record.rs:121–139,243–287의 consistency와 삭제 fence, external 보호 중 실제 사용자 소유의 영구 보호만 남김. 동일 새 증표가 없으면 관리→사용자 양도를 성공 처리하지 않는다.

근거: hosted_execution.rs:602,677 external successor/state-change 거절, discord/herdr_terminate.rs:615–617, restart_recovery.rs:249, idle_cleanup.rs:37–40, thread_launch.rs:128–137 기존 사용자 소유 보호. RG fence 및 binding withhold(adopt_skip.rs:246–268) 유지. 양도 뒤 boot/idle GC/stop/clear/reconnect/late hook과 stale queued permit이 old nonce를 다시 활성화하지 않게 한다. CoreExecution::close/end 호출0. 현재 process가 사용하는 context/hook 파일을 바로 지우지 않는다. 자체 late hooks는 옛 thread에 기록·게시·작업을 유발하지 않고 user CLI 동작을 막지 않도록 existing withheld/NotApplicable 경계(codex_hook.rs:121–139, adopt_skip.rs:39)를 확인; 실제 계속 입력 가능한지 코디 실기.

Released는 old thread의 영구 재사용 방지 tombstone이며 native ID 예약은 해제. 양도된 live 창의 실제 location/PID/nonce 증거는 유지한다. 정확한 Released proof가 있는 경우만 이전 AgentDesk marker가 있는 창을 새 등록 허용, 아직 managed이면 거절. 같은 창에서 다시 bind 후 사용자 직접 창 닫기→같은 native ID 재개, 새 thread·새 pin. 옛 thread 입력/게시/자동재개0.

## 5. CLI/API 및 거절

agentdesk bind [채널], agentdesk unbind [스레드], agentdesk bindings. RT:144,236–275,278–288,290–328, routes/domains/runtime.rs:294–298, cli/herdr.rs:41–74,104–129. POST /api/sessions/adopt-external은 신규 등록, GET은 상태/다음 행동(비밀 없는 정보), DELETE 숫자 또는 literal self는 하나의 예약 함수. self는 local only·실제 자기 live process 및 exact registration/nonce 확인, numeric은 기존 owner forwarding, 모두 current row CAS. 재시도가 successor를 풀지 않게 등록 식별 유지. thread_id를 POST에서 제거. 권한/Fence 기존 그대로, 별도 API/Discord 경로 없음.

| 사유 | 동작 |
|---|---|
| 원래 창 live | 사용자에게 직접 닫으면 이어 간다는 안내, 수락 글 유지 |
| 원래 창/대화/계정/cwd/proof 불명 | 시작하지 않고 이유 안내 |
| 이미 등록·관리 실행 | 기존 link 또는 관리 중, 새 thread0 |
| 후보 복수/불일치 | 후보 보여 주고 멈춤 |
| Releasing/Released | 입력0 및 새 스레드 재등록 안내 |
| agy #11415 전 / host·platform 미지원 | 명시 거절, 외부 shell이나 다른 실행에 넣지 않음 |

skills/bind-agentdesk/SKILL.md, skills/unbind-agentdesk/SKILL.md 및 skills/manifest.json 하나, CLI guide(src/cli/guide.rs:14–40,64–93)와 docs/data/api-endpoints.json에 새 명령·API·상태 안내. Codex의 $bind-agentdesk 실제 스킬 확인은 선행. 외부 앱 hook(moshi-hook 등) 불필요. 신규 관리 실행의 existing AgentDesk hook만 사용한다.

## 6. 기존 Herdr 이용자 및 삭제(③)

EP와 EA:336–503, AD:22–196, herdr_registry.rs:91, herdr_gate.rs:745–761,1259–1276, launch_host.rs:288–310, owner_execution.rs:157–191,329–341 및 O live adopted init/child scan이 현재 live Herdr 입양에 붙어 있다. R3에서는 이 경로가 불필요하다. 단 AD의 실제 pin/child helper와 사용자 소유 Released 보호는 다른 계약에서 재사용. live-adopt와 실제 ownership protection을 같이 삭제하지 않는다.

1. 지금 연결돼 있는 코디네이터/다른 이용자는 사용자 명시 결정 전까지 현재대로 복구·유지. 무단 unbind/terminate/restart 없음. 실제 운영 행을 이번 보지 않았다.
2. 코디가 새 resume 4칸 검증. 기존 연결마다 사용자에게 이전과 재bind 방식 안내, 동의된 경우만 정상 해제/답 정산 후 새 등록, 원래 창은 사용자만 닫는다.
3. authoritative 두 노드에서 이전 Herdr Bound/Releasing0, unread/unknown0이 확인돼야 live adopter/restore를 지우는 배포 가능. old Retired/old thread tombstone은 보존. 형태가 달라지면 배포 시 승인된 일회성 절차로, 영구 dual-format/legacy runtime fallback 추가 금지. 증명 못 하면 구 기능 유지·새 방향 착지 보류.
4. 실제 교체 착지에서 old 신규 Herdr bind/등록 grant/live writer를 함께 지운다. 등록의 읽기 전용 원래 창 종료 확인 및 generic Released 보호는 계속한다. Herdr 자체 은퇴는 #7583 조건 별도.

## 7. 크기 — R2 +359~519 재산정

현재 코드에서 읽은 삭제 범위(빈 줄/주석 제외)와 새 구현 예상이다. 실제 구현/측정 아님. 기존 active Herdr0 전에는 그 코드를 삭제 실적으로 세지 않는다.

| 파일군 | 삭제 예상 | 추가 예상 |
|---|---:|---:|
| EP 전체303 → bind_probe | 303 | 105~145 |
| AD:22–196 live-only(154) | 154 | 15~35 |
| herdr_registry/gate/launch_host/owner_execution의 adopter·grant·boot | 108 | 8~20 |
| EA:336–503,592–694 및 thread_id/destination 구경로 | 285 | 205~280 |
| EX:64–121,205–292,294–373 및 등록 migration | 205 | 165~235 |
| O rotation/adopted_children(104), host/first_init:301–337, binding_context/herdr_resume:122–133; 초기 pin/범위/receipt | 145 | 160~250 |
| CLI/herdr:41–74,99–129 및 RT/args/guide | 65 | 100~130 |
| terminal_switch/thread_host/HL/resume_plan, Claude handoff, Codex restart_intent/codex_resume/first_input | 15 | 190~285 |
| fallback_route/owner_record/queue preclaim/child route | 20 | 80~155 |
| managed release mutation/boot/late hook guard | 20 | 55~100 |
| 합계 | 1320 | 1083~1635 |

순증 -237~+315(중앙 +39). R2보다 작은 최종 범위이지만 실제 계정 proof, Codex first-key 전 native 확인의 upstream 비용은 코드에서 아직 확인 불가, 별도. 구 사용자와의 이관 없이 삭제를 먼저 산정하지 않는다. LEAN_REPORT: 높은 추정 +315.
LEAN_PROD_NET=+39 (구현 예상, 이번 문서 제품 실측0).
LEAN_SMALLER=Claude/Codex의 공용 resume 한 경로만 구현하고 외부 --session 검색 편의와 direct-root live-adopt를 늘리지 않는다. agy는 #11415 뒤 검증. 정확한 종료·권한·동일 대화·출력·정산 계약은 줄이지 않는다.

direct-root를 같이 두면 R2 리뷰의 standing/register +25~40, host record +10~15, 외부 write custody/지연 제출 +40~60, 별도 boot/출력 분기와 live adopter 유지 약 +50~90, 적어도 +125~205, host 원자성/직접 root upstream proof 비용 별도다. resume 불가능 provider가 실제 확인되기 전 근거 없음.

### 구현 조각

| 조각 | 대상·예산 | RED→GREEN |
|---|---|---|
| 0 선행 | 제품0, host/provider/account/permission/old end/native proof | 코디 actual 4칸, Codex first-key 이전 ID 확인, 양도 뒤 같은 창 계속. agy #11415 |
| 1 등록·대기/공통 release API·DB | EP/AD/EA/EX/CLI/route/preclaim; 삭제1032/추가670~980(순증 -362~-52, old 삭제 gate 이후) | 실제 등록·두 노드 중복·alive/unknown/boot, queue preserved, 외부 키0 |
| 2 공용 재개·출력 범위 | TS/HL/Claude/Codex resume + O initial pin/scoped publication; 삭제160/추가350~535(순증 +190~375) | 등록 종료 proof 확인 후 관리 native ID 그대로, fresh fallback0, 이전 기록 소급 게시0 |
| 3 양도 권한 | mailbox/fence/hooks, EA/EX와 O 비용은 앞 두 조각 포함; 추가 분량 삭제20/추가55~100(순증 +35~80) | current scope/child cutoff/terminal 실패 개수·정산, 양도 뒤 old thread 권한0, 창 유지 |
| 4 실제 삭제 | live adopter/grant/old runtime adapter; 삭제108/추가8~20(순증 -100~-88) | 기존 사용자 허락 없는 해제0 및 old authoritative Bound/Releasing0 확인 후 단일 runtime code; Released 보호 유지 |

위 조각 비용은 파일군 중복 없이 배분한 예상이며, 서로 의존하는 release API/store/권한 구현은 함께 검증한다. 실측은 각 구현 조각에서. 이번 문서 제품0.

## 8. ①~⑤ 구현 시험 및 DoD 검증(이번 시험 코드/실행 없음)

| 번호/기존 시험 후보 | RED→GREEN |
|---|---|
| ① terminal_switch/tests.rs, hosted_turn_launch/tests.rs, Claude handoff, Codex restart_resume_pg_tests | 관리 predecessor 없음→real external registered end+owner+source/pin/account/cwd 검증으로 정확한 native ID. wrong ID/profile/permission/clear, Codex before-key native proof 없음은 key0. Claude/Codex×hc/rex 네 칸 |
| ② herdr_terminate_tests.rs, input_owner/drive_tests.rs | old live/agent만 끝남/keep·교체/reboot/PID 재사용/다른 node/endpoint 불명 모두 새 launch0, old 키·종료0, accepted queue 보존. 확정 종료 뒤 관리 실행1, 재시작/응답유실에도 동일 글1회 |
| ③ dispatched_sessions_tests.rs, owner_execution tests | 동일 native/두 node 채널 경합 하나, old thread reuse 금지; 실제 사용자 동의 없는 구 Herdr 해제0·기존 복구. old authoritative0 이후 live adapter 삭제/Released 보호 |
| ④ host_claude_takeover_tests.rs, always_on_repost_tests.rs, mailbox/turn_finalizer 기존 시험 | 409→durable202, 현재 parent lower/upper 및 child 요청 cutoff, B 혼입0, 오래된 Unresolved 무관. 현재 실패2 안내 뒤 풀림. cancel_token/AgentDesk settlement 전 release0, 재시작 뒤 권한0, old thread input0, 반환 창 직접 쓰기 정상/late hook 무효 |
| ⑤ agy_recorded 기존 시험 및 #11415 TUI 시험 | resume unsupported/rejected/unknown→fresh fallback 및 외부 shell 입력0. 직접 root 예외는 exact 안전 proof 전 비활성. 향후 동일 native ID·cwd/account/permission 확인 |
| 기존 API/guide | RT/CLI 기존 parser 및 docs, single POST/GET/DELETE self/numeric와 권한 및 receiver fence, thread_id 제거, 상태 응답 및 새 명령 |

| provider | 시험 |
|---|---|
| Claude | hc/rex, 외부 등록→원래 창 직접 닫기→관리 same ID→답1→해제→같은 새 창 직접 사용, subagent/미게시/restart 대조 |
| Codex | 실제 $bind-agentdesk, 두 host 독립 process, before-key same ID/abort/queue/해제 동일 |
| agy | 해당 없음(#11415 외부 TUI 선행), 이후 ①~⑤ |
| 스레드 | parent/두 노드 custody/같은 native 경쟁, FIFO, old thread 입력·게시0, exact release scope 및 새 bind |

코디 실제 실기에서 각 provider와 종료/재개/권한/양도 뒤 창 사용 확인. Rust build/test 및 실제 engine 호출 없음.

### 외부 의존/실패 경로

| 의존 | 기대 동작/시험 |
|---|---|
| 환경 상속/helper/namespace | 현재 실행/정확한 원본 못 증명→거절(①②) |
| 임시 dir/socket alias 및 host handle | canonical 등록 endpoint 및 original immutable identity만, 다른 node fallback 금지(②) |
| endpoint/CLI 링크 없음 | 이유/대기, 원래 창 조작 금지(②⑤) |
| 계정 root/login·model/permission·cwd | 일치/승인 못 증명→hold/거절, 다른 계정·workspace·권한으로 전환하지 않음(①) |
| old 창 live/교체/reboot/PID reuse | exact 종료 불명→queue 유지(②) |
| managed launch 불명 | 동일 attempt/nonce, 증명 전 재생성/kill 없음(②) |
| resume 실패/wrong ID/prekey 증거 없음 | Fresh 및 key0(①⑤) |
| DB/owner/clear/receipt 불명 | stale effect·거짓 등록/완료 금지(①~④) |
| child·과거 미게시·다음 direct turn | child cutoff 및 lower/upper, scoped 실패만 안내, 이후 turn 혼입0(④) |
| 자체 hook·boot 지연 | Released nonce 재활성/old 게시·새 launch0, local 직접 사용 계속(④) |
| thread create/commit 유실 | 이름/외부 소유 thread 정리 금지(③) |

## 9. R2 리뷰 대응, 이슈 DoD 수정 제안

| 리뷰 | R3 |
|---|---|
| P0 확인 뒤 외부 shell로 돌아감 | 원래 창에 mutation0, 관리 create만. 설계로 원인 제거, 실기 미확인 |
| P1-1 child 사용 후 영구 해제 대기 | child 요청 upper 기록, per-turn 인과 증명 제거 |
| P1-2 예전 Unresolved 때문에 영구 해제 대기 | 현재/마지막 턴 lower+upper, terminal 게시 실패 수·불명 안내 후 release |
| P2-1 hc 늦은 입력, P2-2 old DB lock stop 경합 | 원래 창 write/DB key lock 폐기, 기존 관리 owner/fence만 |
| P2-3 AgentDesk 정산 전 해제 | native settlement 및 cancel_token/active turn 완료 후 양도 |
| P2-4 hc/rex adopted standing 누락 | 그 live input 구조 자체 삭제, 원래 창 종료만 읽고 새 managed liveness 사용 |
| P2-5 Herdr 시점 | 사용자 허락 없는 구 세션 해제 금지, 실제 old authoritative0/검증 후 live adopter 단일 교체 |

이슈나 PR은 변경하지 않았다. 기존 문구에서 부합하지 않는 부분을 아래처럼 변경 제안한다.

| 기존 DoD/내용 | 새 문장 |
|---|---|
| 1 외부 Claude/Codex 스킬→스레드 답1 | hc와 rex에서 자기 대화를 새 스레드에 등록하고 원래 창을 사용자가 직접 닫은 것을 확인하면 AgentDesk 관리 실행으로 같은 대화를 다시 열어 입력 및 답1(네 칸) |
| 2 unbind 답 게시 및 세션 계속 | 현재 답/AgentDesk settlement가 끝나면 스레드 연결만 해제(현재 못 올린 조각은 개수/불명 안내). AgentDesk가 띄운 그 창을 끄지 않고 사용자에게 반환 |
| 3 답 중 API 해제·재시작 | durable parent lower/upper·child cutoff 및 정확한 owner/settlement 보존, 동일 요청을 재시작 뒤 완료 |
| 4 해제 후 전달0, 재bind | 옛 thread 새 입력0, 반환 창에서 새 등록 가능. 새 스레드 등록 및 원래 창 사용자가 닫기 후 이어받기 |
| 5 agy 동일 | #11415 뒤 actual native resume 검증; 불가능하면 정확히 입증된 direct-root만 검토. 현재 미지원 |
| 6 일반/managed/already bound 거절 | 정확한 원래 window/종료/대화 증명 없는 일반 terminal, 현재 managed, 이미 등록된 대화 사유 안내. 새 방향에서 셸에서 실행했다는 자체만으로 거절하지 않음 |
| 7 moshi-hook 없음 | 외부 앱 hook 없이 등록·종료 확인·관리 실행·게시·해제. 필요한 경우 기존 AgentDesk hook |
| 8 기존 CLI 없음, guide/API docs | 동일, 기존 Herdr 사용자의 강제 해제 없는 명시 이관 gate 포함 |
| AgentDesk가 붙인 세션을 끝내거나 재시작하지 않는다 | 원래 사용자 창에는 입력·종료0. 원래 창 종료 뒤 새 관리 실행은 정상 관리 권한, unbind 때에는 창 종료 없이 사용자에게 반환 |
| 일반 terminal에는 글 넣을 길이 없다 | 원래 창에는 아예 글을 넣지 않는다. 원래 창/대화 신원과 최종 종료 증명 불가면 등록/재개 거절 |

사용자 체험(여섯 줄):
1. 밖에서 띄운 세션에서 /bind-agentdesk [채널](Codex는 $bind-agentdesk), 새 스레드 링크를 받는다.
2. 원래 창을 직접 닫는다. 스레드에도 "창을 닫으면 이어 갑니다"가 표시되고 먼저 온 글은 기다린다.
3. 종료 확인 후 다음 입력부터 AgentDesk가 hc/rex에서 동일 대화를 이어 열어 순서대로 답한다.
4. /unbind-agentdesk 또는 같은 API로 해제를 요청한다. 현재 답과 정산을 마치고, 못 올린 조각을 알린 뒤 연결만 끊는다.
5. 같은 hc/rex 창에서 계속 직접 글을 입력한다. 예전 스레드로 답을 올리지 않는다.
6. 다시 연결할 때 새 /bind-agentdesk로 새 스레드를 등록한다.

R3 문서는 메인의 새로운 방향을 구체화했다. 현행 resume 명령 지원과 이관용 새 proof를 구분한다. 안전 증명 없는 계정/창/provider의 자동 재개, 원래 창 키 주입, 기존 코디네이터 강제 해제는 허용하지 않는다.
