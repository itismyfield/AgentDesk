# #12528 아이메시지 대화 창구 설계

## 1. 어떤 답을 폰에 보내는가

**한 질문이 독립된 실행을 열고 그 실행이 성공으로 닫힌 경우에만 서버가 최종 공개 답 한 건을 보낸다.** 바쁜 때 들어왔어도 기존 작업이 끝나고 그 질문만 다음 실행을 열었다면 자동으로 보낸다. 반대로 쉬는 때 시작한 질문에 도중에 다른 입력이 합류하면 첫 질문도 자동 회신에서 뺀다. 즉시 입력은 유지한다. 판정을 쉽게 하려고 바쁜 입력을 일부러 미루거나 다른 세션으로 옮기지 않는다.

| 공급자 | 쉬던 세션에서 단독으로 시작 | 기존 실행에 질문 하나가 실제로 합류 | 두 질문 이상 또는 디스코드 입력과 혼합 | 성공으로 닫는 증거 |
|---|---|---|---|---|
| Claude | **가름 · 실측 필요**. 같은 `sessionId` 또는 `session_id`, 원본 파일·실행 세대, `user.uuid`와 `message.content`의 등록 행을 티켓에 잇는다. 그 실행의 공개 `assistant.message.content[]` 중 답 텍스트만 쓴다. | **못 가름**. `type=queue-operation, operation=remove, reason=absorbed_mid_turn`, `attachment.type=queued_command`의 사람 입력, user 행은 소비를 보인다. 다음 assistant가 원래 보고서를 마저 쓸 수 있다. | **못 가름**. 하나의 assistant가 두 질문과 원래 일을 함께 설명할 수 있다. `parentUuid`로도 답 범위는 정해지지 않는다. | 같은 실행의 확인된 종료 행과 `Edge::Closed`, `Disposition::Executed`, terminal receipt 일치. `type=system, subtype=turn_duration`의 `durationMs` 또는 계속 실행하지 않는 `stop_hook_summary` 등 기존 확인 경로를 쓴다. 중단·거절·단순 result 감지만으로 보내지 않는다. |
| Codex | **가름 · 실측 필요**. 부모 `session_meta.payload.id`, `event_msg`의 `payload.type=task_started`와 `payload.turn_id`, `response_item` user의 `payload.internal_chat_message_metadata_passthrough.turn_id`를 잇는다. ID가 없으면 같은 구간의 유일한 `item_completed.UserMessage` 내용 지문과 유일한 입력 행 대응이 필요하다. | **못 가름**. 하나의 `turn_id`에 user가 추가된 뒤 `AgentMessage`가 앞 작업의 결과만 담을 수도 있다. | **못 가름**. `phase=final_answer`도 같은 턴의 여러 입력을 한꺼번에 마감할 수 있다. | 같은 `turn_id`의 비동기 아닌 `item_completed` 중 `item.type=AgentMessage`, `item.phase=final_answer`에 해당하는 공개 답과 성공 `task_complete`를 모두 확인한다. error·turn_aborted·실패 상태·종료 전 final 단독은 제외한다. |
| agy | **가름 · 실측 필요**. `TurnKey(destination,id,nonce)`, `execution_nonce`, `conversation`, `session`, `Live.inputs`와 실제 등록 입력 하나를 잇는다. | **못 가름**. `RecordedPrompt.steered` 및 DB member는 소비 증거다. `TurnOutput.body`에 기존 일의 후속 문장이 들어갈 수 있다. | **못 가름**. `reply_breaks`는 출력의 분할 지점이다. 질문 둘이 들어가도 `Recorded.terminal`과 body는 하나다. | `RecordedPrompt.completed()`, `Terminal::Done{conversation,body,sha256}`, `Plan.outcome()=Completed`, 마지막 순번·fingerprint·정산 receipt가 모두 맞아야 한다. Done은 취소·실패에도 생긴다. |

예를 들어 A 작업 중 B를 넣고 “A 결론 → B 답 → A 부록”이 하나의 종료 행 앞에 쌓이면 B 이후 전부, 마지막 글, 첫 답장 글 어느 것을 골라도 잘못 보낼 수 있다. 질문마다 **다른 닫힌 실행**이 검증되면 각각 판정한다. 같은 실행에서는 질문이 하나만 추가돼도 `imsg_reply.py --origin … --final`을 남긴다. 합류가 확정되고 대상과 공개할 답을 명시적으로 고른 경우에만 발송한다. 출처·권한·소비·발송 여부 자체가 불명인 경우에는 이 명령도 보류한다. 답 문구, 시간 간격, 마지막으로 말한 사람이나 에이전트의 추정으로 자동 분배하지 않는다.

### 판정은 기존 기록에서 한 번만 한다

기준은 공통 채팅 이동 브랜치(PR 12662) `e26f6d24736e73c74a880cd8ae966d3338f47f57`이다. 앞 초안 `e4b3e102d0`의 좌표를 이 트리에서 대조했다. 아래 `chat/`, `discord/`, `writer/`, `routes/`는 각각 `src/services/chat/`, `src/services/discord/`, `src/services/tui_o/writer/`, `src/server/routes/`이다. 줄 번호는 현재 코드, ‘신규’는 구현할 자리다.

1. `writer/reply_anchor.rs:22–76,88–93,214–279`의 `ReplyRef`는 디스코드 표시 위치로 둔다. `RunAnchor`의 start/end, opener/joined, contested, pieces에 **출처와 무관한 실제 입력 집합과 미확인 여부**를 보탠다. `writer/input_facts/native/projection/membership.rs:66–106,130–155,156–228`에서 `receipt::exact`로 묶은 등록 티켓을 Discord ID 필터 **전**에 수집한다. 같은 행의 표현만 하나로 합치고 같은 글을 두 번 쓴 입력은 둘이다. 직접 입력, 미등록 행, 충돌, 합류, 자동 작업과 화면 입력까지 반영한다. `answers()`는 다음 조각 전까지 자르고 Registered를 건너뛴다. 그 구간을 그대로 보내지 않는다.
2. `src/domain/human_input.rs:60–72`의 `is_discord_key`와 더 좁은 `is_real_discord_message_id_value`는 둘 다 합성 번호를 제외한다. `chat/input/turn_start.rs:62–75,100–133`, `chat/queue/input_owner/origin.rs:53–86`의 예약·안정 번호는 이 범위 밖이다. `anchor_of`, `PieceOwner::Discord`, `writer/deliver/prepared.rs:147–159,201–212`의 첫 미회신 본문 선택과 반응은 그대로 둔다. 실제 Discord 번호가 없어도 등록 입력은 집합에 남는다.
3. Claude는 `src/services/agent_protocol/claude_record.rs:29–44,84–108`, `writer/input_facts/native.rs:47–98,714–719,842–858,921`, `src/services/tui_o/shadow/identity.rs:55–85`, `src/services/tui_turn_state/claude_meta.rs:444–462`의 행·종료 구분을 재사용한다. Codex는 `writer/input_facts/native/codex.rs:68–95,112–166,175–206,273–302`의 부모·행·mirror·종료 대조를 재사용한다. `answered`로 정산된 실행이라도 실제 성공 종료 증거가 없으면 자동 발송을 열지 않는다.
4. `src/services/tui_input/human_frame/history/v2/native_proof.rs:11–26`의 `membership_row/range`, `closer_range`, run, 티켓과 `chat/finish/native_effects.rs:36–101,128–168,598–620`의 attempt·episode·execution_nonce·파일 세대가 일치해야 한다. 현행 `evidence.range`는 회원 행 끝부터 종료까지라서 그 앞에 있던 입력을 놓칠 수 있다. 최초 실행 경계부터 닫힌 범위 전체의 집합을 같은 projection에서 봉인해 `CapturedProof`에 싣는다. 회원 행 뒤만 보고 단독이라고 판정하지 않는다.
5. `chat/finish/native_completion.rs:138–170,192–222,248–274,296–297,482–510,526–557`의 `RunFold`는 Claude·Codex용이고 `answer()`는 해당 범위 전체다. 현재 재생은 원본 digest가 달라도 본문이 남을 수 있다. 발송에는 원본·본문 두 digest와 종료 revision 일치, 온전한 공개 최종 텍스트가 필요하다. 잘린 수집, 누락된 증거, `chat/finish/live_turn.rs:281`의 진행 중 본문, `chat/finish/native_completion.rs:318`의 무티켓 저장은 불허한다.
6. agy는 `chat/input/start/intake_turn/agy_recorded.rs:286–296,331–345,398–414,583–614`에서 시작한다. `src/services/tui_o/store/agy_spool.rs:4–41`은 출처 지문만 만든다. 실제 입력과 봉인은 `src/services/tui_o/store/agy_delivery.rs:22–39,59–100,163–174,708–731`에 있다. `src/services/agy_acp/relay/recorded_output.rs:87–109,182–187`, `chat/answer/agy/projection.rs:194–234`에서 steered, unproven, declined, screen_pending과 members를 대조한다. 명확히 반납된 입력은 다음 실행에서 다시 판정하고 미정산·직접 입력·followup·context_lost·자율 실행은 제외한다. `src/services/agy_acp/relay/output.rs:375–388,547–550,738`, `src/services/agy_acp/relay/recorded_turn.rs:910–944`, `chat/answer/agy/autonomous/screens.rs:19,140`의 화면 경계로 답을 추정하지 않는다.
7. `chat/answer/agy/live.rs:692–751,788–836`에서 판정 근거를 같은 봉인에 넣는다. `chat/answer/agy/plan.rs:120–133,171–211`, `chat/answer/agy/replay.rs:397–425`에서 재검증한다. `src/services/agy_acp/steering.rs:168–225`는 정산 후 합류 행을 지운다. **삭제 전** 같은 트랜잭션에서 집합을 대조하고 판정을 고정한다. 복구 때 빈 표나 `Live.inputs` 하나만으로 단독으로 바꾸지 않는다. 구버전 봉인에 필드가 없으면 자동 발송 0이다.

공통 결과는 `입력 티켓 집합, 실행 키와 세대, 원본 범위·지문, 성공 종료, 공개 답 참조·지문, 단독/혼합/미확인`이다. 디스코드는 이 근거로 기존 표시·정산을 계속하고 별도 발송 권한을 만들지 않는다. 서버는 단독 결과 한 개와 승인된 접수 한 건이 서로 유일하게 대응할 때만 자동 준비한다. `src/db/turns.rs:154–165,280–315`의 `consumed_origin_ids`에는 전달 표식도 섞일 수 있어 배열 길이로 입력 수를 세지 않는다. 다른 사람의 내용까지 없다는 의미상 보장은 행 구조만으로 얻을 수 없다. 공개 범위가 불명확하면 자동 발송을 보류한다.

