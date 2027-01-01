# 폰 기기 서명을 대시보드 사용자로 알아보기 (#13323)

상태: 리뷰 지적을 반영했다. ① 읽기를 먼저 구현한다. ②③은 조각마다 사용자의 공개 허락이 있은 뒤에만 구현한다.
코드 기준: `7b35f66edc334c28cf0004d3334a4c82c24f8a2f`(① 구현 전). 경로에 `src/` 가 없으면 `src/server/` 아래다.

## 쉬운 요약 열 줄

1. 폰은 요청마다 도장(기기 서명)을 찍는다. 서버는 이 도장을 보고 "대시보드에 로그인한 그 주인"으로 알아본다.
2. 폰 전용 주소를 기능마다 새로 만들지 않는다. 폰은 대시보드와 같은 주소를 쓴다.
3. 폰이 할 수 있는 일은 코드 한 곳의 목록에 적는다. 목록에 없는 주소는 폰에서 모두 거절한다.
4. 서버 관리와 폴더 신뢰는 목록에 넣지 않는다. AI 권한 요청도 목록에 새 주소를 넣지 않고, 이미 있는 카드 주소로만 읽고 답한다.
5. 도장에는 주소 뒤 조건(`?limit=20` 같은 것)도 들어간다. 지금 쓰는 앱은 조건을 보내지 않으므로 그대로 된다.
6. 세 번에 나눠 연다: ① 대화 읽기 ② 글 보내기와 멈추기 ③ 모델, 결정, 자동 작업. 스위치를 내리면 바로 닫힌다.
7. 폰을 해제하면 다음 요청부터 막히고, 열려 있던 실시간 연결도 1분 안에 끊긴다.
8. **먼저 고칠 위험:** 지금 서버는 도장이 없는 요청에도 답한다. 바깥에서 새 주소에 닿게 하면 도장 없는 사람도 읽을 수 있다.
9. 그래서 폰이 들어오는 문(포트)을 따로 두고, 그 문에는 허락한 주소만 붙인다. 도장 없는 요청과 목록에 없는 주소는 모두 거절한다. 이것이 ①의 첫 작업이다.
10. 지금 폰만 쓰는 주소 가운데 옛 중계용 세 개는 나중에 지운다. 기기 연결용 주소와 카드 주소는 남긴다.

## 0. 리뷰어가 먼저 볼 것: 무서명 요청

- `server.auth_token` 이 없으면 `dashboard_auth_strength` 는 누구에게나 `AuthStrength::None` 을 주고 통과시킨다(`routes/auth.rs:162-169`). 대화 읽기 함수는 사용자를 확인하지 않는다(`routes/agents/transcripts.rs:86-111`). 지금 바탕에 있는 것은 접속 주소가 loopback 이나 사설망인지 보는 확인뿐이다(`web_surface/peer_filter.rs:50`).
- 폰의 공개 주소는 앞문 프록시를 거친다. 프록시가 같은 컴퓨터에 있으면 서버에는 loopback 으로 보인다. `HumanInputCaller` 는 loopback 이고 `Forwarded`/`X-Forwarded-For` 가 없으면 `LocalProcess` 로 본다(`routes/auth.rs:299-317`). 앞문이 이 머리말을 붙이는지는 이 조사에서 확인하지 못했다.
- 따라서 "기기 서명을 알아본다"만으로는 안전하지 않다. **서명을 빼면 더 넓은 권한을 얻는 구조**가 남기 때문이다.
- 결정: `mobile.listen_port` 로 `127.0.0.1` 전용 포트를 하나 더 연다. 이 포트는 일반 라우터에 표시를 붙여 다시 쓰지 않는다. 허락한 `/api` 주소와 `/ws` 만 올린 **작은 라우터**를 따로 만든다. 훅, 화면 파일, 시험 제어 경로는 처음부터 붙지 않으므로 나중에 일반 라우터가 늘어도 이 문은 넓어지지 않는다.
- 작은 라우터의 가장 바깥에서 서명을 먼저 확인한다. 기기 서명이 없는 요청은 있는 주소든 없는 주소든 401 이다. 없는 주소라는 답(403 `device_route_not_allowed`)도 서명 확인 뒤에 나온다. `GET /ws` 만 서명 대신 기기용 실시간 표를 본다.
- 앞문은 7절 ①의 일곱 주소만 이 포트로 보내고, 이미 쓰는 `/api/mobile/v2/*` 는 지금처럼 일반 포트로 보낸다. 앱이 쓰는 공개 주소는 늘지 않는다.
- `mobile.listen_port` 를 적지 않으면 포트를 열지 않는다. 지금과 똑같이 동작한다. 포트를 열지 못하면 오류를 기록하고 서버의 나머지는 그대로 뜬다. 폰 길만 닫힌다.
- Host 로 가르는 안은 버린다. 공개 이름은 이미 허용 Host 에 들어가고(`web_surface/host_allowlist.rs:340-348`), Host 는 보내는 쪽이 적는 값이다. 앞문의 주소 목록은 둘째 자물쇠로 함께 쓴다.
- 전용 포트가 없는 옛 서버로는 앞문이 연결되지 않는다. 새 서버와 옛 서버가 섞여 있어도 무서명 통과가 생기지 않는다.

