# #12573 위임 한 건을 끝까지 한 카드에서 보기

부탁한 채널 또는 스레드에서 카드 한 장으로 진행을 보고, 일이 끝나면 같은 세션이 결과를 받아 대화를 잇는다. 위임 작업의 수명은 첫 답보다 길 수 있다.
기준은 착수 시점의 origin/main `ffe056787a`다. #12520이 수정한 파일만 `b9a38b89dc`에서 읽었다. 구현은 #12520 병합 뒤 시작한다. #11788과 독립이며 호스트 이름으로 분기하지 않는다.
아래에서 D는 `src/services/discord/`, S는 `src/services/`, R은 `src/server/`, A는 `src/services/agents/delegation.rs`다. 줄은 변경할 현재 자리이며 표의 시험은 구현 단계 계획이다.

## 이슈 완료 기준 원문
- [ ] 위임하면 부탁한 채널에 카드가 하나만 생기고 끝날 때까지 그 카드만 바뀐다(실제 화면 사진).
- [ ] 대기, 작업 중, 끝남, 실패, 중단과 걸린 시간이 누르지 않아도 카드에 보인다.
- [ ] 맡은 에이전트가 글을 내면 15초 안에 카드의 마지막 2줄이 바뀐다(두 맥에서 각 1회 실측).
- [ ] 맡긴 일이 아닌 다른 대화의 내용은 카드에 나오지 않는다.
- [ ] 서버를 재시작해도 카드가 이어서 바뀌고, 끝난 위임은 끝남으로 남는다(실측 1회).
- [ ] 카드 갱신을 위해 새로 도는 확인이 0개다. 내용이 바뀔 때만 카드를 고친다.
- [ ] 백그라운드 서브에이전트 글이 같은 모양의 카드로 보인다(실제 화면 사진).
- [ ] 실행하지 못한 글과 AI 오류 안내가 카드로 나오고, 누르면 다시 보내진다(각 1회 실측).
- [ ] 서버가 직접 올리는 글의 목록이 있고, 글로 남긴 것마다 이유가 적혀 있다.
- [ ] 위임이 끝나면 맡긴 세션이 결과를 받아 그 채널에서 스스로 답한다(cc, cdx, agy 각 1회 실측).
- [ ] 백그라운드 작업을 남기고 답이 끝나면 기다리는 중으로 보이고, 다 끝난 뒤 한 번만 알린다(실측 1회).
- [ ] 옛 글 조립 코드를 지우고 제품 코드 순증을 PR에 적는다.

### 기준별 구현과 판정
|위 순서|주요 변경 자리|관찰할 결과와 시험|
|---|---|---|
|1|R/routes/agents.rs:792 · D/delegation_card.rs:13,30 · A:1329|T1에서 접수와 끝의 메시지 ID가 같고 새 결과 글 0개, 실물 전후 사진|
|2|D/a2ui/render.rs:32,40 · A:893,930|T1·T2에서 수명별 본문·시각·단추와 색 확인, 상태 클릭 0회|
|3|D/turn_finalizer/live_turn.rs:379 · D/agy_delivery/producer.rs:1507 · A:1373|T1 및 양방향 맥 실측에서 마지막 출력부터 같은 글의 두 줄 변경까지 각각 15초 이내|
|4|A:487,960,1339 · S/agents/input_result.rs:256|T3에서 옆 대화·비밀 표식이 카드와 깨우기 입력에 0건|
|5|A:672,699,1238 · R/worker_registry/registry.rs:261|T2와 재시작 실측에서 진행 재개, 끝난 글과 알림 수 불변|
|6|D/pg_wakeup.rs:55 · A:1383|T1에서 무출력·같은 본문이면 편집 0회, 추가 주기 작업 0개, 연속 편집 간격 10초 이상|
|7|D/subagent_card.rs:362,707,720 · D/status_panel_orphan_store.rs:489|T6에서 시작·대기·끝 사진, 연결과 복구 후 같은 모양|
|8|D/catch_up/recovery.rs:166 · S/turn_summary_line/provider_error_presentation.rs:41 · D/chat_cards.rs:304|T5와 두 종류 각 1회 실측, 한 번 누르면 원문 하나, 재클릭 시 추가 입력 0개|
|9|아래 전수표의 각 생산자와 R/outbox_actionable_delivery.rs:123|T6와 게시 경로 대조, 글로 유지한 각 행의 근거 검토|
|10|A:1027,1064 · R/routes/agents_turn_target.rs:380|T2·T4와 cc·cdx·agy에서 각 1회, 원 채널의 자발적 답과 결과 전달 확인|
|11|D/turn_finalizer/native_effects.rs:465 · D/agy_delivery/replay.rs:395|T4와 실물 1회에서 첫 답 뒤 기다림·알림 0회, 연결된 마지막 답 뒤 1회|
|12|A:966–1035 · D/delegation_card.rs:43–67|구현 PR에서 아래 삭제 내역과 `pr_cap_prod.py`의 제품 추가·삭제·순증 실측 대조|

## 한 장의 내용과 수신자
- `### <맡긴 일>` 아래에 `<맡긴 쪽> → <맡은 쪽>`, `**작업 중** · <t:…:R> 시작`, 인용 두 줄, `작업 보기` 링크와 빨간 `중단`을 둔다. 대기는 접수 시각, 작업과 기다림은 첫 시작 시각이 기준이다. 제목은 원래 부탁의 첫 줄(A:948), 양쪽은 표시 이름과 채널로 쓴다.
- 끝나면 `**끝남** · 3분 44초`처럼 첫 시작부터 최종 확인까지의 고정 시간을 쓴다(시작 전 취소는 접수부터). 인용을 최종 답 앞 두 줄로 바꾸고 단추는 `전체 답 보기`만 남긴다. 대기 회색, 작업 파랑, 기다림 주황, 끝 초록, 실패 빨강, 중단 진회색이다. 실패·중단은 안전한 사유와 가능한 조치를 보인다.
- D/a2ui/command.rs:48의 텍스트·행과 D/a2ui/render.rs:32,40의 container·accent를 재사용한다. 공개 메시지의 주소·수명은 DB가 맡는다. 명령용 개인 상세 캐시는 쓰지 않는다. 제목·인용·깨우기 모두 비밀을 가리고 멘션과 마크다운 제어를 무력화한다. 번호는 단추 내부와 링크에만 쓴다.
- 작업 링크는 실제 작업 채널이나 스레드로 간다. 최종 답 링크는 S/tui_o/writer/deliver.rs:927의 Posted 또는 D/agy_delivery/replay.rs:377,395의 본문 수신증에서 같은 실행의 최종 답 첫 조각을 골라 guild·실제 목적지·메시지로 만든다. 끝줄, 가상 입력 번호, 최신 채널 글은 쓰지 않는다. 수신증이 늦으면 작업 링크를 유지하다 확인 때 교체한다. 답이 없으면 사유와 작업 링크만 둔다.
- D/subagent_card.rs:368,652,759의 기존 카드는 같은 렌더러에 시작·기다림·사용량·종결을 넘긴다. 연결 단추와 출력 스레드를 유지한다. D/status_panel_orphan_store.rs:489의 옛 본문 판독도 양쪽 형식을 읽고 같은 렌더러로 복구한다.