## 2. 이슈 수용 기준 원문

- [ ] 폰에서 보낸 메시지가 10초 안에 세션에 들어간다(실측 5회)
- [ ] 에이전트가 회신 명령을 실행하지 않아도 답이 폰에 한 번 온다(Claude, Codex, agy 각 1회 실측)
- [ ] 다른 일을 하던 세션에 끼어든 메시지에도 그 물음의 답만 폰으로 오고, 하던 일의 글은 폰으로 가지 않는다(실측 2회)
- [ ] 맥미니 연결이 끊기거나 서버가 다시 켜져도 빠지거나 두 번 간 메시지가 0건이다(각 1회 실측)
- [ ] 등록되지 않은 사람의 메시지, 문자 메시지, 개인 대화는 읽어 오지 않는다(시험)
- [ ] 옛 받기 스크립트와 회신 명령, 회신 장부, 상주 등록이 지워지고 앞뒤 줄 수를 PR 에 적는다

이번 변경은 설계뿐이다. 1–5는 구현과 측정 전이다. 6의 명령 전면 삭제는 혼합 답 귀속이 풀릴 때까지 남는다. 수동 결과를 자동 회신 성공으로 집계하지 않는다.

## 3. 공통 채팅과 창구의 경계

`Cargo.toml:9,49`, `crates/adk-chat/Cargo.toml:2,9,30`을 따라가면 라이브러리 뿌리는 `src/adk_chat_lib.rs`이다. `src/services/chat/mod.rs:5`가 이를 다시 내보낸다. `src/adk_chat_lib.rs:92–102,161–165,320–331,404–405`는 서버의 target과 디스코드 파일도 직접 포함한다. 폴더를 옮긴 것만으로 의존 방향이 바뀌지는 않았다. 새 창구는 서버 조립부 → 기존 adk-chat의 공통 접수 및 adk-engine의 창구 업무 → adk-runtime의 값·저장(`src/adk_runtime_lib.rs:80–81,93,151–153`) 순으로 잇는다. 창구 업무는 디스코드 기능이나 adk-chat을 가져오지 않는다.

| 일 | 디스코드와 함께 쓰는 코드 | 디스코드만 | 아이메시지만 |
|---|---|---|---|
| 받기 | `chat/queue/human_input.rs:6–14`의 요청, 기존 사용자·권한·목표 검증 | `discord/receive.rs:215,551,656,686,792–800`의 gateway, 메시지·첨부·반응 | 기존 SSH로 구동한 필터, 허용 목록, 한 줄 스트림, 읽기 위치, 외부 답장 관계 |
| 입력 책임 | `chat/queue/input_owner/`의 티켓, 보관·소유자 선택, 순서·중복 판정, `chat/status/turn_deliver.rs:138–175`의 시작·대기 판단 | 실제 원문 번호와 표시용 답장, gateway 재수집 | 승인한 origin과 합성 티켓의 결합, 개인별 기본 채널, 전용 대화 범위 |
| 진행 | `chat/input/start/`와 `chat/queue/input_owner/target.rs:76–95`의 시작·재개·끼어들기, recorded writer와 세대 확인 | Discord thread 관측과 공개 권한을 기존 어댑터에서 제공 | 인용한 발송을 같은 사람·세션·스레드로 복원 |
| 완료 | 기존 native projection, `chat/finish/`, `chat/answer/agy/`의 집합·공개 답·완료 증거와 재생 | `ReplyRef`·첫 답장·분할·카드·상태 표시 | 증거를 등록 수신자에 결합, 단문 변환, 발송 한 자리, 명시 회신 |
| 저장·복구 | 기존 intake_outbox, mailbox, turns, session transcript, 메시지 outbox | Discord post receipt, A2UI·handoff의 기존 처리 | `src/services/imsg_reply/`, `src/db/imsg_reply.rs`의 승인·위치·발송과 관계, 기존 보내기 등록 |

**공통 쪽에는 창구 이름을 남기지 않는다.** 현 기준 `src/adk_chat_lib.rs`와 `src/services/chat`에서 대소문자 무시 `imessage|imsg_` 일치 파일은 시험 포함 20개다. 공통 루트가 끌어오는 파일도 함께 고친다. 구체적 이동은 다음과 같다.

- `src/adk_chat_lib.rs:102`의 전용 import를 없앤다. `src/adk_engine_lib.rs:133` 아래 기존 전용 업무는 유지하고 신규 `src/services/external_input.rs`로 실제 공용인 사람 입력, 저장 티켓, recorded writer 선택·복구와 완료 통지를 옮긴다. 기존 `src/services/imsg_reply/agy_input.rs:16–88,110–188,228–278`에서 카드·handoff와 공유하는 부분을 분리한다. `src/services/tui_o/store/agy_spool.rs:4–41`의 이름 있는 출처 타입은 중립적인 지문 값으로 바꾸고 전용 지문 생성과 옛 형식 해석은 전용 모듈에 둔다. 저장된 해시 도메인과 티켓 바이트는 보존한다. 단순 별칭으로 전용 모듈을 공통에 다시 내보내지 않는다.
- `chat/queue/input_owner/origin.rs:24–75,106–124`의 `Imessage`에는 이미 다른 사람 입력도 들어온다. `src/services/turn_orchestrator/queued_head/v2.rs:91–100`의 판정과 함께 `ExternalHuman`으로 통합한다. 서버가 검증한 사람 종류·불투명 티켓과 저장된 출처를 전달한다. decision·routine·restart의 구분은 유지한다. 기존 전용 `imessage_identity`의 계산은 어댑터가 맡고 `stable_identity` 소비처인 `chat/input/turn_start.rs:69`, `chat/queue/input_owner/start.rs:18–39`, `chat/status/headless_turn.rs:155–170`, `chat/status/turn_deliver/prepared.rs:172` 모두 같은 저장 키를 사용한다. 문자열을 보고 권한을 획득하는 분기를 없앤다.
- `routes/agents_turn_target.rs:143–160,473–479`는 공통에 컴파일된다. 기존 `imessage_deliver_required` 응답 결정은 서버 경계로 옮기고 공통에는 검증된 writer 필요 여부만 넘긴다. `discord/connect.rs:223–262`의 선택 함수도 채팅의 recorded writer 준비 확인으로 옮긴다. 기존 봇 기동 시 장착 순서와 generation 검증을 유지한다. `chat/input/start.rs:54–76`, `chat/finish/execution_context.rs:18,52`, `chat/input/start/intake_turn/agy_recorded.rs:219–240`, `chat/input/start/headless_turn/replay_start.rs:172–196`에서 중립 claim과 지문만 본다.
- `chat/status/turn_deliver.rs:35–36,204–232,252–265,292–297,336–358`의 전용 안내 생성과 회신 객체를 떼고 저장·실행 결합만 공용으로 남긴다. `chat/input/answer_style.rs:45–64`의 출처 제외는 검증된 사람 입력의 내부 정보 비표시로 바꾼다. `chat/input/start/headless_turn.rs:483`, `chat/queue/input_owner/start.rs:30`, `chat/input/start/provider_dispatch/owner_input.rs:556–566,1079–1100`, `chat/input/start/provider_dispatch/owner_input/acp_input.rs:150–175`의 안내 복원은 제거하고 큐 복원·거절은 유지한다. 사용자 원문·디스코드 본문·프롬프트에 회신 계약을 덧붙이지 않는다.
- 공통 시험의 출처 생성은 중립 fixture로 바꾸고 창구별 승인·표 이름·거절 검사는 기존 서버·DB 시험으로 이동한다. `chat/queue/input_owner/origin.rs:182`, `chat/queue/input_owner/target.rs:132`, `chat/status/turn_deliver.rs:509`의 인라인 시험도 포함한다. 전용 스키마 문자열과 과거 표현의 파싱은 저장·업그레이드 경계에만 둔다. `src/services/session_notice.rs:8–38`의 과거 제어문 노출 방지는 보존한다. 새 외부 채팅 trait, 공급자 파서, 별도 호스트 제어, 크레이트 분리는 추가하지 않는다.

## 4. 맥미니 안에서 먼저 거른다

기존 5초마다 SSH를 재사용하는 받기는 다른 대화 본문까지 건넨 뒤 거른다. 새 `scripts/imessage_channel_reader.py` 하나를 **기존 권한으로 승인된 SSH 세션 안에서만** 실행한다. 터미널 서버·별도 데몬에는 기록 접근을 맡기지 않는다. 연결·기기 권한, 포트, 열쇠, 보내기 상주 등록은 바꾸지 않는다. 현재 허가로 실행·전용 범위 판정·보내기 확인이 불가능하면 해당 기능을 켜지 않고 중단 사유를 기록한다.

1. 시작과 등록 변경 때 기존 등록을 한 세대로 읽는다. 읽기 실패·빈 목록·중복 대응·권한 불명은 본문 접근 0, 입력 전송 0이다. 열린 세대도 폐기한다. 보내기 전용 계정에 속한 허용된 일대일 대화, 그 상대와 등록자, 받은 방향, 서비스 iMessage, 반응·삭제·시스템 이벤트 아님을 **본문 취득 전** 현지 메타데이터에서 모두 대조한다. 같은 등록자의 개인 대화·다른 계정·단체·SMS도 제외한다. 모르는 범주를 허용으로 해석하지 않는다.
2. 같은 일관된 읽기 범위에서 통과한 행만 `text`, 없으면 `attributedBody`의 글자 부분을 푼다. 허용 조건과 등록 세대를 프레임 작성 직전 다시 확인한다. 첨부·미리보기·헤더·파일명은 보내지 않는다. 글자와 그림이 같이 있으면 글자만, 그림만 있으면 `unsupported`다. 해독 실패는 빈 글로 소비하지 않는다. 필터 밖 행의 본문·개인 식별자·오류 원본·거절 샘플은 stdout, stderr, 로그, 진단에 남기지 않는다.
3. 원본이 유지되는 동안 `(source_generation, ROWID)` 순서로 새 범위를 현지에서 1초 이내 간격으로 확인한다. 행 번호는 위치이고 중복 키는 기존 GUID에 대응하는 안정 `origin_id`다. 승인된 출처별 불투명 참조로 전달하며 구 키와의 일대일 대조를 인계한다. 재접속·리더 변경·등록 갱신 때 키를 다시 만들지 않는다. 원본 교체, 위치 역행, 재생 범위 소실, 지연 확정 행을 앞질러 건너뛸 가능성이 있으면 위치 진행을 멈춘다. 연속 확정 경계와 보존 가능 기간은 활성화 전 검증한다.
4. 서버 리더와 한 SSH 연결에서 양방향 UTF-8 JSON Lines를 쓴다. 한 줄 하나, 개행은 JSON 이스케이프, 최대 64 KiB, 버전 1이다. 알 수 없는 버전·타입·필드·초과·중간 절단은 ACK 없이 닫는다. 입력은 미확정 한 건까지만 내보낸다. 입력 ACK 대기 중에도 심박과 기존 발송 결과는 처리한다.

