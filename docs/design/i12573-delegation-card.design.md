# #12573 위임 한 건을 끝까지 한 카드에서 보기
위임을 부탁한 채널이나 스레드에서 한 장으로 진행을 보고, 끝나면 같은 세션이 결과를 받아 대화를 잇는다. 줄 번호는 origin/main `63101cf089` 기준이다. #12520의 카드 조립·관찰 변경은 병합 뒤 재사용한다. #11788과 독립이며 호스트 이름으로 분기하지 않는다.
아래에서 D는 `src/services/discord/`, S는 `src/services/`, R은 `src/server/`, A는 `src/services/agents/delegation.rs`다. 줄 번호는 변경 전 기준이다. 시험은 구현 계획이다. Y는 scripts/e2e, M은 그 아래 tui_relay, O는 S/cluster/intake_router_hook/owner_record다.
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
|1|R/routes/agents.rs:788 · D/delegation_card.rs:13,30 · A:1329|T1에서 접수와 끝의 메시지 ID가 같고 새 결과 글 0개, 실물 전후 사진|
|2|D/a2ui/render.rs:32,40 · A:893,930|T1·T2에서 수명별 본문·시각·단추와 색 확인, 상태 클릭 0회|
|3|D/turn_finalizer/live_turn.rs:379 · D/agy_delivery/producer.rs:1507 · A:1373|T1 및 양방향 맥 실측에서 마지막 출력부터 같은 글의 두 줄 변경까지 각각 15초 이내|
|4|A:487,960,1339 · S/agents/input_result.rs:256|T3에서 옆 대화·비밀 표식이 카드와 깨우기 입력에 0건|
|5|A:672,699,1238 · R/worker_registry/registry.rs:261|T2와 재시작 실측에서 진행 재개, 끝난 글과 알림 수 불변|
|6|D/pg_wakeup.rs:55 · A:1383|T1에서 무출력·같은 본문이면 편집 0회, 추가 주기 작업 0개, 연속 편집 간격 10초 이상|
|7|D/subagent_card.rs:362,707,720 · D/status_panel_orphan_store.rs:489|T6에서 시작·대기·끝 사진, 연결과 복구 후 같은 모양|
|8|D/catch_up/recovery.rs:166 · S/turn_summary_line/provider_error_presentation.rs:41 · D/chat_cards.rs:330|T5와 두 종류 각 1회 실측, 한 번 누르면 원문 하나, 재클릭 시 추가 입력 0개|
|9|아래 전수표의 각 생산자와 R/outbox_actionable_delivery.rs:123|T6와 게시 경로 대조, 글로 유지한 각 행의 근거 검토|
|10|A:1027,1064 · R/routes/agents_turn_target.rs:380|T2·T4와 cc·cdx·agy에서 각 1회, 원 채널의 자발적 답과 결과 전달 확인|
|11|D/turn_finalizer/native_effects.rs:465 · D/agy_delivery/replay.rs:395 · D/turn_finalizer/transcript_lines/native_codex.rs:52|T4와 실물에서 같은 턴의 미결 번호가 있으면 마지막 완료까지 0회, 없으면 첫 답에 1회, 별도 후속 답마다 1회|
|12|A:966–1035 · D/delegation_card.rs:43–67|구현 PR에서 아래 삭제 내역과 `pr_cap_prod.py`의 제품 추가·삭제·순증 실측 대조|
## 두 가지 카드
- 진행 카드는 `### <맡긴 일>` 아래에 `<맡긴 쪽> → <맡은 쪽>`, `**작업 중** · <t:…:R> 시작`, 인용 두 줄, `작업 보기` 링크와 빨간 `중단`을 둔다. 대기는 접수 시각, 작업과 기다림은 첫 시작 시각이 기준이다. 제목은 원래 부탁의 첫 줄(A:948), 양쪽은 표시 이름과 채널로 쓴다.
- 끝나면 `**끝남** · 3분 44초`처럼 첫 시작부터 최종 확인까지의 고정 시간을 쓴다(시작 전 취소는 접수부터). 인용을 최종 답 앞 두 줄로 바꾸고 단추는 `전체 답 보기`만 남긴다. 대기 회색, 작업 파랑, 기다림 주황, 끝 초록, 실패 빨강, 중단 진회색이다. 실패·중단은 안전한 사유와 가능한 조치를 보인다.
- 안내 카드는 짧은 명사 제목, 무슨 일인지, 할 일, 단추 하나만 둔다. 두 틀 모두 전수표의 쉬운 해요체 문장을 쓰고 할 일이 없으면 없다고 적는다. 이모지·내부 이름·원시 오류·내부 번호는 숨긴다. 대안 중 하나만 출력한다. D/a2ui/render.rs:32,40의 container·accent와 #12520의 행 조립을 두 틀이 공유한다. 주소·수명은 DB에 둔다. 멘션·마크다운 제어는 차단한다.
- 작업 링크는 실제 작업 채널이나 스레드로 간다. 최종 답 링크는 S/tui_o/writer/deliver.rs:927의 Posted 또는 D/agy_delivery/replay.rs:377,395의 본문 수신증에서 같은 실행의 최종 답 첫 조각을 골라 guild·실제 목적지·메시지로 만든다. 끝줄, 가상 입력 번호, 최신 채널 글은 쓰지 않는다. 수신증이 늦으면 작업 링크를 유지하다 확인 때 교체한다. 답이 없으면 사유와 작업 링크만 둔다.
- D/subagent_card.rs:368,652,759와 D/status_panel_orphan_store.rs:489는 연결·사용량·출력 스레드를 보존해 진행 카드로 복구한다. 백그라운드 결과와 감시 횟수도 이 틀을 쓴다. 안내 링크는 권한이 있는 원글·기록·일감으로 연결한다. 재전송 불가면 이유와 ‘원문 보기’, 원문이나 대상이 없으면 ‘대화 보기’만 둔다. 화면 공유 종료 때 시청 링크를 제거한다.
## 접수와 컴퓨터 사이의 전달
1. R/routes/agents.rs:619,651,703,715에서 원래 요청을 확정한다. 같은 에이전트의 새 스레드(D/agent_handoff/thread_worker.rs:57–98)와 일반 위임(D/agent_handoff.rs:362,425,434)이 A:672의 같은 기록을 쓴다. 키는 A:487의 reference다. 서버 발급 키는 원본이고 호출자 발급 키는 `dlg:ref:`와 해시다. 후자는 A:521,609의 경로와 원본을 함께 검증한다.
2. audit_logs의 첫 delegation_target 행(A:255,672)의 detail에 기존 terms와 함께 버전, 원 요청 채널·부모·provider·세션·양쪽 신원, 작업 목적지, 가린 제목, 깨우기 의도와 카드 상태를 둔다. 카드 상태에는 발신 봇·서버·메시지 ID, 실행·후속 키, 출처 위치, 미결 작업, 시각, 두 줄, 링크, 저장한 판과 마지막으로 표시한 판의 번호·편집 시각을 둔다. 별도 원장·열 없이 아래 부분 인덱스만 더한다. A:699는 발급 경로에 따라 ID가 빠지므로 두 경우 모두 첫 행만 갱신한다. 깨우기 결과는 기존 delegation_wake만 읽는다. 기존 kv_meta 경로의 ID는 이전할 때 한 번 받아온다.
3. R/routes/agents.rs:651의 호출자 ID별 접수 잠금을 서버 발급에도 넓힌다. 일반 경로도 스레드처럼 대상·경로·입력 예약 번호를 시작 전 확정한다(현재 R/routes/agents.rs:761,765는 시작 뒤다). 접수 응답이나 같은 실행 증거로 활성화한 뒤 R/routes/agents.rs:788의 게시 전에 :803의 잠금을 놓는다. 재시도는 최초 조건·대상과 D/health/headless_turn.rs:139의 접수를 먼저 대조한다. 거절 확정만 준비를 폐기하고 불명은 보류한다.
4. D/delegation_card.rs:13,30,57에서 요청 채널 소유자가 아래 절차로 접수 한 장을 게시한다. 다른 노드는 게시 의도만 남기고 accept_card에 대기를 반환한다. ID가 있으면 편집한다. 최초 생성은 고정 nonce·enforce_nonce와 중단 단추를 쓴다. 이미 종결됐으면 단추를 비활성화한다. 전송 뒤 장애는 D/task_notification_delivery/gateway.rs:121을 확장해 원래 봇·채널·접수 구간·단추 reference가 맞는 한 건에서만 ID를 회수한다. 빈 본문 해시로 찾거나 불명인 채 재게시하지 않는다.
5. 작업 노드는 출력 경계에서 검증한 변경만 첫 행에 반영한다. 접수·출력·정산·이관·깨우기 변화와 같은 트랜잭션에서 기존 adk_delegation_result를 본문 없이 깨운다. migrations/postgres/0238_delegation_result_pg_wakeup.sql:8,14의 종결·경로 삽입 알림은 유지한다. migrations/postgres/20261222183800_projects.sql:101의 프로젝트 알림은 출력마다 보내지 않는다.
6. R/worker_registry.rs:191,261–265의 DelegationResultCards는 현재 LeaderOnly다. 같은 등록의 범위를 WorkerLocal로 바꿔 R/worker_registry/registry.rs:119,261,268,430,436에서 리더 대기와 실행 전용 노드 제외를 벗어난다. 모든 노드가 시작·재연결 때 복구하고 D/pg_wakeup.rs:55,56,195의 DelegationResult와 OwnerControl을 합쳐 듣는다. migrations/postgres/0240_owner_control_pg_wakeup.sql:38–41의 소유 변경 때도 즉시 다시 고른다.
7. R/mod.rs:143,163의 등록부에 전달된 HealthRegistry를 쓴다. D/runtime_bootstrap.rs:340,363–373은 실행 전용 노드에도 토큰을 캐시하고 D/health.rs:213에 worker를 등록한다. D/health/unbound_owners.rs:6의 목록과 D/outbound/send_gate.rs:123,141,491에서 원 봇 ID와 채널을 대조한다. D/outbound/bot_http.rs:230,238은 게이트웨이 문맥 없이도 REST를 만든다. 최초 생성은 provider_http로 바인딩을 확인하고 편집은 resolve_original_bot_http로 발신자를 고정한다. 요청 provider·실제 채널의 활성 소유자만 처리한다. R/routes/agents_turn_deliver/card.rs:26,56의 배치 판정과 단독 실행의 유일한 바인딩을 쓰고, 모호하거나 봇이 다르면 보류한다.
8. 예약은 O/output.rs:140,156의 소유 세대와 위임 행을 잠깐 잠그고 판·원 봇·시도 번호·DB 시각을 기록해 커밋한다. 잠금 없이 D/http.rs:350,394를 호출한다. 마침은 다시 짧게 잠가 같은 시도 번호와 세대일 때만 성공한 판과 DB 시각을 적는다. 그 사이 생긴 새 판은 남겨 둔다. 전송 중 이동해도 새 소유자가 병렬 편집하지 않는다. 옛 응답은 수신증으로만 남기고 새 소유자가 실제 메시지를 대조한다. 장애로 시도가 남으면 기존 요청 종료 확인 뒤 대조한다. 불명인 동안 중복 생성·편집하지 않는다.
9. 모든 간격은 DB clock_timestamp() 기준이다. 예약에서 직전 편집의 DB 시각에 10초를 더해 최초 허용 시각을 정하고 A:1396의 기존 대기를 최초 허용 시각까지 당긴다. 변경이 몰리면 최신 판만 보내고 종결·E10도 간격을 지킨다. 같은 내용이면 편집을 생략한다. 관측·기록 2초, 합치기 10초, 전송 3초가 평시 목표다. 다른 키의 지연은 분리한다. D/pg_wakeup.rs:11의 60초 복구 외 새 주기 조회는 없다. 장애 중 15초는 보장하지 못한다. A:1145,1238,1373의 전체 후보 재조회 대신 변경은 migrations/postgres/0023_analytics_indices.sql:31의 종류·키로, 복구는 미표시·미통지·다음 기한이 있는 위임만 대상으로 한 부분 인덱스(예정 시각·id)로 찾는다. 현 소유·시각을 LIMIT 전에 걸러 예정 시각·id 순으로 A:32의 32건씩 비운다. 입력 없는 실행도 영수증 확정 때 해당 위임 키를 표시 대상으로 넣는다. 종결 후에는 미처리분이 없으면 인덱스에서 빠진다.
## 어떤 출력을 실을 수 있는가
- D/router/message_handler/headless_turn.rs:476과 S/agents/origin_metadata.rs:20의 원본·reference 쌍을 예약한 실행과 대조한다. 호출자 ID 단독, 위조된 reference, 다른 provider나 에이전트·채널, 같은 채널의 다른 세션·실행은 탈락한다. A:1339의 agent 일치만으로 통과시키지 않는다. 부모는 권한 판정에만 쓰고 실제 thread ID를 비교한다. D/agy_delivery/projection.rs:260,299,302의 논리 채널과 실제 목적지가 다르면 실행 키의 목적지와 검증한 부모를 각각 맞춘다.
- Claude·Codex 화면 모드는 D/turn_finalizer/active_supply.rs:1300 → D/turn_finalizer/live_turn.rs:97,161,178,188,258,330,379에서 해당 AttemptId의 owning_episode와 실행 문맥(D/turn_finalizer/execution_context.rs:133), 원본 구간이 유효할 때 RunFold.answer(D/turn_finalizer/native_completion.rs:276)를 쓴다. 맡은 채널에 사람 글이 끼거나 원문이 섞인 실행은 오염 표시를 저장해 인용을 지운다. 최종 답·링크·깨우기 본문에서도 제외하고 안전한 사유만 알린다. 공식 통신·재생도 같다. 출처 교체나 읽기 실패 때 구간을 닫는다.
- 공식 통신과 agy 화면은 D/router/message_handler/intake_turn/agy_recorded.rs:395 → D/agy_delivery/producer.rs:930,1507 또는 D/agy_delivery/recovery.rs:553에서 실행 nonce·TurnKey·입력 묶음을 확인한다. #12520의 인계 표제와 사용자 제공 metadata는 귀속 증거로 쓰지 않는다. 이미 공개 가능한 답 본문만 취한다. S/agy_acp/relay/output.rs:374,546,745의 답과 생각·도구를 분리하고, 화면의 입력 표시·시스템 안내도 제외한다.
- 제목·두 줄·마지막 답·작업 결과·깨우기 모두 원래 실행의 조각을 합친 뒤 src/domain/tool_summary.rs:481–488,507의 safe_section으로 주소·자격·토큰과 등록된 비밀값을 먼저 가린다. src/utils/redact.rs:105의 기존 개인키 경계 판정을 공유해 END가 없으면 BEGIN 줄부터 끝까지 숨긴다. 새 탐지식은 없다. 읽기 시작 위치가 불명확하거나 가림이 거절되면 인용을 비운다. 저장·줄 선택·A:960의 길이 제한은 그 뒤다. 진행 중은 마지막 두 줄, 끝은 S/agents/input_result.rs:235,256,324의 검증된 답 앞 두 줄이다.
- 종료 전 작업 증거와 마지막 위치를 먼저 저장한다. D/turn_finalizer/native_effects.rs:488에서 영수증이 :503의 본문보다 앞설 수 있어 S/agents/input_result.rs:317–324의 기록 유예를 지킨다. D/agy_delivery/replay.rs:395,412에서도 정산 전에 증거를 반영한다. 재생은 같은 실행의 위치 이하를 무시하고 후속 실행으로 넘어갈 때만 위치를 새로 매긴다.
## 답이 끝난 뒤 남은 일
답의 귀속과 성공을 먼저 확인한다. 모든 방식에서 **그 턴에 시작한 것이 증명되고 완료를 연결할 수 있는 작업 번호**만 집합에 넣는다. 완료한 번호를 빼고 하나라도 남으면 E4, 비었으면 E7이다. 세션 전체의 모름·활동 표시, 불완전한 관측, 추적할 수 없는 방식은 첫 성공 답을 막지 않는다.