## 접수와 컴퓨터 사이의 전달
1. R/routes/agents.rs:622,654,706,718에서 원래 요청을 확정한다. 같은 에이전트의 새 스레드(D/agent_handoff/thread_worker.rs:57–98)와 일반 위임(D/agent_handoff.rs:395,460,469)이 A:672의 같은 기록을 쓴다. 키는 A:487의 reference다. 서버 발급 키는 원본이고 호출자 발급 키는 `dlg:ref:`와 해시다. 후자는 A:521,609의 경로와 원본을 함께 검증한다.
2. audit_logs의 첫 delegation_target 행(A:255,672)의 detail에 기존 terms와 함께 버전, 원 요청 채널·부모·provider·세션·양쪽 신원, 작업 목적지, 가린 제목, 깨우기 의도와 카드 상태를 둔다. 카드 상태에는 발신 봇·서버·메시지 ID, 실행·후속 키, 출처 위치, 미결 작업, 시각, 두 줄, 링크, 저장한 판과 마지막으로 표시한 판의 번호·편집 시각을 둔다. 새 원장이나 스키마는 없다. A:699는 발급 경로에 따라 ID가 빠지므로 두 경우 모두 첫 행만 갱신한다. 깨우기 결과는 기존 delegation_wake만 읽는다. 기존 kv_meta 경로의 ID는 이전할 때 한 번 받아온다.
3. R/routes/agents.rs:654의 호출자 ID별 PG 잠금을 서버 발급에도 넓힌다. 접수 중에는 :806까지 잡은 잠금을 재사용하고 재획득하지 않는다. 경로·대상·입력 예약 번호를 저장한 뒤 실행을 허용한다. 일반 경로도 스레드처럼 시작 전에 경로를 커밋한다(현재 :765는 시작 뒤다). 재시도는 같은 대상과 최초 조건을 확인하고 D/health/headless_turn.rs:139로 접수 여부를 먼저 본다. 거절 확정은 준비만 폐기하고 접수 불명은 보류한다. 접수 응답 또는 해당 실행 증거로만 활성화한다.
4. D/delegation_card.rs:13에서는 요청 채널 소유자만 잠금을 잡고 게시한다. 다른 노드는 같은 행에 게시 요청을 남기고 기존 응답의 accept_card에 대기 상태를 반환한다. 저장된 ID를 우선한다. 없으면 같은 발신 봇과 D/delegation_card.rs:57의 고정 nonce·enforce_nonce로 한 번 만든다. 전송 전 의도와 시각을 남긴다. 첫 전송은 항상 중단 단추가 있는 접수 양식으로 한다. 종결이 먼저 확정됐으면 중단을 비활성화한다. 전송 직후 서버가 멈춘 경우를 위해 D/task_notification_delivery/gateway.rs:121의 대조를 확장한다. 빈 본문 해시로 찾지 않고 원래 봇·채널·접수 구간·단추의 reference가 일치하는 한 건에서만 ID를 회수한다. 불명인 채로 재게시하지 않는다.
5. 작업 컴퓨터가 출력 경계에서 바뀐 상태만 첫 행에 조건부로 쓴다. 접수·출력·정산·이관 보류·깨우기 결과가 바뀌면 같은 트랜잭션에서 기존 `adk_delegation_result`에 빈 알림을 보낸다. 본문은 알림에 넣지 않는다. migrations/postgres/0238_delegation_result_pg_wakeup.sql:8,14는 종료·경로 삽입만 알린다. migrations/postgres/20261222183800_projects.sql:101의 프로젝트 알림까지 출력마다 깨우지 않는다.
6. R/worker_registry/registry.rs:261–275는 모든 노드에서 D/pg_wakeup.rs:55를 구독한다. A:1238,1373의 기존 소비자가 표시할 변경판 또는 미처리 종결만 찾는다. 원 요청 provider와 실제 채널의 활성 소유자만 편집하고 깨운다. R/routes/agents_turn_deliver/card.rs:26,69의 소유 판정과 S/cluster/intake_router_hook/owner_record/output.rs:140,156의 세대·이동 잠금을 공유한다. 소유 행이 없으면 같은 라우터의 세션 배치와 생존 노드를 본다. 단독 실행은 유일한 로컬 바인딩으로 확인한다. 모호하면 보류한다.
7. 접수 때와 같은 키에 편집 하나만 진행한다. 잠금 뒤 최신 판·소유 세대·원래 봇을 재확인하고 D/outbound/send_gate.rs:125,494와 D/http.rs:439,483으로 생성 또는 편집한다. 보내기 직전에 판과 시각을 예약하고 성공한 판만 표시 완료로 기록한다. 응답이 끊기면 같은 메시지를 대조한 뒤 다음 허용 시각에 최신 판만 반영한다. 이동 중에는 옛 소유자의 편집을 마친 뒤 새 소유자가 이어받는다. 같은 채널과 발신 봇을 유지한다. 실행자나 부모 채널로 우회하지 않는다.
8. 직전 편집부터 10초 동안 맨 끝 변경만 모은다. 미전송 변경이 있을 때만 A:1396의 기존 대기를 가장 이른 전송 가능 시각으로 당긴다. 한 번 보내면 예약도 끝난다. 처음 시각을 뒤로 밀지 않는다. 종결은 낡은 진행 표시를 대체하고 이후 진행 이벤트를 무시한다. 추가 출력이 없어도 같은 제한 안에서 마지막 편집을 마친다. 표시 내용이 같으면 편집 없이 표시한 판의 번호만 갱신한다.
9. 정상 경로 예산은 관측·DB·알림 2초, 합치기 최대 10초, 전송 3초다. A:1105의 30초 깨우기와 다른 카드가 편집을 막지 않게 같은 루프 안에서 키별로 독립 처리한다. 표시할 변경이 없는 행과 아직 보낼 수 없거나 다른 노드가 맡은 행은 LIMIT 전에 거른다. 알림은 합쳐지므로 한 번 깰 때 남은 변경도 비운다. 60초 복구 대기(D/pg_wakeup.rs:11)는 장애용이다. 새 통신 경로·주기 조회는 0개이며 장애 중 15초는 보장할 수 없다.