| 줄 · 방향 | 필수 필드와 처리 |
|---|---|
| `open` 서버 → 현지 읽기 프로그램 | `v, type, lease, scope, registry_rev, source_generation, after, mode`. mode는 신규·인계·재개를 구별한다. 실제 주소는 전송하지 않고 본문을 명령행에 넣지 않는다. |
| `ready` 프로그램 → 서버 | 같은 버전·범위·세대·등록판과 `floor, head`. 최초 설치에만 현재 확정 head를 시작 위치로 영속화한 후 ACK한다. 그 다음부터 새 글이다. 인계·재개에 head 초기화 금지. |
| `input` 또는 `unsupported` 프로그램 → 서버 | 공통 `v, type, lease, scope, registry_rev, source_generation, prev, pos, origin_id, person_ref, conversation_ref`와 선택 `reply_ref`. input에만 `text`, unsupported에는 고정 사유만 둔다. |
| `advance` 및 `ack` | 허용 범위에서 처리할 글이 없는 구간은 본문 없는 불투명 위치 전진만 통지한다. 불허 대화의 건별 정보는 없다. 서버는 이전 위치 일치와 연속 구간 확정 후 `lease, pos, receipt`로 ACK한다. |
| `sent_ref`, `send`, `result` | 확인 발송 관계, 기존 보내기 등록에 한 번 넘길 `action_id, scope, recipient_ref, payload, digest`, 그 결과 `action_id, digest, sent_ref, status`. 실제 발송 참조와 수신 범위는 현지에서 대조한다. 관계 등록에는 본문이 없다. |
| `ping/pong`, `closed` | 2초마다 세대와 상태만 교환한다. 3회 누락·EOF·세대 교체면 연결을 닫고 1·2·4·8초 상한의 재접속 간격을 쓴다. 정상 ready 뒤 초기화한다. 상태 신호는 위치를 옮기지 않는다. |

합성 입력 한 줄의 예시는 다음과 같다. 위치와 대화·사람 표기는 실제 식별자와 무관하다.

```json
{"v":1,"type":"input","lease":"L2","scope":"S","registry_rev":"R","source_generation":"G","prev":"P","pos":"Q","origin_id":"O","person_ref":"A","conversation_ref":"C","reply_ref":"F","text":"청록"}
```

`src/server/worker_registry.rs:150,191`의 LeaderOnly로 부팅 정산 뒤 등록한다. `src/server/worker_registry/registry.rs:63–79,114–119,423–432,455–497`, `src/services/cluster/node_registry.rs:62–68,97–105`의 리더 epoch 종료에 읽기와 새 송신을 중단한다. 로컬 epoch만으로 노드 간 순서를 정하지 않는다. PG의 출처별 배타 임대와 증가 세대를 받아 모든 위치·접수·발송 전이에 대조한다. 맥미니도 같은 출처에서 한 프로세스만 잠금을 갖고 EOF·심박 만료 때 반납한다. 옛 잠금 해제와 새 세대 확인 전에는 두 번째 읽기를 열지 않는다. 이전 세대 프레임·지연 ACK는 무효다. 재생은 가능하고 중복 접수는 불가하다.

## 5. 세션 선택, 접수와 복구

### 어디에 넣는가

`threads.jsonl`의 관계를 PostgreSQL `imsg_thread_refs`로 한 번 이전한다. 키는 전용 계정·대화·등록자·확인된 발신 참조다. 값은 발신 순번, 등록 세대, agent, provider, 논리 채널, 실제 스레드, session key, 재개할 원세션 식별자와 확인 증거다. 본문을 복제하지 않는다. `register_thread`를 쓰는 외부 발송자도 **확인된 발송**과 원래 허용된 대상이 일치하는 관계만 등록한다. 기존 보내기 등록이 소비하는 폴더에 제어 파일을 섞지 않는다. 현지에서 `register_thread`가 남긴 확인 관계를 프로그램이 `sent_ref`로 내보내고 PG 반영 ACK까지 같은 참조로 보존한다. 서버 답의 관계는 발송 확인과 같은 거래에서 저장한다. 외부와 내부가 같은 참조를 보고하면 한 건으로 합친다. 확인 순번은 출처가 부여한다. 접속 순서, 도착 시각으로 최신을 바꾸지 않는다.

- 인용 참조가 있으면 그 세션과 **그 스레드**부터 찾는다. 외부 확인이 아직 안 들어왔으면 앞선 관계부터 인수하고 재평가한다. 참조 불일치·다른 사람·부모 변경·모호함은 보류한다. 임의로 기본 채널에 보내지 않는다.
- 인용이 없으면 같은 허용 범위에서 직전까지 확인된 마지막 발송의 세션, 그런 관계가 없으면 등록자별 기본 채널 순이다. 순서가 불명인 미확인 발송이 앞에 있으면 보류한다. 세션 선택은 최초 접수와 함께 고정한다. 재생 때 새로 생긴 마지막 답으로 바꾸지 않는다.
- `routes/agents_turn_target.rs:47–140,319–345,408–437` 및 `routes/agents_turn_target/thread.rs:13–89`로 등록·provider·실제 부모를 검증한다. `chat/status/turn_deliver/prepared.rs:61–104,107–133`은 현재 일반 cold thread에 `thread_cold`를 돌려준다. 기존 thread.claim_input·소유 확인에 **검증된 재개 대상**을 추가하고 `chat/input/start/headless_turn.rs:434–441`의 resume, `chat/input/start/unverified_thread_resume.rs:22–59`의 실패 처리를 쓴다. 같은 세션 재개가 확인되지 않으면 새 세션으로 대체하지 않는다. 별도 fork를 띄우지 않는다.

### 승인된 한 건을 어느 지점에서 책임지는가

`routes/agents_turn_deliver.rs:125–183,223–300`의 요청 검증 이후 부분을 서버 내부 함수로 추출한다. 리더는 실제 등록에서 얻은 사람과 허용 대상을 넘겨 **직접 호출**한다. 자기 HTTP 호출이나 `start` 후 409를 받고 `deliver`를 다시 부르는 경합을 없앤다. 기존 HTTP 호출자 구분, 사용자·채널·스레드·노드 승인과 카드 승인 순서를 유지한다. 외부에서 `source` 또는 metadata를 흉내 내도 전용 수신 증명과 발송권을 만들 수 없다. 전용 키 공간을 공개 요청이 먼저 차지하지 못하게 한다.

`src/services/imsg_reply/admission.rs:54–105,142–181,221–253,295–325`와 `src/db/imsg_reply.rs:84–141,197–240`은 예약, 실제 전달, 정산이 떨어져 있다. `admitting`이나 `unknown`, 미완료 audit 파일만으로는 재전달 여부가 정해지지 않는다. 새 수신은 다음 순서로 확정한다.

1. 승인과 기존 `replay_existing/replay_with_hash`의 동일성 검사를 공유한다. 범위, 등록자, 원본 참조, agent/provider·대상·부모, 요청 지문이 다르면 충돌이다. 기존 `origin_id` PK가 전역 기준이고 짧은 합성 번호만으로 동일성을 결정하지 않는다. 수신 위치별 동일성도 유일하게 묶는다. `src/services/imsg_reply/agy_input.rs:90–108`의 부모 지문을 유지한다.
2. **한 PG 거래**에서 출처 세대와 `prev`를 잠그고 확인한다. 현재 승인·대상 버전을 재검증하고 기존 origin 행, 합성 message ID와 저장 티켓, 목표·본문 지문, 실제로 복원 가능한 intake_outbox receipt와 delivery, 처리 위치를 함께 쓴다. `src/db/replay_disposition/write/start.rs:6–16,36–59`의 `register_or_reuse_on_tx`, `src/services/cluster/intake_router_hook/owner_record/custody.rs:10–31,60–111,125–144`의 `stage_inner`를 기존 거래를 받는 본체로 분리한다. 신규·기존 반환 양쪽에서 바깥이 한 번만 commit한다. 채널 잠금 → receipt → delivery 순서와 소유 세대·home revision 대조를 보존한다. 단독 replay_only 행, 메모리 큐, 보관되지 않은 예약은 접수로 세지 않는다.
3. 새 `imsg_channel_cursor`와 기존 의무 행의 intake 참조를 연결한다. 한 delivery에 한 티켓, 동일한 `(provider, 실제 채널, 합성 ID)`에 다른 origin은 거부한다. 거래가 끝난 뒤에만 ACK하고 소유자를 깨운다. `admission=admitting` 중에도 완전한 보관 쌍이 있으면 그 쌍으로만 계속한다. 실제 시작·대기·합류는 뒤에 정산한다. 불변 중복 키와 증명은 24시간 의무 만료 뒤에도 재생 가능한 동안 유지한다. 같은 origin이 다시 오면 승인과 저장 범위 대조 후 기존 receipt를 반환한다. 위치 역행·뛰어넘기·중복 전달이 없다.
4. `unsupported`나 올바른 등록의 확정적인 입력 거절에는 실행 delivery 대신 종결 사유와 한 번의 실패 알림 결정을 같은 거래에 남긴다. 인가 없는 행은 접수 대상 밖이다. 일시적인 대상 불명·저장 장애·충돌은 ACK하지 않는다. 필터 제외 구간은 검증한 advance만 반영한다.
5. `src/services/cluster/intake_worker.rs:432–460,623–672`에서 저장된 delivery ID에 연결된 출처를 복원한다. 현재 `verified_human`만 켜면 DiscordHuman이 된다. `chat/input/start/intake_turn/worker_entry.rs:6–41,59–99`도 agy 결합을 보류하고 `discord_input`으로 키를 다시 짠다. 저장한 키·권한·티켓을 조회하는 공통 진입을 기존 dispatch 앞에 두고 같은 소유자만 인수한다. `chat/input/dispatch/replay_admission.rs:5–33,68`, `chat/input/start/headless_turn/replay_start.rs:227–265`의 discord/headless 키를 교차 재생성하지 않는다. 바인딩 유실·조회 오류 시 Discord 경로로 떨어지지 않는다.
6. `chat/queue/input_owner/ingress.rs:648–667`의 합성 입력 거절은 유지한다. 소유 노드는 `chat/input/start/provider_dispatch/owner_input.rs:881–916` → `chat/queue/input_owner/start.rs:9–69`의 `admit_synthetic`과 `chat/queue/input_owner/admission.rs:19–31,65–94`의 티켓 조회·원본 재사용을 쓴다. `chat/status/turn_deliver.rs:204–222,252–278,336–358`의 새 번호 예약도 저장 티켓에 맞춘다. `bind_episode(..., None)`의 빈 nonce에 임의 값을 넣지 않는다. 실제 attempt와 nonce를 얻은 뒤 `src/db/imsg_reply.rs:243–294`의 episode·queue 결합을 한 번 확정한다.
7. 바쁘면 기존 입력 소유자가 즉시 Claude·Codex 주입 또는 agy steering을 시도한다. `chat/status/turn_deliver/prepared.rs:150–202,204–224`는 현재 `reply.is_none()`일 때만 agy steering을 시도한다. 회신 안내와 입력 승인 결합을 분리해 검증된 사람 입력은 같은 선택을 받게 한다. `Joined`는 한 번의 합류, `Held`는 대조 대기, `Queue`만 같은 티켓으로 큐에 간다. writer 불명이나 이중 소유 때는 새 실행을 열지 않는다. 일반 worker로 agy의 로컬 결합 보류를 우회하지 않는다.

