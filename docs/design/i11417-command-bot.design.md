# #11417 두 노드에서 명령 봇 하나로 슬래시 명령 처리

Refs #11417 · [이슈와 완료 기준](https://github.com/itismyfield/AgentDesk/issues/11417) · r2 개정 · 12월 26일 12시 53분 결정 · 제품 순증 예상 +510줄

두 노드가 같은 명령 앱으로 Discord에 연결한다. 채널을 맡은 노드가 자신의 Serenity Context로 응답하고 기존 Poise 명령을 실행한다. 노드 사이에 명령·결과·토큰을 보내지 않는다.

12월 26일 격리 시험에서 빈 intents로 두 서버에 연결했을 때 글 수신과 턴 생성은 모두 0건이었다. 두 서버가 같은 `/help`를 받았고 첫 응답 하나만 성공했다. 늦은 쪽은 404/10062 또는 400/40060을 받았다. 놓친 글을 읽는 catch_up은 intents와 독립적으로 작동했다.

## 1. 연결과 등록

`AGENTDESK_COMMAND_BOT` 기본값은 꺼짐이다. 꺼져 있으면 기존 provider가 길드에 명령을 등록하고 처리한다. 켜면 양쪽 dcserver가 provider gateway 보유 여부와 무관하게 명령 앱의 기존 HTTP 자격과 설정의 길드 ID를 사용한다. 명령 앱은 빈 intents로 Ready와 해당 앱·길드의 InteractionCreate만 처리한다. provider 초기화, 메시지 처리, catch_up, 입력 worker를 시작하지 않는다.

리더가 Ready에서 명령 앱에 23개를 등록한다. provider는 기존 메시지 처리와 catch_up에서 슬래시 입력을 식별할 이름만 유지한다. 시험 인스턴스는 명령 앱에 연결하지 않고 명령도 등록하지 않는다. 글로벌 명령의 자동 조회·정리는 없다.

## 2. 상태 차트

```mermaid
stateDiagram-v2
    [*] --> 수신
    수신 --> 종료 : 다른 앱 또는 다른 길드
    수신 --> 채널확인 : 슬래시 또는 자동완성 또는 패널
    채널확인 --> 노드확인 : provider 한 곳
    채널확인 --> 리더오류 : 미확정
    노드확인 --> 리더오류 : DB 실패 또는 시간 초과
    리더오류 --> 실패응답 : 리더
    리더오류 --> 종료 : 그 외
    노드확인 --> 종료 : 다른 노드가 담당
    노드확인 --> 권한확인 : 자신이 담당
    권한확인 --> 실패응답 : 거부 또는 확인 실패
    권한확인 --> 후보응답 : 자동완성
    권한확인 --> 접수 : 슬래시 또는 패널
    접수 --> 종료 : 첫 응답 실패 또는 결과 불명
    접수 --> 실행 : 첫 응답 성공
    실행 --> 종료 : 후속 응답 또는 패널 갱신
    후보응답 --> 종료
    실패응답 --> 종료
    종료 --> [*]
```

### 채널과 실행 노드