## 1. 지금의 서명

| 항목 | 지금 | 자리 |
|---|---|---|
| 형식 | `dpop+jwt`, ES256, P-256. 키 지문은 공개 키의 sha256 | `src/services/mobile/device.rs:96-116` |
| 서명하는 것 | 방법 `htm`, 주소 `htu`, 시각 `iat`, 일회용 값 `jti`, 본문 `body_sha256`. 모르는 칸은 거절 | `src/services/mobile/device.rs:48-56` |
| 대조 | 방법과 주소 → 시각 → 본문 순서 | `src/services/mobile/device.rs:125-133` |
| 주소 | 설정의 `public_origin` + 받은 그대로의 path. Host 는 쓰지 않음 | `routes/mobile.rs:112-126` |
| query | 하나라도 있으면 거절. `dpop` 이 둘이어도 거절 | `routes/mobile.rs:116-120` |
| 오래된 요청 | 서버 시각과 60초 넘게 다르면 `clock_skew`. 답에 `server_time` 이 있음 | `src/services/mobile/device.rs:9,92`, `routes/mobile.rs:132-133` |
| 되풀이 | PostgreSQL 에 (키, `jti`)를 한 번만 넣음. 5분 뒤 지움 | `src/db/mobile_devices.rs:81-98` |
| 취소, 만료 | 조회 때 계산: 취소됐거나 지금 설정의 주인이 아니면 `revoked`, 90일 안 쓰면 `expired` | `src/db/mobile_devices.rs:33-40`, `routes/mobile.rs:173-182` |
| 다른 자격 | `authorization`, `cookie`, `x-agent-id`, `x-channel-id` 가 있으면 403 | `routes/mobile.rs:31,95-105` |

- 되풀이 기록은 5분, 허용 시각은 앞뒤 60초(최대 120초 폭)라서 기록이 먼저 지워져 다시 쓰이는 틈은 없다.
- 지금은 일회용 기록이 기기 조회보다 먼저다(`routes/mobile.rs:139-145` 뒤에 `:164`). 등록 안 된 키도 행을 쌓을 수 있다.
- 새 길과, 이미 연결된 기기가 쓰는 `/api/mobile/v2` 의 다섯(`GET device`, `DELETE device`, `cards/sync`, `cards/{id}/press`, `cards/{id}/assets/{n}`)은 기기 조회 → 기기 상태 → 요청 수 제한 → 일회용 값 → 만료일 늘리기 순서로 바꾼다. 연결 전에 쓰는 `pairings`, `pairings/{id}/claim` 둘만 지금 순서를 둔다.

### query 를 넣는 방법
- 아래 규칙은 작은 라우터와 `/api/mobile/v2` 에 똑같이 쓴다.
- `htu` 를 `public_origin + 원문 path + (query 가 있으면 "?" + 원문 query)` 로 만든다. 순서를 바꾸거나 풀어 쓰지 않고 받은 글자 그대로 비교한다. 빈 `?` 도 글자로 친다.
- 옛 앱 + 새 서버: 옛 앱의 성공한 요청에는 query 가 없었다(있으면 거절됨). query 없는 `htu` 는 글자가 같으므로 깨지지 않는다.
- 새 앱 + 옛 서버: query 있는 요청만 401 이다. 앱은 `GET /api/mobile/v2/device` 의 `features`(`routes/mobile.rs:205-208`)에 새로 넣는 `signed_query: true` 와 `access` 를 보고 새 길을 쓴다.
- 옮기는 순서: 서버 배포 → 모든 서버가 새 판인지 확인 → 앱 배포 → 앞문 공개.
- `query_sha256` 같은 새 칸은 넣지 않는다. 옛 서버가 모르는 칸을 거절하므로 query 없는 요청까지 깨진다.
- 중간 프록시가 주소를 다시 쓰면 서명이 틀려 거절된다. 안전한 쪽의 실패이며, 공개 전에 실제 앞문으로 확인한다.

## 2. 사용자를 알아보는 길 전수표