| 장애 시점 | 복구 주체와 결과 |
|---|---|
| 읽기 중 끊김·거래 전·거래 중 종료 | 읽기 담당이 마지막 PG 위치 뒤부터 다시 읽는다. 롤백된 origin·보관·위치는 모두 0이다. |
| commit 직후 ACK 유실·이전 리더 뒤늦은 전송 | 새 리더가 저장된 쌍을 찾고 동일 receipt로만 응답한다. 이전 세대 쓰기와 두 번째 보관·실행은 허용하지 않는다. |
| ACK 뒤 소유자 깨우기 전·다른 컴퓨터로 인계 | 기존 intake worker가 held·미시작 delivery를 재발견한다. `src/services/cluster/intake_router_hook/owner_record/plan.rs:186–228,270`의 재배치와 `src/services/cluster/intake_router_hook/owner_record/input_start.rs:18–82`의 원본·세대 확인을 쓴다. 로컬 차단·원격 보류는 유지한다. |
| 티켓 접수·주입 도중 서버 재시작 | 소유자가 티켓 상태, front, episode, 소비 receipt를 대조한다. 이미 처리됐으면 정산만, 미시작이 증명되면 같은 티켓만 진행한다. `started_unclassified` 등 소비 불명은 보류한다. |
| 종료 정산 직전·직후 재시작 | native는 `chat/finish/native_effects.rs:457–517`에서 receipt와 정확한 공개 답 저장 후 effect ACK 전까지 같은 proof로 결정한다. agy는 `chat/answer/agy/projection.rs:346–369,412–429`에서 기존 거래에 넣는다. 재생 시 이미 있는 결정을 재사용한다. |
| 준비 뒤·외부 인계 전후 종료 | 아래 발송 경계를 넘지 않은 준비만 진행한다. 경계를 넘은 경우 확인 재조회만 허용한다. |

원본 보존, 유효한 등록, 연결·저장소·소유자 복구와 공정한 재처리 아래 승인된 텍스트는 결국 한 번 접수된다. 접수와 실제 세션 입력을 별도 계측한다. 미확정 주입·외부 부수효과까지 무조건 무손실이라고 할 수 없다.

## 6. 발송 한 번과 실패 알림

`migrations/postgres/0139_imsg_reply_obligations.sql:2–50,53–104`의 `imsg_reply_actions`를 쓴다. 현재 이 표 이름의 직접 참조는 마이그레이션과 시험에만 있다. `migrations/postgres/0152_imsg_external_admission.sql:1–5`가 허용한 external은 카드·handoff 접수에 필요하다. 기존 두 표·FK·이미 적용한 마이그레이션은 유지한다. 새 마이그레이션 하나에서 다음을 적용한다.

- `UNIQUE(origin_id,purpose,action_key)`와 미해결 한 자리만으로는 키가 다른 final, 이미 끝난 final 뒤 fallback을 막지 못한다. `purpose IN ('final','fallback')`에 **상태와 무관하게 origin당 평생 한 행**만 허용한다. 자동·명시 final, 거절·글자 없음 fallback 모두 이 제약 안이다. 기존 충돌을 검사하고 발견 시 자동 삭제·선택 없이 중단한다. `source=imessage`, 승인된 수신 증명과 등록 범위, 해당 결정 종류를 잠근 뒤에만 준비한다. external이나 오래된 예약만으로는 준비할 수 없다.
- 준비의 고정 키는 `origin_id + 결정 종류 + 실행·답 증거 지문`이다. 수신 범위, 공개 답 버전, 변환된 바이트·지문과 action UUID를 같은 행에 고정한다. 동일 요청은 현재 상태만 돌려주고 다른 본문·대상은 충돌이다. 준비 이후 내용을 재생성하지 않는다. 한 실행의 자동 답 지문은 원본 실행과 대상 티켓으로 유일하게 묶어 다른 origin으로 복사하지 않는다. 권한이 철회되면 노출이나 발송을 멈춘다.
- `claimed`(준비) → `handing_off`(한 송신자만 조건부 갱신 후 commit) → `submitted`(기존 보내기 폴더에 인계됨) → `sent`(확인) 또는 `unknown`(결과 모름)이다. `handing_off`와 `submitted`를 상태 제약과 미해결 인덱스에 추가한다. `sent_at`은 `sent`에만 허용하고 확인 증거를 필수로 한다. `not_sent`는 인계 전 확정 실패에만 쓴다. 전송 직전 세대와 현재 권한을 다시 검사한다. `handing_off`에 들어간 이후 다른 노드·새 연결·명시 명령 모두 다시 인계할 수 없다.
- 보내기는 기존 맥미니 등록을 쓴다. 폴더에 썼다는 응답은 제출 증거다. 현지의 `is_sent=1`인 새 보낸 행을 **해당 action과 수신 범위, 고정 본문 지문, 고유 발송 참조**에 일대일로 귀속할 수 있어야 `sent`다. 확인·관계·종결을 같이 commit한다. 현재 이 결합이 가능한지는 실측이 필요하다. 단순 최신 행·시각·본문 일치만으로는 확인하지 않는다. 기존 등록이 정확한 결합을 제공하지 못하면 자동 발송은 켜지 않는다.
- 인계 시작 후 응답 유실, 재시작, 서로 다른 확인 후보는 `unknown`이다. 늦은 정확한 영수증에 의한 `unknown → sent` 정산만 허용한다. 인계 직전 죽으면 실제 0회, 직후 죽으면 1회일 수 있다. 외부 부수효과와 PG를 한 거래로 묶을 수 없어 이 구간의 무손실은 보장할 수 없다. 인가된 원래 디스코드 대화에 “아이메시지 답이 전송됐는지 확인하지 못했어요. 중복을 막기 위해 자동으로 다시 보내지 않습니다.”를 action별 한 번만 낸다. 권한 불명은 비공개 진단만 남긴다.

**본문과 사용자 표시.** 공급자가 최종 공개한 답만 순서대로 모은다. 생각·도구 입출력·중간 진행·footer·내부 경로·비공개 링크를 제외한다. 표는 행마다 ‘열 이름과 값’, 코드는 울타리를 벗긴 들여쓰기와 줄바꿈으로 보낸다. 파일·그림 데이터는 전송하지 않는다. 공개 첨부만 있는 답에는 “파일은 원래 대화에서 확인해 주세요.” 한 건만 허용한다. 공개 여부가 불분명하거나 본문과 공개 첨부가 모두 없거나 `NO_REPLY`이면 자동 답을 만들지 않는다. 최대 유니코드 코드포인트 1,500개 안에서 조합 문자 묶음이 끊기지 않게 자른다. 길면 “ … 나머지는 원래 대화에서 확인해 주세요.”까지 상한에 포함한다. 여러 메시지로 나누지 않는다.

확실한 입력 거절은 “메시지를 세션에 넣지 못했어요.”, 글자 없는 허용 입력은 “글자만 전달할 수 있어요.”를 같은 수신자에게 한 번 보낸다. 권한·소비 불명, 일시 대기, 거절된 사람에게는 0회다. 회신 재촉, 진행·만료·상태 알림은 만들지 않는다. 정상 디스코드에는 사용자 원문과 공개 답만 남긴다. 사용자가 직접 쓴 ‘회신’ 문장은 지우지 않는다. `routes/imessage_input_notice.rs:8–67,81–115`의 옛 머리말과 회신 줄 파서를 제거하고 승인 원문을 직접 쓴다. `src/services/message_outbox/source_registry.rs:4,106`와 `src/domain/outbound/outbox/source.rs:23`의 loopback 제한을 유지한다. 원문은 채널·origin, 불명 고지는 채널·action의 서로 다른 outbox 중복 키를 쓴다. 저장한 접수·불명 상태에서 빠진 enqueue를 재개하되 이미 발행한 글은 다시 만들지 않는다.

### 정할 것

