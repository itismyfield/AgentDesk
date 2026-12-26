# #11422 외부 AI용 MCP 최소 개방 설계

Refs #11422

기준: origin/main `6bef6e034f8ae57d29f7351d890743291b743124` (조사 기준 `6d50e76f4628a70ed1e965c5775969121a683ef1` 이후 관련 파일 변경 없음). 이슈 #11422·#9227·#9573 본문, `docs/remote-agent-mailbox.md`, `docs/design/remote-agent-sidecar-cautions.md`, 사이드카와 본체 경로를 확인했다. 설계만 수행했다. 사용자 승인 이전에는 구현·접속·배포하지 않는다.

## 1. 결론과 코드 재사용

권장안은 기존 MCP 사이드카, `remote_agent_requests`, 요청 UUID, 턴 시작·결과 조회를 재사용하되 **명령이나 파일 작업을 할 권한이 없는 격리된 텍스트 전용 에이전트 하나**에 한정하는 것이다. 기존 운영 에이전트는 바로 열면 안 된다. 현 코드에서 그런 격리를 증명하지 못했다.

| 현재 경로 | 코드 좌표 | 재사용 |
|---|---|---|
| Discord 질문 → Dot | `src/services/discord/router/intake_gate/remote_agent.rs:6–95`, `src/services/remote_agent_mailbox/store.rs:18–79` | 요청 ID, 출처, 접수 원자성 |
| 로컬 에이전트 → Dot | `src/server/routes/agents_remote_requests.rs:34–73`, `store.rs:108–164` | 승인 호출자, 동일 ID 재시도, 호출자별 답 조회 |
| 홈 노드 전달 | `store.rs:166–185`, `loopback.rs:60–104,165–182` | 비공개 우편함, 홈 노드 책임, 기한 |
| 응답 정산 | `store.rs:200–212,249–286,315–359` | 원본 요청 확인, 첫 최종 답 단독 정산 |
| 사이드카 | `sidecars/remote-agent-mailbox/src/server.ts:13–50,74–93,141–165,177–240`, `store.ts:56–106` | 인자 검증, OAuth, 암호화 저장소 |

반대 방향인 외부 AI→로컬 에이전트는 현재 없다. `/requests`는 본체가 외부 서비스를 깨우는 등록 경로, `/replies`는 이에 대한 답을 받는 경로다. 외부 작업을 기존 요청에 대한 답으로 위장하지 않는다.

로컬 턴의 공통 진입점은 `src/server/routes/agents.rs:290–295,388–418,456–485`의 대상 확인·기존 origin 조회, `src/services/discord/health/headless_turn.rs:145–205,223–285,329–374`의 수락·실행, `src/services/agents/input_result.rs:141–190,324–345`의 결과 조회다. 관리 API를 외부에 프록시하지 않고 내부 기능을 좁은 전용 포트로 재사용한다.

### Dot 단일 가정 전수표(관련 구현 범위)

| 파일:줄 | 단일 가정 | 변경 |
|---|---|---|
| 사이드카 `config.ts:52–68,72` | 단일 service·owner·client, 기존 3 scope | 검증 주체별 등록 및 권한. 비공식 서비스 제외 유지. |
| `server.ts:25–50,71–116` | Dot 도구·이벤트 고정 | 공용 도구 레지스트리에서 권한별 노출. |
| `server.ts:125–128,141–165` | grant에 신원 없음, 고정 owner 비교 | 검증된 주체·클라이언트·승인 권한 전달. |
| `server.ts:215–224` | 등록이 단일 Events 처리기로 연결 | 기존 outbound 등록 의미 유지. |
| `store.ts:55,108–117,137–159` | `this.dot`, 단일 소유·서비스·구독 | 소유권을 검증된 내부 principal로 명시 전달. |
| `store.ts:161–180`, `mailbox.ts:81–114` | 단일 owner의 회신 작업 | 소유권 필터와 권한을 검증 주체에 귀속. |
| `events.ts:33–39,102–165,167–201` | Dot 이벤트, 단일 구독·서명키 | 기존 Dot 이벤트 보존. 새 호출자 Events 제외. |
| `src/config/remote_agents.rs:8,13–18,52–55,72–76` | outbound 질문은 Dot만 | #9573의 outbound 제한 유지. inbound 허용목록은 방향 구분하는 동일 정책 구조로 확장. |
| `src/cli/ask_external.rs:16–18` | 기본 외부 서비스 Dot | 유지. |
| `src/server/routes/agents_remote_requests.rs:34–73` | `may_call` 방향의 질문/답 | 로컬 에이전트→Dot 계약 유지. 일반 외부 작업에 직접 노출하지 않음. |