| 길 | 지금 무엇으로 아는가 | 얻는 것 | 기기 서명을 넣은 뒤 |
|---|---|---|---|
| 로그인 쿠키 | `adk_user_session` → DB 세션(`routes/request_actor.rs:138-150`) | 사용자. 주인은 role 과 설정 id 가 모두 맞아야 함(`:106-110`) | 그대로. `dpop` 과 함께 오면 거절 |
| `X-Agent-Id` | 등록된 에이전트인지만 봄, 스스로 적는 값(`:205-216`) | `RequestActor::Agent` | 그대로. 함께 오면 거절 |
| 서버 Bearer | `auth_token` 과 같은가(`routes/auth.rs:139-146`) | `ServerAdmin`, `HumanInputCaller::ServerToken` | 그대로. 함께 오면 거절 |
| 토큰 미설정 | 확인 없음(`routes/auth.rs:167-169`) | `None` 으로 통과 | 일반 포트는 그대로. 작은 라우터는 이 판정을 쓰지 않고 서명이 없으면 거절 |
| loopback 화면 | loopback 접속 + loopback Origin/Referer(`routes/auth.rs:173-183`) | `Loopback` | 그대로. 작은 라우터는 이 판정을 쓰지 않음 |
| 내부, hook, 수집 | 정한 path + loopback(`routes/auth.rs:73-77,216-231`) | `Loopback` | 그대로. 작은 라우터에는 이 주소가 없음. 서명이 없으면 401, 있으면 403 |
| 컴퓨터끼리 | 등록 노드 주소 + 머리말 + 정한 path(`routes/auth/tailnet_peer.rs:24-56`) | `TailnetPeer` | 그대로. 작은 라우터는 이 판정을 쓰지 않음 |
| 노드가 넘긴 요청 | Bearer + `x-agentdesk-dashboard-action`(`routes/auth.rs:250-255`) | `DashboardAction` | 그대로. 기기 요청의 `x-agentdesk-*` 는 거절 |
| 같은 출처 화면 | Origin 과 Host 가 같음(`web_surface/browser_guard.rs:181-192`) | `DashboardAction`(`routes/auth.rs:256-279`) | 그대로. 작은 라우터는 이 판정을 쓰지 않음 |
| 로컬 사람 입력 | Bearer 또는 전달 머리말 없는 loopback(`routes/auth.rs:291-318`) | 사람 글 접수, relay, 운영자 | 그대로. 이 추출을 쓰는 주소를 작은 라우터에 올리지 않음 |
| 컴퓨터끼리의 입력 결과 | `InputResultCaller`: 토큰이 없고 전달된 요청이면 등록 노드 주소와 머리말, 아니면 로컬 사람 입력과 같음(`routes/auth.rs:322-350`) | 입력 결과 읽기 | 그대로. 작은 라우터에 없음 |
| 브라우저 연결 쿠키 | `adk_pairing` → 기다리는 연결(`routes/user_session.rs:153,196`) | 그 연결 하나를 보고 세션으로 바꾸기 | 그대로. `cookie` 가 함께 오면 거절하고 이 주소는 작은 라우터에 없음 |
| 주인별로 나눠 읽기 | `session_token` 과 `signed_in` 으로 주인을 가려 읽은 값을 나눠 씀(`routes/personal_site.rs:48-83`) | 일정, 할 일, 사용자 목록 읽기 | 그대로. 이 층을 쓰는 주소는 작은 라우터에 없음 |
| 예약 훅 | 주소 안의 비밀값(`routes/domains/ops.rs:48-51`). `auth_middleware` 밖의 공개 domain | 예약 한 번 실행 | 그대로. 작은 라우터에 없음 |
| 화면 넘겨받기 | 직접 접속한 사람 주소와 화면마다의 표(`routes/desktop_handoff/mod.rs:121-127`). `auth_middleware` 밖 | 화면 보기와 입력 | 그대로. 작은 라우터에 없음 |
| 결정 요청의 주인 | `x-agentdesk-decision-owner` 값의 해시(`routes/decisions.rs:165-167`) | 그 결정을 보고 답하고 닫기 | 그대로. 작은 라우터에 없고 `x-agentdesk-*` 는 거절 |
| `/ws` | 일회용 표, Bearer, 토큰 미설정이면 통과(`dashboard_auth.rs:77-107`) | 모든 방송 | 4절의 기기용 표를 더함. 작은 라우터의 `/ws` 는 기기용 표만 받음 |
| 기기 서명 | `/mobile/v2/*` 안에서만(`routes/mobile.rs:81-162`) | 그 처리 함수의 기기 | 서명 확인과 사용자 확인을 `routes/request_actor.rs` 한 곳으로 모음 |

쿠키를 직접 읽는 자리는 `routes/calendar.rs:175` 와 `routes/user_session.rs:294` 에도 있다. 둘 다 기기 목록에 넣지 않으며, 기기를 이곳에서 알아보게 고치지 않는다.