| 선택할 계약 | 채택 의견 |
|---|---|
| 섞인 답 명령 | 기존 `imsg_reply.py --origin … --final`만 남긴다. 기존 승인된 실행자가 해당 요청에 대한 공개 답만 명시하고 서버가 `mixed` 결정을 확인한 뒤 한 자리를 얻는다. 자동 대상으로 확정됐거나 입력 소비가 불명인 경우는 거절한다. 수신자 지정, 진행 회신, 원문 조회, 파일 직접 전송은 없앤다. 전체 턴을 복사하거나 다른 질문과 공유하지 않는다. |
| 서버에 명시 답을 전달하는 방법 | 기존 인증과 호출 권한이 있는 서버의 기존 포트에 `POST /api/agents/{id}/turn/reply` 하나를 둔다. 외부 명령만 호출한다. 입력은 `origin_id, execution_ref, text`로 제한하고 현재 실행자·대상 세션·등록자·소비 티켓·혼합 결정을 대조한다. 합류가 확인된 원본 티켓의 불투명 origin과 실행 참조를 기존 도구 문맥에서만 조회한다. 대화 본문에 명령이나 식별자를 붙이지 않는다. 명령은 원래 요청의 origin을 지정하고 답은 표준 입력에서 받는다. 실행 참조는 인증된 호출자의 문맥과 서버의 티켓 결합으로 검증한다. 종료 전에 제출하면 발송하지 않고 같은 의무 행에 후보 하나만 두며 종료가 혼합으로 확인될 때만 채택한다. 단독이면 후보를 버리고 원래 자동 답을 쓴다. 권한 없는 호출은 본문 처리 전 거절하고, 동일 요청에는 기존 결과, 다른 요청에는 충돌, 종료 판정 전에는 대기 결과를 준다. 명시할 문장을 가를 수 없으면 보류한다. 기존 권한으로 해당 실행 범위를 증명할 수 없다면 새 열쇠를 발급하지 않고 이 연결을 중단한다. |
| 외부 발송자 연결 | `imsg_send.py`의 기존 send·`register_thread` 표면을 보존한다. 현지에서 확인한 관계만 같은 스트림으로 서버에 등록한다. 일반 수신자·세션 지정 API나 새 포트를 열지 않는다. |

## 7. 상태 모델과 진입점 전수표

구현 때의 모델은 승인된 입력별 위치·접수·소비, 실행별 전체 입력과 종료, origin별 최종 발송 한 자리, 읽기 세대와 소유 세대를 따로 둔다. 이번에는 상태 차트 파일을 바꾸지 않는다. ‘신규’는 구현할 파일을 가리키며 아직 코드 줄이 없다.

| 전이 | 현재 코드 좌표 | 구현에서 추가·변경할 자리 |
|---|---|---|
| 비활성 → 읽기 권한 획득·첫 위치 설정 | `src/server/worker_registry.rs:150,191`, `src/server/worker_registry/registry.rs:63,114,423–432` | 신규 `src/server/imessage_channel.rs`가 출처 임대와 인계 모드를 검증한다. |
| 새 글 → 거름·읽음 또는 글자 없음 | 서버에 현지 필터 없음 | 신규 `scripts/imessage_channel_reader.py`의 범위 검증·본문 해제·프레임 작성, 신규 `src/server/imessage_channel/stream.rs`의 검증 |
| 읽음 → 접수·ACK / 재생 / 충돌 | `routes/agents_turn_deliver.rs:135,223–300`, `src/services/imsg_reply/admission.rs:142,221–253`, `src/db/imsg_reply.rs:84–141`, `src/services/cluster/intake_router_hook/owner_record/custody.rs:86–143` | 신규 `src/services/imsg_reply/channel.rs`, `src/db/imsg_reply/channel.rs`가 승인·티켓·보관·위치를 원자 확정한다. |
| 연결 끊김 → 마지막 확정 위치 재개 / 리더 교체 | `src/server/worker_registry/registry.rs:455–497`, `src/services/cluster/node_registry.rs:62–68,97–105` | 신규 stream과 채널 저장소가 이전 세대 효과를 차단한다. |
| 접수 → 소유자 지정·교체 / 재시작 → 보관 재개 | `src/services/cluster/intake_router_hook/owner_record/custody.rs:156,394`, `src/services/cluster/intake_router_hook/owner_record/plan.rs:186,218,270`, `src/services/cluster/intake_router_hook/owner_record/input_start.rs:18–82`, `src/services/cluster/intake_worker.rs:432–460` | 동일 등록 티켓·미시작 증거로만 인계한다. |
| 접수 → 턴 시작·재개 / 보류 → 같은 증거로 정산 | `chat/status/turn_deliver.rs:138–175,200–234,292–331`, `chat/queue/input_owner/start.rs:42–69`, `chat/status/headless_turn.rs:139–193` | 저장된 합성 예약과 기존 세션·스레드 소유자를 결합한다. |
| 진행 → 한 입력 끼어듦 → 두 번째 입력 또는 Discord 합류 | `chat/queue/input_owner/target.rs:76–95`, `chat/queue/input_owner/effect/claude.rs:30`, `chat/queue/input_owner/effect/codex.rs:31–48`, `chat/status/turn_deliver/prepared.rs:150–222` | 개별 티켓을 기존 실행 집합에 넣고 합류할 때 단독 후보를 무효화한다. |
| 진행 → 답 끝 / 실패·거절·취소 | `chat/finish/native_effects.rs:36–101,457–517`, `chat/answer/agy/live.rs:571,726–751,788–836`, `chat/answer/agy/replay.rs:397–425` | 공통 종료 증거를 한 번 봉인한다. 실패·취소는 자동 준비하지 않는다. |
| 답 끝 → 단독 자동 / 혼합 명시 대기 / 증거 부족 보류 | `writer/reply_anchor.rs:30–76`, `writer/input_facts/native/projection/membership.rs:156–228`, `chat/answer/agy/projection.rs:194–234,412–429` | 신규 `src/services/external_input.rs`에서 같은 결과를 정산한다. 명시 요청은 신규 `routes/imessage_reply.rs`에서 검증한다. |
| 단독·명시·확정 거절 → 준비 | `migrations/postgres/0139_imsg_reply_obligations.sql:53–104`, 현행 발송 호출 없음 | 신규 `src/services/imsg_reply/send.rs`와 `src/db/imsg_reply/actions.rs`가 final 또는 fallback 한 자리만 잡는다. |
| 준비 → 인계 시작 → 보냄 → 확인 / 결과 모름 → 늦은 확인 | 같은 마이그레이션 74–91행, `routes/imessage_input_notice.rs:81–101` | 신규 stream·actions에서 인계 전 조건부 갱신, 확인 관계 저장, 미확인 고지. 결과 모름에서 보내기 전이 없음 |
| 진행 → 명시 후보 보관 → 혼합 채택 또는 단독 폐기 | `chat/finish/native_effects.rs:457–517`, `chat/answer/agy/projection.rs:412–429` | 신규 `routes/imessage_reply.rs`와 send가 같은 origin을 잠근다. 후보 자체는 발송권이 없다. |
| 외부 발송 확인 → 관계 인수·재생 → 다음 인용 해석 | `routes/agents_turn_target.rs:408–437`, `routes/agents_turn_target/thread.rs:13–89` | 신규 stream·채널 저장소에서 발송 참조와 범위를 대조한다. |

| 진입점 | 코드 좌표와 수렴점 |
|---|---|
| 실제 새 입력·ACK·재연결·부팅·리더 변경 | 신규 현지 reader ↔ 서버 worker. `src/server/worker_registry/registry.rs:28–40,468–497`부터 같은 접수로 재생한다. |
| 기존 HTTP start·deliver·handoff·origin 없는 요청 | `routes/domains/runtime.rs:127–130`, `routes/domains/agents.rs:36` → `routes/agents.rs:246,382,437,568,742,783`, `routes/agents_turn_deliver.rs:64–78,125–135,317–350`. 기존 외부 입력 권한과 재조회만, 새 발송권 없음 |
| origin 있는 요청·승인 카드·recorded 입력 | `routes/agents_turn_deliver/origin_admission.rs:9–82,99–130`, `routes/agents_turn_deliver/agy_input.rs:12–31,60–105`, `routes/agents_turn_deliver/audit.rs:32–57`, `routes/agents_turn_deliver/card.rs:17,110,171`. 옛 chat_cards 호출은 `discord/button_cards.rs:333–356,381–418`로 이동했다. `routes/domains/runtime.rs:31`의 카드 입구도 유지한다. |
| 디스코드 실시간·직접·prepared·스레드 | `discord/receive.rs:215,551,686,792`, `chat/status/turn_deliver.rs:361–374,440–463`, `chat/status/turn_deliver/prepared.rs:25–60,107–133`, `routes/agents_turn_target/thread.rs:13–89` → 같은 입력 소유자. 다른 창구 입력은 혼합 판정에 포함한다. |
| 원격 worker·mailbox 복구·대기 앞글·agy 바인딩 복원 | `chat/input/boot.rs:40,105`, `chat/input/start/intake_turn/worker_entry.rs:6–99`, `chat/input/start/provider_dispatch/owner_input.rs:881,916,938,1079–1100`, `chat/input/start/provider_dispatch/owner_input/acp_input.rs:150–175` → 같은 보관·소유·정산 |
| native 실시간·재생·티켓 없는 종료 | `chat/finish/native_effects.rs:271–275,364,457–517`, `chat/finish/receipt.rs:6–46`, `chat/finish/native_completion.rs:318,526,560`. 티켓 없는 종료·진행 화면·거절은 자동 경로에서 제외한다. |
| recorded 실시간·복구·자율 실행 | `chat/input/start/intake_turn/agy_recorded.rs:583–614`, `chat/answer/agy/replay.rs:299,329,397–425`, `chat/answer/agy/autonomous/screens.rs:19,140`. 동일 봉인만 정산하고 자율 실행은 제외한다. |
| 명시 회신·실패 알림·발송 복구·외부 관계 등록 | 신규 reply·send·stream → actions. 외부 `register_thread`는 확인 관계만 쓰며 발송을 재개하지 않는다. |

구현 묶음에서 `docs/statecharts/i12528/ImessageChannel.tla`와 설정을 만든다. TLC로 입력 두 개와 디스코드 한 개, 실행 두 개, 리더·소유 세대 둘, ACK 유실과 임의 지점 끊김·재시작·인계·두 합류 순서를 탐색한다. 안전식은 origin별 접수 수 ≤ 1, 확정 위치 앞 승인 입력의 보관 누락 0, 답별 외부 인계 ≤ 1, 자동 본문의 다른 작업 조각 0, 폐기 세대 효과 0이다. 정상화와 보존 가정 아래 승인된 입력은 결국 접수된다. 먼저 위치 선행, 이전 세대 허용, 혼합 전체 전송, unknown 재전송 모델의 반례를 각각 남긴 뒤 정상 모델의 불변식과 조건부 진행성을 확인한다.

## 8. 전환과 삭제 순서