## 어떤 출력을 실을 수 있는가
- D/router/message_handler/headless_turn.rs:476과 S/agents/origin_metadata.rs:20의 원본·reference 쌍을 예약한 실행과 대조한다. 호출자 ID 단독, 위조된 reference, 다른 provider나 에이전트·채널, 같은 채널의 다른 세션·실행은 탈락한다. A:1339의 agent 일치만으로 통과시키지 않는다. 부모는 권한 판정에만 쓰고 실제 thread ID를 비교한다. D/agy_delivery/projection.rs:260,299,302의 논리 채널과 실제 목적지가 다르면 실행 키의 목적지와 검증한 부모를 각각 맞춘다.
- Claude·Codex 화면 모드는 D/turn_finalizer/active_supply.rs:1300 → D/turn_finalizer/live_turn.rs:97,161,178,188,258,330,379에서 해당 AttemptId의 owning_episode와 실행 문맥(D/turn_finalizer/execution_context.rs:133), 원본 구간이 유효할 때 RunFold.answer(D/turn_finalizer/native_completion.rs:276)를 쓴다. 새 입력, 무관한 원문 합류, 출처 교체나 읽기 실패가 생기면 그 구간을 닫는다.
- 공식 통신과 agy 화면은 D/router/message_handler/intake_turn/agy_recorded.rs:404 → D/agy_delivery/producer.rs:930,1507 또는 D/agy_delivery/recovery.rs:553에서 실행 nonce·TurnKey·입력 묶음을 확인한다. #12520의 인계 표제와 사용자 제공 metadata는 귀속 증거로 쓰지 않는다. 이미 공개 가능한 답 본문만 취한다. S/agy_acp/relay/output.rs:374,546,745의 답과 생각·도구를 분리하고, 화면의 입력 표시·시스템 안내도 제외한다.
- 각 조각을 이어 줄을 복원하고 경계에 걸친 비밀까지 전체 문맥에서 가린 뒤, 비어 있지 않은 마지막 두 줄 각각에 A:960의 short_text를 적용한다. 끝은 S/agents/input_result.rs:235,256,324가 검증한 최종 답 앞 두 줄이다. 뒤섞인 실행은 최종 답·링크·깨우기에도 원문을 싣지 않는다. 표시할 내용이 없으면 상태만 남긴다.
- 종료 전 작업 증거와 마지막 위치를 먼저 저장한다. D/turn_finalizer/native_effects.rs:488에서 영수증이 :503의 본문보다 앞설 수 있어 S/agents/input_result.rs:317–324의 기록 유예를 지킨다. D/agy_delivery/replay.rs:395,412에서도 정산 전에 증거를 반영한다. 재생은 같은 실행의 위치 이하를 무시하고 후속 실행으로 넘어갈 때만 위치를 새로 매긴다.

## 답이 끝난 뒤 남은 일
판정 단위는 위임에 속한 실행과 그 실행에서 시작한 작업 ID 집합이다. 전체 세션이 한가한지 또는 답의 문구로 추측하지 않는다. 미결, 모두 정산, 확인 불가를 구분한다.

|공급자|이미 아는 사실과 한계|위임에 반영할 증거|
|---|---|---|
|Claude 화면|S/claude_tui/activity/background.rs:36,67,146,214,293은 턴·도구별 자식과 Clear/ChildPending/Unknown을 안다. S/claude_tui/activity/mod.rs:554는 불완전한 관측을 거른다.|선택한 턴의 슬롯만 집계한다. 원래 작업 ID의 정식 완료·중지나 자식 종료를 결합한다. 세션 전체 Clear를 복사하지 않는다.|
|Codex 화면|D/turn_finalizer/transcript_lines/native_codex.rs:52,74,144는 task_complete 뒤의 CommandExecution 완료와 turn_id·item ID를 읽는다. 열린 작업 전수는 모른다.|같은 원본 범위의 시작·종료 ID를 짝지어야 한다. D/tui_prompt_relay/codex_idle_rollout.rs:60,95의 늦은 완료도 해당 ID에만 반영한다. 시작 증거가 빠진 비동기 실행은 미확인이다.|
|공식 통신 공통|S/agy_acp/relay/output.rs:385,515,534,763은 열린 도구를 추적하고 이월한다. S/agy_acp/relay/idle.rs:184,203,223,291은 세션 단위다. S/agy_acp/dialect.rs:252,269의 async_task는 Claude만 지원하고 Codex idle은 답 경계다.|이번 실행에서 연 toolCallId와 Claude asyncTaskId만 추적한다. Codex·agy에서 별도 작업을 띄운 도구의 종료만으로 그 작업의 종료를 추정할 수 없다. agy 예약 작업은 S/agy_acp/relay/recorded_output.rs:441,1037의 parent→next를 보존한다.|
|agy 화면|S/agy_acp/relay/recorded_turn.rs:650,663,678이 run_command의 task와 종료를 맞춘다. :1087의 EndTurn에도 남을 수 있다. :923–935는 후속 답을 구별한다.|실행·대화·호출 순번과 task ID가 같은 SYSTEM 종료에만 연결한다. 다른 도구의 분리 작업과 누락된 ID는 미확인이다. D/agy_delivery/producer.rs:1487의 background_ready는 생각 번역용이다.|