`src/bootstrap.rs:90–121,198`의 PG 및 원격 채널 충돌 확인도 보존한다. 명시적인 Dot outbound 제한을 삭제해 기존 허용 대상을 넓히지 않는다. 서비스별 브리지/DB를 새로 만들지 않는다.

## 2. 외부 글의 권한 및 실행 경계

| 제한 | 현재 코드와 판정 |
|---|---|
| 대상 에이전트 | 현재 outbound `may_call`만 있으므로 inbound 주체별 허용목록 필요. |
| 파일·명령 | `src/config/discord.rs:93–119`의 allowed_tools 설정, `headless_turn.rs:71–74,441–460`의 기존 provider 설정 사용. 이것만으로 기능 전부의 강제 차단을 증명하지 못함. |
| Codex | `services/codex/herdr_turn.rs:307–319`, `services/codex.rs:291–297,557–569`에 읽기 전용 선택 및 지시문. 읽기 전용은 파일 읽기·명령·기존 세션 기능까지 모두 차단하는 증거가 아님. |
| Claude | `services/claude_tui/session.rs:351`, `services/claude/tui_session_launch.rs:668`의 현행 실행 설정에서 엄격한 외부 무도구 격리를 증명하지 못함. |
| agy | `services/agy_acp/request.rs:8–29`의 ProviderDefault/ReadOnly는 명령·비밀·다른 MCP 전부 차단 보증이 아님. |
| 다른 에이전트 위임 | #9573 및 내부 위임/API 존재. 프롬프트 지시만으로는 호출 금지 보증 불가. |
| 비밀 | `services/remote_agent_mailbox/store.rs:81–97`의 알려진 비밀 검사만으로 모든 비밀 접근을 막지는 못함. |
| 안내 | `agents_remote_requests.rs:11,68`의 외부 자료 안내는 모델 지시문이며 접근 제어가 아님. |

첫 대상의 필수 조건: 개인 홈·프로젝트·운영 파일, 기존 대화·메모리와 분리된 일회성 텍스트 컨텍스트. 명령·파일·브라우저·내부 API 및 MCP·위임 기능 미제공. 허용된 모델 요청 외 네트워크·자격 증명 접근 차단. 서버가 출처를 표시하고 본문을 비신뢰 데이터로 전달하며 외부 입력에는 권한·주체 변경 필드 금지.

격리/무도구 성질을 설정값이나 모델의 자기 보고로 추정하지 않는다. 제한을 실제로 검증한 대상만 등록하고 수락 전 재확인한다. 검증 불가면 접수·실행 불가. 현재 provider 설정에서 얻을 수 없다면 선행 설계를 다시 확인한다. 첫 대상은 한 외부 주체와 1:1로 묶인 전용 에이전트이며 기존 개인 컨텍스트와 섞지 않는다.

운영자가 고정한 표시 이름과 민감정보가 제거된 작업 본문을 정해진 전용 채널에 보이게 한다. operational-alert 출처 및 멘션 차단으로 이 표시가 다시 입력 턴을 열지 않도록 한다. 실제 수락은 기존 턴 시작 경로 한 번뿐이다.

## 3. 로그인, 소유권 및 영속 정산

각 외부 연결에 별도 계정/주체·승인 클라이언트를 발급한다. 기존 OAuth 2.1 코드 교환과 PKCE를 사용하고 정확한 발급자·대상 리소스, introspection active/만료/주체/클라이언트 및 scope를 확인한다. 클라이언트 식별 확인이 불가하면 연결하지 않는다. 자동 가입·공유 bearer 키로 권한을 넓히지 않는다.