1. 구현은 한 묶음이다. 동작을 끈 채 기존 허가만으로 현지 차단, 원본 보존·위치, 세 공급자별 단독 증거, writer·원격 보관, 발송 영수증과 등록 경로를 합성 입력으로 검증한다. 설치 전·등록 없음에는 SSH·스풀·전역 초기화를 시작하지 않는다.
2. 기존 받기 상주 등록과 예약 재시작을 중지하고 프로세스·미완료 호출 종료를 확인한다. 마지막으로 **연속 확정한** 위치, pending 원본·중복 키, 확인된 발송 관계와 미확정 발송을 구분해 한 번 인계한다. 과거 장부의 pending을 무조건 재전달하지 않는다. 구 처리의 공백이나 이미 넘긴 발송을 판별할 수 없으면 전환을 보류한다.
3. 새 origin·티켓과 기존 키의 대응, 미완료 건과 확인 관계를 PG에 반영한다. 인수 뒤 옛 장부 쓰기와 옛 명령의 직접 발송을 막고 새 reader 한 개를 그 위치 다음부터 연다. 인계 동안 온 새 글도 재생한다. 구·신 reader 동시 활성 시간은 0이다. 현지 기존 보내기 상주 등록은 삭제하지 않는다.
4. 확인 뒤 옛 받기·재촉·상태 알림·장부 의존과 프롬프트를 제거한다. `src/services/imsg_reply/mod.rs:37–62,70–81,103–135`의 진행·최종 지시와 `ADK_IMSG_OBLIGATIONS`, `routes/agents_turn_deliver.rs:56–61,164`의 스위치, 시험 환경 키 `src/config/test_instance/environment.rs:130`을 함께 걷어낸다. 스위치를 단순히 끄면 `routes/agents_turn_deliver/agy_input.rs:60–64`가 external로 저장하므로 먼저 서버 수신 증명으로 바꾼다. 전용 안내가 필요했던 경로는 3절 전부다. 기존 DB 접수·감사·거절·재생 계약은 유지한다.
5. 되돌릴 때 새 접수·발송을 멈추고 임대·현지 잠금 종료를 확인한다. 확정 위치와 접수·발송 증거를 유지하고 `handing_off/submitted/unknown`은 확인만 한다. 동일한 현지 선별과 단일 발송 제약을 지키는 버전에만 인계한다. 현재의 사후 필터 스크립트로 자동 복귀하지 않는다. 조건 미충족 시 받기는 중지하고 기존 승인 범위의 명시 처리만 남긴다. 새 reader를 끄기 전에 옛 reader를 켜지 않는다.

### 저장소 밖 파일별 예산

외부 원문이 이 환경에 없는 네 스크립트의 현재 줄 수는 인계 자료 수치다. 아래 앞뒤 수치는 원시 줄 기준이다. 예상치는 구현 전에 잡은 작업량이며 실제 삭제량은 전환 PR에서 같은 파일별로 다시 잰다. 목록이 없거나 데이터인 행은 합계에서 제외한다.

| 외부 대상 | 현재 → 예상 | 처리 |
|---|---:|---|
| `imsg_inbound.py` | 649 → 0 | 기존 반복 조회·사후 필터·자기 HTTP·상태 알림 제거 |
| `imsg_send.py` | 525 → 490 | 장부·상태 관련 약 70줄 제거, 확인 관계 전달 약 35줄 추가. 기존 send·register_thread 유지 |
| `imsg_reply.py` | 99 → 48 | 직접 보내기·진행·장부 등 약 85줄 제거, 명시 final 전달 약 34줄 추가. 혼합 해소 후에만 0 |
| `imsg_fork.py` | 366 → 366 | family-profile-probe 의존이 끝날 때까지 보존 |
| `agentdesk-issue-pipeline/scripts/imsg_brief.py` | 127 → 127 | 현지 계수. 83행 send 호출 호환, 직접 등록 호출을 가정하지 않는다. |
| `agentdesk-issue-pipeline/scripts/merge_ready_watch.sh` | 335 → 299 | 현지 계수. 5·56–68·310–311행의 imsg_pending, 9·183–199·322–323행의 imsg_unanswered 제거, 249행의 전용 seen 참조만 제거 |
| **위 여섯 파일** | **2,101 → 1,330** | **삭제 약 841, 추가 약 70, 순감 약 771줄**. 이 중 옛 받기와 두 감시 분기만으로 순감 685줄 |
| `agentdesk-issue-pipeline/scripts/test_merge_ready_watch.py` | 568 → 약 530 | 시험 별도. 35·121–138·315–333행의 폐기된 알림 전용 준비와 시험 정리 |
| `imessage-decision-alert/notify.py` | 미측정 → 현행 유지 | 기존 발송과 관계 등록 검증 |
| `family-morning-briefing/send_briefing_imessage.py` | 미측정 → 현행 유지 | 기존 호출 호환, 가족에게 시험 발송 금지 |
| `family-profile-probe/probe_headless.py` | 미측정 → 현행 유지 | fork·send 의존 유지 |
| `_shared.prompt.md` | 미측정 → 일반 안내 0 | ‘아이메시지 요청 회신 계약’ 절과 요약 줄 제거. 명시 답 대상에만 기존 도구의 한정된 사용법을 둔다. |
| 구 받기 상주 등록 | 파일명·줄 수 미제공 → 활성 0 | 재시작 예약 포함 제거. 기존 보내기 등록은 그대로 |
| 재촉·상태 알림 별도 스크립트·등록 | 파일명·줄 수 미제공 → 활성 0 | 전환 전 소유 환경에서 파일별 목록·줄 수 확보. 위 스크립트에 포함된 줄은 중복 차감하지 않는다. |
| 구 회신 장부, `threads.jsonl`, 읽기 위치·미답변 seen 파일 | 데이터 행 수 미측정 → 운영 읽기·쓰기 0 | 확인 건 인계·불명 건 격리 후 옛 장부 폐기. 보존 대상은 기존 정책 적용. 내용 열람으로 계수하지 않는다. |

## 9. 구현 한 묶음과 크기

이동 커밋은 PR 12662 병합 `5a315df786`에 포함된다. `i11422-mailbox-own-turn`도 `ffe056787a`로 선행 착지했다. 옛 `discord/health/turn_deliver.rs`의 해당 작업은 `chat/status/turn_deliver.rs`에서 이어간다. 전체 코드 착수 조건 `landed:i11788`은 별도로 확인한다. 이동 PR 하나로 전체 이슈 완료를 가정하지 않는다. 기존 채팅 분리 파일과 겹치지 않는 범위는 R의 신규 현지 reader·서버 stream과 S의 신규 발송 저장 파일이다. 별도 선행 구현으로 쪼개지 않는다. 저장소 PR 하나로 착지하고 외부 스크립트 반영에 별도 PR이 필요해도 전체 둘 이내로 유지한다.

| 조각 | 대상과 선행 | 제품 순증 예상 | 기존 시험 파일에 한 개씩 추가할 RED → GREEN | 실측 |
|---|---|---:|---|---|
| A 공통 입력 | 아래 A 파일. `landed:i11788` 및 i11422 뒤 | +115 | ① `src/server/routes/agents_turn_deliver/agy_input_pg_tests.rs`의 `busy_registered_input_reaches_active_turn_once_pg`. 회신 의무 때문에 즉시 합류가 빠짐 → 기존 승인·세대 검사를 통과한 원문 한 건만 즉시 소비 | 세 공급자 바쁜 입력·닫힌 스레드 |
| N native 답 | 아래 N 파일. A 뒤 | +310 | ② `chat/finish/native_completion_tests.rs`의 `only_closed_single_input_yields_public_answer_pg`. 종료만으로 단독 답을 복원할 수 없음 → 실제 종료 정산 후 단독 답 한 건, 앞 작업·합류·변조·잘림은 0 | Claude·Codex 단독과 혼합, 별도 다음 턴 |
| G recorded 답 | 아래 G 파일. A와 N의 값 계약 뒤 | +169 | ② `chat/answer/agy/agy_delivery_tests.rs`의 `sealed_members_survive_recovery_without_extra_reply`. 합류 정산 뒤 빈 집합과 단독 구분 불가 → 재생 전후 같은 단독 답 한 건, 화면·자율·혼합은 0 | agy 재시작 전후 |
| R 읽기·접수 | 아래 R 파일. A 뒤, 현지 필터·기존 권한 필요 | +1509 | ⑥ `src/server/routes/agents_turn_deliver/pg_tests.rs`의 `filtered_stream_survives_takeover_once_pg`. 현지 차단·보관 위치 동시 확정 부재 → 합성 원천부터 두 리더·실제 소유자까지 허용 원문만 한 번 도달 | 입력 다섯 번, 단절·리더 이동·원격·인용 |
| S 발송·전환 | 아래 S 파일과 외부 목록. N·G·R 뒤, 정확한 발송 확인 필요 | +415 | ② `src/server/routes/imessage_input_notice_tests.rs`의 `one_final_or_fallback_across_restart_pg`. 서버 발송 없음 → 자동·명시·거절 경합에서도 한 번, 불명 재전송 0·고지 한 번 | 폰 회신·기존 외부 발신·되돌림 |
| 합계 | 한 묶음, 기능별 별도 착지 없음 | **+2518** | 시험 이름은 계획이며 이번 설계에서는 만들거나 돌리지 않는다. | 운영 실측 전 |

각 시험은 기존 운영 진입점에서 합성 입력을 시작해 실제 수락·소비·출구 결과를 검사한다. 내부 필드 모양을 고정하거나 시험이 장부를 지워서 장애를 만들지 않는다. 기존 티켓·첫 답장·감사·스키마 시험으로는 현지 차단부터 완료와 외부 발송까지의 공백을 잡지 못한다. 새 시험 파일은 만들지 않는다. 모듈이나 시험을 지울 때 남는 동작은 대표 결과 시험 하나로 보존한다. `scripts/audit_maintainability/layers.toml:177,242–244`의 소유·근거를 같이 갱신한다. 옛 `scripts/check_tui_o_writer_census.py`, `scripts/crate_split/partition.json`, `scripts/crate_split/tests/test_vistool.py`는 현재 추적 파일이 없다. 착수 시 유효한 기대 목록과 생성기를 재확인하고 해당 항목만 조정한다.

### 제품 파일별 산정

현재는 해당 파일의 `wc -l`, 추가·삭제는 비시험 변경 예산이다. 예상 후는 현재 원시 줄 수에 그 증감을 적용한 값이다. 기존 인라인 시험 길이는 고정으로 가정했다. 신규 파일은 현재 0, ‘-’는 초안과 대조해 기존 기능을 그대로 쓰는 곳이다. 구현 전 예산은 총 +3224 / −706, 순증 +2518줄이다. 현지 reader를 저장소에 넣어 제품 합계에 포함했다. 외부 순감으로 상쇄하지 않는다. 구현 때 `pr_cap_prod.py`로 비시험 코드 순증을 다시 재고 +5,000을 넘으면 NEEDS_COORD로 넘긴다.