온전한 기록에서 분리 실행이 없거나 모든 시작과 종료가 맞을 때 정산한다. 신호 누락·잘림·알 수 없는 분리 실행이면 `기다리는 중 · 남은 작업 확인 필요`로 둔다. 같은 출처 재생 또는 식별된 후속 답으로만 다시 판정한다. 시간 경과로 성공시키지 않는다.
후속은 미결 ID와 완료 이벤트가 가리키는 답의 구간 또는 명시적 parent→next만 허용한다. D/agy_delivery/autonomous.rs:335,357은 지금 입력 목록이 비어 있다. S/agy_acp/relay/recorded_output.rs:935,1001 및 화면·기본 기록의 작업 완료 경계에서 부모와 후속 키를 원 위임에 묶고 그 답과 수신증을 따로 판독한다. 첫 답의 입력 영수증은 덮어쓰지 않는다. 새 사람 입력이 끼거나 부모가 여럿이면 연결하지 않는다.
완료 이벤트만 오면 아직 기다린다. 같은 위임의 이어진 답에서 미결과 미확인이 모두 없어질 때만 그 답으로 끝낸다. [U] 시작·후속 식별자를 제공하지 않는 실행, 서버 밖에서 임의로 분리한 프로세스는 자동 종결을 증명할 수 없다. 해당 모드의 실제 기록에서 연결 증거를 검증하기 전 완료로 판정하지 않는다.

