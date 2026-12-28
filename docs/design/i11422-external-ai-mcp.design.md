# #11422 외부 AI의 작업을 소유자가 확인하고 시작하기

Refs #11422

- [x] 2026-12-28에 범위를 정했다. 첫 연결은 웹 Claude 한 계정이다. 기존 에이전트에게 맡기되 Decision 포럼에서 소유자가 시작을 눌러야 한다.
- [ ] 웹 Claude에서 접수, 상태 조회, 최종 답 수신을 한 번 확인한다.
- [ ] 미등록 신원·에이전트와 타인의 요청 조회를 거절한다.
- [ ] 중복과 재시작에도 같은 작업이 한 번만 들어가고 답을 다시 받을 수 있다.
- [ ] 채널 본문에는 보낸 쪽과 링크 한 줄, Decision 포럼에는 전체 글과 두 버튼이 보인다.
- [ ] 사이드카를 끄면 외부 접속만 끊긴다.
- [ ] 점박이 질문과 답이 전과 같이 왕복한다.
- [ ] 소유자가 시작을 누르기 전에는 어느 에이전트에게도 본문을 보내지 않는다.
- [ ] 다른 사람이 누르면 거절한다.

## 1. 사람이 확인하는 범위

기본은 꺼짐이다. 채널과 포럼의 독자 범위를 먼저 확인한다. 포럼 독자는 요청 전문을 읽을 수 있다. 소유자가 누르면 해당 채널의 기존 세션과 도구 권한으로 실행되므로 요청의 출처와 내용을 모두 검토해야 한다. 채널의 답 중 최종 텍스트는 외부 호출자가 가져갈 수 있다. 자동 필터로 자유 문장에 담긴 기밀의 의미까지 판단할 수는 없다.

일반 결정의 게시, Discord 버튼, 선택 기록과 전달 경로를 사용한다. 별도 버튼 라우터나 작업 표를 만들지 않는다. 외부 요청은 기존 요청 저장 트랜잭션에서 결정과 두 선택지를 함께 만들며 일반 질문의 추천 모델 호출을 거치지 않는다. 외부 글에는 추천 숫자가 없다. 승인 전 일반 채널에는 “외부 요청 · Claude 웹”과 미리보기를 억제한 포럼 링크 한 줄만 둔다. 대시보드는 전문을 복사하지 않고 포럼에서만 선택할 수 있다고 안내한다. 링크는 기존 발신함에 운영 알림으로 넣는다. 직접 인용, 인접 글과 스레드 첫 글을 읽는 경로는 메시지 본문과 첨부를 쓴다. 포럼 전문은 카드의 텍스트 구성 요소에만 둔다.

버튼의 식별자에 원문 해시와 임의 값을 묶는다. 접수한 원문은 변형 없이 코드 블록으로 표시한다. 멘션을 해석하지 않으며 코드 블록을 닫을 문자, 제어 문자, 숨은 문자, 앞뒤 여백, 표시 한도 초과는 접수 단계에서 거절한다. 클릭 시 소유자, 게시 봇과 앱, 메시지, 현재 표시 본문과 버튼을 확인한다. 트랜잭션에서 해시와 내용, 대상, 기한을 다시 확인한다. 외부 요청의 직접 입력, 숫자·이름으로 쓴 선택, 대시보드, 만료와 거절은 입력 턴을 만들지 않는다. 일반 결정의 글 선택은 유지한다.

## 2. 권한과 도구

공개 범위는 POST /mcp와 두 OAuth 보호 리소스 메타데이터 경로다. 사이드카가 기존 OAuth introspection으로 발급자, 대상 리소스, 활성 상태, 만료, 주체, 클라이언트와 권한을 확인한다. 별도 사전 등록과 Authorization Code + PKCE S256을 사용한다. 원시 자격 정보는 작업 ID나 사용자 이름으로 쓰지 않는다. 운영자만 별도 계정과 등록을 관리한다.

| 도구 | 권한 | 입력 | 출력 |
|---|---|---|---|
| submit_work | work:submit | request_id(UUID), agent(허용된 에이전트 ID), text | 같은 ID를 유지하며 현재 상태 반환 |
| work_status | work:read | request_id | 자기 요청 상태 |
| work_result | work:read | request_id | 상태와 확정된 최종 답. 최초 제공 시각을 기록한다. |

사이드카는 발급자·리소스·주체·검증한 클라이언트를 순서대로 담은 JSON 배열의 UTF-8 SHA-256 소문자 hex를 내부 신원으로 쓴다. 본체의 remote_agents.inbound에서 신원별 허용 목록을 확인한다. 사설 POST /work는 기존 홈 노드 listener와 별도 자격을 쓴다. 일반 AgentDesk API, DB, 포럼 주소, 실행 ID, 이벤트 구독은 외부로 제공하지 않는다. 새 도구를 열 때는 사이드카 등록·권한, 본체의 사설 처리 형식과 허용 정책이 모두 필요하다.

점박이는 기존 mailbox:read, mailbox:write, mailbox:events 계약을 유지한다. read_request, reply, report_progress, publish_message와 이벤트는 Claude 웹에 주지 않는다. 점박이 outbound 허용 목록, 호출자와 구독 소유권은 그대로다. 등록을 폐기하면 새 접수·수락·조회가 거절된다. 이미 실행 중인 턴을 무관한 채널 중지로 취소하지 않는다.

## 3. 저장과 전이