**넓어지지 않는 근거**
1. 일반 포트의 대시보드 길은 `dpop` 을 보지 않는다. 지금과 같은 코드로 간다. 기기 판정은 작은 라우터와 `/api/mobile/v2` 에서만 한다.
2. 작은 라우터에는 `auth_middleware` 가 없다. 서명 확인에 실패하면 401/403 으로 끝나고, 익명이나 loopback 으로 내려갈 길이 없다.
3. 그래서 `AuthStrength` 에 새 값을 더하지 않는다. 기기를 `ServerAdmin` 이나 `Loopback` 으로 바꿔 부르는 자리도 없다.
4. 기기 사용자는 요청 extension 으로만 전달한다. 바깥에서 적을 수 있는 머리말로 전달하지 않는다.

**둘 이상이면:** 이기는 쪽은 없다. `dpop` 과 쿠키, `authorization`, `x-agent-id`, `x-channel-id` 중 하나라도 함께 오면 403 `agent_request` 로 거절한다. `dpop` 이 둘이면 401 이다. 쿠키와 등록된 `X-Agent-Id` 가 함께 오면 지금처럼 400 `actor_ambiguous` 다(`routes/request_actor.rs:218`).

## 3. 기기에서 되는 일을 가르는 한 곳

### 문의 자리와 순서
작은 라우터 `device_router`(`routes/mod.rs`)의 바깥 `layer` 에 `device_gate`(`routes/mobile.rs`)를 둔다. 라우터 전체를 감싸므로 없는 주소와 방법이 다른 요청도 지난다.

1. `GET /ws` 는 4절의 표 확인으로 보낸다. 나머지는 모두 아래를 지난다.
2. 다른 자격 머리말이 있으면 403 이다.
3. 정한 상한(16 KB)까지만 본문을 읽고 서명을 확인한다. 서명이 없거나 틀리면 401 이다.
4. 기기 조회와 상태 → 요청 수 제한 → 일회용 값 → 만료일 늘리기 순서로 확인한다.
5. HEAD 이거나 `x-agentdesk-*` 머리말이 있으면 403 이다. 이 머리말은 서명에 들지 않는데 처리 함수가 뜻을 둔다.
6. 설정의 주인과 같은 `dashboard_users` 줄을 읽는다. 없거나 주인 role 이 아니면 거절한다.
7. 읽은 본문을 요청에 되돌리고 `DeviceUser` 를 넣는다. 목록에 있는 주소면 처리 함수로 가고, 없으면 403 `device_route_not_allowed` 다.

서명 확인은 `routes/mobile.rs` 의 `caller` 에서 `routes/request_actor.rs` 로 옮겨 `/mobile/v2/*` 와 함께 쓴다. `/mobile/v2/*` 는 일반 포트에 남고 작은 라우터에는 올리지 않는다.

### 목록
- `device_reads`(`routes/domains/runtime.rs`)의 (주소, 방법과 처리 함수) 일곱 줄이 전부다. 라우터를 이 표로 만들므로 허락 목록과 실제 경로가 어긋날 수 없다. 표에 적기 전까지 새 주소는 기기에 403 이다.
- 시험은 일곱 주소가 서명으로 열리고, 그 밖의 주소와 HEAD 가 서명이 있어도 거절되는지 본다.
- 스위치는 `mobile.access: none | read`, 기본 `none`. ②③에서 `talk`, `manage` 를 더한다. `public_origin`, `link_required`, `mobile.listen_port` 를 요구한다(`src/config/mobile.rs`). `none` 이면 표가 비어 서명이 맞아도 모두 403 이다.
- 일곱 주소는 모두 Full 서버가 필요하다. `/api/agents` 는 `admin_api`, `/ws` 는 `dashboard` 가 켜진 서버에만 있다(`web_surface.rs:25-30`). Full 이 아닌 서버는 포트를 적어도 열지 않고 경고를 남긴다.

### 같은 사용자여도 기기에서 안 되는 일
- (②부터) `resolve` 와 `signed_in` 은 `HeaderMap` 대신 머리말과 `DeviceUser` 를 함께 담은 `Presented` 를 받는다. 기기면 쿠키 갱신 없는 `SignedIn` 을 만든다. 사용자를 정하는 곳은 계속 이 파일 하나다.
- `same_origin` 은 Origin 이 없으면 거절한다(`routes/request_actor.rs:79-82`). 이 검사는 브라우저가 쿠키를 저절로 붙이는 위험을 막는다. 기기 서명은 저절로 붙지 않으므로 `DeviceUser` 가 있을 때만 통과시킨다. 쿠키를 만드는 주소는 열지 않는다.
- `HumanInputCaller` 에 기기 변형을 **넣지 않는다**. `is_local_operator` 는 추출이 되기만 하면 참이고(`routes/mod.rs:239-244`), relay 주소도 같은 추출로 막기 때문이다(`routes/mod.rs:232-237`). 글 보내기만 받는 별도 타입 `HumanSender` 를 두고 `deliver_turn_input` 에서만 쓴다.
- `DashboardAction` 은 ②부터 주인 기기의 목록 주소에만 넣는다. 사람이 멈춘 기록(`routes/agents_stop.rs:38-59`)을 남기는 데 필요하다. 이 표시로 범위가 넓어지는 Discord 읽기(`routes/discord.rs:238-251`)는 목록에 없다.
- `automations/control` 의 `scope: all` 은 로컬 운영자만 된다(`routes/queued_inputs_api.rs:329-339`). 기기는 운영자가 아니므로 거절된다.
- 작은 라우터의 모든 응답에 `Cache-Control: private, no-store` 를 붙인다. 지금 일반 포트는 `user-session` 과 `mobile` 에만 붙는다(`web_surface.rs:63-77`).