| 조각 | 파일 | 현재 | 추가 / 삭제 예상 | 예상 후 | 근거 |
|---|---|---:|---:|---:|---|
| A | `src/adk_chat_lib.rs` | 595 | +1 / −1 | 595 | 공용 업무 import |
| A | `src/adk_engine_lib.rs` | 209 | +1 / −0 | 210 | 업무 모듈 등록 |
| A | `src/services/external_input.rs` | 0 | +242 / −0 | 242 | 공용 티켓·writer·종료 결과 조립 |
| A | `src/services/imsg_reply/agy_input.rs` | 282 | +38 / −162 | 158 | 전용 결합·구 지문 해석만 남김 |
| A | `src/services/tui_o/store/agy_spool.rs` | 54 | +9 / −19 | 44 | 값 타입 중립화 |
| A | `src/services/discord/connect.rs` | 634 | +2 / −35 | 601 | writer 조회 이동 |
| A | `src/services/chat/input/start.rs` | 159 | +40 / −4 | 195 | recorded 준비 확인 |
| A | `src/services/chat/finish/execution_context.rs` | 145 | +2 / −2 | 145 | 출처 지문 |
| A | `src/services/chat/input/answer_style.rs` | 200 | +4 / −2 | 202 | 사람 입력 표시 |
| A | `src/services/chat/input/start/headless_turn.rs` | 561 | +12 / −3 | 570 | 재개·안내 제거 |
| A | `src/services/chat/input/start/headless_turn/replay_start.rs` | 291 | +18 / −7 | 302 | 저장 키 재사용 |
| A | `src/services/chat/input/start/intake_turn/agy_recorded.rs` | 624 | +9 / −7 | 626 | 세대·티켓 결합 |
| A | `src/services/chat/input/start/provider_dispatch/owner_input.rs` | 1654 | +14 / −22 | 1646 | 큐 복원과 안내 제거 |
| A | `src/services/chat/input/start/provider_dispatch/owner_input/acp_input.rs` | 209 | +6 / −6 | 209 | claim 복원 |
| A | `src/services/chat/input/turn_start.rs` | 393 | +9 / −3 | 399 | 같은 예약 사용 |
| A | `src/services/chat/queue/input_owner/origin.rs` | 188 | +15 / −33 | 170 | 사람 종류 통합·지문 계산 이동 |
| A | `src/services/chat/queue/input_owner/start.rs` | 90 | +7 / −8 | 89 | 저장 티켓 결합 |
| A | `src/services/chat/status/headless_turn.rs` | 338 | +5 / −4 | 339 | 기존 입력 조회 |
| A | `src/services/chat/status/turn_deliver.rs` | 536 | +34 / −54 | 516 | 승인·큐 티켓·안내 분리 |
| A | `src/services/chat/status/turn_deliver/prepared.rs` | 226 | +45 / −28 | 243 | steering과 cold thread 권한 |
| A | `src/services/turn_orchestrator/queued_head/v2.rs` | 896 | +7 / −5 | 898 | 사람 입력 분류 |
| A | `src/services/turn_orchestrator/queued_head/v2/control.rs` | 370 | +1 / −1 | 370 | 결합 오류 |
| A | `src/services/turn_orchestrator/queued_head/v2/hold_notice.rs` | 330 | +2 / −1 | 331 | 보류 표시 |
| A | `src/services/queue/cancel_effects.rs` | 562 | +3 / −3 | 562 | 취소 시 결합 반납 |
| A | `src/server/routes/agents_turn_target.rs` | 604 | +6 / −19 | 591 | redirect 경계 이동 |
| A | `src/server/routes/agents.rs` | 827 | +17 / −13 | 831 | 기존 start·handoff 호환 |
| A | `src/server/routes/agents_turn_deliver/agy_input.rs` | 109 | +21 / −13 | 117 | writer 검증·상호 배제 |
| N | `src/domain/human_input.rs` | 72 | +37 / −0 | 109 | 공통 완료 값 |
| N | `src/services/tui_input/human_frame/history/v2/native_proof.rs` | 75 | +14 / −0 | 89 | 전체 입력 근거 |
| N | `src/services/tui_o/writer/reply_anchor.rs` | 285 | +49 / −1 | 333 | RunAnchor 입력 집합 |
| N | `src/services/tui_o/writer/input_facts/native/projection/membership.rs` | 233 | +67 / −3 | 297 | 합류·직접·충돌 봉인 |
| N | `src/services/tui_o/writer/input_facts/native/codex.rs` | 307 | +18 / −0 | 325 | 성공 종료 구별 |
| N | `src/services/tui_o/writer/input_facts/native.rs` | 962 | +21 / −0 | 983 | Claude 종료 증명 |
| N | `src/services/chat/finish/native_effects.rs` | 705 | +47 / −2 | 750 | 원본 전 범위 검증·정산 |
| N | `src/services/chat/finish/native_completion.rs` | 712 | +56 / −2 | 766 | 단독 공개 답과 재생 검증 |
| N | `src/services/chat/finish/receipt.rs` | 62 | +11 / −2 | 71 | 티켓 연결 |
| G | `src/services/tui_o/store/agy_delivery.rs` | 1030 | +34 / −1 | 1063 | 봉인 필드·구버전 처리 |
| G | `src/services/chat/answer/agy/live.rs` | 1335 | +35 / −2 | 1368 | 완료·입력 근거 고정 |
| G | `src/services/chat/answer/agy/plan.rs` | 357 | +15 / −1 | 371 | 봉인 검증 |
| G | `src/services/chat/answer/agy/replay.rs` | 880 | +25 / −3 | 902 | 같은 증거 복원 |
| G | `src/services/chat/answer/agy/projection.rs` | 552 | +48 / −2 | 598 | 공개 답·소유 증거 대조 |
| G | `src/services/agy_acp/steering.rs` | 230 | +23 / −2 | 251 | 합류 삭제 전 정산 |
| R | `scripts/imessage_channel_reader.py` | 0 | +310 / −0 | 310 | 현지 필터·위치·기존 발송 연동 |
| R | `src/server/mod.rs` | 618 | +1 / −0 | 619 | 모듈 등록 |
| R | `src/server/worker_registry.rs` | 818 | +9 / −0 | 827 | LeaderOnly 명세 |
| R | `src/server/worker_registry/registry.rs` | 531 | +24 / −0 | 555 | 시작·취소 |
| R | `src/server/imessage_channel.rs` | 0 | +181 / −0 | 181 | 리더·수신·송신 조립 |
| R | `src/server/imessage_channel/stream.rs` | 0 | +188 / −0 | 188 | 한 줄 검증·재연결 |
| R | `src/server/routes/agents_turn_deliver.rs` | 884 | +64 / −20 | 928 | 내부 접수 추출 |
| R | `src/server/routes/agents_turn_deliver/origin_admission.rs` | 138 | +32 / −18 | 152 | 기존 origin 재사용 |
| R | `src/server/routes/agents_turn_deliver/audit.rs` | 98 | +10 / −4 | 104 | 원문 표시 정산 |
| R | `src/services/imsg_reply/mod.rs` | 263 | +33 / −78 | 218 | 구 안내·스위치 제거와 티켓 이관 |
| R | `src/services/imsg_reply/admission.rs` | 331 | +55 / −16 | 370 | 기존 검증 공유 |
| R | `src/services/imsg_reply/channel.rs` | 0 | +224 / −0 | 224 | 접수·이어가기·세대 |
| R | `src/db/imsg_reply.rs` | 427 | +22 / −5 | 444 | 거래 분리와 모듈 등록 |
| R | `src/db/imsg_reply/channel.rs` | 0 | +211 / −0 | 211 | 임대·위치·접수·관계 |
| R | `migrations/postgres/<다음순번>_imessage_channel.sql` | 0 | +126 / −0 | 126 | 위치·관계·기존 발송 제약 |
| R | `src/services/cluster/intake_router_hook/owner_record/custody.rs` | 436 | +53 / −10 | 479 | 외부 거래에 보관 결합 |
| R | `src/services/cluster/intake_router_hook/owner_record/input_start.rs` | 83 | +14 / −3 | 94 | 보관 키 확인 |
| R | `src/services/cluster/intake_worker.rs` | 816 | +30 / −4 | 842 | 저장 출처 복원 |
| R | `src/services/cluster/intake_turn.rs` | 54 | +9 / −1 | 62 | 입력 분류 |
| R | `src/services/chat/input/dispatch/replay_admission.rs` | 130 | +17 / −4 | 143 | 공통 보관 키 |
| R | `src/services/chat/input/start/intake_turn/worker_entry.rs` | 103 | +63 / −9 | 157 | 티켓 소유자 인계 |
| R | `src/config/test_instance/environment.rs` | 948 | +0 / −1 | 947 | 옛 스위치 제거 |
| R | `scripts/audit_maintainability/layers.toml` | 299 | +10 / −4 | 305 | 소유·근거 위치 |
| S | `src/services/imsg_reply/send.rs` | 0 | +194 / −0 | 194 | 발송·단문·확정 거절 |
| S | `src/db/imsg_reply/actions.rs` | 0 | +157 / −0 | 157 | 최종 한 자리와 확인 정산 |
| S | `src/server/routes/mod.rs` | 274 | +1 / −0 | 275 | 명시 답 등록 |
| S | `src/server/routes/domains/runtime.rs` | 308 | +4 / −0 | 312 | 명시 답 경로 |
| S | `src/server/routes/imessage_reply.rs` | 0 | +83 / −0 | 83 | 기존 호출자·실행 대조 |
| S | `src/server/routes/imessage_input_notice.rs` | 115 | +29 / −53 | 91 | 원문·미확인 고지 |
| - | `crates/adk-chat/Cargo.toml` | 88 | +0 / −0 | 88 | 기존 연결 유지 |
| - | `src/domain/human_input/native_source.rs` | 274 | +0 / −0 | 274 | 기존 실행 좌표 |
| - | `src/services/tui_o/writer/deliver/prepared.rs` | 316 | +0 / −0 | 316 | 실제 답장 선택 유지 |
| - | `src/services/agy_acp/relay/recorded_output.rs` | 1111 | +0 / −0 | 1111 | 기존 종료 증명 |
| - | `src/db/replay_disposition/write/start.rs` | 144 | +0 / −0 | 144 | 기존 on_tx 사용 |
| - | `src/server/routes/agents_turn_target/thread.rs` | 94 | +0 / −0 | 94 | 기존 부모 확인 |
| - | `src/services/chat/queue/input_owner/ingress.rs` | 760 | +0 / −0 | 760 | 합성 거절 유지 |
| - | `src/services/imsg_reply/episode.rs` | 5 | +0 / −0 | 5 | 기존 episode 키 |
| - | `src/services/discord/receive.rs` | 816 | +0 / −0 | 816 | 실시간 입력 유지 |
| - | `src/services/discord/button_cards.rs` | 741 | +0 / −0 | 741 | 카드 호환 |