1. interaction의 채널 정보와 캐시로 부모를 확인한다. 명령 봇은 ACK 전 Discord REST 조회를 하지 않는다. 대기 노드에는 provider 캐시가 없으므로 두 노드 모두 Ready에서 길드 채널 목록을 한 번 읽어 기존 이름 저장소에 둔다. 부모를 이름이나 별칭으로 등록한 스레드는 이 이름으로 찾는다. 자료가 부족하면 실패를 알린다. 스레드의 허용 목록과 provider는 부모 기준으로 검사한다. 실제 작업 대상은 자식 ID다. `validate_bot_channel_routing_with_provider_channel`을 통과한 런타임의 shared·provider·token으로 요청별 Data를 만든다. 원격 채널에는 기존 stop·clear 제한을 적용한다.
2. 담당 노드는 일반 글을 배치하는 `resolve_target`에서 읽는다. 배치의 기준도 일반 글과 같이 provider 게이트웨이 임대를 획득한 노드(`registered_gateway_holder`)다. 클러스터 리더와는 다른 노드일 수 있다. 순서는 활성 세션의 소유 노드, 지정 노드, 에이전트 기본 노드, 선호 라벨이다. 지정 노드는 `host_decision_of`의 실행 노드, `channel_node_override`가 돌려준 `/node` 선택 또는 부모 설정, 설정된 O 집(`configured_home`) 순서로 정한다. 집은 두 노드에서 같은 값이라 한쪽만 맡는다. 스레드는 부모의 에이전트 설정과 집을 따른다. 라우팅이 `enforce`가 아니면 일반 글이 게이트웨이에 남으므로, 세션 소유를 읽지 않고 호스트와 O 집이 모두 없는 채널은 게이트웨이가 맡는다.
3. 명령은 턴을 시작하지 않으므로 지정 노드와 소유 노드의 로그인·준비 상태, 진행 중인 전달은 검사하지 않는다. 고른 노드가 온라인이고 해당 provider의 입력 worker를 광고하면 그 노드가 맡는다. 고른 노드가 없으면 일반 글을 받는 게이트웨이가 맡는다. 지정 노드가 오프라인이거나 게이트웨이 임대를 획득한 노드가 없으면 리더가 맡는다. 사라진 노드의 소유 기록은 없는 것으로 보아 `/clear` 복구 경로를 유지한다. 활성 소유 노드가 둘 이상이거나 Hold 또는 조회 오류이면 실행을 막고 리더가 실패를 알린다.
4. 공개 도움말 이외에는 기존 `check_auth`와 `user_is_authorized`를 사용한다. `/allowall`은 `check_owner`도 필요하다. 공개 허용은 글을 받는 노드의 설정이므로 이 명령은 세션이 어디에 있든 provider gateway가 맡고, 임대를 획득한 노드가 없으면 리더가 실패를 알린다. 공개 허용에만 의존하는 요청은 담당 노드가 실제 provider gateway일 때만 허용한다. 다른 노드에 위임하지 않는다.

### 접수와 실행

Discord의 첫 응답 기한은 생성 후 3초다. 경로·권한·자동완성은 생성 시각부터 2.3초 예산을 공유한다. 슬래시 명령은 defer 성공을 확인한 뒤 Poise에 응답이 시작됐음을 알려 처리한다. 모델 목록, 노드 목록 재확인, 세션 조작은 접수 뒤에 수행한다. 자동완성은 후보만 반환하고 확인 실패 시 빈 목록으로 끝낸다.

모델·노드·sidecar 패널은 클릭마다 경로·권한과 해당 프로세스의 패널 상태를 확인한다. 만료되거나 소유 노드가 바뀌어 상태가 없으면 패널을 다시 열어야 한다. 첫 응답이 성공해야 변경 사항을 저장한다. ACK 성공 직후 프로세스가 죽거나 ACK 결과를 잃으면 효과가 없을 수 있다. 자동 재실행은 없다.

interaction 응답과 후속 분할 글에는 명령 앱의 Context를 쓴다. 세션과 입력 처리에 필요한 HTTP는 provider 자격을 쓴다. 실시간·catch_up 공통 입력 검사에서 명령 앱의 interaction 결과 글을 제외한다. 명령 봇의 오류에는 원문 요청, 웹훅 URL, 봇·상호작용 토큰을 남기지 않는다. provider 봇의 공통 오류 처리는 바꾸지 않아 오류 원인과 인자 안내가 그대로 나온다.

## 3. 명령 전수표

아래의 채널은 위 규칙으로 결정한 담당 노드를 뜻한다.