`issuer + resource + subject + verified client`를 등록된 내부 principal로 매핑한다. 원시 토큰·메일 주소·주장한 표시 이름을 식별값으로 노출하지 않는다. 기존 Dot owner 매핑은 보존한다. 변경 필요 시 닫힌 상태에서 일회성 비파괴 변경 후 확인하고, 런타임 두 인증의 fallback은 만들지 않는다.

매 호출에서 활성 주체·scope·허용목록을 확인하고 본체의 비공개 서비스 인증과 대상 자격·소유권을 재확인한다. 운영자만 등록·폐기한다. 권한 폐기는 새 접수·수락·조회 전 적용하고 기존 접수의 내부 정산을 다른 주체로 옮기지 않는다. 일반 채널에 범위 없는 중지를 보내지 않는다.

### 세 도구

| 도구 | 인자 | 결과 |
|---|---|---|
| `submit_work` | `request_id`(UUID, 동일 요청 재시도 시 고정), 허용 `agent` 별칭, `text` | 접수 ID와 상태. 실행 완료가 아님. |
| `work_status` | `request_id` | 자기 요청의 상태·기한·제한된 오류 종류 |
| `work_result` | `request_id` | 자기 요청의 확정된 최종 텍스트 또는 미완료/실패. 최초 제공 시각은 멱등 기록. |

추가 인자 금지. 채널, provider/model 변경, 명령 종류, 파일 경로, 메타데이터, 위임 대상, 임의 URL, 세션·비밀값, 취소·관리 기능 미제공. submit은 쓰기 도구로 표시하며 사용자의 명시적 요청에 한해 사용한다. 결과 제공 시각을 기록한다면 읽기 전용으로 오표시하지 않는다. 모든 내용은 비신뢰 텍스트다.

**도구를 하나 더 열 때 고칠 곳:** 사이드카의 도구 등록(`server.ts`)과 권한 이름(`config.ts`), 본체의 비공개 처리(`remote_agent_mailbox/loopback.rs`), 주체별 허용목록(`src/config/remote_agents.rs`) 네 곳이며 하나라도 빠지면 거절한다. 새 작업을 저장하는 도구일 때만 마이그레이션이 더 필요하다.

### 기존 표와 상태 차트

신규 작업 표 대신 `remote_agent_requests`를 확장한다. `0241_remote_agent_requests.sql:1–37`, `20261224160916_remote_agent_callers.sql:21–29`의 CHECK를 새 출처에 맞게 확장한다. 외부 principal, 고정 target의 에이전트·채널·provider 증거, 최초 결과 조회 시각, 작업 표시 outbox 참조를 추가한다. 이전 두 요청 종류와 혼합 금지. 기존 행 백필·열 삭제 없음.

1. **접수:** 권한, 크기, 한도를 검증한 뒤 기존 request UUID, 입력 해시, 주체, 고정 target 원자적 저장. 같은 주체/ID/대상/본문이면 기존 상태, 다른 본문은 충돌, 다른 주체는 존재 유무를 노출하지 않는 거절.
2. **진행:** 기존 턴 시작 계약과 request UUID의 불변 origin 사용. `queue_io/input_owner/origin.rs:111–124` 및 `admission.rs:58–68,80–105`의 영속 수락 티켓 재사용. 복구 완료 전/수락 여부 미확인에는 기다리고 증거 없이 다시 실행하지 않는다. 기존 `HttpStart::previous`와 영속 수락 계약을 실제 시험으로 증명한 전용 대상 경로만 허용.
3. **답 준비:** `input_result::lookup` 및 `terminal_details`에서 정확한 원래 origin·고정 target만 확인해 기존 요청 행에 최종 답·해시·정산 시각 기록. 다른 채널이나 위임으로 검색 범위를 넓히지 않음. 공개 가능한 최종 본문만 반환, 실행 로그·내부 추론·artifact 경로·세션/채널·다른 사람 식별 정보 제외. 실패 및 빈 결과를 성공으로 변환하지 않음.
4. **받아 감:** 최초 결과 응답 생성 시각 기록, 동일 결과 재조회 가능. 이는 서버가 제공했다는 뜻이지 외부 모델이 실제 읽었다는 보장이 아니다.