열지 않는 것: 설정, 클러스터, 온보딩, 계정과 제공자 인증, 에이전트 만들기·고치기·지우기, `GET /api/agents/{id}`(프롬프트 내용이 답에 있음, `routes/agents_crud.rs:95-99`), prompt-audit, Discord 원문, 결정 만들기(`/decision`, `/decisions*`), handoff, 채널 mode, internal, hook, 세션 종료, 화면 공유, users, user-session, projects, calendar, my-tasks.
권한 요청은 카드 주소(`cards/sync`, `cards/{id}/press`)로 읽고 답할 수 있다. 권한 요청만을 위한 주소는 열지 않는다. 폴더 신뢰와 권한 확인 생략 동의는 카드 주소로도 읽거나 답할 수 없다. 또 대화 기록에는 도구 호출과 결과가 들어 있어(`src/db/session_transcripts/event.rs:8-18`) 대시보드 주인이 보는 만큼은 보인다.

## 4. 실시간 연결

- **받기:** `POST /api/auth/ws-ticket` 에 기기 서명을 보낸다. 지금 발급은 Origin 이 필요하다(`dashboard_auth.rs:51-52`). 표의 소유자를 `Browser { origin }` 또는 `Device { device_id }` 로 나누고, 기기 표는 Origin 을 요구하지 않는다.
- **수명과 한 번만 쓰기:** 지금 값 그대로 15초, 서버당 1024개다(`dashboard_auth.rs:8-9`). 표는 해시로 보관하고 쓸 때 지운다(`dashboard_auth.rs:77-90`). 연결할 때 기기 상태를 다시 읽는다. 접속 기록에 `ticket` 값을 남기지 않는다.
- **섞어 쓰기 금지:** 작은 라우터의 `/ws` 는 기기 표만 받는다. 브라우저 표, Bearer 길, 토큰 미설정 통과는 쓰지 않는다.
- **제한은 표를 따라간다:** 두 포트는 표 보관함과 연결 수를 함께 쓴다. 기기 표로 연 연결은 일반 포트로 들어와도 보이는 범위, 연결 4개, 취소 확인, 전송 시간 제한을 똑같이 받는다.
- **필요한 서버:** `/ws` 는 대시보드가 켜진 Full 서버에만 있다.
- **취소되면 끊기:** 기기 연결은 15초마다 기기 상태를 읽고, 취소나 만료면 닫는다. 이 조회는 만료일을 늘리지 않는 읽기 전용이다. 열어 두기만 한 연결이 90일을 늘리지 않는다. 조회 한 번은 5초까지 기다리고, 마지막 성공에서 45초가 지나도록 실패가 이어지면 닫는다. 그래서 1분을 넘지 않는다.
- **느린 폰:** 확인은 보내기와 따로 돈다. 보내기가 막혀 있어도 취소되면 끊긴다. 보내기 하나는 10초까지만 기다린다. 처음의 `connected` 와 밀린 내용을 보낼 때도 같다. 5초마다 보내는 ping 에 30초 동안 아무 답이 없으면 닫는다. 통신망을 옮긴 폰의 죽은 연결이 네 자리를 오래 차지하지 않는다.
- **다시 연결:** `since` 로 밀린 방송을 다시 줄 때도(`ws.rs:59-75`) 아래와 같은 거르기를 지난다.

| 방송 | 기기 | 이유 |
|---|---|---|
| `connected`, `dashboard_resync` | 보냄 | 글이 없음 |
| `dashboard_changed` 중 `turn`, `agent` | ①부터 | id, 채널 번호, 일하는 중인지만 있음(`dashboard_events.rs:13-37`) |
| `dashboard_changed` 중 `decision` | ③부터 | DM 결정도 id 는 올 수 있음. 내용은 상세 주소가 받는 사람을 확인 |
| `dashboard_changed` 의 나머지 주제 | 안 보냄 | 프로젝트, 일정, 할 일, 사용자 |
| `dispatched_session_*`, `agent_status` | 안 보냄 | 작업 폴더와 세션 정보가 있음(`src/db/dispatched_sessions.rs:409-430`) |
| `agent_created`, `agent_deleted`, 모르는 종류 | 안 보냄 | 관리 정보. 기본이 거절 |