|공급자|이미 아는 사실과 한계|위임에 반영할 증거|
|---|---|---|
|Claude 화면|S/claude_tui/activity/background.rs:36,67,146,214,293은 턴·도구별 자식과 Clear/ChildPending/Unknown을 안다. S/claude_tui/activity/mod.rs:554는 불완전한 관측을 거른다.|해당 턴·도구의 자식 번호와 정식 완료·중지, 자식 종료만 맞춘다. 세션 전체의 Clear나 Unknown을 가져오지 않는다.|
|Codex 화면|D/turn_finalizer/transcript_lines/native_codex.rs:52,74,144,174,189는 task_complete 뒤의 명령 완료와 turn_id·item ID, 답을 읽을 수 있다. 열린 작업 전수는 모른다.|D/turn_finalizer/transcript_lines/native_codex.rs:12의 완료 값에 :58의 turn_id도 전달해 출처·턴·작업 번호를 모두 맞춘다. 남았다는 증거가 있으면 E4, 없으면 관측이 불완전해도 유효한 성공 답은 E7로 즉시 끝내고 깨운다. 늦은 후속 답은 E10이다.|
|공식 통신 공통|S/agy_acp/relay/output.rs:385,515,534,763은 열린 도구를 추적하고 이월한다. S/agy_acp/relay/idle.rs:184,203,223,291은 세션 단위다. S/agy_acp/dialect.rs:252,269의 async_task는 Claude만 지원하고 Codex idle은 답 경계다.|같은 실행의 toolCallId와 지원되는 asyncTaskId만 센다. 분리 작업의 열린 번호와 종료를 맞출 수 없으면 첫 답으로 끝낸다. S/agy_acp/relay/recorded_output.rs:441,1037의 parent→next를 보존한다.|
|agy 화면|S/agy_acp/relay/recorded_turn.rs:650,663,678,1087은 run_command의 task를 본다. :923–931은 다음 행이 PLANNER_RESPONSE일 때만 후속으로 묶어 연속 SYSTEM 중 앞의 완료를 버릴 수 있다.|필터보다 앞에서 같은 실행·대화의 확인된 번호별 완료를 모두 모아 읽은 위치와 함께 저장한다. 같은 step은 재생하지 않는다. 이 경계에서 추적할 수 없는 종류는 첫 답으로 끝낸다. D/agy_delivery/producer.rs:1487의 background_ready는 생각 번역용이다.|