`registered→progress→final`을 접수/진행/답 준비에 대응시키고 `collected_at`으로 받아 감 표현. `store.rs:166–185`의 `begin_wake` 및 `:362–395` expiry는 송신 방향 전제이므로 외부 작업은 기존 Dot wake에 들어가지 않으며 반대 방향 증거로만 진행·정산한다.

`server/worker_registry.rs:1012–1020,1045–1053` 및 `remote_agent_mailbox/loopback.rs:165–182`의 홈 워커를 사용한다. 현재 private listener는 PG 상태만 갖는다. 상위 턴 시작/결과 기능을 좁은 포트로 주입하여 하위 runtime의 서버 역의존 방지. 새 공개 관리 API 없음.

기존 600초 접수 기한 및 7일 결과 보존을 우선 적용한다. 시간 초과 후 다른 요청 번호로 반복하지 않는다. 실행 여부 미확인은 실제 권한·실행 증거가 해제되기 전 동일 대상 예약을 풀지 않는다.

`docs/statecharts/remote-agent/RemoteMailbox.tla:41–70`과 cfg·기대 TSV 확장. 같은 ID 수락≤1, 남의 업무 조회 0, 비승인 대상 진입 0, 조회가 새 실행을 유발하지 않음, 재시작 후 증거 기반 진행 불변식. 기한 초과·폐기·응답 소실 반례 포함. 실제 상태 차트 시험은 구현 시 진행.

## 4. 공개 범위와 제한

공개 HTTPS 경로는 기존 사이드카의 다음 세 가지뿐이다.

- `POST /mcp` (Streamable HTTP)
- `GET /.well-known/oauth-protected-resource/mcp`
- `GET /.well-known/oauth-protected-resource`

OAuth IdP의 발견·인가·토큰 경로는 별도 인증 서버의 것으로 AgentDesk에 공개하지 않는다.

`server.ts:177–240`의 경로 allowlist, Host·Origin·크기 확인 유지. 새 외부 주체에게 이벤트 capability 및 구독 메서드를 노출하지 않으며 요청 시 거절. 기존 Dot 이벤트는 기존 권한에서만 유지한다.

기존 `/requests` 및 `/replies`와 신규 작업 접수/조회 서비스 간 계약은 기존 전용 비공개 loopback listener 안에서만 처리한다. 공개 프록시 연결 금지. 대시보드, dcserver 전체 API, DB, 세션·파일·명령·위임·관리 경로 비공개. 인터넷 노출 설정·DNS·인증서·계정 연결은 설계 범위 밖.

| 항목 | 첫 상한 제안 |
|---|---:|
| 주체별 새 작업 | 최근 1시간 3개 |
| 전체 새 외부 작업 | 최근 1시간 6개 |
| 동시 접수~정산 | 주체/대상별 1개, 전체 1개 |
| 입력 | 1,400 UTF-16 단위 및 8KiB |
| 결과 | 공개 가능한 최종 텍스트 8,000 UTF-16 단위 및 32KiB |
| 상태·결과 조회 | 주체별 분당 12회 |
| MCP HTTP 본문 | 기존 65,536바이트 유지 |

본문 초과 시 조용히 축약해 성공하지 않는다. 기존 요청 행의 접수·완료 상태를 PG 트랜잭션에서 집계해 재시작·동시 호출·재시도로 한도를 늘리지 않는다. 동일 접수 ID는 신규 한도 미차감. 조회·잘못된 HTTP 요청도 제한한다. 검증 실패 시 거절한다.

기능 OFF/주체 폐기: 신규 외부 접수·수락·조회 거절, 기존 Dot 유지. 사이드카 전체 중단 시 MCP 외부 접속과 Dot 연결이 끊기되 일반 AgentDesk 채널·턴·워커 정상 유지. 이미 수락한 안전한 작업의 내부 정산과 새 외부 접근을 구분한다.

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

## 6. 최소 조각과 검증