방송에 대화 글은 없다. 앱은 `turn` 알림을 받으면 `/transcripts/live` 를 다시 읽는다. 진행 글은 그 사이에도 일정 간격으로 읽어야 한다.
볼 수 있는 대화는 대시보드 주인과 같다. 비공개 채널도 에이전트에 묶여 있으면 보인다. 지금 기기는 주인 것만 살아 있어(`src/db/mobile_devices.rs:35-37`) 사람 사이의 구분은 생기지 않는다. 나중에 다른 사용자의 기기를 연다면 대화와 방송에 채널별 확인을 먼저 넣어야 한다.

## 5. 서버가 두 대 이상일 때

| 판정 | 보관 | 어느 서버나 같은가 |
|---|---|---|
| 서명, 시각 | 요청과 서버 시계 | 서버 시계 차이만큼 다를 수 있음. 시계 동기화가 전제 |
| 되풀이, 기기 상태 | 공유 PostgreSQL | 같음. 다른 서버에 다시 보내도 거절 |
| 목록 | 코드 | 같은 판이면 같음. 공개 전에 모든 서버의 판을 확인 |
| `public_origin`, 주인 | 서버마다 설정 | 같게 둬야 함. 다르면 서명이나 기기가 거절됨 |
| `access` | 서버마다 설정 | 같게 둬야 함. **다르면 넓은 쪽이 열린다.** 앞문이 `read` 인 서버로 보낸 요청은 그 서버에서 열리고, 한 서버만 `none` 으로 내려서는 닫히지 않는다 |
| 실시간 표 | 서버 메모리(`dashboard_auth.rs:19`) | **다름.** 다른 서버가 받으면 401, 앱은 다시 받음 |
| 요청 수 제한 | 공유 PostgreSQL 의 일회용 값 기록을 셈 | 같음. 기기마다 모든 서버와 두 포트를 합쳐 셈 |
| 방송 | `dashboard_changed` 는 PostgreSQL 알림 | 모든 서버에 감. `since` 기록은 서버마다 달라 resync 로 맞춤 |

앞문이 한 서버로만 보내면 메모리 표로 충분하다. 요청마다 나눠 보내면 표를 PostgreSQL 에 해시로 두고 `DELETE … RETURNING` 으로 한 번만 쓰게 바꾼다. 운영 앞문의 분배 방식은 확인하지 못했으므로 ① 구현 전에 정한다.
다른 서버의 세션을 읽을 때는 받은 서버가 대신 읽어 온다(`routes/agents/transcripts.rs:188-222`). 기기 서명을 다른 서버로 넘기지 않는다. 판정은 처음 받은 서버에서 끝낸다.

## 6. 공격표

시험은 새 파일 없이 있는 파일에 더한다. D=`src/services/mobile/device/tests.rs`, M=`src/services/chat/decisions/forum/dashboard_tests/mobile_devices.rs`, W=`ws.rs` 의 시험, T=`dashboard_auth/tests.rs`. 이름은 새로 만들 시험이다.

| 공격 | 막는 자리 | 시험 |
|---|---|---|
| 서명 없이 새 주소 호출 | 작은 라우터의 문에서 401 | M `device_port_opens_seven_addresses_and_only_to_a_connected_signature_pg` |
| 서명 되풀이(다른 서버 포함) | 공유 DB 의 일회용 값 | 위 시험의 줄 |
| 경로 정규화(`..`, 끝 `/`) | 받은 path 그대로 서명 대조, 작은 라우터에 없으면 403 | 위 시험의 줄 |
| 이중 슬래시, 대소문자 | 위와 같음 | 위 시험의 줄 |
| 퍼센트 인코딩 | 풀지 않은 글자를 서명 대조. 서명이 맞아도 라우터가 표의 주소로 보지 않으면 403 | 위 시험의 줄 |
| query 바꾸기, 더하기, 순서 바꾸기 | `htu` 에 원문 query | M `mobile_device_request_covers_its_query_and_is_looked_up_and_limited_first_pg` |
| 방법 바꾸기, HEAD | `htm` 대조, 작은 라우터의 방법 대조, HEAD 거절 | 위 시험의 줄 |
| 본문 바꾸기 | `body_sha256`, 줄마다 본문 상한 | D 의 지금 시험 + 첫 시험의 줄. 본문을 그대로 넘기는 시험은 본문을 받는 ②에서 |
| 서명 밖 머리말로 뜻 바꾸기 | 문에서 다른 자격과 `x-agentdesk-*` 거절 | 위 시험의 줄 |
| 취소된 기기의 새 요청 | 문에서 매번 DB 조회 | 위 시험의 줄 |
| 취소된 기기의 열린 연결 | 15초 확인, 45초 상한 | W `revoked_device_socket_closes_within_a_minute_pg` |
| 훔친 실시간 표 | 15초, 한 번, 기기 상태 재확인, 방송 거르기. 15초 안에 먼저 쓰는 것까지는 못 막음 | T `device_ticket_is_single_use_and_expires` |
| 시각이 틀린 폰 | 401 `clock_skew` + `server_time`. 허용 폭은 늘리지 않고 앱이 차이를 더해 다시 서명 | D 의 지금 ±60초 시험 |
| 너무 많은 요청 | 기기마다 1분 240번, 넘으면 429 + `Retry-After`. 서명 전 요청은 앞문이 제한. 기기마다 연결 4개 | query 시험과 같은 시험. 연결 4개는 M `device_ticket_keeps_its_limits_on_either_port_pg` |
| 등록 안 된 키로 DB 채우기 | 기기 조회 뒤에 일회용 값 기록 | query 시험과 같은 시험 |
| 다른 사용자의 채널 번호 | 지금은 주인 기기만 통과. ② 글 보내기는 채널이 그 에이전트의 것인지 확인 | M `device_cannot_send_to_a_channel_outside_the_agent_pg` |
| 다른 사람 이름으로 글 보내기 | 본문의 작성자(`routes/agents_turn_deliver.rs:34`)가 기기 사용자와 다르면 403 | M `device_message_author_is_the_signed_user_pg` |
| 운영자 흉내 | `HumanInputCaller` 를 쓰는 주소는 작은 라우터에 없음. ②에서 다시 시험 | M `device_is_never_a_local_operator_pg` |