E4는 첫 답과 남은 번호를 함께 보관한다. 마지막 작업이 끝나면 후속 답을 기다리지 않고 첫 답과 가린 작업 결과로 E5에서 닫고 한 번 깨운다. 실패·중단은 E8·E9를 따른다. Codex 화면 D/tui_prompt_relay/codex_idle_rollout.rs:80,95,102는 지금 카드만 올린다. 카드 전송 전에 완료 번호와 결과를 위임에도 반영한다. 카드 재시도·재시작은 완료를 중복 반영하지 않는다.
E6은 기다리던 중에 이미 연결된 후속 답이 시작된 경우다. 부모 작업의 완료가 가리키는 답이나 명시적 parent→next만 받는다. D/agy_delivery/autonomous.rs:335,357의 빈 입력 목록만으로 연결하지 않는다. S/agy_acp/relay/recorded_output.rs:935,1001과 화면 경계에서 출처를 확인한다. 첫 영수증을 보존하고 남은 번호도 이월한다. 이미 시작된 답은 그 종료에서 정산한다.
E10은 끝난 후 원래 위임에 연결된 별도 최종 답이 도착한 경우다. Codex 화면에서는 D/tui_prompt_relay/codex_idle_rollout.rs:60,80의 기존 읽기로 원래 출처·세션·turn_id의 닫힘 위치 뒤부터 다음 사람 입력 전까지 새 최종 답이나 명시적으로 연결된 후속 실행을 확인한다. 같은 카드에 다시 쓰고 그 답만 한 번 더 알린다. 부모가 여럿이거나 근거 없는 다음 답, 단순 명령 출력, 편집·재생은 제외한다.
## 상태 차트와 전이 진입점
[AgyAcpScreen](../statecharts/i11415/AgyAcpScreen.chart.mmd#L13) 13–14,17,26,38행의 위임 분기 수정안이다. Following의 작업 ID를 모아 Ready→Settled에서 E4·E7을 나누고 마지막 완료는 E5, Settled→Awaiting은 E6, Stopping→Cancelled는 E9로 잇는다. [ModeInputs](../statecharts/i8834/ModeInputs.chart.mmd#L30) 30–35행의 실행 시작·답변 완료에도 적용한다.
```mermaid
flowchart LR
    start((접수)) -->|E1| Q[대기] -->|E2| R[작업 중] -->|E7| F[끝남]
    R -->|E3| R
    R -->|E4| W[기다리는 중] -->|E6| R
    W -->|E5| F
    Q & R & W -->|E8| X[실패]
    Q & R & W -->|E9| C[중단]
    F -->|E10| F
```
|전이|입력과 코드 좌표|효과|
|---|---|---|
|E1|R/routes/agents.rs:569,715,788 → D/agent_handoff.rs:425 또는 D/agent_handoff/thread_worker.rs:62,90|수락하면 한 장을 보인다. 이미 시작·종결했다면 ID 확보 직후 최신 판으로 고친다|
|E2|D/router/message_handler/headless_turn.rs:476 → D/turn_finalizer/live_turn.rs:178 또는 D/agy_delivery/producer.rs:950|예약한 실행과 일치할 때 첫 시작 시각을 고정한다|
|E3|D/turn_finalizer/live_turn.rs:379 · D/agy_delivery/producer.rs:1507 · D/agy_delivery/recovery.rs:553|같은 실행의 답이 바뀌면 두 줄을 교체한다|
|E4|D/turn_finalizer/native_effects.rs:465 · D/agy_delivery/replay.rs:395 · A:1314|이 턴에서 열린 작업 번호가 확인된 경우만 기다린다|
|E5|S/claude_tui/activity/background.rs:214 · D/tui_prompt_relay/codex_idle_rollout.rs:95 · S/agy_acp/relay/idle.rs:203,223 · S/agy_acp/relay/recorded_turn.rs:678|각 번호가 처음 닫힐 때만 반영한다. 마지막 번호가 닫히면 첫 답과 결과로 끝내고 한 번 알린다|
|E6|D/turn_finalizer/active_supply.rs:1486과 D/turn_finalizer/native_completion.rs:303(Claude) · 별도 후속 실행이 시작된 E2(Codex) · D/agy_delivery/autonomous.rs:304,335 및 D/agy_delivery/autonomous/screens.rs:152,156 · S/agy_acp/relay/recorded_output.rs:458|연결을 확인한 다음 답이 시작되면 작업 중으로 돌아간다. 답이 끝나면 E4 또는 E7로 간다|
|E7|A:1238,1314 · S/agents/input_result.rs:369–379|이 턴의 미결 번호가 없으면 첫 성공 답으로 끝내고 한 번 깨운다|
|E8|S/queue/cancel_effects.rs:406,442 · D/turn_finalizer/native_effects.rs:257,488 · D/agy_delivery/live.rs:674 · D/agy_delivery/projection.rs:300|실패·빈 답·부분 결과는 사유를 구별해 실패로 알린다. 취소가 확인되면 E9를 우선한다. retained는 ‘실행하지 않고 보관’을 명시한다. 기록 불일치는 공개를 보류한다|
|E9|D/delegation_card.rs:70 → A:830,418 · S/automation/stop.rs:68 · R/routes/queue_api.rs:135 · E8의 영수증 경계|시작 전 취소나 실행 중단 확정 때만 중단으로 알린다. 남아 있을 수 있는 자식은 따로 표시한다|
|E10|D/tui_prompt_relay/codex_idle_rollout.rs:60,95 → D/turn_finalizer/transcript_lines/native_codex.rs:52,174,189 · A:1064,1238|Codex 화면 등에서 귀속을 검증한 늦은 답이 끝나면 같은 카드의 인용·시각·링크를 교체하고 그 답에 대해 한 번 더 알린다|
|상태 유지|A:343,1145,1373 · R/worker_registry/registry.rs:261|이관 보류·기한은 같은 카드에 덧붙인다. 실패·중단은 종결이다. 끝남은 E10 이외에는 다른 답을 받지 않는다|
## 보고 방식과 복구
- 현재 A:52,1321은 ServerCard가 기본이고 Secretary만 깨운다. 위임에서는 `report_by` 선택을 없앤다. 누락과 `expect_reply:true`는 깨우고, 명시한 `false`만 깨우지 않는다. A:119에서 워커 직접 회신용 false로 바뀌기 **전**의 값을 A:69에 저장한다. 위임은 D/agent_handoff.rs:165–180의 일반 회신 문구를 ‘이 실행에 최종 답을 남기고 별도 전송하지 말 것’으로 교체한다. 일반 handoff의 회신 계약은 유지한다.
- A:50–66,76,88,93,113,119–126,1003–1035,1319–1329의 세 보고자와 충돌 검사, R/routes/agents.rs:79,622의 선택, D/agent_handoff.rs:370 및 D/agent_handoff/thread_worker.rs:34의 분기를 정리한다. 옛 세 값은 입력에서만 흡수한다. 발급 검증 A:473을 Stop으로 바꾼다. A:27,743,789의 옛 태그 판독만 이미 올라간 단추를 구별하기 위해 남긴다. A:750,849–852의 상태 단추 생성·문장 응답을 없애고 소유자·채널을 확인해 같은 메시지에 새 진행 카드로 답한다. 중단 권한 검사는 A:836,853에 남긴다.
- prompts/secretary-delegation.md:5–6, docs/data/api-endpoints.json:1574,1580,1627,1657,1670, R/worker_registry.rs:263과 S/agents/delegation_tests.rs:697,844,885,943,1027,1169, D/prompt_builder/dispatch_contract_tests.rs:168, D/agent_handoff/accepted_tests.rs:107,117,130 및 D/tui_prompt_relay/relay_e2e/discord_mock.rs:736을 새 계약에 맞춘다.
- A:1064,1103,1197,1323의 기한 확인과 결과 보고는 현재 같은 wake_requester를 쓴다. ServerCard 결과는 지금 게시만 하며 기한 깨우기는 같은 길을 탄다. R/routes/agents_turn_target.rs:380–393은 로컬 대기 성공도 성공으로 돌린다. 두 호출 모두 위임 행의 같은 잠금에서 종결·영수증·기한과 delegation_wake를 재확인한다. 종결 우선으로 아직 실행되지 않은 기한 요청을 결과 한 건에 합친다. 이미 공유 접수한 기한 건은 같은 번호를 유지하고 시작 직전에 같은 잠금으로 최신 사유와 본문을 고른다. 기한 턴이 먼저 실제 시작한 경우만 나중 결과와 구분한다. 명시적 false는 전부 카드만 바꾼다.
- E4에는 알리지 않는다. E5·E7의 첫 정산은 기존 키, E10은 위임·원 실행·후속 turn_id·최종 답의 고정 기록 ID(없으면 검증한 최초 위치)로 키를 만든다. 첫 답의 ID도 남겨 편집·중복·재생은 거르고 서로 다른 답만 순서대로 처리한다. 위임 잠금에서 통지 의도와 답별 키를 한 번 기록한다. D/queue_io/input_owner/origin.rs:106의 dlg-wake: 해시로 입력 번호를 고정한다. A:1027의 재조회 지시 대신 상태·가린 답·링크를 준다. 기한과 결과를 합쳐도 접수 원문은 불변으로 두고 실행 직전에만 결합한다.
- 클러스터에서는 D/health/turn_deliver/prepared.rs:11, D/router_ports.rs:92, D/outbound/ports.rs:52의 게이트웨이 전용 시작을 우회한다. S/cluster/intake_router_hook/o_input/fallback_route.rs:257,264,272의 공유 접수 부분을 재사용해 같은 노드도 O/custody.rs:41,88,91의 intake_outbox에 한 번 넣는다. 채널·provider·고정 입력 번호와 요청자를 묶는다. S/cluster/intake_worker.rs:623,661,666에서 사람이 보낸 글로 표시하거나 합치지 않고 위임 기록으로 출처를 확인해 NextTurn으로 보낸다. 바쁘면 같은 접수를 대기시킨다. D/health/runtime_resolve.rs:191,199의 실행 전용 REST와 D/router/message_handler/intake_turn/worker_entry.rs:33,82와 D/router/intake_dispatch/admission.rs:116의 실제 시작 경계에서 O/input_start.rs:52–59의 소유 세대·미시작 조건 갱신을 통과해야 한다. 큐에 넣을 때는 registered_not_started를 유지하고 실제 시작의 started_unclassified 전환을 같은 접수 번호로 확인한다. 로컬 큐·accepted는 완료가 아니다. 시작 기록을 확인한 뒤에만 woken을 쓴다.
- 보내기 전 503 등 미접수 확정은 즉시 예약을 풀어 pending으로 되돌린다. 응답 불명은 같은 접수 키를 먼저 조회한다. 응답을 잃은 503과 사전 거절을 구분한다. 같은 노드는 D/runtime_bootstrap.rs:371의 큐 복원 뒤 미시작 건만 잇는다. 이동은 O/plan.rs:186의 미시작 인계와 세대 검사로 옛 큐 실행을 막는다. 시작 후 기록 직전 장애는 시작 증거로 woken만 복구한다. 단독 실행은 기존 HttpStart를 쓰되 D/health/headless_turn.rs:139,162의 로컬 결과만으로 끝내지 않고 src/db/turns.rs:73,367,425,428의 동일 실행 시작·종결 증거를 대조해 시작 전 실패를 제외한다. 실제 시작이 불명확하면 보류한다. 원 세션·사용자·채널 권한을 다시 확인한다. 미표시와 미통지는 A:1251의 하루 밖도 독립 복구한다. Unknown Message는 재생성하지 않고 깨운다. 403·429는 ID를 유지해 최신 판을 재개한다.
- 첫 턴 영수증을 곧바로 위임 종료로 쓰는 A:241,330,362,431,853,1166과 S/automation/list.rs:219,455는 같은 위임 상태를 본다. R/routes/agents_input_result.rs:99의 입력 영수증은 보존한다. 중단은 소유자·채널·현재 실행을 다시 확인하고 해당 원본이나 그에 연결된 후속 실행에만 적용한다. 기다리는 동안 정확한 중단 대상이 없으면 미확인으로 남기고 이관을 거절한다. 다른 대화나 프로세스를 중단하지 않는다.
## 다시 보내기와 나머지 알림
- 미실행은 D/catch_up/recovery.rs:113,142,163의 미처리 사람 글마다 원문에 답글 카드 한 장을 단다. AI 오류는 해당 실패 실행의 사용자 글 하나를 D/turn_finalizer/execution_context.rs:14–20 또는 D/agy_delivery/projection.rs:237,260,261,345의 실제 목적지·원글 ID에서 식별한다. 클릭 시 원 채널의 원글을 다시 읽고 작성자·내용·수정 여부와 미처리 또는 해당 실패 영수증을 대조한다. 보내는 것은 원래 사용자 본문이다. 오류 문구, 이전 AI 답, 합성 프롬프트, ‘이어서 진행해 주세요’는 보내지 않는다.
- 서버가 저장한 원글 ID·작성자·본문 해시를 기준으로 원 작성자와 현재 입력 권한·부모·봇·메시지·만료를 모두 확인한다. 외부 a2ui 본문은 재전송 권한을 만들 수 없다. 삭제·변경·첨부 복원 불가·여러 입력·시스템 발신·이미 처리됨·실행 여부 불명·도구를 한 번이라도 호출한 뒤의 AI 오류·도구 기록 불명·부작용 가능·안전 거부는 카드를 만들 때부터 재전송 단추를 빼고 클릭할 때도 다시 걸러 이유를 표시한다. 도구 사용은 실행 전체의 도구 호출 기록으로 판정한다. 요약 목록이 비었다는 사실만으로 허용하지 않는다. 예전 D/outbound/o_writer_io.rs:269의 문자열 검사로 새 단추를 만들지 않는다.
- D/chat_cards.rs:242,330,358의 oneShot에 원 채널·원글 번호·실패 회차를 고정한다. 최초 클릭만 D/chat_cards.rs:393 → R/routes/agents_turn_deliver/card.rs:17,118,171 → D/chat_cards.rs:436으로 간다. 소유 노드가 원글 접수 잠금 아래 D/queue_io/input_owner/admission.rs:65,72와 D/health/headless_turn.rs:156,193, src/db/turns.rs:395에서 원글 번호로 대기·실행·종결·선행 재전송을 대조한다. 원글이 대기·실행 중이거나 성공·다른 종결·별도 재접수 기록이 있으면 거절한다. 카드가 가리킨 미실행 또는 도구 사용 전 실패 한 건만 허용한다. 별도 클릭 번호로 접수하지 않는다. 원글 번호를 입력 출처와 접수 기록 양쪽에 남기고 실패 회차별 한 번만 예약한다. 원문만 보내며 D/chat_cards.rs:446,481,510에서 접수 확인 때 닫고 불명은 잠근 채 복구한다. 거절 확정만 재시도를 허용한다.
- 전수표에서 바꿀 32행을 모두 적용한다. 안내 글을 조립하던 곳은 안내 카드 함수 하나를 호출하게 하고 옛 조립 함수를 지운다. 게시 전 키와 이유를 기존 전달 기록에 남기고 게시 후 수신 번호를 결합한다. 안내마다 별도 렌더러를 만들지 않는다. outbox는 서버 출처·사유와 구조화한 값으로 분기하고 원글 참조·nonce·발신자·수신증을 보존한다. 오류는 본문·끝줄에서 분리해 한 번만 표시하고 일반 끝줄은 유지한다.
- 진행 표시 중지에는 재전송을 붙이지 않는다. 자율 프로젝트는 기존 중복 방지 키·기한·결정 링크를 유지한다. 여러 사유가 같은 코드인 D/queue_io/retained_notice.rs:112,134는 보관·거절·불명 상태를 조립 전에 나눈다.
## 문구를 바꾸기 전에 옮길 판정
원래 봇·실제 채널·게시한 메시지 번호를 기존 수신증에 대조하고 출처와 사유 코드를 읽는다. 답글이면 원문 번호까지 맞춘다. 본문·표제·사용자가 넣은 값에는 권한을 주지 않는다. 새 카드에서는 두 틀의 고정된 구성 요소 번호로 종류와 공개 사유만 구별한다. 전수표 번호와 상황별 대안 순서를 사유에 일대일로 배정해 고정하고 이후 문구·순서 변경과 분리한다. 빈 content도 처리하고 구성 요소를 재귀로 읽는다. 서버 안내로 분류할 근거가 있으나 발신 봇·경로나 사유가 불명확하면 자동 입력과 단추 실행은 보류한다. 임의 카드와 번호 영역을 분리하고 동작 권한은 서버에서 검증한다. 옛 문장 판독은 이미 발행한 구 형식 중 원래 봇이 쓴 글에만 한정한다.

|대상|문장·모양에 묶인 판정과 관찰 지점|교체 기준|
|---|---|---|
|미실행·보관|D/catch_up/restart_notice.rs:5의 `is_restart_gap_notice` → D/catch_up/classification.rs:39,125의 noticed_messages·분류기 · D/catch_up/phase2.rs:28 · D/catch_up/recovery.rs:218,298,338 · D/queue_io/input_owner/ingress.rs:134,156|분류기와 phase2_pre_gate는 빈 글 검사 전에 만료 기록·원문 번호와 사유를 본다. Hold::is_notice를 보관 통지의 발신 봇·답글 참조·접수 기록 대조로 바꾼다. 사람이 같은 문장을 쓰면 통과시킨다.|
|이슈·경보|src/domain/outbound/outbox/identity.rs:29 · R/outbox_actionable_delivery.rs:65 · D/turn_admission.rs:25,35,54의 has_non_turn_provenance·is_allowed_turn_sender·is_legacy_announce_issue_card · D/router/intake_gate/gate.rs:381,387 · D/catch_up.rs:24 · D/catch_up/classification.rs:134 · D/queue_io/retained_notice.rs:168 · D/formatting/delivery.rs:60 · D/decisions/followup.rs:389,406|실시간과 복구에 같은 판정을 쓴다. 이슈 게시 번호와 outbox 출처·사유를 먼저 본다. 기존 경보·감시 출처 표식은 보존한다. 결정의 RESULT_DUE는 기존 꼬리글 확인 대상에서 빠지므로 통지 수신 번호로 식별한다. 같은 봇의 일반 지시는 막지 않는다.|
|자식·작업|D/status_panel_orphan_store.rs:281,497–523 · D/subagent_events.rs:157 · D/task_notification_delivery/card_render.rs:6,10,61,76 · D/task_notification_delivery/mod.rs:255,366 · D/task_notification_delivery/store/inline_claim.rs:9,53 · D/task_notification_delivery/inline_delivery.rs:8|복구 행에 제목·상태·작업 키를 보존한다. 상태 아이콘과 줄 수 대신 S/subagent_notification_card.rs:53의 종류·결과·작업 ID를 쓴다. 원본 Monitor event 해석은 입력 경계에만 둔다.|
|오류·재생|D/outbound/o_writer_io.rs:268–280 · D/chat_cards.rs:301,347 · D/agy_delivery/plan.rs:47,52,130,167,216의 shows_failure·shows_stop과 복구 · D/agy_delivery/live.rs:674,690|실패 원인과 실행 결과를 S/tui_o/store/agy_delivery.rs:86,92의 기록에 버전별로 보존한다. 실패·중단·미전송 검증과 재생 지문에도 반영한다. 구 기록은 원래 지문으로 검증한다. 일반 이어가기 단추는 별개다.|
|화면 질문|S/session_host/model.rs:145 · S/session_host/terminal_switch.rs:192 · S/agy_acp/relay/screen.rs:27 · D/agy_delivery/live.rs:408 · S/agy_acp/relay/recorded_turn.rs:1074,1100|질문 종류, 읽기 실패와 중단 결과를 출력 조각의 출처로 넘긴다. 같은 문장의 답변도 보존한다.|
|감시·중복|Y/run_tui_relay.py:981,3183,3779 · M/queue_notice.py:5,10의 duplicate_content_key · M/assertions.py:179,201,228,366,445,774,820 · M/turn_summary.py:35,39 · M/status_chrome.py:19,44 · M/surface_assertions.py:60,353|봇·종류·사유·원문 번호로 거절과 경보를 센다. 같은 원문에 같은 통지가 두 번 오면 다른 게시 번호라도 중복이다. 허용 목록도 출처·사유 쌍으로 좁힌다. 편집은 같은 번호의 구성 요소까지 비교하고 일반 끝줄은 계속 검사한다.|
|감시 결과|Y/post_deploy_turn_smoke.py:118 · Y/continuous/smoke_driver.py:46 · scripts/dev_instance/driver.py:146 · M/cli_cell_posts.py:33,85,95 · M/cli_cell_smoke.py:82 · M/test_cell_resolution.py:115,157|거절 목록을 비우지 않고 코드와 게시 번호로 판정한다. #12520 보완판의 중첩 글 읽기를 적용해 잘못된 봇·누출·중복도 확인한다. 서버 로그 코드 계약을 보존한다.|
|시험 P01–06|S/agents/delegation_tests.rs:255,390,549,933,1060,1083,1190,1226 · D/agent_handoff/accepted_tests.rs:168,179,183 · D/tui_prompt_relay/relay_e2e/discord_mock.rs:736 · D/subagent_card.rs:1169,1195,1247 · D/health/registry_tests.rs:319,376,408,1227,1547,1712,1889 · D/status_panel_orphan_store_tests.rs:137|고정 문구와 모의 전송의 정지 조건을 발신자·단추 종류·같은 글 편집·최종 결과와 실제 입력 수로 바꾼다.|
|시험 작업·출처|D/tui_prompt_relay/tests/codex_direct_owner_tests.rs:167,184 · S/tui_task_card.rs:680,707 · S/subagent_notification_card.rs:217,243 · D/task_notification_delivery/mod.rs:152,157 · D/task_notification_delivery/tests.rs:29,94,142,163 · D/task_notification_delivery/inline_contract_tests.rs:129,166,220 · D/turn_admission.rs:125,152 · S/message_outbox/identity_tests.rs:55 · R/outbox_actionable_delivery.rs:388 · S/routines/execution_mode_pg_tests.rs:996 · R/routes/agent_input_tests.rs:1019|작업별 갱신과 재입력 차단을 본다. 숨김·길이·출처 검사는 유지한다.|
|시험 미실행·보관|D/catch_up.rs:1367,1406,1425 · D/catch_up/classification_order_tests.rs:1222 · D/catch_up/too_old_drop_pg_tests.rs:135 · D/catch_up/phase2_bot_boundary_tests.rs:16 · D/catch_up/queue_notice_reuse_tests.rs:8 · D/router/intake_gate/live_entry_tests.rs:900 · D/router/message_handler/provider_dispatch/owner_input_settled_front_tests.rs:96 · D/runtime_bootstrap/gateway_runtime/slash_command_tests/cancel_queued_tests.rs:259|같은 원문에 대한 한 번의 통지·재수집 차단과 인용한 사람 글의 접수를 본다.|
|시험 전달|D/queue_io/input_owner/notice_tests.rs:92,96,203,464,519 · D/queue_io/input_owner/drive_tests/retry_wait_tests.rs:641,668,680,685,1144,1145 · D/turn_finalizer/native_root_tests.rs:459,1639 · D/router/intake_gate/busy_inject/payload_tests.rs:193 · D/catch_up/frontier_sweep_tests/scanner_progress_tests.rs:465,470,656,657,771 · D/runtime_bootstrap/o_writer_host/tests/owner_execution/boot_input_gateway_tests.rs:653,730,927,1733 · D/runtime_bootstrap/o_writer_host/tests/owner_execution/boot_input_more_tests.rs:242,252,644 · D/runtime_bootstrap/o_writer_host/tests/owner_execution/thread_child_retirement_tests.rs:901|미전달·불명·보류·해제별 사유와 동일 메시지의 변경을 본다.|
|시험 오류·중단|S/turn_summary_line_tests.rs:119,217 · S/turn_summary_line/quota_tests.rs:878 · S/tui_o/writer/turn_summary_tests.rs:118,122 · S/tui_o/writer/turn_summary_actor_tests.rs:656,664 · S/tui_o/writer/retire_tests.rs:485 · S/claude_tui/hook_server/observation_ingress_tests.rs:713,720,824 · D/chat_cards/tests.rs:436,452 · D/turn_presence/supervisor_tests.rs:115,232,252,254 · D/admin_host_guard_tests.rs:321,720 · D/router/intake_dispatch/queued/transition_busy_tests.rs:628 · D/router/message_handler/provider_dispatch/start_failure_missing_tests.rs:58,270,556,739|오류 코드·재개 시각과 원문 입력을 보고, 보통 끝줄과 일반 이어가기를 분리한다.|
|시험 화면·공식 통신|D/agy_delivery/relay_tests.rs:337 · D/agy_delivery/relay_tests/streams.rs:1256 · D/agy_delivery/recorded_tests.rs:60,185,214 · D/agy_delivery/agy_delivery_tests.rs:1586,1667,1986,2065,2225 · D/agy_delivery/agy_delivery_tests/pending/prepared_tests.rs:705,1093,2612 · D/router/message_handler/intake_turn/agy_recorded_tests.rs:1154,1340,1472,1640,3365,3709|재생 전후 결과·단추 가능 여부·알림 수를 본다.|
|시험 경보|S/routines/reliability_pg_tests/run_diagnostics_tests.rs:275 · S/tui_o/alarm.rs:635,743,797 · D/router/intake_gate/decision_guard_tests.rs:485,486 · D/decisions/ask_tests.rs:2016 · tests/e2e/main.rs:862,1001,1209,1493,1661 · tests/e2e/smoke_test.rs:1186,1258,1431,1599,1775,1980,2187,2189|종류·사유·수신 번호로 구분하고 기밀 노출과 중복을 검사한다.|
|감시 시험|M/test_restart_queued_inputs.py:85 · M/test_surface_assertions.py:247 · M/test_post_deploy_turn_smoke.py:109,259,1128 · M/test_turn_summary.py:35,48 · M/test_assertions.py:518,561 · M/test_bulk_assertions.py:222 · Y/tests/test_continuous_release_host.py:529 · tests/e2e/tui_relay/scenarios/E-8-restart-between-turns.yaml:10 · tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml:61 · tests/e2e/tui_relay/scenarios/E-51-codex-clear-and-turns.yaml:59 · tests/e2e/tui_relay/scenarios/E-65-agy-clear-and-turns.yaml:41 · tests/e2e/tui_relay/scenarios/E-66-agy-stop-and-steer.yaml:89|별도 글·편집과 거절·허용을 판별한다. E-8의 기존 이어가기 계약은 구 단추에만 적용한다.|
## 두 PR의 교체 범위와 순증 예산
1. 진행 카드 P01–06. A:39–40,369–377,878–939,966–1035,1045–1050,1120–1143,1198–1200,1319–1330의 181줄과 A:50–66,76–77,88,113,119–126,699–715,1071–1094,1110–1117,1224–1277의 130줄, D/delegation_card.rs:43–55,58–67의 23줄, D/subagent_card.rs:363–368의 6줄, D/task_notification_delivery/card_render.rs:33–85의 53줄, S/tui_task_card/completion_card.rs:7–101의 95줄을 교체한다. 삭제 488, 추가 638(공통 틀·작업 165, 저장·소유·편집 160, 귀속·후속 180, 깨우기·이관 133), 순증 +150이다.
2. 안내 N07–32는 전송 경로별로 삭제/추가를 한 번씩 센다. ① 원문 답글·직접 HTTP 10/80(D/catch_up/restart_notice.rs:14–17, D/router/intake_gate.rs:41–46), ② shared.say 29/39(D/turn_presence/supervisor.rs:838–855, D/router/message_handler/intake_turn/host_refusal.rs:46–57), ③ outbound 80/56(D/router/intake_dispatch/notice.rs:66–127, D/queue_io/input_owner/delay_notice.rs:87–96,122–129), ④ message_outbox 62/93(D/queue_io/retained_notice.rs:112–133,152,163, S/claude/fresh_notice.rs:23–48,62–64,97–99, S/routines/discord_log/presentation.rs:6–11), ⑤ 답변·끝줄 104/91(S/turn_summary_line/provider_error_presentation.rs:9–66,72–91, S/turn_summary_line.rs:13,174–180, D/agy_delivery/live.rs:690–701, D/outbound/o_writer_io.rs:268–272,279–283), ⑥ 전용 REST 35/55(S/issue_announcements.rs:353–388, R/routes/desktop_handoff/card.rs:56,87,104는 연결만 계산). 삭제 320, 추가 414, 순증 +94다.
3. 앞선 357줄은 전부 같은 PR에서 교체한다. 단추·옛 건의 옛 조립 함수를 남기지 않는다. 삭제 후보 808줄은 main에서 공백·주석과 중복 범위를 제외한 수다. 추가 예산 1,052줄에는 대체 판정도 들어간다. 진행 쪽에 소유·인덱스·공통 틀, 안내 ①에 공통 재전송, 나머지에 문구·경로별 판독을 배분했다. 두 PR 합계 +244줄이다. PR마다 pr_cap_prod.py로 재고, +150·전체 +250을 넘으면 공통 접수·전송 호출을 합쳐 줄인다. 32행은 유지한다. 경로별 적용은 ① N07·10·11·15·16·32, ② N12·14·16, ③ N17–19, ④ N18·20–29·32, ⑤ N08·09·13·17, ⑥ N30·31이다. 여러 경로를 타는 행은 공통 문구를 한 번만 센다.
4. 같은 세션이 PR 1에서 진행 판독·감시부터 바꾸고 모든 노드가 읽을 때 진행 카드를 켠다. 하루 안의 옛 건은 같은 PR에서 변환한다. 옛 건에서만 Secretary를 깨우고 WorkerDirect의 직접 답은 중복시키지 않는다. ServerCard는 새 틀로 결과를 표시한다. 이전 woken·outbox 키를 보존한다. 원래 봇·채널과 저장 ID, 누락 시 중단 단추 reference로 같은 글을 찾아 content를 비우고 갱신한다. 불명은 재게시하지 않는다. 구 게시자를 이 PR에서 지운다. 바로 이어 PR 2에서 안내 판독·시험을 먼저 옮기고 26행의 게시·재전송을 전환하며 옛 조립 함수를 지운다. 활성화 뒤에는 두 양식을 읽는 판까지만 되돌린다.
## 구현 단계 증명 계획
- T1 ①② `one_delegation_one_message_pg`은 실제 handoff 두 경로와 Discord 모의 전송에서 현행 분리 게시·마지막 출력 누락을 재현한다. T2 ② `delegation_restart_move_once_pg`는 리더 외 실행 전용 노드와 두 소비자, 바쁜 세션·미접수 503·시작 직후 재기동·편집 중 이동·기한 경합·삭제·실패·취소에서 중복과 유실을 확인한다. 기존 R/worker_registry.rs:376의 outbox 행 단언을 실제 수신으로 바꾼다.
- T3 ④ `delegation_isolates_turns_pg`는 끼어든 사람 글·분할 토큰·닫히지 않은 개인키을 섞어 공개 메시지와 깨우기 입력을 본다. T4 ①⑤ `delegation_waits_then_wakes_pg`는 번호 없는 첫 답, 작업 두 건의 연속 완료, 새 답 없는 Codex, 명시적 false를 실제 입력 경계로 비교한다. Codex 화면은 미결 증거 없는 첫 답과 늦은 후속 답을 재시작·재생해 최초 1회, 후속 1회, 재생 0회를 검증한다. 현재 첫 영수증 종결과 기본 무통지가 실패해야 한다.
- T5 ①④ `retry_original_once_pg`는 실제 만료·오류 카드의 원문 번호, 도구 사용 후 단추 부재, 권한 거절과 일반 접수·클릭 경합을 확인한다. T6 ⑥은 시험 서버에서 32행별 카드·링크·경보 판정과 같은 문장의 사람 입력을 확인한다. 현재 T5는 원문 재전송 단추가 없어 실패해야 한다. 기존 시험 모듈을 넓히고 내부 필드·문자열 고정 시험은 만들지 않는다. 시험이 직접 영수증을 쓰거나 지우지 않는다.
- 시험 서버에서는 출력 사이에 10초 미만의 연속 변경과 바로 뒤의 종결을 넣어 편집 시각·최종 내용·무출력 구간을 대조한다. Herdr·tmux, 일반 채널·스레드, 화면·공식 통신에서 위 표의 사진과 전달 수를 기록한다. 배포 뒤 실제 두 맥의 교차 방향마다 마지막 출력 시각과 Discord 편집 시각 차이, 운영 재시작과 이동, 세 종류 요청자의 자발적 답을 다시 확인한다. 구현 전 실측은 없다. 설계 상태 모델은 두 노드, 이동·장애 복구·사전 거절 각 최대 한 번, 바쁨 해제와 미결 0·1·2건을 교차했다. 2,404개 상태와 7,480개 전이에서 이른 완료·중복 시작·막힘·복구 불가 각 0건이다. 실제 시작의 원자적 소유 대조와 통신 복구를 전제한다.
## 서버가 Discord에 올리는 글 전수표

줄 번호 기준은 origin/main `63101cf089`다. 경로 앞은 기본 `src/services/discord/`, S는 `src/services/`, R은 `src/server/`다. 쉼표로 묶은 줄은 같은 파일이다.
채널·스레드·포럼·개인 응답과 작성기·outbox를 대조했다. #12520이 맡은 상태·도움말·노드·대기열 조회·인계 표시는 제외했다. 편집과 재시도는 묶고 반응·화면 입력·CLI 단독 전송·시험 글은 제외했다.
P01–P06은 진행, N07–N32는 안내다. P03·P04는 첫 판의 이관 보류와 확인 기한을 각각 적었다. 각 칸의 /는 같은 순서의 상황별 대안이다. 하나만 적은 칸은 공통이다. 중괄호에는 가린 표시값만 쓴다. N08·09에서 도구 사용이 확인되거나 불명확하면 ‘이미 작업이 진행됐을 수 있어요.’와 ‘먼저 작업 결과를 확인해 주세요.’, ‘원문 보기’로 바꾼다. 시각·담당·소요 시간을 모르면 해당 부사어나 문장을 뺀다. N31은 기한이 없어도 ‘화면을 볼 수 있어요.’를 쓴다. 조사는 표시 이름에 맞춘다. {이유}는 사유별로 정한 한 문장이다.

|번호|글을 올리는 자리|지금 모양|판정|이유|제목|무슨 일|할 일|단추|
|---|---|---|---|---|---|---|---|---|
|P01|delegation_card.rs:44,58|보냄·접수·번호와 상태·중단|바꿈|접수부터 하나의 진행 카드로 쓴다|{맡긴 일}|{맡긴 쪽}이 {맡은 쪽}에 부탁했어요.|지금 하실 일은 없어요.|작업 보기·중단|
|P02|S/agents/delegation.rs:1003,1329|결과 본문 또는 보고자 안내|바꿈|답과 링크를 접수 카드에 덮어쓴다|{맡긴 일}|{맡은 쪽}이 일을 마쳤어요. / 일을 마치지 못했어요. / 작업을 중단했어요.|따로 하실 일은 없어요. / 작업 내용을 확인해 주세요. / 따로 하실 일은 없어요.|전체 답 보기 / 작업 보기 / 작업 보기|
|P03|S/agents/delegation.rs:370,374|이관 보류|바꿈|앞선 위임에 사유를 덧붙인다|{맡긴 일}|앞선 작업의 중단을 확인하지 못해 다른 도우미에게 넘기지 않았어요.|작업이 멈췄는지 먼저 확인해 주세요.|작업 보기·중단|
|P04|S/agents/delegation.rs:1045,1200|확인 기한 경과|바꿈|기한은 같은 카드에 표시한다|{맡긴 일}|약속한 시간까지 작업이 끝나지 않았어요.|기다리는 동안 따로 하실 일은 없어요.|작업 보기·중단|
|P05|subagent_card.rs:362,378,759,890 · status_panel_orphan_store.rs:489|제목·작은 상태 글·연결 단추와 복구 편집|바꿈|위임과 모양을 통일하고 연결과 복구를 보존한다|{도와줄 일}|다른 도우미가 일을 시작했어요. / 남은 작업을 기다려요. / 작업을 마쳤어요. / 작업이 멈췄어요.|따로 하실 일은 없어요. / 따로 하실 일은 없어요. / 따로 하실 일은 없어요. / 작업 내용을 확인해 주세요.|연결하기 / 연결하기 / 작업 보기 / 작업 보기|
|P06|task_notification_delivery/card_render.rs:36,55 · task_notification_delivery/inline_delivery.rs:95,108,126 · tui_prompt_relay/codex_idle_rollout.rs:102|백그라운드 결과·모니터 횟수 글|바꿈|작업 결과는 같은 틀로 표시하고 기존 메시지별 갱신을 유지한다|{작업 이름}|작업이 끝났어요. / 새 소식이 {횟수}번 왔어요. / 작업에 실패했어요.|따로 하실 일은 없어요. / 따로 하실 일은 없어요. / 작업 기록을 확인해 주세요.|결과 보기 / 작업 보기 / 작업 보기|
|N07|catch_up/recovery.rs:166 · catch_up/restart_notice.rs:14 · catch_up/api.rs:145|24시간 지난 미실행 글에 답글|바꿈|원문 하나를 확인해 다시 보낼 수 있다|실행 기한 만료|24시간 안에 처리하지 못해 이 글을 실행하지 않았어요.|아직 필요하면 원래 글을 다시 보내 주세요.|다시 보내기|
|N08|S/turn_summary_line.rs:174,177 · S/turn_summary_line/provider_error_presentation.rs:41,72 · S/tui_o/writer/turn_summary.rs:441,590 · agy_delivery/live.rs:697,744|AI 오류 글 또는 끝줄 안의 오류·한도·재개 시각|바꿈|오류 부분만 조치 카드로 분리하고 재전송 여부를 표시한다|답변 오류|답을 마치지 못했어요. / 사용 한도를 다 썼어요. {시각}부터 다시 쓸 수 있어요. / 다시 로그인해야 해요. / 대화가 너무 길어요. / 안전 문제로 답할 수 없어요.|잠시 뒤 다시 보내 주세요. / 한도가 풀리면 다시 보내 주세요. / 다시 로그인한 뒤 보내 주세요. / 새 대화에서 요청해 주세요. / 내용을 고쳐서 보내 주세요.|다시 보내기 / 다시 보내기 / 다시 보내기 / 원문 보기 / 원문 보기|
|N09|outbound/o_writer_io.rs:269,280 · chat_cards.rs:301,347|Claude 모델 오류의 이어서 하기|바꿈|원래 요청 재전송과 일반 이어가기를 구분한다|모델 선택|선택한 모델을 찾지 못했어요.|다른 모델을 고른 뒤 원래 글을 다시 보내 주세요.|다시 보내기|
|N10|agy_delivery/autonomous/screens.rs:114 · outbound/o_writer_io/agy/recovery.rs:26|화면 agy가 권한 또는 답 대기|바꿈|터미널에서 응답해야 한다는 조치를 알린다|화면 응답 대기 / 화면 읽기 실패|열린 창에서 승인이나 답을 기다려요. / 작업 창을 읽을 수 없어요.|작업 창에서 직접 답해 주세요. / 작업 창을 확인해 주세요.|대화 보기|
|N11|router/message_handler/intake_turn/replay_start.rs:134,166|결과 없이 정리된 입력의 재실행 생략|바꿈|실행 여부가 불확실해 자동 재전송하지 않는다|실행 결과 누락|앞선 실행 결과가 없어 다시 실행하지 않았어요.|작업이 끝났는지 먼저 확인해 주세요.|원문 보기|
|N12|turn_presence/supervisor.rs:653,660,838,846,980|진행 표시 중지·대기열 정체|바꿈|실제 중단과 관측 불가를 구별한다|진행 표시 중지|작업이 계속되는지 알 수 없어 진행 표시를 멈췄어요. / 기다리는 글이 다음 순서로 넘어가지 않아요.|답이 이어지는지 확인해 주세요. / 작업 창을 확인해 주세요.|대화 보기|
|N13|S/agy_acp/relay/recorded_turn.rs:1074,1094,1100 · agy_delivery/live.rs:674|화면 agy 중단 미확인·기록 중단·창 종료|바꿈|중단 여부와 누락 가능성을 오류 카드에 한 번만 싣는다|작업 중단 확인|중단 요청이 전달됐는지 알 수 없어요. / 답이 끝나기 전에 창이 닫혔어요. / 답을 끝까지 읽지 못했어요.|다시 보내기 전에 작업 창을 확인해 주세요.|대화 보기|
|N14|router/message_handler/intake_turn.rs:347 · router/message_handler/intake_turn/host_refusal.rs:75 · session_runtime.rs:97|작업 폴더 없음·세션 시작 거부|바꿈|원인과 설정 조치를 구분한다|시작 실패|작업 폴더가 없어요. / 대화를 시작할 수 없어요.|폴더를 설정한 뒤 다시 보내 주세요. / 채널 설정을 확인해 주세요.|원문 보기|
|N15|router/message_handler/attachments.rs:62,68,82,88 · outbound/channel.rs:295|업로드 실패 또는 저장 위치와 크기|실패 바꿈, 성공 둠|실패에만 재첨부 안내가 필요하다|첨부 실패|보내신 파일을 저장하지 못했어요.|원래 파일을 다시 첨부해 주세요.|원문 보기|
|N16|router/intake_gate.rs:41 · router/intake_gate/busy_inject.rs:189 · router/intake_gate/remote_agent.rs:99|저장 오류·추가 입력 또는 접수 미확인|바꿈|중복 위험이 있어 확인 필요를 표시한다|접수 확인|글을 저장하지 못했어요. / 글이나 추가 요청이 전달됐는지 알 수 없어요.|작업이 시작됐는지 먼저 확인해 주세요. / 중복될 수 있으니 아직 다시 보내지 마세요.|원문 보기|
|N17|router/intake_dispatch/notice.rs:69,89,148,184 · router/intake_dispatch/boot_custody.rs:424 · agy_delivery/live.rs:587,588,589|시작·전달·첨부 보류·거부, 추가 글 미확인|바꿈|자동 처리와 사용자가 조치할 경우를 구분한다|처리 보류 / 전달 실패 / 첨부 대기 / 첨부 실패 / 전달 확인 / 추가 글 거절 / 추가 글 확인|글을 보관했어요. 준비되면 처리해요. / 연결이 끊겨 글을 전달하지 못했어요. / 파일을 기다리고 있어요. / 파일을 가져오지 못했어요. / 글이 전달됐는지 알 수 없어요. / 추가로 보낸 글 중 일부를 처리하지 못해 다시 보내지 않았어요. / 추가로 보낸 글을 읽었는지 알 수 없어요.|따로 하실 일은 없어요. / 연결을 확인한 뒤 다시 보내 주세요. / 지금 하실 일은 없어요. / 원래 파일을 다시 첨부해 주세요. / 중복될 수 있으니 아직 다시 보내지 마세요. / 빠진 내용만 다시 보내 주세요. / 같은 글을 다시 보내기 전에 답을 확인해 주세요.|원문 보기|
|N18|router/enqueue_loss.rs:62 · queue_overflow_dlq.rs:51 · router/message_handler/provider_dispatch/start_failure.rs:209|큐 저장 실패·용량 초과·복구 실패|바꿈|입력 유실 가능성과 조치를 눈에 띄게 한다|대기열 오류|대기열에 넣지 못해 글을 전달하지 못했어요. / 기다리는 글이 많아 처리하지 못했어요. / 작업을 복구하지 못해 글을 대기열에서 뺐어요.|필요하면 원래 글을 다시 보내 주세요. / 대기열이 줄면 다시 보내 주세요. / 처리됐는지 먼저 확인해 주세요.|원문 보기|
|N19|queue_io/input_owner/ingress.rs:319 · queue_io/input_owner/delay_notice.rs:64,79,123|보관·지연·전달 완료 글|바꿈|같은 원문에서 기다림이 끝났는지 보인다|전달 대기 / 전달 지연 / 창 닫기 / 전달 완료|글을 받았어요. 차례가 되면 전달해요. / {시간}째 기다리고 있어요. / 앞서 연 창이 남아 있어요. / 기다리던 글을 전달했어요.|따로 하실 일은 없어요. / 따로 하실 일은 없어요. 기다리기 어려우면 취소할 수 있어요. / 앞서 연 창을 닫아 주세요. / 따로 하실 일은 없어요.|원문 보기|
|N20|queue_io/retained_notice.rs:24,141,153,164|보관 사유·프로세스 종료·시작 미확인|바꿈|미전달 확정과 불확실을 구분한다|글 보관 / 글 보관 / 전달 실패 / 작업 종료 / 시작 대기 / 일부 접수|전달됐는지 알 수 없어 글을 보관했어요. / 전달하지 못해 글을 보관했어요. / 글을 전달하지 못했고 따로 보관하지도 않았어요. / 답을 쓰던 작업이 끝났어요. / 작업이 시작됐는지 알 수 없어 글을 대기열에 뒀어요. / 일부만 접수돼 나머지를 보관했어요.|중복될 수 있으니 먼저 확인해 주세요. / 필요하면 다시 보내 주세요. / 필요하면 새 글로 보내 주세요. / 마지막 답을 확인해 주세요. / 지금 하실 일은 없어요. / 빠진 내용만 보내 주세요.|원문 보기|
|N21|turn_finalizer/active_supply.rs:220,251 · S/message_outbox/recovery_refusal.rs:21 · S/message_outbox/forward_exhausted.rs:17|세션 이전·복구·다른 노드 전달 실패|바꿈|입력별 복구 조치와 중복 위험을 보인다|대화 이동|대화를 옮기거나 복구하는 동안 답을 받지 못했어요. / 다른 컴퓨터에서 실행하지 못했어요.|처리됐는지 확인해 주세요. / 필요하면 다시 보내 주세요.|원문 보기|
|N22|S/cluster/intake_router_hook/owner_record/plan.rs:133,268,366 · S/cluster/intake_router_hook/owner_record/event.rs:173|연결 대기·배정 보류·해제 안내|바꿈|처리 대상과 다음 행동을 구분한다|컴퓨터 연결|연결되면 글을 순서대로 전달해요. / 앞서 연 창이 남아 있어요. / 연결 설정이 바뀌어 글을 처리하지 못했어요.|지금 하실 일은 없어요. / 앞서 연 창을 닫아 주세요. / 필요하면 다시 보내 주세요.|대화 보기|
|N23|S/remote_agent_mailbox/store.rs:239,270,275,280 · outbound/send_gate.rs:103|외부 에이전트 답과 만료·접수 실패|답 둠, 실패 바꿈|일반 답은 보존하고 재시도가 위험한 경우를 알린다|답변 지연 / 요청 실패 / 접수 확인|답을 기다릴 시간이 지났어요. / 요청을 등록하지 못했어요. / 요청이 전달됐는지 알 수 없어요.|먼저 답이 왔는지 확인해 주세요. / 잠시 뒤 다시 보내 주세요. / 중복될 수 있으니 아직 다시 보내지 마세요.|원문 보기|
|N24|S/claude/fresh_notice.rs:70,104 · R/routes/agents_turn_target/rotation.rs:81|이어받기 실패·새 세션 전환·인계 보관|바꿈|이전 맥락이 사라졌는지 분명히 한다|새 대화 / 인계 보류|이전 대화를 잇지 못해 새로 시작했어요. / 새 대화로 넘길 글을 보관했어요.|필요한 내용을 다시 알려 주세요. / 원래 대화에서 인계 상태를 확인해 주세요.|대화 보기|
|N25|S/tui_o/alarm.rs:405,444|출력 게시 중단·게시 확인 불가|바꿈|손실과 전송 미확인을 구분한다|답변 게시 지연|{시각}부터 답을 올리지 못하고 있어요. / 답이 올라갔는지 아직 알 수 없어요.|답이 이어지는지 확인해 주세요. 같은 글을 다시 보내지 마세요.|대화 보기|
|N26|S/project_engine/planner.rs:356,366|자율 프로젝트 전체 완료와 마지막 일감|바꿈|프로젝트와 마지막 일감을 함께 보여 준다|프로젝트 완료|{프로젝트}의 모든 일이 끝났어요. 마지막 일은 ‘{일감}’이에요.|따로 하실 일은 없어요.|프로젝트 보기|
|N27|S/project_engine/triage.rs:116 · S/project_engine/decision.rs:362,370|자율 프로젝트 진행 문제와 점검 요청|바꿈|어느 일감이 막혔는지와 필요한 조치를 보인다|프로젝트 점검|{프로젝트}에서 ‘{일감}’이 멈췄어요. {이유}|해당 일감을 확인해 주세요.|일감 보기|
|N28|decisions/followup.rs:77,181,253,305,379,555,581|미답·의견 전달·파일 제외·결론·장기 미처리|장기 미처리 바꿈, 나머지 둠|지연만 알리고 토론과 지정 멘션은 유지한다|결정 처리 지연|결정한 지 하루가 지나도 처리 결과가 없어요.|결정한 내용과 진행 상황을 확인해 주세요.|결정 보기|
|N29|S/routines/discord_log.rs:185,528,546 · S/routines/discord_log/presentation.rs:73 · S/routines/discord_log/failure_alert.rs:97|루틴 변경 이력·일시정지·실패·연속 실패|경보 바꿈, 이력 둠|조치할 경보만 구별하고 반복 이력은 짧게 남긴다|예약 작업 점검|‘{작업}’이 멈췄어요. / ‘{작업}’을 실행하지 못했어요. / ‘{작업}’이 {횟수}번 연속 실패했어요.|실행 기록을 확인해 주세요.|기록 보기|
|N30|S/issue_announcements.rs:85,220,364,383,424,436|이슈 생성과 완료를 한 글에 편집|바꿈|제목·담당·소요 시간·링크가 있는 상태 보고다|새 일감 / 일감 완료|‘{일감}’을 등록했어요. {담당} 님이 맡았어요. / ‘{일감}’을 마쳤어요. {걸린 시간} 걸렸어요.|따로 하실 일은 없어요.|일감 보기|
|N31|R/routes/desktop_handoff/card.rs:56,87,150|화면 준비·시청 링크·기한·종료|바꿈|같은 글에 링크 수명과 닫힘을 표시한다|화면 공유|화면을 준비하고 있어요. / {시각}까지 화면을 볼 수 있어요. / 화면 공유가 끝났어요.|지금 하실 일은 없어요. / 화면을 보려면 아래 단추를 눌러 주세요. / 따로 하실 일은 없어요.|대화 보기 / 화면 보기 / 대화 보기|
|N32|health/channel_clear.rs:176 · commands/control/provider_reset.rs:85,100 · outbound/channel.rs:279 · commands/effort_restart/notice.rs:17|초기화 결과·설정 적용 시점·작업 중단|중단 바꿈, 나머지 둠|중단 후 자동 재개 여부를 알린다|설정 적용|설정을 바꾸느라 잠시 멈췄어요. 다시 시작하면 작업을 이어가요.|따로 하실 일은 없어요.|대화 보기|

|글을 올리는 자리|지금 모양|판정|이유|
|---|---|---|---|
|subagent_card.rs:129,148|연결 스레드의 출력과 도구 줄|둠|원문 흐름과 도구별 편집 대상이다|
|task_notification_delivery/footer_only_marker.rs:37 · tui_prompt_relay/task_notification_prompt.rs:43|끝줄로 처리하는 작업 알림 기록|둠|본문과 중복되는 카드 생성을 막는다|
|S/tui_o/writer/deliver.rs:682,873 · agy_delivery/live.rs:990 · agy_delivery/replay.rs:380,392|일반 답·생각·도구 한 줄·끝줄|둠|순서와 원문, 기존 편집 및 수신 확인을 유지한다|
|S/agy_acp/relay/output.rs:392,623,814 · agy_delivery/live.rs:635,643,703,990|할 일 진행, 답 길이 한도, 압축 완료, 함께 끝난 작업|둠|도구 활동·본문 끝·명령 확인의 일부라 원래 순서와 편집 단위를 유지한다|
|outbound/o_writer_io.rs:378 · outbound/o_writer_io/agy.rs:115 · outbound/o_writer_repost_io.rs:343|첨부·보관한 출력 재게시|둠|파일과 원래 출력이 전달 대상이다|
|S/tui_o/writer/input_notices.rs:133 · tui_prompt_relay/synthetic_start_wiring.rs:93,151 · tui_prompt_relay/notice_gateway.rs:10|직접 입력·추가 입력·주입 표시|둠|어느 입력에 답했는지 알려 주는 짧은 대화 기록이다|
|R/routes/imessage_input_notice.rs:88,97|외부에서 받은 입력 사본|둠|사용자가 쓴 원문이다|
|router/message_handler/pre_admission_control.rs:98,107 · tui_prompt_relay.rs:185|로컬·미지원 명령 안내|둠|입력 명령에 대한 짧은 교정이다|
|outbound/reaction_control.rs:50 · turn_finalizer/native_effects.rs:552|반응 실패 시 접수 대체 글·철회 확인|둠|한 줄의 원문별 수신 확인이다|
|S/cluster/intake_router_hook/owner_record/fallback/notice.rs:61,66,71 · R/outbox_actionable_delivery/routing_notice.rs:45|담당 컴퓨터 전환·복귀|둠|새 대화가 시작되는 지점에 한 줄이면 충분하다|
|decisions/project.rs:42,241,351 · decisions/publication.rs:140,188,380,529|자율 프로젝트 및 일반 결정 포럼 질문·첨부·선택·종결|둠|이미 선택 카드이며 결정 기록과 연동된다|
|S/routines/channel_input.rs:174,192,231 · health/routine_delivery.rs:137,139|루틴 시작·프롬프트·감지 카드|둠|시작 표지와 원문이고 감지는 이미 카드다|
|chat_cards.rs:157,170,725,774 · session_choice.rs:722 · safety_refusal_card.rs:62|요청한 UI·차트·질문·권한·안전 거부|둠|이미 조작 가능한 카드다|
|user_pairing.rs:97,146|기기 확인 숫자·승인과 거절|둠|이미 확인 단추가 있는 보안 절차다|
|commands/text_commands.rs:39,50,55,63,72,86,105,109,165,176,218 · commands/text_commands/native_stop.rs:33 · commands/restart.rs:70,97,140|정지·초기화·재시작 답글|둠|명령 한 건의 짧은 성공 또는 거절이다|
|commands/fast_mode.rs:45 · commands/tuimode.rs:52 · commands/tui_passthrough.rs:51,83,105,148 · commands/session.rs:49|설정·터미널 명령·이어받기 응답|둠|명령 확인 한 줄과 기존 응답 범위를 유지한다|
|commands/skill.rs:111,139,172,212 · commands/tool_call.rs:116 · commands/system_prompt.rs:107,131,135,160 · commands/usage_footer.rs:33|실행 거절·호출 결과·프롬프트·개인 설정 안내|둠|호출자에게 돌려줄 원문·파일·단문이다|
|commands/sidecar.rs:21,31 · sidecar_interaction.rs:499,565|기기 선택과 연결 결과|둠|이미 메뉴가 있는 조작 화면이다|
|runtime_bootstrap/gateway_runtime.rs:386,489 · picker_components.rs:22,38 · delegation_card.rs:119 · safety_refusal.rs:33 · decisions/discussion.rs:56|권한·만료·오류 또는 단추 응답|둠|누른 사람에게만 보이는 확인이다|
|outbound/send_api.rs:64 · outbound/send_to_agent.rs:72 · outbound/manual_delivery.rs:377,395,398 · R/outbox_actionable_delivery.rs:212|API·중계로 받은 글과 긴 첨부|둠|서버가 내용을 정하지 않는 전달물이다|