### 시험·준비 코드 별도

| 파일 | 현재 → 예상 |
|---|---:|
| `src/services/chat/input/start/intake_turn/agy_recorded_tests.rs` | 3956 → 3956 |
| `src/services/chat/input/start/provider_dispatch/owner_input_settled_front_tests.rs` | 833 → 833 |
| `src/services/chat/queue/input_owner/notice_tests.rs` | 668 → 668 |
| `src/services/chat/queue/input_owner/target.rs` | 145 → 145 |
| `src/services/chat/status/turn_deliver/inject/test_hook.rs` | 107 → 99 |
| `src/services/chat/terminal/relay_e2e/mod.rs` | 887 → 887 |
| `src/server/routes/agents_turn_deliver/agy_input_pg_tests.rs` | 622 → 674 |
| `src/services/chat/finish/native_completion_tests.rs` | 1278 → 1342 |
| `src/services/chat/answer/agy/agy_delivery_tests.rs` | 5613 → 5661 |
| `src/server/routes/agents_turn_deliver/pg_tests.rs` | 1859 → 1972 |
| `src/server/routes/imessage_input_notice_tests.rs` | 927 → 970 |
| `src/db/imsg_reply_tests.rs` | 91 → 91 |
| `src/services/tui_o/writer/reply_anchor_tests.rs` | 397 → 397 |
| `src/services/discord/button_cards/tests.rs` | 1973 → 1973 |
| `src/services/discord/connect/gateway_runtime/slash_command_tests/cancel_queued_tests.rs` | 616 → 616 |

위 표의 인라인 시험·시험용 hook은 제품 증감에서 뺐다. 실제 확인은 기존 동일성·권한·오류·순서·스레드·진단 비노출 시험까지 포함한다. 응답 없는 옛 스크립트를 전제로 한 시험만 삭제 대상으로 판단한다.

## 10. 환경·실패 경로 전수표

| 상황 | 책임자 | 동작과 사용자 결과 |
|---|---|---|
| 맥미니 연결 끊김·읽는 노드 교체 | LeaderOnly worker·현지 reader | 4절 세대 반납 후 마지막 확정 위치에서 이어 읽는다. 끊긴 동안 임의 진행·반복 알림 없음 |
| 서버 재시작 | PG 보관·소유자·종료 정산·발송 담당 | 미시작만 이어가고 동일 티켓·종료 증거로 재생한다. 제출 경계 이후는 재발송하지 않는다. |
| 보내기 결과를 모름 | 발송 담당·기존 메시지 outbox | unknown 유지, 원래 디스코드에만 한 번 고지. 같은 확인만 수용 |
| 세션 닫힘·닫힌 스레드 | 목표 확인·기존 session resume | 동일 대상을 재개한다. 불일치 보류, 확정 거절 때만 해당 사람에게 실패 한 번 |
| 다른 컴퓨터의 세션 | cluster 라우팅·해당 소유자 | `chat/status/turn_deliver.rs:39–61,440–454`의 로컬 차단을 유지한다. 기존 인계가 가능한 노드에서만 실행하며 미지원·소유 불명은 보류한다. |
| 답이 길거나 표·코드·파일 포함 | 전용 본문 변환기 | 1,500자 안의 공개 텍스트 한 건. 분할·비공개 자료 전송 금지 |
| 그림만 있는 입력 또는 답 | 현지 reader·발송 담당 | 입력은 unsupported 안내 한 번, 공개 파일뿐인 답은 파일 안내 한 번. 개인 대화·불명 자료는 0건 |
| 여러 입력·디스코드 혼합 | 종료 정산·명시 회신 담당 | 실행별 전체 입력을 대조하고 혼합은 명시한 질문별 답만 허용한다. 명시 답을 구별할 수 없으면 보류한다. |

세션 호스트 다형성은 해당 없음이다. tmux·Herdr 모두 기존 host·owner·nonce 검증(`src/domain/human_input/native_source.rs:187–222`)과 같은 전달 경계를 쓰며 호스트별 조작을 추가하지 않는다.

## 11. 검증 절차와 판정

현재 설계 조각은 Claude·Codex·agy·스레드 모두 manual 문서 검토만 한다. 다음 표는 구현 후 계획이다. WSL은 실제 기록 대신 합성 원천, 같은 줄 규격의 가짜 연결과 발송기, 일회용 PG, 원본과 다른 작업에 각각 고유한 시험 문자열을 쓴다. 실제 공급자와 기존 owner 경계에서 관찰되기 전까지 표 1의 ‘가름’ 칸은 **실측 필요**다.

| 공급자 | 순서와 판정 | 실행자리 |
|---|---|---|
| Claude | 쉬는 세션에 ‘청록이라고만 답해 주세요’를 넣고 정확한 user·종료·단독 공개 답과 확인 한 건을 대조한다. 별도 작업 중 같은 문장을 넣고 앞 작업 문장이 섞인 assistant 및 다음 독립 실행을 각각 재현한다. 실제 합류는 자동 0, 명시한 답만 1, 별도 실행은 자동 1이다. | preland-wsl |
| Codex | 단독 정상 종료와 final만 있는 경우를 나눈다. 작업 중 ‘산호’, ‘자두’ 두 질문과 Discord 글을 한 turn_id에 넣는다. 각각 소비 한 건, 전체 자동 복제 0, 명시한 두 답에 앞 작업 문자열 0이다. 같은 본문·다른 ID와 비동기 답도 대조한다. | preland-wsl |
| agy | 단독 실행과 steering 합류를 비교한다. 직접 입력·unproven·취소도 봉인 직후와 정산 직후에 재시작한다. 단독만 자동 1, 합류는 명시 답 한 건, 이미 제출한 답 추가 0이다. | preland-wsl |
| 스레드 | 외부 발송자의 확인 참조에 답장한다. 같은 스레드·부모·세션을 확인한 뒤 닫고 재개한다. 인용 없음은 마지막 확인, 관계 없음은 사람별 기본으로 간다. 다른 등록자·거짓 참조·권한 철회는 전달 0이다. | preland-wsl |
| 공통 | 허용·미등록·SMS·같은 사람의 다른 사적 대화·단체·반응·등록 읽기 실패를 섞는다. 금지 본문 접근 시 실패하는 합성 원천에서 실제 현지 필터를 돌리고 스트림·서버·발송 모두 유출 0을 확인한다. 긴 답과 그림만 있는 입력·답도 각각 확인한다. | preland-wsl |
| 공통 | ACK 직전 단절, 보관 직후 재시작, 두 리더 경쟁, 다른 소유 노드, 인계 전후 종료를 5절 순서대로 재현한다. 허용 origin별 보관·소비·확인 수와 unknown 무재시도를 대조한다. 옛 HTTP·카드·handoff의 재생에도 발송 0이다. TLC 반례와 정상 모델 결과를 함께 남긴다. | preland-wsl |
| 공통 | 아래 한 차례의 전용 시험 대화에서 사람이 보낸 시각과 실제 세션 입력 시각, 답 확인 시각·건수만 대조한다. | postdeploy-live · manual |

### 착지 후 사람이 한 번에 진행할 순서

1. 이미 등록되고 허용된 **본인 시험 대화**만 쓴다. 가족·개인 대화에는 시험하지 않는다. 실제 메시지 기록을 열거나 본문을 수집하지 않는다. 사람이 폰에서 보내고 수신 여부를 확인한다. 기기와 서버의 시간 오차가 판정을 바꿀 수 있으면 미측정으로 둔다.
2. 미리 정해 둔 시험 대상별로 쉬는 Claude에 “청록 한 단어로 답해 주세요”, Codex에 “산호 한 단어로 답해 주세요”, agy에 “자두 한 단어로 답해 주세요”를 차례로 보낸다. 각 답을 확인한 뒤 다음 글을 보낸다. 회신 명령 없이 공급자별 확인 1회씩이어야 한다.
3. 네 번째는 위 시험 스레드에서 받은 답을 인용해 “같은 대화에서 보라라고 답해 주세요”, 다섯 번째는 인용 없이 “연두라고 답해 주세요”를 보낸다. 폰 발신 시각부터 실제 세션 소비 시각까지 **각각 10초 이내 5/5**인지 기록한다. HTTP 성공·예약·큐 등록만으로 통과시키지 않는다.
4. 서로 구별되는 합성 작업이 진행 중인 두 세션에 각각 “달이라고만 답해 주세요”, “별이라고만 답해 주세요”를 넣는다. 사람은 질문별 답 하나와 원래 작업 글 노출 0 여부만 판정한다. 두 건 모두 실제 합류인지, 명시 회신인지 별도 실행인지 구분한다. 실물 본문을 보고서에 옮기지 않는다.
5. 허가된 시험 환경에서 읽기 연결 끊김 중 “연결 확인”, 서버 재시작 경계에 “재개 확인”을 각각 한 번 보낸다. 복구 후 두 실험을 따로 집계해 누락·중복 모두 0인지 본다. 수신 확인이 불명인 건은 성공으로 세지 않는다. 동시 시험 스레드는 둘 이내로 한다.
6. 사용한 전용 시험 대상의 시각·건수와 합성 검증 결과, 삭제 전후 파일 계수를 구현 PR에 적는다. 발송 확인 부족·입력 불명·혼합 명령 잔존은 각각 미충족으로 남긴다.

**NEEDS_MAIN 없음.** 혼합 실행의 명시 회신 유지는 이슈가 정한 예외다. 새 권한·포트·열쇠를 전제로 삼지 않는다. 정확한 발송 귀속, 입력 보존, 명시 답의 실행 범위가 기존 권한으로 확인되지 않으면 해당 경로를 활성화하지 않는다. 이 설계로 이슈를 닫지 않는다.