요청 수 숫자는 제안값이다. 앱의 읽는 간격을 잰 뒤 정한다. 지금 `/api/*` 에는 공통 요청 제한이 없다.

## 7. 조각마다 여는 주소

아래 표가 사용자에게 허락받을 전체 목록이다. 조각은 앞 조각을 포함한다.
### ① 읽기 (`access: read`)

| 방법과 주소 | 읽거나 바꾸는 것 | 필요한 까닭 |
|---|---|---|
| GET `/api/agents` | 에이전트 목록과 마지막 대화 시각 | 첫 화면 |
| GET `/api/agents/{id}/turn` | 지금 하는 일의 상태 | 진행 표시 |
| GET `/api/agents/{id}/transcripts` | 지난 대화. query 있음 | 대화 보기, 찾기 |
| GET `/api/agents/{id}/transcripts/{turn_id}` | 대화 하나의 자세한 기록 | 펼쳐 보기 |
| GET `/api/agents/{id}/transcripts/live` | 진행 중인 글 | 실시간 보기 |
| POST `/api/auth/ws-ticket` | 15초짜리 표를 만듦 | 실시간 알림 |
| GET `/ws?ticket=…` | 4절의 방송만 | 실시간 알림 |

- 파일: `src/config/mobile.rs`, `src/db/mobile_devices.rs`, `mod.rs`, `web_surface.rs`, `dashboard_auth.rs`, `ws.rs`, `routes/request_actor.rs`, `routes/mod.rs`, `routes/domains/runtime.rs`, `routes/mobile.rs`, `routes/mobile/cards.rs`, `routes/auth.rs`.
- `/api/agents` 는 `admin_api`, `/ws` 는 대시보드가 켜진 서버에만 있다. 둘 다 Full 서버다(`routes/mod.rs:208-213`, `web_surface.rs:25-30`). 앞문은 Full 서버로 보내야 한다.

### ② 말하기 (`access: talk`)

| 방법과 주소 | 읽거나 바꾸는 것 | 필요한 까닭 |
|---|---|---|
| POST `/api/agents/{id}/turn/deliver` | 사람 글 하나를 접수 | 보내기 |
| POST `/api/agents/{id}/turn/stop` | 진행 중인 일을 멈춤 | 멈추기 |
| POST `/api/channels/{id}/clear` | 채널의 대화를 비움 | 새 대화 |
| GET `/api/channels/{id}/queued-inputs` | 기다리는 글 | 대기 글 보기 |
| POST `/api/channels/{id}/queued-inputs/cancel` | 기다리는 글 하나를 취소 | 대기 글 취소 |

- Discord 글과 같은 접수 함수를 쓴다. `source` 는 서버가 정하고 `handoff`, `a2ui_card` 처럼 특별한 값은 거절한다. 앱 글을 사람 글로 치는 고침은 따로 진행 중이며, 합쳐진 결과를 쓰고 여기서 다시 만들지 않는다.
- `turn/start` 는 사람 글 접수가 아니므로 열지 않는다. `origin_id` 는 필수로 해서 재시도가 글을 두 번 넣지 않게 한다.
- 파일: `routes/domains/runtime.rs`, `routes/auth.rs`, `routes/agents_turn_deliver.rs`. 코드 약 120줄, 시험 약 250줄.