| 명령 | 실행 노드 | 유지할 동작 | 후속 UI |
|---|---|---|---|
| `/resume` | 채널 | 현재 경로·기존 resume dispatcher | 없음 |
| `/status` | 채널 | 채널의 로컬 실행 상태 | 없음 |
| `/clear` | 채널 | 기존 복구와 소유 검사 | 없음 |
| `/stop` | 채널 | 현재 턴과 기존 취소·재검증 | 없음 |
| `/cancel-queued` | 채널 | 해당 mailbox의 대기 입력만 취소 | 없음 |
| `/skill` | 채널 | skills cache·restore·입력 | 없음 |
| `/model` | 채널 | 지원 모델과 채널 설정 | 모델 메뉴, 적용·초기화·취소 버튼 |
| `/node` | 채널 | 다음 세션 배정, 현재 소유 유지 | 노드·기본값 메뉴 |
| `/sidecar` | 채널 | 패널을 연 프로세스가 선택한 Mac을 조작 | Mac·기기 메뉴, 연결·해제 버튼 |
| `/fast` | 채널 | provider 기능·설정 소유 검사 | 없음 |
| `/tool-call` | 채널 | 해당 실행 환경의 도구 카드 설정 | 없음 |
| `/thinking` | 채널 | 해당 실행 환경의 생각 줄 설정 | 없음 |
| `/effort` | 채널 | 실제 모델 지원 단계 | 없음 |
| `/compact` | 채널 | 활성 세션의 압축 기능 | 없음 |
| `/queue` | 채널 | 해당 runtime의 현재 채널 또는 all 범위 | 없음 |
| `/health` | 채널 | 해당 runtime 진단 | 없음 |
| `/allowall` | provider gateway | owner 확인, 글을 받는 노드의 공개 허용 설정 | 없음 |
| `/usage` | 채널 | 해당 노드의 사용량 수집 | 없음 |
| `/usage-footer` | 채널 | 채널별 공유 설정 | 없음 |
| `/help` | 채널 | 대상 provider와 전체 명령 목록 | 없음 |
| `/system-prompt` | 채널 | 현재 채널 문맥 | 없음 |
| `/restart` | 채널 | 기존 세션 재시작·시작 입력 | 없음 |
| `/terminal` | 채널 | 기존 엔진 전환 | 없음 |

## 4. 환경과 실패 경로

| 의존성 또는 실패 | 기대 동작 | 확인 방법 |
|---|---|---|
| 두 프로세스의 환경 변수 상속 | 기본 꺼짐, 전환 시 양쪽 동일 설정 | 기본값 기동 시험과 착지 양쪽 Ready 확인 |
| 시험 인스턴스 | 명령 앱 연결과 길드 등록 생략 | 등록 시험과 기동 전후 목록 비교 |
| 앱 자격·길드 ID 누락 | 연결 생략, 원인만 기록 | 격리 기동에서 로그와 연결 수 확인 |
| 임시 디렉터리 | 전달 파일·노드 간 공유 경로 의존성 없음 | 서로 다른 임시 루트에서 명령 실행 |
| 별도 노드 endpoint 부재 | 로컬 실행과 Discord 응답 가능 | 노드 간 명령 endpoint 없이 두 노드 검증 |
| CLI 링크 부재 | 접수까지 CLI 불필요, 실행 오류는 기존 명령에서 처리 | 링크 없는 환경에서 도움말과 실행 명령 비교 |
| 실행 프로세스 종료·노드 임대 만료 | 오프라인 확인 후 리더가 담당, 기존 패널은 만료 | 지정 노드 종료 후 새 명령과 기존 패널 비교 |
| 리더와 provider gateway가 다른 노드 | 일반 글과 같은 노드가 담당 | 게이트웨이 임대를 비리더가 획득한 배치 시험 |
| Ready의 채널 목록 조회 실패 | 경고만 기록, 이름으로 등록한 부모는 확인 실패로 안내, 다음 Ready에 다시 조회 | 목록 응답으로 채운 대기 노드의 스레드 시험 |
| DB 불통·호스트 판정 보류·활성 소유 노드 충돌 | 실패 안내, 실행 0 | 닫힌 격리 풀 시험, 두 노드에 세션을 둔 시험 |
| 권한 없음·채널 미확정 | 실행 0, 비공개 안내 또는 빈 후보 | 미허용 사용자 시험과 무소속 채널 실기 |
| ACK 거부·응답 유실 | 명령 효과 0, 재시도 없음 | callback 거부 시험과 두 연결 실기 |
| Discord REST 지연 | 조회 예산 만료 시 실패, 자동완성은 빈 후보 | 지연된 조회와 오래된 interaction 시험 |
| 대상 외 메시지·턴 | 일반 글은 기존 provider 처리, 결과 글은 턴 0 | 실시간·catch_up 대조와 분할 글 확인 |
| 명령 봇의 오류 기록 | 자격·요청 URL 노출 없음 | 접수·등록 실패 로그와 사용자 오류 확인 |