## 상태 차트와 전이 진입점
기존 [AgyAcpScreen](../statecharts/i11415/AgyAcpScreen.chart.mmd#L13)의 13–14, 17, 26, 38행을 아래처럼 확장한다. 위임이 붙으면 Following에서 작업 ID를 모으고 Awaiting→Ready→Settled의 답 정산은 E4·E7로 나눈다. Settled→Awaiting은 E6, Stopping→Cancelled는 E9에 연결한다. [ModeInputs](../statecharts/i8834/ModeInputs.chart.mmd#L30)의 실행 시작과 답변 완료도 같은 전이에 넣는다. 별도 위임 차트는 없다. 이 단계의 변경안은 이 한 장에 둔다.

```mermaid
stateDiagram-v2
    state "작업 중" as Run
    state "기다리는 중" as Wait
    [*] --> 대기 : E1
    대기 --> Run : E2
    Run --> Run : E3
    Run --> Wait : E4
    Wait --> Wait : E5
    Wait --> Run : E6
    Run --> 끝남 : E7
    대기 --> 실패 : E8
    Run --> 실패 : E8
    Wait --> 실패 : E8
    대기 --> 중단 : E9
    Run --> 중단 : E9
    Wait --> 중단 : E9
```

|전이|입력과 코드 좌표|효과|
|---|---|---|
|E1|R/routes/agents.rs:572,718,792 → D/agent_handoff.rs:460 또는 D/agent_handoff/thread_worker.rs:62,90|수락하면 한 장을 보인다. 이미 시작·종결했다면 ID 확보 직후 최신 판으로 고친다|
|E2|D/router/message_handler/headless_turn.rs:476 → D/turn_finalizer/live_turn.rs:178 또는 D/agy_delivery/producer.rs:950|예약한 실행과 일치할 때 첫 시작 시각을 고정한다|
|E3|D/turn_finalizer/live_turn.rs:379 · D/agy_delivery/producer.rs:1507 · D/agy_delivery/recovery.rs:553|같은 실행의 답이 바뀌면 두 줄을 교체한다|
|E4|D/turn_finalizer/native_effects.rs:465 · D/agy_delivery/replay.rs:395 · A:1314|정상 답 경계에 미결·미확인이 있으면 결과·깨우기 유보|
|E5|S/claude_tui/activity/background.rs:214 · D/tui_prompt_relay/codex_idle_rollout.rs:95 · S/agy_acp/relay/idle.rs:203,223 · S/agy_acp/relay/recorded_turn.rs:678|원래 작업의 완료만 기록한다. 아직 알리지 않는다|
|E6|D/turn_finalizer/active_supply.rs:1486과 D/turn_finalizer/native_completion.rs:303(Claude) · D/tui_prompt_relay/codex_idle_rollout.rs:95와 E2(Codex) · D/agy_delivery/autonomous.rs:304,335 및 D/agy_delivery/autonomous/screens.rs:152,156 · S/agy_acp/relay/recorded_output.rs:458|연결을 확인한 다음 답이 시작되면 작업 중으로 돌아간다. 답이 끝나면 E4 또는 E7로 간다|
|E7|A:1238,1314 · S/agents/input_result.rs:369–379|정산된 성공 답을 고정하고 아래 규칙으로 한 번 알린다|
|E8|S/queue/cancel_effects.rs:406,442 · D/turn_finalizer/native_effects.rs:257,488 · D/agy_delivery/live.rs:674 · D/agy_delivery/projection.rs:300|실패·빈 답·부분 결과는 사유를 구별해 실패로 알린다. 취소가 확인되면 E9를 우선한다. retained는 ‘실행하지 않고 보관’을 명시한다. 기록 불일치는 공개를 보류한다|
|E9|D/delegation_card.rs:70 → A:830,418 · S/automation/stop.rs:68 · R/routes/queue_api.rs:135 · E8의 영수증 경계|시작 전 취소나 실행 중단 확정 때만 중단으로 알린다. 남아 있을 수 있는 자식은 따로 표시한다|
|상태 유지|A:343,1145,1373 · R/worker_registry/registry.rs:261|이관 거절·기한은 기존 카드에 덧붙인다. 재시작·이동·중복 입력은 같은 판을 복구한다. 끝남·실패·중단은 흡수 상태다|

## 보고 방식과 복구
- 현재 A:52,1321은 ServerCard가 기본이고 Secretary만 깨운다. 위임에서는 `report_by` 선택을 없앤다. 누락과 `expect_reply:true`는 깨우고, 명시한 `false`만 깨우지 않는다. A:119에서 워커 직접 회신용 false로 바뀌기 **전**의 값을 A:69에 저장한다. 위임은 D/agent_handoff.rs:197–216의 일반 회신 문구를 ‘이 실행에 최종 답을 남기고 별도 전송하지 말 것’으로 교체한다. 일반 handoff의 회신 계약은 유지한다.
- A:50–66,76,88,93,113,119–126,1003–1035,1319–1329의 세 보고자와 충돌 검사, R/routes/agents.rs:80,625의 선택, D/agent_handoff.rs:403 및 D/agent_handoff/thread_worker.rs:34의 분기를 정리한다. 옛 요청 세 값은 전환기 입력에서만 읽어 새 규칙으로 합친다. 이미 접수한 옛 건은 명시적 false를 복원할 수 없어 기존 알림 계약을 유지한다. worker_direct는 중복 보고시키지 않는다. A:473의 발급 검증은 Stop 기준으로 바꾸고 A:27,743,750,789,850의 상태 읽기는 옛 단추 호환 동안 유지한다.
- prompts/secretary-delegation.md:5–6, docs/data/api-endpoints.json:1574,1580,1627,1657,1670, R/worker_registry.rs:263과 S/agents/delegation_tests.rs:697,844,885,943,1027,1169, D/prompt_builder/dispatch_contract_tests.rs:168, D/agent_handoff/accepted_tests.rs:107,117,130 및 D/tui_prompt_relay/relay_e2e/discord_mock.rs:736을 새 계약에 맞춘다.
- A:1064의 선조회 후 attempted 삽입은 노드 간 경합과 기록 직후 장애에 취약하다. 회신 대상만 종결 트랜잭션에서 같은 위임 잠금으로 기존 delegation_wake에 종결 키별로 한 행을 pending으로 둔다. 그 행을 조건부로 attempted로 바꾼 소유자만 잠금을 놓고 전송한다. 성공·실패·취소마다 A:1027의 요청에 상태·가린 결과 앞부분·작업 링크를 인용 자료로 넣는다. 재조회 지시를 걷어낸다. A:1197의 명시적 기한 확인은 별개 키로 첫 답 전까지만 허용한다. 기다리는 중이거나 회신 불필요면 기한도 카드에만 쓴다.
- 기존 wake_requester → R/routes/agents_turn_target.rs:380–393의 NextTurn을 따른다. 바쁜 세션은 기존 대기열로 간다. `dlg-wake:`와 원본 해시를 고정하고 D/queue_io/input_owner/origin.rs:106의 stable_identity로 같은 접수 번호를 쓴다. R/routes/agents.rs:407–413처럼 채널과 입력 키별 잠금 아래 D/health/headless_turn.rs:139,162의 HttpStart.previous로 접수를 먼저 찾는다. 기존 접수·대기·실행·정산이 확인되면 woken으로 고정하고, 확실히 미접수일 때만 start한다.
- 시도 중인 건은 다른 소비자가 맡지 않는다. 시간 초과나 시작 직후 장애 때는 미확인으로 남긴다. 이전 시도의 종료 또는 소유권 인계를 확인한 뒤 그 접수 번호와 영수증을 대조한다. 이동 전 호스트의 미확인 입력은 새 호스트 큐가 비었다는 이유로 재전송하지 않는다. 인계 확인 뒤에만 재개한다. 원 세션·사용자·채널 권한을 다시 대조한다. 연결이 끊겼거나 대상이 바뀌면 다른 대화에 전달하지 않는다. 카드 편집 실패와 깨우기 실패는 서로를 막지 않으며 미확인은 카드에 표시한다.
- 재시작은 첫 행의 미표시·미통지 상태부터 복구한다. A:1251의 24시간 제한 밖도 포함하고 src/db/turns.rs:425,428의 보관 영수증까지 대조한다. 완료한 판은 다시 보내지 않는다. Discord가 정확히 Unknown Message를 돌려주면 삭제를 존중해 재생성하지 않고 알림은 진행한다. 403·429·통신 불명은 ID를 보존하고 권한 복구·전송 재개 때 최신 판만 보낸다.
- 첫 턴 영수증을 곧바로 위임 종료로 쓰는 A:241,330,362,431,853,1166과 S/automation/list.rs:219,455는 같은 위임 상태를 본다. R/routes/agents_input_result.rs:99의 입력 영수증은 보존한다. 중단은 소유자·채널·현재 실행을 다시 확인하고 해당 원본이나 그에 연결된 후속 실행에만 적용한다. 기다리는 동안 정확한 중단 대상이 없으면 미확인으로 남기고 이관을 거절한다. 다른 대화나 프로세스를 중단하지 않는다.

## 다시 보내기와 나머지 알림
- 미실행은 D/catch_up/recovery.rs:113,142,163의 미처리 사람 글 하나만 원문 답글 카드로 만든다. AI 오류는 해당 실패 실행의 사용자 글 하나를 D/turn_finalizer/execution_context.rs:14–20 또는 D/agy_delivery/projection.rs:237,260,261,345의 실제 목적지·원글 ID에서 식별한다. 클릭 시 원 채널의 원글을 다시 읽고 작성자·내용·수정 여부와 미처리 또는 해당 실패 영수증을 대조한다. 보내는 것은 원래 사용자 본문이다. 오류 문구, 이전 AI 답, 합성 프롬프트, ‘이어서 진행해 주세요’는 보내지 않는다.
- 서버가 저장한 원글 ID·작성자·본문 해시를 기준으로 원 작성자와 현재 입력 권한·부모·봇·메시지·만료를 모두 확인한다. 외부 a2ui 본문은 재전송 권한을 만들 수 없다. 삭제·변경·첨부 복원 불가·여러 입력·시스템 발신·이미 처리됨·실행 여부 불명·부작용 가능·안전 거부는 재실행을 막고 이유를 표시한다. 예전 D/outbound/o_writer_io.rs:269의 문자열 검사로 새 단추를 만들지 않는다.
- D/chat_cards.rs:216,304,332의 oneShot을 원 채널·원글·실패 회차별 고정 token으로 등록한다. 미실행은 원글당 한 건이다. 게시 재시도도 같은 token을 쓴다. 원글 접수와 같은 잠금에서 대기·실행·이미 재전송된 원글을 제외한다. 서버가 확인한 원문만 D/chat_cards.rs:321에서 pending_payload에 넣는다. 같은 revision을 한 번만 바꿀 수 있어 최초 클릭만 D/chat_cards.rs:367 → R/routes/agents_turn_deliver/card.rs:17,118 → D/chat_cards.rs:410의 소유자 claim을 거친다. 송신 확인 시 닫고 D/chat_cards.rs:420,455에서 단추를 없앤다. 전달 불명은 잠근 채 D/chat_cards.rs:484의 기존 복구에 맡기며 명백한 거절만 다시 허용한다.
- D/catch_up/classification.rs:33,39,125와 D/catch_up/recovery.rs:218은 옛 글과 새 카드의 원래 봇·원글 참조·서버 기록을 함께 인식해 재수집을 막는다.
- 실패 원인과 재설정 시각은 기존 오류 출력에서 꺼내 카드에 한 번만 표시한다. 정상 끝줄은 그대로 둔다. 전수표의 변경 행은 기존 전송부에서 공통 a2ui 제목·상태·설명·단추를 쓰며 기존 원문 참조·nonce·발신자·편집 수신증을 보존한다. outbox는 서버가 정한 source와 reason_code로만 구분한다.
- D/turn_presence/supervisor.rs:653,660의 경보는 실행 중일 수 있으므로 재전송을 붙이지 않는다. S/project_engine/planner.rs:356과 S/project_engine/decision.rs:362의 완료·문제 카드는 기존 중복 방지 키와 보관 기한을 유지한다. 결정 포럼에 연결된 경우 그 링크도 보존한다.

## 삭제 예산과 배포 순서
1. 먼저 지울 후보를 공백·주석 제외로 셌다. A:39–40,369–377,878–939,966–1035,1045–1050,1120–1143,1198–1200,1319–1330은 181줄, D/delegation_card.rs:43–55,58–67은 23줄, D/subagent_card.rs:363–368은 6줄, D/turn_presence/supervisor.rs:838–855는 17줄이다. 글 조립·발송 교체 227줄이다.
2. A:50–66,76–77,88,113,119–126,699–715,1071–1094,1110–1117,1224–1277의 선택·저장·조회 교체 130줄까지 총 357줄이다. 대체 코드 예산은 렌더링 85, 저장·구독·편집 120, 출력·작업 귀속 110, 깨우기·이관 65, 재전송 75, 기타 알림 52로 총 507줄, 목표 순증 +150이다. 구현 실측은 PR의 pr_cap_prod.py로 남긴다. 삭제 후보 전부 교체를 가정한 예산이며 호환 코드와 공급자별 증거 보강으로 초과할 수 있다.
3. 첫 커밋은 기존 경로를 읽는 공통 렌더러와 두 ID 형식의 저장·복구부터 넣는다. 두 번째는 공급자 증거와 소비자를 넣되 기존 게시자가 새 버전 행을 건너뛰게 한다. 전 노드가 읽을 수 있게 된 뒤 세 번째로 새 접수·편집·깨우기를 함께 전환한다. 네 번째로 재전송·전수표와 옛 조립 코드 삭제를 마친다.
4. 이미 발행한 결과는 기존 outbox 키와 woken 기록으로 건너뛴다. 진행 중인 구 카드는 저장 ID나 원래 봇·중단 단추 일치로 찾아 옛 content를 비우고 같은 글을 전환한다. ID를 확인할 수 없는 구 건은 기존 종결 경로를 유지한다. 구 건을 모두 처리한 뒤 호환 게시자를 지운다. 새 버전 활성화 뒤에는 두 양식을 모두 읽는 판까지만 되돌린다.

## 구현 단계 증명 계획
- T1 ①② `one_delegation_one_message_pg`은 실제 handoff 두 경로와 Discord 모의 전송에서 현행 분리 게시·마지막 출력 누락을 재현한다. T2 ② `delegation_restart_move_once_pg`는 두 소비자, 전송 직후 재시작·소유권 이동·삭제·실패·취소에서 중복과 유실을 확인한다. 기존 R/worker_registry.rs:376의 outbox 행 단언을 실제 수신으로 바꾼다.
- T3 ④ `delegation_isolates_turns_pg`는 무관한 동시 입력과 비밀 표식을 섞어 공개 메시지와 깨우기 입력을 본다. T4 ①⑤ `delegation_waits_then_wakes_pg`는 첫 답 뒤 작업이 남은 경우, 후속 완료와 명시적 false를 실제 입력 경계로 비교한다. 현재 첫 영수증 종결과 기본 무통지가 실패해야 한다.
- T5 ①④ `retry_original_once_pg`는 실제 만료·오류 카드의 원문, 권한 거절과 동시 클릭을 확인한다. T6 ⑥은 시험 서버의 서브에이전트·경보 화면 확인이다. 현재 T5는 원문 재전송 단추가 없어 실패해야 한다. 기존 시험 모듈을 넓히고 내부 필드·문자열 고정 시험은 만들지 않는다. 시험이 직접 영수증을 쓰거나 지우지 않는다.
- 시험 서버에서는 출력 사이에 10초 미만의 연속 변경과 바로 뒤의 종결을 넣어 편집 시각·최종 내용·무출력 구간을 대조한다. Herdr·tmux, 일반 채널·스레드, 화면·공식 통신에서 위 표의 사진과 전달 수를 기록한다. 배포 뒤 실제 두 맥의 교차 방향마다 마지막 출력 시각과 Discord 편집 시각 차이, 운영 재시작과 이동, 세 종류 요청자의 자발적 답을 다시 확인한다. 이 설계 단계에서 수행한 실측은 없다.

## 서버가 Discord에 올리는 글 전수표

기준은 main `ffe056787a`다. #12520이 수정한 파일은 `b9a38b89dc` 기준이다. 경로 앞은 기본 `src/services/discord/`, S는 `src/services/`, R은 `src/server/`다. 쉼표로 묶은 줄은 같은 파일이다.
채널·스레드·포럼·개인 응답을 만드는 곳부터 HTTP 전송, 작성기, outbox까지 대조했다. 같은 글의 재시도와 편집은 한 행에 묶었다. #12520에서 바꾼 상태·도움말·노드·대기열 조회와 인계 표시 등은 뺐다. 반응만 붙이는 동작, 화면 입력, CLI 단독 전송, 시험용 글은 제외했다.

|글을 올리는 자리|지금 모양|바꿈 또는 둠|이유|
|---|---|---|---|
|delegation_card.rs:44,58|보냄·접수·번호와 상태·중단|바꿈|접수부터 하나의 진행 카드로 쓴다|
|S/agents/delegation.rs:1003,1329|결과 본문 또는 보고자 안내|바꿈|답과 링크를 접수 카드에 덮어쓴다|
|S/agents/delegation.rs:370,374,1045,1200|이관 보류·확인 기한 경과|바꿈|기존 위임에 사유를 붙여 잘못된 재위임을 막는다|
|subagent_card.rs:362,378,759,890 · status_panel_orphan_store.rs:489|제목·작은 상태 글·연결 단추와 복구 편집|바꿈|위임과 모양을 통일하고 연결과 복구를 보존한다|
|subagent_card.rs:129,148|연결 스레드의 출력과 도구 줄|둠|원문 흐름과 도구별 편집 대상이다|
|task_notification_delivery/card_render.rs:36,55 · task_notification_delivery/inline_delivery.rs:95,108,126 · tui_prompt_relay/codex_idle_rollout.rs:102|백그라운드 결과·모니터 횟수 글|바꿈|작업 결과는 같은 틀로 표시하고 기존 메시지별 갱신을 유지한다|
|task_notification_delivery/footer_only_marker.rs:37 · tui_prompt_relay/task_notification_prompt.rs:43|끝줄로 처리하는 작업 알림 기록|둠|본문과 중복되는 카드 생성을 막는다|
|catch_up/recovery.rs:166 · catch_up/restart_notice.rs:14 · catch_up/api.rs:145|24시간 지난 미실행 글에 답글|바꿈|원문 하나를 확인해 다시 보낼 수 있다|
|S/turn_summary_line.rs:174,177 · S/turn_summary_line/provider_error_presentation.rs:41,72 · S/tui_o/writer/turn_summary.rs:441,590 · agy_delivery/live.rs:697,744|AI 오류 글 또는 끝줄 안의 오류·한도·재개 시각|바꿈|오류 부분만 조치 카드로 분리하고 재전송 여부를 표시한다|
|outbound/o_writer_io.rs:269,280 · chat_cards.rs:275,321|Claude 모델 오류의 이어서 하기|바꿈|원래 요청 재전송과 일반 이어가기를 구분한다|
|agy_delivery/autonomous/screens.rs:114 · outbound/o_writer_io/agy/recovery.rs:26|화면 agy가 권한 또는 답 대기|바꿈|터미널에서 응답해야 한다는 조치를 알린다|
|router/message_handler/intake_turn/replay_start.rs:134,166|결과 없이 정리된 입력의 재실행 생략|바꿈|실행 여부가 불확실해 자동 재전송하지 않는다|
|turn_presence/supervisor.rs:653,660,838,846,980|진행 표시 중지·대기열 정체|바꿈|실제 중단과 관측 불가를 구별한다|
|S/tui_o/writer/deliver.rs:682,873 · agy_delivery/live.rs:990 · agy_delivery/replay.rs:380,392|일반 답·생각·도구 한 줄·끝줄|둠|순서와 원문, 기존 편집 및 수신 확인을 유지한다|
|S/agy_acp/relay/output.rs:392,623,814 · agy_delivery/live.rs:635,643,703,990|할 일 진행, 답 길이 한도, 압축 완료, 함께 끝난 작업|둠|도구 활동·본문 끝·명령 확인의 일부라 원래 순서와 편집 단위를 유지한다|
|S/agy_acp/relay/recorded_turn.rs:1074,1094,1100 · agy_delivery/live.rs:674|화면 agy 중단 미확인·기록 중단·창 종료|바꿈|중단 여부와 누락 가능성을 오류 카드에 한 번만 싣는다|
|outbound/o_writer_io.rs:378 · outbound/o_writer_io/agy.rs:115 · outbound/o_writer_repost_io.rs:343|첨부·보관한 출력 재게시|둠|파일과 원래 출력이 전달 대상이다|
|S/tui_o/writer/input_notices.rs:133 · tui_prompt_relay/synthetic_start_wiring.rs:93,151 · tui_prompt_relay/notice_gateway.rs:10|직접 입력·추가 입력·주입 표시|둠|어느 입력에 답했는지 알려 주는 짧은 대화 기록이다|
|R/routes/imessage_input_notice.rs:88,97|외부에서 받은 입력 사본|둠|사용자가 쓴 원문이다|
|router/message_handler/intake_turn.rs:347 · router/message_handler/intake_turn/host_refusal.rs:75|작업 폴더 없음·세션 시작 거부|바꿈|원인과 설정 조치를 구분한다|
|router/message_handler/attachments.rs:62,68,82,88 · outbound/channel.rs:295|업로드 실패 또는 저장 위치와 크기|실패 바꿈, 성공 둠|실패에만 재첨부 안내가 필요하다|
|router/message_handler/pre_admission_control.rs:98,107 · tui_prompt_relay.rs:185|로컬·미지원 명령 안내|둠|입력 명령에 대한 짧은 교정이다|
|router/intake_gate.rs:41 · router/intake_gate/busy_inject.rs:189 · router/intake_gate/remote_agent.rs:99|저장 오류·추가 입력 또는 접수 미확인|바꿈|중복 위험이 있어 확인 필요를 표시한다|
|router/intake_dispatch/notice.rs:69,89,148,184 · router/intake_dispatch/boot_custody.rs:424|시작·전달·첨부 보류 또는 거부|바꿈|자동 처리와 사용자가 조치할 경우를 구분한다|
|outbound/reaction_control.rs:50 · turn_finalizer/native_effects.rs:552|반응 실패 시 접수 대체 글·철회 확인|둠|한 줄의 원문별 수신 확인이다|
|router/enqueue_loss.rs:62 · queue_overflow_dlq.rs:51 · router/message_handler/provider_dispatch/start_failure.rs:209|큐 저장 실패·용량 초과·복구 실패|바꿈|입력 유실 가능성과 조치를 눈에 띄게 한다|
|queue_io/input_owner/ingress.rs:319 · queue_io/input_owner/delay_notice.rs:64,79,123|보관·지연·전달 완료 글|바꿈|같은 원문에서 기다림이 끝났는지 보인다|
|queue_io/retained_notice.rs:24,141,153,164|보관 사유·프로세스 종료·시작 미확인|바꿈|미전달 확정과 불확실을 구분한다|
|turn_finalizer/active_supply.rs:220,251 · S/message_outbox/recovery_refusal.rs:21 · S/message_outbox/forward_exhausted.rs:17|세션 이전·복구·다른 노드 전달 실패|바꿈|입력별 복구 조치와 중복 위험을 보인다|
|S/cluster/intake_router_hook/owner_record/plan.rs:133,268,366 · S/cluster/intake_router_hook/owner_record/event.rs:173|연결 대기·배정 보류·해제 안내|바꿈|처리 대상과 다음 행동을 구분한다|
|S/cluster/intake_router_hook/owner_record/fallback/notice.rs:61,66,71 · R/outbox_actionable_delivery/routing_notice.rs:45|담당 컴퓨터 전환·복귀|둠|새 대화가 시작되는 지점에 한 줄이면 충분하다|
|S/remote_agent_mailbox/store.rs:239,270,275,280 · outbound/send_gate.rs:105|외부 에이전트 답과 만료·접수 실패|답 둠, 실패 바꿈|일반 답은 보존하고 재시도가 위험한 경우를 알린다|
|S/claude/fresh_notice.rs:70,104 · R/routes/agents_turn_target/rotation.rs:81|이어받기 실패·새 세션 전환·인계 보관|바꿈|이전 맥락이 사라졌는지 분명히 한다|
|S/tui_o/alarm.rs:405,444|출력 게시 중단·게시 확인 불가|바꿈|손실과 전송 미확인을 구분한다|
|S/project_engine/planner.rs:356,366|자율 프로젝트 전체 완료와 마지막 일감|바꿈|프로젝트명과 끝난 일을 분리하고 내부 ID를 숨긴다|
|S/project_engine/triage.rs:116 · S/project_engine/decision.rs:362,370|자율 프로젝트 진행 문제와 점검 요청|바꿈|어느 일감이 막혔는지와 필요한 조치를 보인다|
|decisions/project.rs:42,241,351 · decisions/publication.rs:140,188,380,529|자율 프로젝트 및 일반 결정 포럼 질문·첨부·선택·종결|둠|이미 선택 카드이며 결정 기록과 연동된다|
|decisions/followup.rs:77,181,253,305,379,555,581|미답·의견 전달·파일 제외·결론·장기 미처리|장기 미처리 바꿈, 나머지 둠|지연 경보를 구분하고 결정 스레드의 짧은 대화와 지정 멘션을 보존한다|
|S/routines/channel_input.rs:174,192,231 · health/routine_delivery.rs:137,139|루틴 시작·프롬프트·감지 카드|둠|시작 표지와 원문이고 감지는 이미 카드다|
|S/routines/discord_log.rs:185,528,546 · S/routines/discord_log/presentation.rs:73 · S/routines/discord_log/failure_alert.rs:97|루틴 변경 이력·일시정지·실패·연속 실패|경보 바꿈, 이력 둠|조치할 경보만 구별하고 반복 이력은 짧게 남긴다|
|S/issue_announcements.rs:85,220,364,383,424,436|이슈 생성과 완료를 한 글에 편집|바꿈|제목·담당·소요 시간·링크가 있는 상태 보고다|
|R/routes/desktop_handoff/card.rs:56,87,150|화면 준비·시청 링크·기한·종료|바꿈|같은 글에 링크 수명과 닫힘을 표시한다|
|chat_cards.rs:143,154,699,748 · session_choice.rs:722 · safety_refusal_card.rs:62|요청한 UI·차트·질문·권한·안전 거부|둠|이미 조작 가능한 카드다|
|user_pairing.rs:97,146|기기 확인 숫자·승인과 거절|둠|이미 확인 단추가 있는 보안 절차다|
|health/channel_clear.rs:176 · commands/control/provider_reset.rs:85,100 · outbound/channel.rs:279 · commands/effort_restart/notice.rs:17|초기화 결과·설정 적용 시점·작업 중단|중단 바꿈, 나머지 둠|작업 중단에는 자동 재개 여부를 보이고 나머지는 명령 확인이다|
|commands/text_commands.rs:36,47,52,60,69,83,102,106,162,173,215 · commands/text_commands/native_stop.rs:33 · commands/restart.rs:70,97,142|정지·초기화·재시작 답글|둠|명령 한 건의 짧은 성공 또는 거절이다|
|commands/fast_mode.rs:45 · commands/tuimode.rs:52 · commands/tui_passthrough.rs:49,81,103,146 · commands/session.rs:49|설정·터미널 명령·이어받기 응답|둠|명령 확인 한 줄과 기존 응답 범위를 유지한다|
|commands/skill.rs:111,139,172,212 · commands/tool_call.rs:116 · commands/system_prompt.rs:107,131,135,160 · commands/usage_footer.rs:33|실행 거절·호출 결과·프롬프트·개인 설정 안내|둠|호출자에게 돌려줄 원문·파일·단문이다|
|commands/sidecar.rs:21,31 · sidecar_interaction.rs:499,565|기기 선택과 연결 결과|둠|이미 메뉴가 있는 조작 화면이다|
|runtime_bootstrap/gateway_runtime.rs:388,491 · picker_components.rs:22,38 · delegation_card.rs:119 · safety_refusal.rs:33 · decisions/discussion.rs:56|권한·만료·오류 또는 단추 응답|둠|누른 사람에게만 보이는 확인이다|
|outbound/send_api.rs:64 · outbound/send_to_agent.rs:72 · outbound/manual_delivery.rs:415,433,436 · R/outbox_actionable_delivery.rs:212|API·중계로 받은 글과 긴 첨부|둠|서버가 내용을 정하지 않는 전달물이다|