### ③ 다루기 (`access: manage`)

| 방법과 주소 | 읽거나 바꾸는 것 | 필요한 까닭 |
|---|---|---|
| GET `/api/channels/{id}/settings` | 채널의 모델, 에포트와 고를 수 있는 값 | 지금 값 보기 |
| POST `/api/channels/{id}/settings` | 모델 또는 에포트 | 바꾸기 |
| GET `/api/decision-inbox` | 사용자가 볼 수 있는 결정 목록 | 결정 보기 |
| GET `/api/decision-inbox/{request_id}` | 결정 하나 | 자세히 보기 |
| POST `/api/decision-inbox/{request_id}/selection` | 고른 답 | 답하기 |
| POST `/api/decision-inbox/{request_id}/opinions` | 적은 의견 | 의견 쓰기 |
| GET `/api/automations` | 자동 작업 목록 | 보기 |
| POST `/api/automations/control` | 자동 작업을 멈춤. 전체 멈추기와 다시 잇기는 거절(지금 `scope: all` 만 됨) | 멈추기 |

- 결정 함수는 이미 `same_origin` 과 `require_connected` 를 쓰므로(`routes/decision_inbox.rs:235-314`) 사용자 확인은 `request_actor.rs` 를 넓히면 따라온다.
- 파일: `routes/domains/runtime.rs`, `routes/queued_inputs_api.rs`, `routes/decision_inbox.rs`. 코드 약 100줄, 시험 약 250줄.
- `/api/routines*` 는 넣지 않았다. 필요하면 이 표를 고쳐 다시 허락받는다.

**모든 조각의 시험:** 6절에서 그 조각의 줄, 목록 밖 주소 전체 거절, 쿠키와 토큰 길의 지금 시험(`routes/auth/tailnet_peer_tests.rs`, `web_surface/browser_guard_tests.rs`)이 그대로 통과.
**되돌리기:** ① 앞문에서 그 주소를 먼저 닫는다. ② 모든 서버의 `access` 를 한 단계 내린다. ③ 서버를 다시 시작한다. ④ 옛 판으로 돌릴 때는 마지막에 한다. 순서를 바꾸면 아직 내리지 않은 서버로 요청이 가서 열린 채로 남는다. 앞문을 먼저 닫아도 이미 열린 실시간 연결은 남을 수 있으므로 ③까지 끝나야 닫힌다. DB 모양을 바꾸지 않으므로 옛 판으로도 돌아갈 수 있다. 이미 보낸 글, 비운 대화, 고른 결정은 되돌아오지 않는다.

## 8. 지울 수 있는 것

| 주소(`/api/mobile/v2` 아래) | 판단 |
|---|---|
| `bridge/keys/{key}`, `bridge/keys/{key}/revoke`, `bridge/revocations` | 지운다. 저장소 밖 옛 중계만 쓴다(`routes/domains/runtime.rs:325-339`) |
| `device`, `pairings`, `pairings/{id}/claim` | 둔다. 연결 전에는 사용자가 없어 대신할 길이 없다 |
| `devices`, `devices/{id}` | 둔다. 폰이 아니라 대시보드가 쓴다 |
| `cards/sync`, `cards/{id}/press`, `cards/{id}/assets/{n}` | 아직 둔다. 대화 길에 카드 화면과 누름 접수가 없다. 같은 일을 하는 공통 주소가 생긴 뒤 다시 본다 |

순서: ①② 를 열고 앱이 옮겨 감 → 옛 중계로 오는 요청이 30일 동안 0인지 호출 수(`routes/route_calls.rs`)로 확인 → 중계 종료 → `bridge/*` 세 주소와 `link_proof`, `link_required` 를 지움. 중계가 살아 있는 동안 `bridge/*` 를 먼저 지우면 옛 길의 취소 확인이 끊기므로 순서를 바꾸지 않는다.

## 9. 리뷰에서 정할 것

1. (정함) 전용 포트와 작은 라우터로 한다(0절).
2. 운영 앞문이 요청을 여러 서버로 나누는가. 나누면 실시간 표를 PostgreSQL 로 옮기는 일이 ①에 들어간다.
3. `turn/stop` 은 에이전트의 세션 하나를 서버가 고른다(`src/services/agents/turn.rs:172-184`). 채널이 여럿이면 보던 대화가 아닌 것이 멈출 수 있다. 추천은 본문에 채널을 받아 다르면 거절하는 것이다.
4. 글 보내기로 들어간 글이 명령이나 권한 질문의 답으로 해석될 수 있는지 ② 전에 시험한다. 그렇다면 기기 글은 그 해석에서 뺀다.
5. 대화 기록의 도구 내용을 폰에도 모두 보일지. 추천은 대시보드와 같게 두는 것이다.