예상 본체 **+365~465줄**, 사이드카 **+115~155줄**. 실제 격리 무도구 실행 프로파일 확보/검증 비용은 현재 제품에서 증명되지 않아 별도 미확인이다. 새 구현이 필요하면 먼저 설계·규모를 다시 확인한다. 이번 설계의 실제 제품 변경은 0줄.

| 조각 | 대상 및 순증 예산 | RED→GREEN |
|---|---|---|
| A 권한 | `config/remote_agents.rs`, 설정 검증·예시·bootstrap. 본체 +35~45 | 미등록 주체, 비허용 대상, 중복 주체, 잘못된 방향 거절; Dot 유지. |
| B 원본 저장 | `remote_agent_mailbox.rs`, `store.rs`, 신규 migration 및 immutable checksums. 본체 +75~95 | 동시 중복, 다른 본문/주체, 기한, 재시작, 한도. 신규 direction의 Dot wake 0. |
| C 비공개 접수 | `remote_agent_mailbox/loopback.rs`, `server/worker_registry/registry.rs`, 포트 연결. 본체 +70~90 | public/private 분리, 잘못된 서비스 인증·비승인 입력·저장 실패 거절. |
| D 제한된 입력 | `agents_turn_target`·`health/headless_turn.rs` 및 `queue_io/input_owner`의 공통 수락 계약. 본체 +105~135 | 격리 검증 실패 시 실행 0, 동일 origin 영속 수락, 실행 수락 직후 재시작 입력 1회. |
| E 결과·표시 | `services/agents/input_result.rs` 결과 계약, 기존 outbox/notice. 본체 +80~100 | 정확한 terminal만 저장, 다른 turn/파일 경로 등 비공개, 고정 채널 표시 1회, 멘션·추가 입력 0. |
| F 공용 MCP | `sidecars/remote-agent-mailbox/src/{config,server,store,mailbox,transport}.ts`, 기존 Events·시험·README. 사이드카 +115~155 | 권한별 3개, 남의 요청 미노출, 동일 ID 복구, Dot 왕복 유지. |

첫 착지는 Events 추가 없이 A~F의 세 도구 완결. D의 안전한 실행 환경 검증 불가 시 기본 OFF 유지. 제품 코드 추정치로 실제 줄 수 및 컴파일 결과 미측정.

| #11422 DoD | 검증 계획 |
|---|---|
| 1 | 설계 확인과 사용자 명시 승인. 현재 미승인. |
| 2 | 승인 후 Claude 별도 신원 → 텍스트 전용 시험 대상에 중립적 요약 요청 → status → result 1회. |
| 3 | 비허용 주체·대상·타 주체 ID·scope 오류, mock IdP/격리 PG. 비허용 입력 및 답 노출 0. |
| 4 | 중복 제출, 커밋 직후 응답 소실, 수락 직후 종료, 정산 후 응답 소실. 동일 요청 입력 1회 및 답 재조회. 미확인 상태에서 임의 재접수 금지. |
| 5 | 고정 시험 채널에 운영자 이름표와 작업 표시 확인. 멘션·다른 채널/턴 0. |
| 6 | 사이드카 OFF일 때 외부 MCP 접속 불가, 일반 로컬 입력·응답 정상. |
| 7 | 기존 Dot Discord 질문/회신 및 `ask-external` 같은 UUID 왕복. 중복 final/구독/권한 회귀 유지. |

환경 실패표: OAuth 검증 실패→거절; 서비스 인증·private endpoint 부재→접수 불가; PG 불가→503 미접수; 복구 전/수락 상태 불명→보류; 환경 격리 미확인→실행 거부; 대상/provider/채널 변경→다른 대상으로 대체하지 않음; 외부 도구/명령/파일/기존 메모리 요구→비실행 범위 거부; 결과 초과/비공개 정보 확인→안전 오류와 미공개. 사이드카는 CLI 링크나 provider 자격 증명을 요구하지 않는다.

| Provider | 검증 |
|---|---|
| Claude | 첫 외부 MCP 후보. AgentDesk의 기존 실행 에이전트는 미개방. |
| Codex | 기존 공통 입력/결과 회귀 대상. 격리 보증 없는 운영 실행 에이전트 미개방. |
| agy | 기존 동작 회귀, 외부 대상 제외. |
| 스레드 | 대상 선택·자동 스레드 생성·위임 금지. |