## 5. 전환과 롤백

1. 전환 전에 앱별 길드·글로벌 등록 목록을 기록하고 두 노드의 명령 앱 자격, 길드, provider 바인딩과 리더 상태를 확인한다. 세션을 종료하고 양쪽에 배포한다.
2. 양쪽에서 스위치를 켜고 기동한다. 리더가 **명령 앱에 먼저 등록**한 뒤 양쪽 수신과 담당 노드의 응답을 확인한다. 실패하면 기존 등록을 유지하고 되돌린다.
3. 다른 봇의 중복 길드·글로벌 명령과 시험 앱의 잔여 등록을 운영자가 한 번 제거한다. 전파 뒤 길드에서 `/clear`가 하나인지 확인한다.
4. 되돌릴 때는 양쪽에서 스위치를 끄고 재기동한다. **기존 provider 등록을 먼저 복원**하고 기록해 둔 목록 및 실제 응답을 확인한 뒤 명령 앱의 등록을 제거한다.

## 6. 완료 기준과 착지 검증

| 이슈 기준 | 증거 |
|---|---|
| 1. 명령 하나 | 전환 뒤 앱별 목록과 길드의 단일 `/clear` 화면 |
| 2. 채널·스레드별 대상 | 세션 없는 채널 지정 시험, 부모 상속 시험, 세션 소유·기본 노드·O 집 시험, 아래 실기에서 대상과 형제 불변 확인 |
| 3. 한 번 실행 | 지정 노드의 설정 토글과 ACK 거부 시험, 양쪽에서 동일 ID 수신 시 실제 효과 비교 |
| 4. 패널·자동완성 | 기존 모델 패널·후보 권한·기한 시험과 아래 실기 |
| 5. 결과가 턴을 열지 않음 | `phase1_skips_registered_human_slash_and_recovers_unknown`에 결과 글과 정상 글을 함께 입력 |
| 6. 시험 인스턴스 | 기본값 연결 생략·운영 전용 등록 시험, 착지에서 기동 전후 목록 비교 |

| 대상 | 양쪽 노드에 번갈아 세션을 둔 시나리오 | 기대 결과 |
|---|---|---|
| Claude | /model 적용, /stop, /clear, /status, /skill 후보 | 대상 노드에 한 번 적용, 상태와 후보 일치 |
| Codex | /model 적용, /stop, /clear, /node 변경, /effort 후보 | 대상 노드에 한 번 적용, 선택한 노드와 후보 일치 |
| agy | 시험 채널에서 /model, /stop, /clear, sidecar 패널 | 지원 동작 한 번, 미지원 안내, 느린 조회 전 ACK |
| 스레드 | 부모의 노드를 상속한 자식에서 /model, /stop, /clear, /status | 부모와 같은 노드에서 자식만 변경, 형제 불변 |

착지 검증에는 interaction ID, 수신 노드, 첫 응답 결과와 경과 시간, 대상의 실제 변화만 기록한다.

<!-- doc-path-refs: removed C/autocomplete.rs C/config.rs C/control.rs C/control/clear_audit.rs C/diagnostics/mod.rs C/model_picker.rs C/node.rs C/session.rs C/session/autocomplete.rs C/session_owner.rs C/skill.rs C/text_commands.rs C/tui_passthrough.rs D/bot_runtime.rs D/catch_up/classification.rs D/discord_io.rs D/formatting/text_reply.rs D/health.rs D/health/runtime_resolve.rs D/model_picker_interaction.rs D/queue_io/transport.rs D/router/intake_gate.rs D/router/intake_gate/gate.rs D/runtime_bootstrap.rs D/runtime_bootstrap/framework_setup.rs D/runtime_bootstrap/gateway_lease.rs D/runtime_bootstrap/gateway_lease/admission.rs D/runtime_bootstrap/gateway_runtime.rs D/runtime_bootstrap/gateway_runtime/command_guard.rs D/session_runtime.rs D/settings/validation.rs D/turn_admission.rs -->

<!-- doc-path-refs: removed src/services/chat/command_guard.rs src/services/chat/framework_setup.rs -->
