# #12528 아이메시지 대화 창구: 답의 귀속과 전달 계약

기준: origin/main `ec3d9f0d51d50433ffb9530bb4de8771af980605` (브리프 기준 `3f96e8cce4943e5e2af545edffff655db9c89708` 이후 변경 대조 포함). 문서만 작성한다. [#12528](https://github.com/itismyfield/AgentDesk/issues/12528)과 [#11788](https://github.com/itismyfield/AgentDesk/issues/11788), #11422는 조회 시 OPEN, 선행 #6245·#7340·#7896·#8125는 CLOSED였다. 제품 변경 0, 실제 메시지·권한·기기·운영 저장소 접근 0. 이하 좌표는 이 기준의 현재 코드이며 새로 쓸 파일은 별도 표시한다.

## 1. 답 가르기부터 결정

**단독 입력으로 시작해 독립적으로 완결된 턴만 자동 회신 후보이다. 끼어든 입력의 소비 증거와 답의 귀속 증거는 다르다. 지금의 세 공급자 모두, 다른 일을 하던 턴 안에서 어느 본문 전체가 어느 질문만의 답인지 보장하는 계약이 없다. 따라서 혼합 턴에는 자동 회신하지 않고 기존 명시 회신 경로를 남긴다.**

'가름'은 전체 대상 답의 증거를 얻은 경우에만 허용하는 설계 판정이며, 현행 자동 회신 구현 또는 실측 성공을 뜻하지 않는다.

| 공급자 | 쉬던 세션에서 단독 입력으로 시작 | 하던 일에 입력 하나 끼어듦 | 입력 둘 이상 또는 Discord·다른 작업과 혼합 | 완료 신호 |
|---|---|---|---|---|
| Claude | **가름(조건부, 실측 필요)**. 같은 세션·파일·실행의 등록 티켓, 정확한 user 행 및 membership receipt, 닫힌 단일 RunAnchor, 다른 입력·자율 작업 없음. 검증된 범위 내 사용자에게 공개된 답 본문 전부. | **못 가름**. queued_command, absorbed_mid_turn, user UUID 및 membership 소비는 확인 가능하나 뒤 assistant의 내용이 앞 작업을 계속할 수 있다. | **못 가름**. 각 질문이 수락됐어도 한 assistant에서 두 질문과 앞 작업에 답할 수 있다. | 검증된 `Edge::Closed`와 성공 terminal disposition, 해당 실행의 receipt 및 digest 일치. 단순 stop 표시·부분 거절·프로세스 종료는 성공이 아니다. |
| Codex | **가름(조건부, 실측 필요)**. 검증된 부모 session_meta, user receipt, 정확한 task_started/turn_id, 단일 입력, 성공 task_complete 및 같은 실행의 닫힌 범위. | **못 가름**. response_item user 및 item_completed UserMessage가 해당 turn에 들어갔다는 증거이지 각 후속 assistant 출력의 소유권이 아니다. | **못 가름**. 같은 turn_id에 여러 user 및 assistant 응답이 있을 수 있다. | 같은 native turn_id의 성공 task_complete, error·turn_aborted·실패 상태 제외. exact receipt와 원본 digest 일치. |
| agy | **가름(조건부, 실측 필요)**. TurnKey·execution·conversation·등록 origin 하나, Live.inputs의 정확한 전체 집합, steered/직접 입력/미확인/자율 실행이 없음 및 성공 완료. | **못 가름**. RecordedPrompt.steered, unproven, declined, screen_pending과 DB members는 소비/합류 정산이며 TurnOutput.body는 실행 전체이다. | **못 가름**. 하나의 Recorded.terminal과 body에 여러 입력이 합류한다. 별도 message 경계도 질문별 귀속 계약은 아니다. | RecordedPrompt.completed(), 실제 성공 Plan.outcome(), 검증된 Terminal::Done digest·receipt·terminal 정산. Done 모양만으로 성공 판단 금지. |

### 근거와 반례

- `src/services/tui_o/writer/reply_anchor.rs:22–44,47–77,88–93,214–279`: ReplyRef는 표시 위치, RunAnchor는 start/end/opener/joined/contested/pieces를 가진다. anchor_of는 실제 Discord 범위의 ID만 선택한다. answers()의 다음 piece 시작까지의 범위와 resolve()의 이전 입력 목록은 소유권 증명이 아니다.
- `src/services/tui_o/writer/input_facts/native/projection/membership.rs:4–35,78–128,130–155,156–228`: receipt::exact, 회원 행·실행 및 예약 티켓과 연결하나 현재 PieceOwner::Discord의 지정은 실제 Discord ID에 한정한다. `src/services/tui_input/human_frame/history/v2/native_proof.rs:5–26,60–74`의 membership_range, membership_row, closer_range, raw witness는 입력/실행 증거다.
- `src/services/tui_o/writer/input_facts/native.rs:43–97,369–379`와 `src/services/agent_protocol/claude_record.rs:32–33,84–108` 및 `src/services/tui_o/shadow/identity.rs:59–85`: Claude의 입력/종료 행 분류를 사용한다. 출력의 UUID나 parentUuid가 있다고 해서 전체 답이 그 질문만을 다룬다고 보지 않는다. 동일 본문, 시각, 글 모양으로 ID를 복원하지 않는다.
- `src/services/tui_o/writer/input_facts/native/codex.rs:55–81,98–149,153–170`: 부모 session_meta, UserMessage의 turn_id/mirror, 종료 ID 및 성공 검증. 같은 turn_id는 같은 실행의 증거이지 특정 합류 질문의 답은 아니다.
- `src/services/tui_o/writer/deliver/prepared.rs:147–159,163–212`: 첫 본문 답장 대상으로만 붙는 Discord 참조이며 두 번째 본문부터는 이미 replied인 ID를 건너뛴다. `src/services/discord/router/turn_start.rs:96–133`, `src/services/discord/health/turn_deliver.rs:204–228,337–359`, `src/domain/human_input.rs:60–72`: headless 예약 ID는 synthetic이다. 이를 실제 Discord ID로 위장하거나 표시 참조 검사를 넓힐 수 없다.
- `src/services/discord/turn_finalizer/native_completion.rs:139–170,184–254,276–278,464–509,511–543,545–610`: CompletionPayload와 RunFold는 검증된 source/range를 읽고 body를 합친다. 정확한 범위라고 해도 그 사이에 있는 다른 작업의 답은 배제되지 않는다. 예: A의 진행 중 B를 넣은 뒤 A의 마무리 → B 답 → A의 남은 설명이 한 종료 범위에 있다. 해당 body 전체 또는 B 뒤의 범위를 B에게 보내면 A를 누출한다.
- `src/services/discord/router/message_handler/intake_turn/agy_recorded.rs:286–289,325–346,392–408,589–616`: TurnKey, source_origin, execution scope, inputs를 유지한 recorded 실행. `src/services/tui_o/store/agy_spool.rs:6–41`의 ImessageSource는 origin 해시, 실제 출력 저장은 `src/services/tui_o/store/agy_delivery.rs:22–101,147–175,292–307`의 TurnKey·Live·Recorded·Seal이다.
- `src/services/agy_acp/relay/recorded_output.rs:87–112,177–183` 및 `src/services/discord/agy_delivery/projection.rs:194–243`: 정확한 steering member와 불명/반납을 정산한다. `src/services/agy_acp/relay/output.rs:374–389,546–563,726–745` reply_breaks는 메시지 경계를 이어서 표시하는 오프셋이다. 입력 origin별 답 본문 경계가 아니다. `src/services/discord/agy_delivery/live.rs:676–728`, `replay.rs:396–451`: 한 합쳐진 body/hash와 member 목록을 봉인·재생·정산한다. agy의 텍스트 기반 소비 판정도 질문별 답의 증거로 승격하지 않는다.
- 최신 main에 추가된 `src/services/agy_acp/relay/recorded_turn.rs:907–960`의 Screen::typed와 `src/services/discord/agy_delivery/autonomous/screens.rs:19,146–151`의 재생은 별도 TurnKey::autonomous 및 step 경계를 제공한다. 이는 화면에서 관측한 자체 입력/후속 작업의 분리이지, 승인된 아이메시지 origin과 전체 공개 답을 연결하는 새 증거가 아니다. 자율 출력은 자동 회신 후보에서 계속 제외한다.
- `src/db/turns.rs:222–229,395–436`의 consumed_origin_ids와 receipt 조회는 원본 입력이 처리된 턴을 식별하는 데 유용하지만 그 턴의 모든 응답을 각각의 origin에 회신할 권한을 만들지 않는다.

### 한 판정 경로와 자동 회신 승인 조건

1. #11788 뒤 공통 값 계약에 **입력 출처가 구별되는 참조**와 **완료된 단독 입력에 귀속된 공개 답 증거**를 둔다. 기존 RunAnchor/membership에서 이미 검증한 입력 티켓을 이용하고 동일 projection에서 외부 origin과 synthetic ID를 정확히 결합한다. provider별 파서 복제나 또 하나의 시간순 답 분배기는 만들지 않는다. 필요하면 RunAnchor의 소유자 집합을 넓히되 기존 Discord opener/joined와 ReplyRef::Fixed, 반응, reply_for는 기존의 실제 Discord ID 검사 그대로이다. 기존 answers()의 범위를 자동 발송 승인으로 바꾸지 않는다.
2. 출처별 internal origin ↔ durable accepted input ↔ verified person/recipient ↔ 정확한 agent/provider/logical channel/thread ↔ execution/session/run ↔ 전체 입력 집합 ↔ 완료 증거 ↔ 공개 본문/순서/내용 hash를 모두 결합해야 한다. 하나라도 없음·충돌·누락·권한 취소·불완전 기록이면 withheld. 외부 호출자가 직접 '답 귀속 완료'를 선언할 수 없다.
3. 단독 턴 판정은 다른 등록 입력만 없다는 검사가 아니다. 모든 Direct/Registered/미분류 입력, 자율·루틴·알림·전환·합류가 없고 해당 공개 body 단위의 전 범위가 한 입력에 속해야 한다. 원래 사용자 질문에 관계없는 작업이 계속되는 가능성이 있으면 자동 대상이 아니다. 현재 증거로 이를 완전히 확인할 수 없는 실행은 실측과 회귀 시험을 거치기 전 disabled. agy는 직접 screen 입력 포함, 재생에서 전체 집합이 사라지면 withheld.
4. body는 기존 공개 응답 정제 경로의 사용자용 텍스트만. 등록 수신자에게 그 채널의 해당 공개 답을 동기화하는 명시 동의와 현재 열람 권한도 있어야 한다. 모델이 스스로 수신자/채널/비공개 자료의 공개 권한을 정할 수 없다. 텍스트/생각을 함께 뽑는 파서를 근거로 내부 생각, 도구 원문·결과·메타데이터를 보내지 않는다. 진짜 자료의 사용자 노출 허용 여부 불확실하면 제외하며 의미가 불완전해지면 수동.
5. 제공자 출력을 구별하는 구조적 귀속과 종료 증거가 미래에 확인되기 전까지는 바쁜 턴 하나도 자동 회신하지 않는다. 시험에서 문장에 표시를 붙여 성공해 보여도 구조적 보증을 대체하지 못한다. 기존 승인된 회신 경로에서 해당 요청에 대한 최종 공개 답만 명시적으로 고르는 방식으로 처리하며, 동일 origin/recipient/권한과 동일 발송 Claim을 공유한다. 정확한 선택이나 사람의 명시적 확인이 없으면 보내지 않는다. 별도 재촉/진행 상태 회신 없음. 혼합 DoD와 회신 명령 전면 삭제는 아직 완료할 수 없다.

## 2. 수용 기준 (이슈 원문)

- [ ] 폰에서 보낸 메시지가 10초 안에 세션에 들어간다(실측 5회)
- [ ] 에이전트가 회신 명령을 실행하지 않아도 답이 폰에 한 번 온다(Claude, Codex, agy 각 1회 실측)
- [ ] 다른 일을 하던 세션에 끼어든 메시지에도 그 물음의 답만 폰으로 오고, 하던 일의 글은 폰으로 가지 않는다(실측 2회)
- [ ] 맥미니 연결이 끊기거나 서버가 다시 켜져도 빠지거나 두 번 간 메시지가 0건이다(각 1회 실측)
- [ ] 등록되지 않은 사람의 메시지, 문자 메시지, 개인 대화는 읽어 오지 않는다(시험)
- [ ] 옛 받기 스크립트와 회신 명령, 회신 장부, 상주 등록이 지워지고 앞뒤 줄 수를 PR 에 적는다

10초는 노출된 사용자 입력이 실제 해당 세션에 들어간 증거까지다. HTTP 2xx, queue 등록만으로는 달성으로 세지 않는다. 승인 대기나 확인 불가 입력의 안전한 대기를 10초 맞추려고 우회하지 않는다. 연결 복구의 무손실·무중복과 불명 발송의 무재전송은 구분한다.

## 3. 읽기: 승인된 전용 출처의 경계

사용자 제공 조사에서 기존 받기는 5초 반복 조회, 사후 발신자·서비스 필터이므로 DoD 5를 충족하지 못한다. 원본의 다른 대화 내용이 연결을 지나오는 방식을 교체한다. 기존 읽기 권한의 범위를 확대하거나 권한 제한을 우회하지 않는다. **전용 계정/대화에 대한 명시적인 등록과 당사자 동의가 있고, 승인된 출처 인터페이스가 내용 취득 전에 그 범위를 강제할 수 있는 경우에만 단일 연결을 활성화한다.** 전용 범위가 개인 대화와 분리되지 않거나 승인된 인터페이스가 이를 보장하지 못하면 기존 수동 경로만 유지한다. 등록된 사람이라는 사실만으로 그 사람의 다른 모든 대화가 허용되지는 않는다. 이 문서는 개인 메시지 저장소의 접근 명령·조회식·수집 방법·OS 권한 변경을 설계하지 않는다.

신규 파일 후보는 `src/server/imessage_channel.rs`(승인된 출처/발송 인터페이스의 경계), `src/services/imsg_reply/channel.rs`(엔진 안의 대화창구 업무 규칙)이다. 아래 형식은 승인·필터를 이미 통과한 합성 fixture와 서버 사이의 논리 계약이다. 승인된 출처의 단일 지속 연결에서 새 이벤트를 받는 목표이고 개인 기록 반복 조회를 새로 구현하지 않는다. 기존 권한 안에서 사전 범위 제한과 확정 위치 제공이 가능한 출처 어댑터가 확인된 뒤의 별도 작업이며 현재 실구현/줄 수는 확인되지 않았다. 원본 계정 식별값·전화번호·대화 번호·실제 원본 헤더를 평문으로 전달하는 형식이 아니다.

| 줄 종류 | 필수 값 | 계약 |
|---|---|---|
| ready | 버전, 승인된 범위 참조, 읽기 세대, 확정 위치의 불투명 참조 | 양측 허용/동의와 현재 리더 세대가 일치할 때만 시작. 위치 불명은 실패. |
| input | 범위 참조, 현재 세대, 안정 origin 참조, 다음 위치 참조, 등록 사람 참조, 검증된 기존 답장 참조(optional), 승인된 공개 text | 출처의 인증된 양방향 세션으로만 수락. raw 식별자/다른 대화/본문 외 메타데이터가 없어야 함. |
| unsupported | 범위·세대·origin 참조와 고정 범주 | 허용된 글에 텍스트가 전혀 없을 때만; 자료 자체·링크·원본 파일명은 안 넘긴다. |
| accepted | 서버가 검증한 origin, 확정된 위치, durable custody receipt 참조 | 실제 durable 접수 뒤에만 ACK, 단순 수신/예약은 미확정. |
| health/closed | 세대와 상태 범주 | 본문/등록되지 않은 사람 정보 없이 연결 종료·권한 불명만 전달. 건강 신호는 접수나 완료 증거가 아니다. |

버전·스키마·크기·권한 검증 실패, 미등록·동의 철회·범위 불명·SMS·개인/다른 대화·단체 대화·반응은 전달하지 않는다. 허용된 문자 텍스트만 처리, 첨부 실제 바이트 없음. 승인된 입력에서 글자만 없으면 기존 고정 알림 '글자만 전달할 수 있어요.'를 정확한 해당 받는 사람에게 한 번 보내는 선택을 유지한다. 알림도 §5 Claim 및 권한 검증을 거친다. 범위 판정과 등록 목록이 읽히지 않으면 입력 내용은 0건이며 바깥에 로그/샘플로도 보내지 않는다.

첫 설치는 승인된 출처가 제공하는 현재 경계 이후 새 이벤트만 받는다. 이전 글의 읽기부터 시작하지 않는다. 전환 시 첫 설치와 구별하여 운영자가 검증한 마지막 확정 위치/원본 dedupe 정보를 한번 인수한다. 기존 의무의 24시간 만료는 cursor 확정·dedupe 폐기의 근거가 아니다. 다시 제공될 수 있는 범위의 origin/receipt/위치/권한 식별 증거는 그 복구 계약 동안 보존하고, 본문은 기존 승인된 입력 내구 저장과 대화 보존 정책에만 맡긴다. 새 복제본이나 비인가 로그는 남기지 않는다. 보존 계약 단절이면 무손실 자동 재연결을 약속하지 않는다. 위치를 추정·시간 기준으로 재설정하지 않는다. 재연결은 PostgreSQL의 마지막 확정 위치 참조 이후만 재제공하며 중복 origin은 기존 접수 증거로 ACK한다. 접수 미확정이면 위치를 진행시키지 않고 제한된 backpressure를 건다. 연결이 끊긴 동안의 보존이 승인된 출처 계약으로 확인되지 않으면 무손실이라고 하지 않는다.

리더: `src/server/worker_registry.rs:148–175` LeaderOnly 등록, `src/server/worker_registry/registry.rs:28,462–498` 리더 epoch 종료 시 future 취소, `src/services/cluster/node_registry.rs:62–68,97–105` 현재 epoch를 재사용한다. 이 사실만으로 외부 읽기 연결이 닫혔다는 증거는 아니다. 승인된 출처도 하나의 현재 읽기 권한과 세대를 강제하고 이전 세대 폐기 확인 없이 새 읽기를 열지 않는다. 서버 접수·위치·송신 Claim 전마다 현재 권한을 다시 검증하고 stale 세대를 거절한다. 일시적으로 리더가 둘이라고 판단하는 상황에도 동일 origin/행 잠금/공통 custody가 한 번만 처리해야 한다. 이전 연결이 끝났는지 불명할 때는 재개를 보류한다. 새 권한 발급이나 강제 종료로 이를 우회하지 않는다. 10초 목표의 실측은 정상 연결에서 직접 놓인 입력 증거를 기준으로 하고 리더 상실 복구 시간은 별도 기록한다.

## 4. 서버 안의 접수, 세션 찾기, 위치 확정

현재 `src/server/routes/agents_turn_deliver.rs:125–188,197–269,276–300`는 body의 source/author/origin으로 공통 전달에 진입한다. HTTP self-call을 만들지 말고 같은 검증된 업무 함수를 직접 호출한다. HTTP 헤더/loopback token이나 source 문자열만으로 아이메시지 권한을 만들지 않는다. `src/server/routes/auth.rs:242–290`의 기존 호출자 구별, `agents_turn_target.rs:47–140,323,397–425` 및 `agents_turn_target/thread.rs`의 agent/provider/부모·스레드 target 확인, `src/services/discord/health/turn_deliver.rs:37–71,441–464`의 author/remote owner/host 승인 검사를 저장된 등록 범위에 함께 적용한다. receipt 재조회도 권한 검증 이후로 유지한다.

인가된 대화에서 정확한 회신 대상 참조가 있으면 그 매핑, 없으면 같은 승인된 수신자와 범위의 마지막 **확인된** 발송 세션, 없으면 그 사람의 전용 기본 채널 순서. 회신 참조가 있는데 검증 실패·불일치하면 다른 채널로 조용히 보내지 않고 보류한다. 매핑은 PostgreSQL의 대화창구 업무 저장에 두되 계정/사람/범위·실제 확인된 발송의 불투명 참조·agent/provider/logical channel/thread/session 관계를 정확하게 묶는다. 같은 thread에서 provider/native conversation의 현재 전용 resume 계약 사용. 없는 session/selector를 추측하거나 새로운 권한 경계로 연결하지 않는다. 기존 `agents_turn_target.rs:143–160`의 agy start redirect 및 정확한 writer selection을 보존하고 공통 접수에서 시작/합류를 결정한다. 닫힌 세션은 현행 resume 가능할 때만 이어가며, 불명·삭제·철회면 알림/보류. 기존 외부 발송 호출자의 register_thread는 검증된 발송 후 관계 저장만 하는 좁은 계약으로 유지한다. 발송 권한이나 다른 수신자 지정 권한을 주는 일반 등록 API가 아니다. 등록된 발송 증거가 없으면 매핑하지 않는다. 이전 threads.jsonl은 한번의 승인된 이전 절차에서 관계만 확인·인수, 애매하면 기존 수동 경로. 제품의 영구 이중 판독 없음.

접수의 기존 장부에는 함정이 있다. `src/services/imsg_reply/admission.rs:54–105,142–181,207–331`/ `src/db/imsg_reply.rs:84–141,197–241`의 origin_id unique 및 재현 응답은 중복 실행을 막지만, 예약하고 실제 접수 전 죽은 경우와 실행하고 ACK 전 죽은 경우가 모두 admitting/unknown일 수 있다. 그 행만으로 eventual delivery를 증명할 수 없다. `src/server/routes/agents_turn_deliver/origin_admission.rs:19–87,99–128`는 기존 전달/인가/재접수, `agy_input.rs:12–31,34–81`와 `src/services/imsg_reply/agy_input.rs:88–154,184`는 정확한 agy writer/generation 및 origin과 예약 메시지 결합을 가진다. shared 외부 origin 경로는 0152 migration 및 a2ui_card/handoff 때문에 삭제 불가.

설계: 기존 PG custody에 등록된 **단일 origin ↔ 안정 synthetic input ID ↔ 실제 recoverable delivery/receipt ↔ 확정 위치**를 하나의 승인된 접수 거래로 저장한다. 공통 `src/db/replay_disposition/write/start.rs:6–16,25–59,73–89,112–143`는 canonical input 및 on-tx 등록/재사용을 제공하나 alone replay_only 등록은 아직 전달 큐가 아니다. `src/services/cluster/intake_router_hook/owner_record/custody.rs:60–104,125–151`에는 receipt+실제 routing delivery를 함께 정산하는 기존 transaction이 있다. 이를 #11788 공통 접수로 연결해 origin/대상/내용·권한 동일성, leader/source generation, stable synthetic ID 중복, recoverable row 및 위치를 함께 확정해야 한다. 기존 소유권/custody와 로컬/원격 판정을 그대로 사용하며 독립 두 번째 큐, 직접 provider 호출, 실제 Discord snowflake 생성은 금지. 기존 PG input owner 거래를 이 경계로 안전하게 넓힐 수 없으면 새 받기 활성화 금지, 설계 재검토. 모든 재실행/cursor ACK가 동일한 안정 키로 간다는 시험 필수. 기존 이슈의 목적상 `turn_deliver.rs:222`의 None만 채우는 것으로는 부족하며 실제 input ticket 소비/episode/nonce 결합이 검증됐을 때만 `db/imsg_reply.rs:243–295`의 bind 및 정산을 사용한다. nonce 합성이나 추측은 하지 않는다.

| 장애 시점 | 복구 계약 |
|---|---|
| 승인된 이벤트를 받기 전/받은 뒤 durable 거래 전 | 확정 위치는 앞으로 가지 않는다. 재연결에서 같은 허가된 origin을 재제공할 수 있다. |
| 접수 거래 직전/직후 process 종료 | 거래가 없으면 미접수, 거래가 있으면 recoverable row/불변 키/위치 모두 존재. ACK 유실은 동일 origin 조회로 확정. |
| origin 하나의 source/내용/대상/사람이 바뀐 재접수 | 기존 409-like conflict와 scoped 진단, 추가 전달/위치 추정 없음. |
| 실행 시작 전 owner가 교체 | 기존 registered_not_started와 custody 증명으로만 현재 owner가 전달을 인수한다. |
| 실행/합류 호출 중 종료 | 기존 input receipt/owner generation으로 실제 소비 확인 시 정산. 아직 시작되지 않았다는 권위 있는 증거가 있으면 동일 키의 기존 소유자가 계속 처리. 증거가 없으면 보류/확인 요청, 재주입 금지. |
| 실행 완료 후 답 발송 준비 전 종료 | exact completion/답 귀속 receipt 재생만. 이전 질문 또는 다른 작업의 출력은 선택하지 않는다. |
| 두 입력이 같은 실행에 들어감 | origin과 입력 수락 증거 각각 단일, 합류 실행의 답을 각 origin에 복제하지 않는다. |

## 5. 발송과 수동 회신: 불확실성을 보존

`migrations/postgres/0139_imsg_reply_obligations.sql:53–104`의 imsg_reply_actions는 기존 origin FK/unique/미정산 슬롯을 제공한다. `git grep imsg_reply_actions`의 직접 제품 호출은 0, schema와 기존 시험뿐이었다. `0152_imsg_external_admission.sql:1–5`가 외부 접수를 더했으므로 해당 의무 표는 넓게 지우지 않는다. 이 표를 서버 발송의 단일 기록으로 확장하는 편이 새 발송 장부보다 작다.

- 발송의 고정 key는 확인된 origin과 해당 답의 정확한 완료 증거를 결합하며, 같은 origin의 최종 회신은 생애 최대 1개 Claim만 허용한다. 기존 unique(origin,purpose,action_key)만으로 두 다른 key의 final을 막을 수 없으므로 해당 제약을 강화한다. 기존 외부 origin은 발송 권한 없음. fallback과 final은 둘 다 사용자에게 최종 결과를 보내는 상호 배타적인 결정으로 관리한다. 수동/자동 경합도 동일 Claim. 등록된 발송 호출자의 외부 회신용 매핑은 verified receipt 등록만 수행하므로 이 자동 발송 슬롯을 임의로 점유하거나 source reply 권한을 얻지 않는다.
- **준비**: 승인된 수신자·대화·출처·현재 권한 및 전체 공개 답의 증거와 렌더링 바이트를 고정한 durable claimed. 제출 전 최종 권한 재검증. 이 준비 이후 발송을 소유할 노드/generation과 원래 연결 범위를 고정한다.
- **보내는 경계**: 실제로 한 번만 인수할 수 있는 준비→handoff CAS를 먼저 확정. 외부 인터페이스에 건넨 뒤의 단순 accepted는 확인된 발송이 아니다. 앞으로 실제 확인된 경우만 sent/확인. 상태를 구별할 forward migration을 추가(기존 claimed/sent/unknown/not_sent 의미와 FK 유지, handed_off 및 시각/receipt 제약 추가; 새 부수효과 장부 없음).
- **확인**: 기존 승인된 보내기의 권위 있는 응답이 정확히 action/수신 범위/고정 payload와 결합되는 것을 검증해 sent 상태와 receipt 및 세션 관계를 함께 확정. 단순 발송 행 증가, 시각 또는 내용이 비슷하다는 추측은 근거 아님. 현재 보내기 등록이 이런 증거를 제공하는지는 실측/계약 확인 필요하며, 지원되지 않으면 자동 발송을 활성화하지 않는다. 이 문서는 기존 OS 권한·외부 계정·발송 경로를 실행하거나 변경하지 않는다.
- **결과 모름**: handoff 시작 이후 ACK/증거가 없거나 중복 후보/권한 불명/서버 재시작이면 unknown을 지속한다. 새로운 Claim, 다른 발송 수단, 동일 본문 재전송 금지. 이미 받은 정확한 확인 증거만 정산한다. 확인되지 않은 전송을 다시 보내지 않으므로 실제 사용자에게 0회일 수도 있고 1회일 수도 있다. 무손실·exactly-once의 무조건 보장은 불가능하다. 권한이 확인된 원래 Discord 세션에 '아이메시지 답이 전송됐는지 확인하지 못했어요. 중복을 막기 위해 자동으로 다시 보내지 않습니다.' 한 번만 표시. 권한·채널 불명이면 비공개 진단만, 다른 채널/사람으로 보내지 않는다. 재확인은 기존 receipt의 확인이며 불명 발송 재시도가 아니다.
- 확실한 not_sent는 **아직 발송 경계를 넘지 않았음**이 증명된 경우에만 유지한다. 승인된 동일 action의 정상 진행만 가능하다. 입력조차 명시적으로 거절된 경우 원래 등록·권한이 확인된 수신자에게 실패 알림 하나('메시지를 세션에 넣지 못했어요.') 허용. 입력/발송의 실제 성립 여부가 불명하거나 수신자 권한 불명에서는 알림을 보내지 않으며 향후 재촉·상태 알림·만료 알림을 만들지 않는다. 최종 답과 실패 알림이 이중 발송되지 않도록 같은 origin 슬롯에서 결정한다.

폰용 글: 렌더링은 오직 검증된 전체 공개 답 범위. 기존 회신 상한 1,500자를 보존한다(Unicode 글자 경계에서 안전하게 단일 글 제한; 장문 끝에 '… 나머지는 허용된 대화 화면에서 확인해 주세요.' 표시를 상한 안에 포함). 표는 행별 제목/값의 일반 텍스트, 코드 블록은 공개 코드의 읽기 가능한 텍스트와 줄바꿈, 파일은 파일 자체·내부 경로/비공개 링크·메타데이터를 보내지 않고 '파일은 허용된 대화 화면에서 확인해 주세요.'라는 고정 안내만 사용한다. 다른 작업의 본문, 도구 로그/생각, 비공개 URL이나 비밀·권한이 확인되지 않은 자료는 결합하지 않는다. 안전하게 변환할 수 없거나 의미가 소실되면 수동. 다중 청크/첨부를 따로 보내서 한 번 발송 규칙을 약화하지 않는다. 고정 렌더링 결과/내용 hash는 Claim 이후 다시 생성하지 않는다.

`src/server/routes/imessage_input_notice.rs:8–67,81–115`의 레거시 머리말 벗기기 자체는 최종 삭제 대상이다. 서버 원문과 기존 scope/dedupe를 이용한 사용자 글 표시는 유지한다. `src/services/message_outbox/source_registry.rs:4,107`, `src/domain/outbound/outbox/source.rs:24`의 기존 loopback 입력 안내를 보존(외부 임의 출처 금지). 고정 회신명령/진행 안내를 사용자 글처럼 보이게 하지 않는다. 전달 거절 시 원문·수신자·다른 작업도 로그로 노출하지 않는다.

## 6. 상태 모형과 코드 연결

집합 O=승인된 origin, I=durable input, A=완료 답 proof, G=현재 읽기/진행 세대. 아래는 향후 `docs/statecharts/i12528/ImessageChannel.tla`의 유한 모델 계획. 이번 변경에서는 TLC나 모델 파일을 추가/실행하지 않는다.

```mermaid
stateDiagram-v2
    [*] --> AuthorisedRead: 정확한 등록/동의/범위
    AuthorisedRead --> Accepted: origin+custody+위치 원자 확정
    AuthorisedRead --> AuthorisedRead: disconnect / 동일 origin / 새 권한 세대
    Accepted --> Accepted: ACK 손실 / 재기동 / 회복 가능한 owner 교체
    Accepted --> InTurn: 기존 시작 또는 합류의 증거
    InTurn --> InTurn: 추가 입력 / 각각의 소비 증거
    InTurn --> Held: 입력 또는 owner 불명
    Held --> InTurn: 정확한 기존 소비 증거
    InTurn --> AnswerEnded: terminal+귀속 검증
    AnswerEnded --> Manual: 귀속 불명 또는 혼합
    Manual --> Prepared: 명시적, 검증된 수동 최종 답
    AnswerEnded --> Prepared: 단독 검증 답
    Prepared --> HandedOff: current 권한 + 단일 CAS
    HandedOff --> Confirmed: exact receipt
    HandedOff --> Unknown: 불명 또는 restart
    Unknown --> Confirmed: exact receipt만 나중에 확인
```

| 행동 | 현 코드 좌표 | 바꿀 곳 |
|---|---|---|
| Read/Disconnect/ChangeLeader | worker_registry.rs:150, registry.rs:463–499, node_registry.rs:62–105 | 승인된 출처 연결/cursor ACK 경계 신규 `src/server/imessage_channel.rs`. |
| Accept/Replay/Conflict | agents_turn_deliver.rs:135–300, imsg_reply/admission.rs:54–105,142–181,221–331, db/imsg_reply.rs:84–141 | 같은 origin/안정 synthetic input/실제 custody/위치 원자 확정. 공통 receipt+custody transaction 근거: db/replay_disposition/write/start.rs:36–59, cluster/intake_router_hook/owner_record/custody.rs:60–151. |
| Start/Join/TwoInputs/Held | health/turn_deliver.rs:138–175,204–234,252–278,292–359; owner_record/input_start.rs:18–82 | 기존 start/queue/steer/정산 호출만. #11788 뒤 공통 진입점, i11422 뒤. |
| AnswerEnded/Manual | writer/reply_anchor.rs:30–77,214–279; membership.rs:156–228; native_completion.rs:464–543,545–610; agy_delivery/replay.rs:396–451 및 projection.rs:194–243 | 검증된 단독 답 증거의 공통 결과, 합류/불명은 수동. |
| Prepared/HandedOff/Confirm/Unknown | 기존 schema 0139:53–104, 현재 제품 호출 없음 | db/imsg_reply.rs 저장과 새 engine channel 업무/서버 승인된 발송 연결. 현재 없는 코드로 명시. |

안전식: 모든 origin에 accepted distinct input 수 ≤1, accepted이면 그 위치까지 durable 재생 증거와 일치; 동일 답 최종 발송 시도 ≤1, unknown 이후 handoff 금지; 자동 발송 내용은 단독이고 깨끗하게 완결된 authorized origin에 귀속된 공개 답 범위이며 다른 작업/다른 origin의 내용 0; 현재 read/send authority를 확인하지 않은 효과 0. 리더 변경은 입력/발송 준비 상태를 되돌리지 않는다. 연결 복구·권한·원본 보존·PG와 owner의 정상화 및 명백한 미소비 증거라는 공정성 조건이 있는 승인 입력은 결국 접수되고 처리된다. 외부 전송과 확인 사이의 원자성 부재나 모호한 소비 상태가 영원히 지속되면 liveness를 주장하지 않는다. TLC에서는 2 origin, 1 mixed run, 2 leader generations, 동일 origin 재제공, ACK 손실, 2개 입력 합류, 준비 후 restart, handoff 후 UNKNOWN/중복 확인을 전수한다. 잘못된 모델(접수 전 cursor, stale owner, 혼합 답 전체 발송, UNKNOWN→send)의 반례를 먼저 만들고 고친 모델의 invariant·조건부 temporal property를 검증한다. 코드 회귀 시험은 모델과 별개이다.

## 7. 진입점 전수표와 코드 배치

| 기존 계약 진입점 | 현재 좌표 | 이 설계의 범위 |
|---|---|---|
| HTTP start/handoff/deliver | routes/agents.rs:247,438,569,777; routes/agents_turn_deliver.rs:125–135 | 기존 사용자·외부 권한 유지, 새 승인 출처는 같은 내부 접수 함수 호출. HTTP self-call 금지. |
| start route agy redirect/target/thread | routes/agents_turn_target.rs:143–160,323,397–425 | 기존 정확한 등록·selector·소속, thread 우선. |
| 외부 origin admission/a2ui/handoff | routes/agents_turn_deliver/origin_admission.rs:9–128, agy_input.rs:12–81, audit.rs; services/discord/chat_cards.rs:410 | 공통 접수 재사용. 0152의 외부 origin이 iMessage 발송 권한을 얻지 않음. |
| owner start/queue and prepared ingress | services/discord/health/turn_deliver.rs:37–71,138–174,204–278,362–375,441–464; health/turn_deliver/prepared.rs:25–59 | 기존 권한과 정확한 generation/host 판정, #11788 이후 공통 port. |
| owner replay / reply context | router/message_handler/headless_turn.rs:476–481; provider_dispatch/owner_input.rs:567,1117; queue_io/input_owner/start.rs:30 | 구 안내 제거는 자동 증명 대상만, 수동 결합 유지. |
| native provider delivery/response ownership | writer/reply_anchor.rs:214–279, deliver/prepared.rs:147–212, native/projection/membership.rs:65–228; turn_finalizer/native_completion.rs:276,464–610 | 기존 projection 확장, Discord 출력 참조와 외부 답 귀속 분리. |
| agy recorded/recovery | intake_turn/agy_recorded.rs:286,325–346,392–408,608; agy_delivery/live.rs:552,703–728, replay.rs:396–451, projection.rs:194–243 | 정확한 sealed 단독 답만. mixed/unknown fail closed. |
| 입력의 Discord 표시 | routes/imessage_input_notice.rs:57–67,81–115; outbox/source_registry.rs:4,107 | 동일 origin, 기존 권한과 표시 dedupe. 레거시 envelope 제거는 전환 완료 후. |
| 승인된 외부 출처 새 이벤트, 실제 발송/관계 등록 | 현재 서버에는 없음 | 신설 `src/server/imessage_channel.rs`, 엔진 `src/services/imsg_reply/channel.rs`와 동일 내부 계약, 수신/발송 명목으로 임의 사람의 권한을 확대하지 않는다. |

현재 `src/adk_engine_lib.rs:133`가 imsg_reply 업무 모듈, `src/domain/human_input.rs`는 adk-runtime 값 계약(`scripts/audit_maintainability/layers.toml:40,123,240–242`), `src/adk_discord_lib.rs:102`가 engine을 이용한다. 신설 coordinator는 adk-engine의 기존 imsg_reply 아래, 공통 귀속/입력 값은 adk-runtime 기존 domain/human_input 아래, DB 실제 transaction은 기존 storage 모듈, 입출처/worker registration은 서버 composition root에 둔다. #11788 완료 전에 adk-discord 기능 크레이트를 역참조해서 새 창구를 만들지 않는다. 기존 공통 start/admission/custody/response proof 계약을 #11788에서 분리된 자리에서 호출하고, 서버가 연결하는 양 창구가 실제로 함께 쓰는 값/port만 남긴다. 단일 소비자 trait, 별도 provider 판정기, HTTP 자기 호출, 호스트별 분기 없음.

## 8. 전환·삭제·되돌리기

전제: source-local 전용 동의/인가·fence가 검증되고 단독 답 자동 발송의 실제 확인 증거도 얻어야 한다. 하나라도 불충분하면 활성화하지 않는다. 사용자에게 알려진 정책인 혼합 수동 회신을 유지하며, 아직 자동화할 수 없는 경로를 지워서 성공인 것처럼 보이지 않는다.

전환은 ① 기존 받기/관련 예약 실행의 종료를 운영자가 확인하고 추가 접수 중단, 미확정 origin/cursor/발송을 확인·보류 ② 기존 등록된 관계와 확정 위치·origin dedupe를 검증된 데이터만 1회 인수하고 보존 ③ 새 worker를 승인된 범위에서 정확한 단일 generation으로 시작해 fixture/수동 시험 ④ 겹치는 구 받기 등록을 지운다. 동시 활성 reader 수는 ≤1, 기존 reader 또는 불명 인계가 끝나지 않으면 새 reader는 0. 기존 sender의 권한 등록은 건드리지 않는다.

되돌리기는 새 reader 및 발송 준비 경로 중단/실제 종료 확인 → 이미 수락된 입력/발송 claim/unknown 공유 상태 유지 → 확정 위치와 승인된 기존 대화 관계의 1회 인계 → 구 reader를 그 위치부터 하나만 허용하는 순서. 이전 구 reader가 사후 개인정보 필터를 갖는다는 보고가 있으므로 **source-local 범위 보장이 없으면 자동 reader로 되돌리지 않고 수동만**. 미확정 입력·발송을 구 버전에서 재실행하지 않는다. 과거 장부는 보존·인가된 접근·보존기간 정책에 따라 처리하며 영구 fallback/alias/이중 경로 기계를 제품에 추가하지 않는다.

| 삭제/보존 대상 | 현재 줄 수 → 예상 | 조건 |
|---|---:|---|
| 외부 imsg_inbound.py | 649 → 0 | 조사 제공 숫자. 승인된 대체 source 계약 및 인계 완료 뒤만. 별도 private 메시지 수집 구현은 이 설계 범위 밖. |
| 외부 imsg_send.py | 525 → 약 525(확인 필요) | 이미 인가된 보내기는 보존. 정확한 발송 증거·register_thread 호환 확인 전 자동 사용 금지. 외부 호출자별 변경량은 원문 없이 확정하지 않는다. |
| 외부 imsg_reply.py | 99 → 약 99(진행 안내 삭제/단일 최종 Claim 연결), 전면 증명 뒤 0 | 현재 혼합은 못 가름, 따라서 유지. 새 보내기 기능을 가진 두 번째 장부/직접 발송 경로는 만들지 않음. |
| 외부 imsg_fork.py | 366 → 366 | family-profile-probe 의존 제거 전 유지. 새 대화창구의 닫힌 세션 답장은 기존 resume. |
| 외부 threads.jsonl | 데이터 행 수 미실측 → 제품의 이중 판독 0 | 확인된 관계의 1회 이전, 이후 원본 보존 정책·권한 준수. |
| 외부 회신 장부/받기 상주 등록/재촉·상태 알림 | 현재 줄 수 미실측 → 받기·재촉·상태 알림 활성 0, 장부는 인수 뒤 신규 쓰기 0 | 정확한 파일 목록/줄 수는 운영자가 저장소 밖 재조사. 수동 최종 회신 의존은 단일 Claim 계약 인수 뒤에만 삭제. |
| 외부 _shared.prompt.md의 회신 계약 및 요약 | 현재 줄 수 미실측 → 자동 대상의 옛 일반 회신 계약 0 | 혼합·불명 대상에는 좁은 명시 최종 회신 규칙만 유지. |
| 외부 imessage-decision-alert/notify.py, family-morning-briefing/send_briefing_imessage.py, family-profile-probe/probe_headless.py, agentdesk-issue-pipeline/imsg_brief.py | 사용자 제공 목록, 각 줄 수 미실측 → 삭제 0 | 승인된 send/register_thread 소비자, 정확한 관계 등록 호환. family probe의 fork 유지. |
| 외부 agentdesk-issue-pipeline/merge_ready_watch.sh의 imsg_unanswered | 줄 수 미실측 → 회신 재촉/구 장부 조회 0 | 나머지 작업은 유지, 같은 상태를 반복 알리는 서버 작업을 대신 만들지 않음. |
| imsg_reply/mod.rs:34–62,70–81,103–136 | 263 → 약 245 | 구 계약/ADK_IMSG_OBLIGATIONS는 전환 및 수동 경로 조건이 충족된 뒤에만 축소·폐기; source 권한 확인은 영구 유지. |
| server/routes/imessage_input_notice.rs | 115 → 약 70 | 8–55 구 머리말 형식 제거, 실제 승인된 한 번의 사용자 글 표시 유지. |
| routes/agents.rs, agents_turn_deliver.rs와 하위, owner_input/start.rs, headless_turn.rs, provider_dispatch/owner_input.rs | 표 §9 | 구 프레임 처리만 변경. 다른 HTTP/외부/카드 경로는 보존. |
| DB 0139/0152와 imsg_reply_obligations | 기존 migrations 보존, forward migration만 | 외부 admission과 단일 발송 상태의 내구 기록은 삭제하지 않는다. |

`scripts/check_tui_o_writer_census.py`, `scripts/crate_split/partition.json`, `scripts/crate_split/tests/test_vistool.py`는 기준의 tracked file에 없었다. 전환 조각 착수 때 실제 현재 기대 목록/생성기를 다시 확인한다. `scripts/audit_maintainability/layers.toml:175,240–242` imsg_reply 항목은 존재한다. 삭제되는 코드/시험의 소유/흐름 목록 갱신과 남는 계약(중복·원본 표시·권한·A2UI/handoff·writer scope) 시험은 같은 조각에 반영하고 baseline을 완화하지 않는다. 이전 migration 편집/수동 생성물 편집 금지.

## 9. 코드 조각과 예산

#11788 미착지 동안 이번 문서만 가능. 아래 실제 코드 조각 전부 `landed:i11788` 뒤에 착수. A1/A2는 신설 읽기·등록·발송과 독립적으로 기존 provider projection의 귀속 계약을 확인하는 조각이나, #11788이 해당 공통 값/입력 경계를 옮기는 부분에서 실제 merge/소유 겹침을 먼저 확인해야 한다. A3의 `src/services/discord/health/turn_deliver.rs`와 i11422-mailbox-own-turn의 점유는 사용자 브리프 근거로 **i11422 착지 후** 처리한다. 현재 main 원문 위치를 후보로 표기하고 새 좌표는 착수 때 치환한다.

| 조각 | 제품 원인/파일 | 예상 순증 예산 | 선행 | 범주 및 기존 시험 파일의 RED → GREEN (새 시험 1개 계획) | 직접 확인 |
|---|---|---:|---|---|---|
| A1-native-answer-scope | domain/human_input, reply_anchor, membership, native completion, Discord adapter 참조 경계 | +260 | #11788 / 공통 타입 좌표 확정 | 회귀 — reply_anchor_tests.rs: synthetic origin은 실제 reply 대상 아님 + exact 단독 완료만 승인 + mixed/partial/unknown withheld, 기존 실제 Discord 첫 본문 답장 동일 | Claude/Codex 단독·합류 합성 fixtures; 기존 검증된 완료와 동일 body인지 대조. |
| A2-recorded-answer-scope | agy recorded/projection/live/replay 및 plan, 공통 답 증거 사용 | +180 | A1 / #11788 | 전달 불변식 — agy_delivery/agy_delivery_tests.rs: 단독 정확 TurnKey·receipt와 two members/unknown/autonomous/restart 대조. 복구 뒤 동일 증거 단 1, 혼합 자동 후보 0 | agy 독립 합성 입력·재생. 모델/생각/도구 비공개 부분 제외. |
| A3-imessage-channel | source/직접 접수/세션 관계/PG admission+action/worker/인가된 send와 수동 Claim을 한 묶음으로 구현. DB 파일을 작은 발송 조각으로 다시 건드리지 않음. | +1,650 | A1+A2 합격, #11788, i11422, 승인된 전용 source/정확한 sender receipt 계약 확인 | DB — agents_turn_deliver/pg_tests.rs: fake reader/transport 두 leader, 동일 origin 중복과 실패/충돌, 접수 직전·직후/발송 handoff 전후 crash, 한 답의 한 Claim, 미등록/비동의/다른 범위/SMS/개인 필터 전에 body 접근 0, 외부 origin 발송 0, thread 매핑 복원. 현 소스 예약 후 crash 손실/미확정 상태 RED→durable custody/정확 발송·불명 hold GREEN. | WSL 합성 proof/PG, 상태 모형 TLC·counterexample, outbox mirror 및 old caller 계약. |
| A4-legacy-retirement | 승인된 외부 구성과 문구 정리; 자동화되지 않는 명시 회신 및 sender/register_thread/fork 의존은 보존 | 내부 제품 +0(서버 관련 소스 정리는 A3에 포함), 외부 줄 수 별도 | A3 및 실측, 애매한 in-flight 0 / 확인된 전환. 완전 혼합 해결 전 final command/legacy manual dependency 전면 삭제 불가. | 외부 계약 — db/imsg_reply_tests.rs: 구 자동 경로 종료 뒤 동일 승인 origin과 단일 Claim 유지, 외부 source/refusal/replay unchanged, old reader 활성 0. 외부 실제 운영 조치는 사용자 검증에서만. | 기존 호출자별 전용 승인 경로, 되돌림에서도 두 reader 없음. |

다음은 예상 파일별 **원시 줄 수 → 변경 후 원시 줄 수** 예산이다(정식 prod-loc 실측 아닌 구현 전 배분, 현재 Rust 시험이 한 파일에 포함된 경우도 raw 기준). 공통/production 코드 변화의 목표 합 +2,090 이하, 외부 정리·아직 확인되지 않은 승인된 출처 어댑터의 크기는 별도이며 내부 제품 상한에서 차감하지 않는다. 불확실한 공통 소유권/회신 검증을 위한 여유 +500을 잡아도 +5,000 한도 이내이다. 실구현에서 동작/의존 증명 불충분이나 예산 초과 시 착수 전에 재설계하고 NEEDS_COORD, 승인/실행/읽기 검증을 생략해서 줄이지 않는다.

| 조각 | 파일 (기준) | raw 예상 |
|---|---|---:|
| A1 | src/domain/human_input.rs | 72 → 122 |
| A1 | src/domain/human_input/native_source.rs | 128 → 148 |
| A1 | src/services/tui_o/writer/reply_anchor.rs | 285 → 336 |
| A1 | src/services/tui_o/writer/input_facts/native/projection/membership.rs | 231 → 303 |
| A1 | src/services/tui_o/writer/deliver/prepared.rs | 316 → 322 |
| A1 | src/services/discord/turn_finalizer/native_completion.rs | 697 → 758 |
| A2 | src/services/agy_acp/relay/recorded_output.rs | 1106 → 1124 |
| A2 | src/services/discord/agy_delivery/projection.rs | 544 → 608 |
| A2 | src/services/discord/agy_delivery/live.rs | 1311 → 1344 |
| A2 | src/services/discord/agy_delivery/replay.rs | 875 → 915 |
| A2 | src/services/discord/agy_delivery/plan.rs | 357 → 370 |
| A2 | src/services/discord/router/message_handler/intake_turn/agy_recorded.rs | 618 → 630 |
| A2 | src/services/tui_o/store/agy_delivery.rs | 1030 → 1030 (기존 durable proof 읽기; 부족하면 보류) |
| A3 | src/services/imsg_reply/channel.rs (신규) | 0 → 약 350 |
| A3 | src/server/imessage_channel.rs (신규, 승인된 인터페이스만) | 0 → 약 240 |
| A3 | src/db/imsg_reply.rs | 427 → 640 |
| A3 | migrations/postgres/다음 정식 순번_imessage_channel.sql (신규) 및 기대 생성물 | 0 → 약 100 (+생성물 별도) |
| A3 | src/services/imsg_reply/admission.rs | 331 → 390 |
| A3 | src/services/imsg_reply/mod.rs | 263 → 245 |
| A3 | src/services/imsg_reply/agy_input.rs | 229 → 242 |
| A3 | src/services/cluster/intake_router_hook/owner_record/custody.rs | 436 → 486 |
| A3 | src/db/replay_disposition/write/start.rs | 144 → 165 |
| A3 | src/server/worker_registry.rs | 820 → 832 |
| A3 | src/server/worker_registry/registry.rs | 529 → 559 |
| A3 | src/server/mod.rs + src/adk_engine_lib.rs | 621+211 → 623+212 |
| A3 | src/server/routes/agents.rs | 812 → 800 |
| A3 | src/server/routes/agents_turn_deliver.rs | 876 → 915 |
| A3 | src/server/routes/agents_turn_deliver/origin_admission.rs | 138 → 165 |
| A3 | src/server/routes/agents_turn_deliver/agy_input.rs | 109 → 114 |
| A3 | src/server/routes/agents_turn_deliver/audit.rs | 98 → 102 |
| A3 | src/server/routes/agents_turn_target.rs, agents_turn_target/thread.rs | 593+94 → 633+110 |
| A3 | src/services/discord/health/turn_deliver.rs | 537 → 565 |
| A3 | src/services/discord/health/turn_deliver/prepared.rs | 227 → 248 |
| A3 | src/services/discord/router/turn_start.rs | 393 → 410 |
| A3 | src/services/discord/queue_io/input_owner/ingress.rs | 730 → 746 |
| A3 | src/services/discord/router/message_handler/headless_turn.rs | 559 → 553 |
| A3 | src/services/discord/router/message_handler/provider_dispatch/owner_input.rs | 1677 → 1672 |
| A3 | src/services/discord/queue_io/input_owner/start.rs | 90 → 84 |
| A3 | src/server/routes/imessage_input_notice.rs | 115 → 70 |
| A3 | src/config/test_instance/environment.rs | 948 → 약 948 (레거시 설정 조건 변경 필요 시) |
| A3 | scripts/audit_maintainability/layers.toml 및 현행 등록·생성물 | 해당 row 갱신, 약 +12 예산. 존재하지 않는 이전 목록 재생성 금지 |
| A4 | 외부 파일/상주 등록/공용 프롬프트 §8 | 실제 원문 줄 수는 별도 작업 필수. 이번 내부 +0 |

A1의 공통 값 계약은 단독 증거 생산자만 공유하며, A2가 다른 provider에 새 classifier를 추가하지 않도록 정확한 입력 귀속 조건을 검수한다. A1/A2가 현행 소비자에서 사용되는 증거로 연결되지 않고 A3만 소비하는 경우 각각 따로 착지시키지 않고 A3와 동일한 착지 묶음으로 제출한다. 사용하지 않는 제품 인터페이스나 선행 착지 전 임시 reexport를 넣지 않는다. 원문의 기대 목록은 삭제가 실제 발생한 조각에서만 연결하며 이미 지워진 스크립트는 복원하지 않는다. 테스트 한 함수는 표/데이터 구동으로 각 조각의 반례를 검증하고 기존 시험을 삭제하지 않는다. 실제 코디의 cap 측정은 착지 전 공식 도구로 검증한다.

## 10. 검증 계획: 실제 실행은 다음 조각

승인된 source/transport의 fake fixture만 preland에서 사용. 실제 폰/다른 사람/운영 기록/계정/권한을 시험 준비에 쓰지 않는다. 개발 코드에는 개인 메시지의 raw 값이나 비밀 대신 합성 토큰만 사용한다. 각 행은 성공·거절·보류 및 실제 횟수, exact scope, accepted/consumed/answer proof/send action/confirmed receipt, 불명 시 무재시도 여부를 기록한다. 같은 글의 두 전송을 성공으로 보지 않는다.

| provider | 절차·기대 | 실행자리 |
|---|---|---|
| Claude | 단독 새 질문 '테스트 청록이라고만 답해 주세요.' → 해당 입력 1회 소비 및 완결 body 1회 prepared/confirmed. 하던 일의 별도 합성 문자열 '이전작업-보내지않음' 진행 중 별도 질문을 넣으면 소비 증거 확인, 자동 발송 0/명시 회신에만 해당 답. | preland-wsl fake |
| Codex | 하나의 turn_id에 두 질문과 기존 Discord 입력을 섞는다. 입력마다 정확한 receipt 1, 전체 body 자동 복제 0, 명시 final 각 1 가능 여부와 다른 작업 0 검사. 단독 turn은 정확한 task_complete로 1회. | preland-wsl fake |
| agy | 단독 TurnKey/nonce/Live.inputs와 완료 digest 1회, 진행 중 입력 합류/직접 입력/unknown 비교. 재시작 후 확인된 receipt나 handoff 불명에서는 재발송 0. | preland-wsl fake |
| 스레드 | 같은 승인된 수신자의 확인된 thread 발송 참조에 답장 → 정확한 해당 스레드/부모/provider. 다른 수신자·잘못된 ref는 매핑도 발송도 없음. 닫힌 세션은 기존 resume 가능한 경우만. | preland-wsl fake |
| 공통 | 연결 끊김·서버 재시작·리더 세대 교체 전후 각 1회 이상. 미등록/SMS/다른 개인 대화/등록 불명 fixture는 내용 취득/연결 전달/서버 접수/발송 0. 확정 이후 ACK 유실과 send unknown은 재실행 0. | preland-wsl fake + TLC |
| 공통 | 사람만 전용으로 등록된 시험 대화에서 직접 아래 순서로 글을 보냄. 실제 계정 등록이나 권한 변경을 자동화하지 않음. | postdeploy-live / manual |

착지 후 사람의 일회 검증 순서(정상 승인 경계와 source/sender 증명이 확인된 시험 환경만):
1. 쉬는 Claude '테스트 청록 한 단어로 답해 주세요'; Codex '테스트 산호 한 단어로 답해 주세요'; agy '테스트 자두 한 단어로 답해 주세요'. 각 폰 발송→실제 세션 입력 증거까지 ≤10초, 응답 command 없이 사용자용 해당 답이 한 번 확인되는지 각각 기록.
2. 그중 처음으로 확인된 답에만 전용 시험 스레드에서 '같은 대화에 답장 시험입니다'라고 답장, 마지막으로 '테스트 보라 한 단어로 답해 주세요'. 5번째까지 입력 지연 5/5(큐 승인·실제 입력 시각 구별), thread routing 확인. 단독 provider 답 3/3 및 전체 응답 수 기록.
3. 기존 합성 작업이 진행되는 승인된 시험 세션 두 곳에 각각 '이 요청의 답은 달입니다', '이 요청의 답은 별입니다'를 넣는다. 앞 작업의 독립 문자열과 그 질문의 답을 구별할 구조적 증거가 없으면 자동 발송 0, 명시 최종 회신 및 누출 0 기록. 자동 합류 DoD 달성으로 집계하지 않는다.
4. 승인된 전용 시험 환경에서만 연결 끊김·서버 재시작을 각각 한 번 유발하는 사람의 시험 절차. 합성 origin 별 durable 입력·종료·외부 확인 증거를 대조한다. send 불명은 보내지 않고 구별하여 0/1 불확실로 기록한다. 운영/개인 메시지에는 적용하지 않는다.
5. 실패·권한 부족·불명이라면 자동 복구를 권한 우회로 해결하지 않고 원래 대화의 사람에게 결과를 확인한다. 모든 실물 검증은 NOT_RUN(현재 문서).

## 11. 착수 조건과 남은 결정

- landed:i11788, i11422-mailbox-own-turn 이후 공통 경로 및 merge 범위 확인.
- A1/A2의 공급자별 독립 답 proof, 승인된 source-local 전용 범위 및 발송 정확 확인 계약을 실제 시험에서 확인해야 A3 자동 경로를 켤 수 있다. 이 전제 없이 reader/auto send를 활성화하지 않는다.
- NEEDS_MAIN: 없음. 혼합 답 귀속 불명에서는 명시 회신을 남기라는 이슈의 결정이 이미 있다. 이를 없애는 것은 새로운 정확한 provider 근거가 생기기 전에는 착수 불가이며, 3편의 정상 답 실측만으로 2편의 혼합 DoD를 닫지 않는다.
- 상태 모형/코드/실기 검증 모두 향후 코드 조각의 몫이다. 현재 문서의 제품 순증 0. LEAN_PROD_NET=+0. LEAN_SMALLER=기존 receipt+final body만 연결하면 짧지만 혼합 답 귀속 및 crash 후 단일 발송 증거를 제공하지 못해 채택하지 않는다.