시험 코드를 만들거나 빌드/Rust/TLC/실물 시험/Discord 전송을 하지 않았다.

## 7. 사용자 결정

1. 첫 연결: **Claude 웹 custom connector 추천.** Dot과 다른 공식 서비스 실물 DoD에 적합하고 사전 등록 OAuth 지원. 대안은 별도 ChatGPT 주체, Copilot Studio, 이용 자격 확인된 Gemini.
2. 첫 대상: **전용 텍스트 응답 에이전트 하나 추천.** 기존 업무 에이전트 권한 추가는 실제 격리 확인 전에는 선택하지 않는다.
3. 막을 범위: 파일 읽기·쓰기, 명령, 브라우저, 내부 API/MCP, 위임, 비밀, 기존 개인 컨텍스트 전부 차단 추천. 첫 사용은 제공 텍스트 질의·정리. 확대는 별도 승인과 실제 강제 집행 검증 뒤 검토.
4. 별도 서비스 주체 등록, 위 한도 제안, 기존 Dot 권한 유지. 실제 IdP 및 노출 방식·환경 선택은 승인 후 진행.

LEAN_CAP=0
LEAN_PROD_NET=0
예상 구현 본체 +365~465, 사이드카 +115~155 (격리 실행 환경 추가 구현 필요성 미확인).
LEAN_SMALLER=기존 턴 시작 API를 직접 공개하는 안은 더 짧지만 최소권한·소유권을 만족하지 못하므로 채택하지 않는다.

설계 완료. 구현·공개·계정 연결은 사용자 확인 후 별도 진행.

## 8. 선행 변경 겹침 확인

2026-12-26 12:13 KST, [PR #11464](https://github.com/itismyfield/AgentDesk/pull/11464) OPEN, head `68f2fe060d89c4cbb1243438025df041d99d2360`의 변경 파일 목록을 읽기 전용으로 확인했다. 본 문서 커밋 자체와 겹치는 파일은 없다. 구현 후보 중 아래 파일 또는 생성물은 겹친다.

| 구분 | 겹치는 경로 |
|---|---|
| 권한·설정 | `src/config/remote_agents.rs`, `agentdesk.example.yaml` |
| 본체 우편함 | `src/services/remote_agent_mailbox.rs`, `src/services/remote_agent_mailbox/{store,loopback}.rs` |
| 사이드카 | `sidecars/remote-agent-mailbox/src/{config,server,store,mailbox,transport}.ts`, `sidecars/remote-agent-mailbox/tests/sidecar.test.mjs`, `sidecars/remote-agent-mailbox/README.md` |
| 계약 문서 | `docs/remote-agent-mailbox.md` |
| 모델과 검증 | `docs/statecharts/remote-agent/RemoteMailbox.tla`, `RemoteMailbox{,Double,Early,Redirect,Skip}.cfg`, `docs/statecharts/expected/remote-agent/RemoteMailbox.tsv`, 같은 모델의 보고서·차트·뷰 생성물 |

PR #11464에서 확인한 [배치 전달 마이그레이션](https://github.com/itismyfield/AgentDesk/blob/68f2fe060d89c4cbb1243438025df041d99d2360/migrations/postgres/20261226091000_remote_agent_delivery_batches.sql)과 [기대값 파일](https://github.com/itismyfield/AgentDesk/blob/68f2fe060d89c4cbb1243438025df041d99d2360/migrations/postgres/expectations/20261226091000.json)은 이 설계의 B 조각에서 추가할 마이그레이션과 별개다. 그러나 우편함 표와 정산 계약의 선행 변경이므로 착지 뒤 현재 스키마·기대값을 다시 확인한다. `src/server/mod.rs` 및 기존 outbox/Discord 알림 경로도 인접 변경이다. #11464가 착지한 트리를 기준으로 구현 범위와 좌표를 재확인하고, 선행 변경의 승인·소유권·배치 및 정산 동작을 보존한다. 이 문서 보존 작업에서는 제품·시험·상태 차트 코드와 해당 PR을 변경하지 않는다.