remote_agent_requests의 request_text와 input_digest를 같은 행에 저장한다. work_owner는 소유권, work_decision은 고정된 에이전트·부모 채널을 담은 결정과의 일대일 연결, work_provider는 실행 주체 검증, work_link는 채널 공지 중복 방지, work_reads와 collected_at은 조회 제한과 첫 제공 시각에 사용한다. 송신용 깨우기·회신·만료와 분리하고 기존 전달과 정산 원장을 공유한다.

| 사건 | 전이와 증거 |
|---|---|
| 접수 | 요청 UUID를 고정한다. 동일 주체·대상·원문 재시도는 현재 상태를 돌려준다. 충돌은 거절한다. registered 상태이며 외부 표시는 waiting이다. |
| 게시 | 기존 pending → posting → disabled 게시 영수증을 사용한다. 영수증을 잃으면 포럼에서 기존 마커를 대조한다. |
| 시작 | 소유자 버튼 확인 후 progress로 전환하고 한 선택 이벤트를 저장한다. 실제 입력은 외부 요청과 보낸 쪽을 표시한 원문이다. 선택·의견 모두 승인 해시와 일치해야 턴 조립과 대기열에서 문구를 그대로 보존한다. |
| 거절·만료 | 거절은 기록만 남기고 닫는다. 미선택 만료·게시 실패도 종료한다. 자동 승인하지 않는다. |
| 실행 | Claude, Codex, agy에 공통인 결정 전달을 쓴다. 부모 채널이 입력 대상이다. 새 스레드를 지정하거나 후속 스레드에 자동 위임하지 않는다. |
| 답 | 원래 결정 이벤트의 origin과 고정 대상에서 terminal 증거를 확인한다. 정산한 답과 해시만 기록한다. 제목, 날짜, PR 번호, 일반 웹 주소를 쓸 수 있다. 경로·멘션·긴 번호·비밀 등 민감한 표기를 검사한다. 중간 경과·도구 기록·경로·식별 정보·오류 원문을 반환하지 않는다. 실패·빈 답·한도 초과는 안전하게 실패 처리한다. |
| 재시작 | 결정 전달 예약과 큐의 원문 해시를 재사용한다. 전달 중에는 예약을 유지한다. 전달이 unknown_closed로 닫히고 실행 증거가 없으면 failed로 정산한다. 전달을 예약하기 전에 권한이나 연결이 사라지면 시도를 닫고 대기 원문을 지운다. 두 경우 모두 같은 요청을 다시 실행하지 않고 새 요청을 받을 수 있다. 조회로 실행을 시작하지 않는다. |
| 가져감 | final을 반복 조회할 수 있다. 최초 제공은 외부 모델의 실제 열람 확인과 구분한다. |

## 4. 제한과 확인

최근 한 시간에 주체별 3건, 전체 6건, 전체 미정산 1건이다. 상태와 결과는 주체별 분당 12회다. 승인 기한은 접수 후 600초이며 정산 후 본문과 결과 보존은 7일이다. 입력은 8 KiB와 카드 전체 1,400 UTF-16 단위, 답은 32 KiB와 8,000 UTF-16 단위, HTTP 본문은 65,536바이트 이내다. 초과한 내용을 잘라 성공으로 처리하지 않는다. 설정과 수동 검증 방법은 [우편함 계약](../remote-agent-mailbox.md#external-work)과 [사이드카 안내](../../sidecars/remote-agent-mailbox/README.md#claude-web)를 따른다.

## 5. 공식 문서 조사

확인일: 2026-12-26 KST. 공개 공식 문서만 확인. 가입/로그인/실제 연결 없음.

| 후보 | 직접 만든 MCP 서버 | 로그인 | Events |
|---|---|---|---|
| Claude 웹/앱 custom connector | 지원, 개인·조직 조건 | OAuth, 사전 등록/CIMD/DCR. 설계는 OAuth만 선택. | MCP Events 지원 미확인 |
| ChatGPT 일반/Work custom plugin | 지원. workspace 권한 조건 | OAuth 2.1+PKCE, 사전 등록/CIMD/DCR. Dot과 별도 신원. | 지원. 조건을 충족하는 cloud 대화 및 dots/webhook 구독. 첫 조각 미사용. |
| Gemini Apps custom app | 지원. 공식 확인 문서에는 미국·영어·개인 계정 조건이 명시됨. 실제 계정 사용 가능 여부 미확인. | Google 개인 계정 및 서버 인증. DCR 또는 수동 자격 등록, 정확한 발급자 호환 미확인. | 미확인 |
| Microsoft Copilot Studio | 기존 MCP 서버 연결 지원 | OAuth 2.0, DCR/수동 구성. 조직 권한·플랜 별도 확인 필요. | 미확인 |

공식 출처:

- [Claude custom connectors](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp)
- [ChatGPT custom MCP](https://developers.openai.com/api/docs/guides/custom-mcp-server), [OAuth](https://developers.openai.com/plugins/build/auth), [MCP Events](https://developers.openai.com/plugins/build/mcp-events)
- [Gemini custom apps](https://support.google.com/gemini/answer/17209137)
- [Copilot Studio existing MCP server](https://learn.microsoft.com/microsoft-copilot-studio/mcp-add-existing-server-to-agent)

지원 문서는 연결 기능 존재의 근거이며 사용자의 실제 계정 권한, 현재 IdP 호환성, 실물 왕복은 미확인. 그록봇·피클·뮤즈 비공식 경로는 조사·구현 범위 밖.

2026-12-28에 [Claude 공식 설정 안내](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp)를 다시 확인했다. 직접 등록하는 OAuth 클라이언트의 콜백은 https://claude.ai/api/mcp/auth_callback 이다. 사용자 계정과 실제 연결 승인은 별도 단계다.
