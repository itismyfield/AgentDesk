# #11417 명령봇 하나로 두 노드의 슬래시 명령 처리

Refs #11417 · [이슈 본문과 완료 기준 6개](https://github.com/itismyfield/AgentDesk/issues/11417) · 설계 7de1f60 개정 · 코드 기준 main 4daf038a68. 문서 변경의 제품 순증은 0줄, 구현 예상은 **+272줄**이다(§10).

두 맥이 같은 command 앱으로 각각 gateway에 연결한다. 고정 노드 한 곳만 명령을 등록하고, 각 노드는 자신이 맡은 interaction만 처리한다. 보통은 세션 소유 노드, `/allowall`은 해당 provider의 메시지 gateway 노드가 맡는다. 실행 노드가 Discord에 직접 답한다. 노드 간 명령 전달, 실행 영수증 표, HTTP만으로 만든 Poise 실행 문맥은 없다.

이 설계는 정상 시 한 번 실행하고, 소유권 경합이나 재시작 때 중복 실행을 막는다. 명령봇 장애 감시·인계·상태 표시와 세션 호스트 변경은 범위 밖이다. 구현 전에는 #11416의 최종 인자와 아래 전수표를 다시 대조한다.

## 0. 구현 첫 조각에서 확인할 가정

[Discord Gateway의 Sharding 절](https://docs.discord.com/developers/events/gateway#sharding)은 같은 `[shard_id, num_shards]`로 여러 세션을 열 수 있고 배포 때 새 연결로 넘길 수 있다고 설명한다. [오류 코드 표](https://docs.discord.com/developers/topics/opcodes-and-status-codes#json-json-error-codes)에서 40060은 이미 응답한 interaction을 뜻한다. 다음 두 가지는 **가정**이다. 이 문서 단계에서 실제 Discord를 측정하지 않았다.

1. 같은 shard의 두 세션에 같은 ID의 명령·버튼·선택 메뉴·자동완성 이벤트가 모두 도착한다.
2. 같은 ID로 첫 응답을 경합시키면 정확히 하나만 성공하고 다른 하나는 40060으로 거절된다.

### 0.1 사람이 수행할 격리 시험

1. 구현 첫 조각에서 운영 앱과 격리한 시험 guild와 기존 시험 인스턴스의 시험 봇만 사용한다. 시험 인스턴스의 자동 등록 금지를 유지한다. 승인된 사람이 시험용 명령 하나(자동완성 인자와 버튼·메뉴가 있는 무해한 응답)를 그 guild에만 일시 등록하고 종료 시 해당 등록만 제거해 전후 목록을 대조한다. 제품에 시험 모드나 정리 코드를 넣지 않는다.
2. 다른 소비자를 멈춘 격리 환경에서 같은 앱·같은 `[0, 1]`로 독립 연결 A와 B를 열고 Identify 제한을 지켜 양쪽 READY를 확인한다. [Interactions 수신 방식](https://docs.discord.com/developers/interactions/receiving-and-responding#receiving-an-interaction)에 따라 HTTP 수신 endpoint와 병용하지 않는다. 토큰·URL·이벤트 본문·입력값은 기록하지 않는다.
3. 사람이 명령 제출 **10회**, 버튼 **10회**, 메뉴 변경 **10회**, 자동완성 입력 **10회**를 한 번에 한 동작씩 시도한다. 자동완성은 입력마다 후보 응답을 기다린다. 입력 하나가 여러 ID를 만들면 전부 집계하고 종류별 서로 다른 ID가 10개 미만이면 보충한다. 화면상 동작도 기록해 양쪽 모두 미수신한 시도를 빠뜨리지 않는다.
4. 시험기에서만 소유 판정과 §4의 실행 제한을 빼고 두 연결이 같은 ID로 첫 응답을 각각 한 번 시도한다. 같은 시험기에서 두 연결을 열고 ID별로 두 수신이 모이면 동시에 전송한다. 생성 후 2.3초까지 짝이 안 오면 누락으로 기록하고 도착한 쪽만 응답한다. 명령은 type 5 뒤 시험 패널 편집, 버튼·메뉴는 type 6, 자동완성은 type 8을 쓴다. 실제 handler나 기기 동작은 호출하지 않는다.
5. 종류별로 시도 수, 고유 ID 수, 양쪽·A만·B만·양쪽 누락 수, A/B별 ACK 성공·40060·기타 오류·결과 불명 수, 양쪽 성공·양쪽 실패 수와 생성부터 ACK까지 최대 시간을 남긴다. 한쪽만 성공한 경우도 두 결과를 **같은 ID끼리** 대조한다.

각 종류에서 누락 0, 모든 ID 양쪽 수신, ID마다 3초 안에 성공 1건과 40060 거절 1건, 기타·불명 0일 때만 통과한다. 표본 통과로 상시 보장을 추론하지 않는다. **통과 기록이 없으면 운영 전환 금지**다. 실패하면 이전 등록을 유지하고 관측치와 대안을 DESIGN_DELTA로 보고한다.

### 0.2 가정이 틀릴 때

| 관측 | 실제 처리와 한계 | 가장 작은 대응과 추가 제품 줄 수 |
|---|---|---|
| 한 연결에만 도착 | 맡은 쪽이면 정상 처리한다. 다른 쪽만 받으면 응답·실행 0으로 시간 초과한다. 무수신도 같다. | 수신 여부나 상대 침묵으로 소유권을 바꾸지 않는다(+0). 유실이 확인되면 두 노드 지원을 충족하지 못한다. 단일 노드에 세션과 수신을 모으는 운영 축소안(+0)은 두 맥 기준을 포기하므로 전환하지 않는다. |
| 두 첫 응답 모두 성공 가능 | 소유 조회 시차나 동일 ID 재수신이 겹치면 ACK만으로는 중복 실행을 막을 수 없다. | §4의 기존 감사 키 한 번 삽입(+19, 본안 포함)으로 ACK 시도 전 실행 후보를 하나로 좁힌다. Discord가 모든 콜백을 성공시켜도 효과는 최대 한 번이다. |
| 첫 응답 거절·불명 | 40060, 만료, 단절, timeout, 응답 유실이면 실행 0이다. | 재전송·다른 노드 인계 없음(+0). 사용자가 상태를 확인한 뒤 새로 누른 동작만 새 ID로 받는다. |

## 1. 연결과 등록의 수명

- `src/cli/dcserver.rs:716-717,824-852,898-914`의 utility 초기화 뒤 각 gateway 활성 노드에서 프로세스당 command 클라이언트 하나를 시작한다. provider별 반복문·lease 획득·reconcile 참여자 수와 분리한다. 두 맥 모두 gateway profile과 같은 command 신원이 필요하다. 기존 `UtilityBotRole::Command` 자격 및 검증된 Discord HTTP 구성을 쓴다. notify는 REST 전송만 유지한다.
- 단일 설치의 고정 노드는 로컬이다. cluster에서는 두 맥에 동일하게 지정한 `gateway_preferred_instance_id`와 안정적인 실제 instance ID가 일치하는 한 곳이다. 미설정·불일치·중복이면 전환하지 않는다. PID나 먼저 READY가 온 순서로 뽑지 않는다. 고정 노드가 내려가도 다른 노드가 등록을 넘겨받지 않는다.
- [Gateway Intents](https://docs.discord.com/developers/events/gateway#gateway-intents)의 `GUILDS`를 켜 채널·스레드 cache를 채운다. 메시지 본문 수신은 필요 없다. READY에서 앱 신원을 확인하고 고정 노드만 허가된 guild에 기존 전체 정의를 등록한다. 이벤트 처리는 `InteractionCreate`의 명령·자동완성·§5의 component로 한정한다. 시험 인스턴스는 운영 command gateway를 열지 않는다.
- `src/services/discord/runtime_bootstrap/framework_setup.rs:15-46,86-133`의 `run_bot_build_slash_commands` 하나에서 등록 정의와 `known_slash_commands` 이름을 얻는다. main에 합쳐진 #11435의 `sync_slash_commands` 시험 인스턴스 차단은 새 등록 위치에도 적용한다. provider·notify에서 빈 목록 덮어쓰기, global 정리, 새 등록을 모두 하지 않는다. 전환 순서는 §8을 따른다.

## 2. 양쪽에서 같은 Poise 처리 코드 호출

Serenity 0.12.5의 [Context 정의](https://docs.rs/serenity/0.12.5/src/serenity/client/context.rs.html#31-42)는 `ShardMessenger`를 요구한다. `src/services/discord/test_fixtures.rs:63-99`도 모의 gateway에 연결한다. provider gateway가 모두 대기 중인 맥에서도 다음 경로가 성립해야 한다.

1. command 클라이언트에 Serenity `Framework` 하나를 붙인다. `init`에서 해당 client의 `shard_manager`를 받고 `dispatch`에서 실제 command `Context`를 받는다. Poise 자동 dispatch를 중복 연결하지 않는다. provider의 일반 `handle_event`도 호출하지 않는다.
2. `src/services/discord/runtime_bootstrap.rs:253-276,302-350,373-406`에서 provider별 shared와 자격이 준비되고 standby도 registry에 들어간다. `src/services/discord/health.rs:281-306`의 실행 환경 중 §3에서 검증한 하나로 요청별 `Data(shared, token, provider)`를 만든다. 전역 Data를 바꾸지 않는다.
3. `src/services/discord/runtime_bootstrap/gateway_runtime/slash_command_tests.rs:237-305`처럼 실제 command Context·manager·공통 options·대상 Data를 Poise 0.7의 `FrameworkContext`에 넣는다. 원래 interaction·actor·options·invocation data를 유지해 `dispatch_interaction` 또는 `dispatch_autocomplete`를 호출한다. 기존 권한·명령 checks와 오류 처리를 거친다. 자동완성은 §5, 나머지는 §4의 첫 응답 결과에 따른다.
4. 명령 결과·편집·메뉴 message ID는 command 앱의 native 응답에서만 얻는다. provider 별도 작업에는 `QueueTransport::from_runtime`과 `intake_deps`(`src/services/discord/queue_io/transport.rs:7-38`)의 provider HTTP·token과 선택적 cache를 쓴다. standby에 `cached_serenity_ctx`가 없어도 `serenity_http_or_token_fallback`을 쓸 수 있다. command Context를 provider로 저장하지 않는다.

특히 `src/services/discord/commands/control.rs:609`의 clear, `src/services/discord/commands/fast_mode.rs:87`과 `src/services/discord/commands/config.rs:141`의 설정 조회, `src/services/discord/commands/system_prompt/reconstruct.rs:48`의 부모 조회를 provider HTTP로 바꾼다. `src/services/discord/commands/skill.rs:123-206`의 restore와 입력, `src/services/discord/commands/restart.rs:120-148,337-344`의 시작 입력, `src/services/discord/commands/tui_passthrough/compact.rs:12-20`의 agy 경로도 같다. `src/services/discord/session_runtime.rs:113-161`과 `src/services/discord/router/message_handler/headless_turn.rs:82,102,373,442-443,493,501`에서 실제로 쓰는 HTTP·선택적 cache를 공통 인자로 좁힌다. 기존 provider 호출부도 이 경계를 공유한다. 새 Poise 실행기나 provider별 처리 코드를 만들지 않는다.

## 3. 채널과 실행 노드

### 3.1 채널·권한 확인

- 원래 command application ID, 허가된 guild, 채널, 사람 ID와 interaction 종류를 검증한다. DM은 제외한다. remote-agent 채널의 기존 `/stop`·`/clear` 예외만 보존한다.
- `src/services/discord/runtime_bootstrap/gateway_runtime/command_guard.rs:93-231`의 payload → 동일 guild cache → 제한된 REST 조회를 재사용한다. 스레드면 부모 ID와 이름이 필요하다. command 봇이 부모를 못 보거나 cache가 비면 **각 수신 노드 자신의 registry**에서 후보 provider의 HTTP로 보충한다. standby도 §2의 provider 자격으로 읽는다. 같은 부모 ID·guild를 확인하고 조회 결과를 재사용한다. 후보를 순차로 기다리며 기한을 늘리지 않는다.
- `src/services/discord/settings/validation.rs:72-105`로 실제 settings·부모 allowlist·agent 역할·provider를 대조해 유일하게 검증된 runtime만 쓴다. 부모는 정책·상속 키다. 소유 조회·세션·응답·패널 대상은 원래 자식 ID다. 단일 미바인딩 runtime이나 기본 settings로 추정하지 않는다. 부모 확인 실패·무소속·복수 후보면 고정 노드만 한 줄 안내, 자동완성은 빈 목록, 실행 0이다.
- `src/services/discord/discord_io.rs:10-57`의 실제 대상 provider와 원래 사람에 대한 검사를 유지한다. owner 미설정은 허가하지 않는다. `/help`의 기존 채널 내 공개 범위와 `/allowall`의 owner 전용 조건을 구분한다. provider의 capability와 설정 변경 검사를 그대로 통과시킨다. 미지원이면 한 줄 이유를 주고 변경하지 않는다.

### 3.2 소유자 판정과 복구

두 노드가 `src/services/discord/commands/session_owner.rs:131-147`의 `resolve_session_owner`를 같은 provider·원래 채널로 조회한다. 유일한 활성 소유자는 해당 instance만 응답한다. 상대 소유이면 즉시 끝낸다. 소유 없음·낡은 기록·조회 불명은 고정 노드가 맡아 **기존 명령별 검사**를 거친다. 이때 응답할 수 없는 다른 노드는 소유 조회 실패를 로컬 실행 허가로 해석하지 않는다. 활성 소유자 충돌이나 실행 자격 불일치는 고정 노드에서 이유를 알리고 강제 실행하지 않는다. 각 노드는 자기 실행 자격도 확인한다. 고정 노드 선택은 다른 노드의 활성 권한을 무효화하지 않는다.

`/clear`의 경로를 정하는 세션 소유 조회는 최대 1초로 제한한다. `StaleOwners`나 이 조회의 시간 초과면 고정 노드가 ACK 후 기존 `ClearCommand::Slash.run`과 `check_clear_owner`를 그대로 호출한다. `src/services/discord/commands/session_owner.rs:17-36,40-86,149-188`은 활성 ledger의 타 노드를 먼저 거부하고, 뒤의 세션 검사만 1초가 지나면 진행한다. 낡은 기록만 남아도 진행한다. 활성 타 소유·충돌·ledger 읽기 실패를 timeout으로 바꾸지 않는다. 설정 변경의 stale 거절(:88-105)도 유지한다.

`/allowall`은 `src/services/discord/gateway_holder.rs`의 `registered_gateway_holder`로 대상 bot의 실제 lease 보유자를 찾는다. 단일 설치는 로컬의 연결된 provider를 쓴다. **세션 소유자와 선호 노드는 이 판정에 쓰지 않는다.** 보유자가 불명확하면 고정 노드가 안내만 한다. 실행 직전에도 로컬 gateway 자격을 확인한다. `src/services/discord/commands/config.rs:535-607`이 변경한 메모리와 로컬 설정을 `src/services/discord/router/intake_gate.rs:443`이 다음 사람 글부터 읽어야 한다. 다른 노드로 설정을 복제하지 않는다. 공개 허용은 해당 노드의 정책이다. 세션 노드에서 사용자가 owner나 명시적 허용 사용자가 아니면 공개 설정에 의존하기 전에 그 노드가 실제 메시지 gateway인지 확인한다. 대기 노드의 낡은 공개 설정으로는 승인하지 않는다. 따라서 공개 설정만으로 접근하는 사용자는 다른 노드의 세션에서 거절될 수 있다.

### 3.3 명령 23개 전수표

‘세션’은 §3.2의 활성 소유 노드 및 고정 노드 규칙, ‘gateway’는 실제 provider 메시지 수신 노드다. 마지막 열의 ‘없음’은 명령 결과에 붙는 버튼·메뉴가 없다는 뜻이다. Discord 고정 인자 선택지는 별개다.

| 명령 | 실행 노드 | 유지할 동작 | 후속 UI |
|---|---|---|---|
| `/resume` | 세션 | 현재 경로·기존 resume dispatcher | 없음 |
| `/status` | 세션 | 채널의 로컬 실행 상태 | 없음 |
| `/clear` | 세션 | §3.2의 복구와 소유 검사 | 없음 |
| `/stop` | 세션 | 현재 턴과 기존 취소·재검증 | 없음 |
| `/cancel-queued` | 세션 | 해당 mailbox의 대기 입력만 취소 | 없음 |
| `/skill` | 세션 | skills cache·restore·입력 | 없음 |
| `/model` | 세션 | 지원 모델과 채널 설정 | 모델 메뉴, 적용·초기화·취소 버튼 |
| `/node` | 세션 | 다음 세션 배정, 현재 소유 유지 | 노드·기본값 메뉴 |
| `/sidecar` | 세션 | 패널을 연 프로세스가 선택한 Mac을 조작 | Mac·기기 메뉴, 연결·해제 버튼 |
| `/fast` | 세션 | provider 기능·설정 소유 검사 | 없음 |
| `/tool-call` | 세션 | 해당 실행 환경의 도구 카드 설정 | 없음 |
| `/thinking` | 세션 | 해당 실행 환경의 생각 줄 설정 | 없음 |
| `/effort` | 세션 | 실제 모델 지원 단계 | 없음 |
| `/compact` | 세션 | 활성 세션의 압축 기능 | 없음 |
| `/queue` | 세션 | 해당 runtime의 현재 채널 또는 all 범위 | 없음 |
| `/health` | 세션 | 해당 runtime 진단 | 없음 |
| `/allowall` | gateway | on·off·status 모두 메시지 권한 판정 위치 | 없음 |
| `/usage` | 세션 | 해당 노드의 사용량 수집 | 없음 |
| `/usage-footer` | 세션 | 채널별 공유 설정 | 없음 |
| `/help` | 세션 | 대상 provider와 전체 명령 목록 | 없음 |
| `/system-prompt` | 세션 | 현재 채널 문맥 | 없음 |
| `/restart` | 세션 | 기존 세션 재시작·시작 입력 | 없음 |
| `/terminal` | 세션 | 기존 엔진 전환 | 없음 |

## 4. 한 번만 실행하는 경계

`src/services/cluster/intake_router_hook/session_owner.rs:56-139`는 자기 instance를 살아 있다고 보고 상대는 worker 목록으로 판정한다. 목록 지연이나 소유 교체 중에는 두 노드가 서로 다른 결론을 낼 수 있다. 프로세스 메모리의 ID 집합은 재시작 때 사라지고, 실행 중에만 잡는 잠금은 늦게 도착한 중복을 막지 못한다.

1. §3을 통과한 실행 후보만 첫 응답 전에 기존 공유 PG의 **명령 수락 감사 이벤트**를 한 번 삽입한다. `migrations/postgres/0222_audit_logs_detail.sql:2`의 `audit_logs.discord_event_key`는 이미 UNIQUE다. 키는 고정 접두어와 앱 ID·interaction ID로만 만든다. 노드·소유자·채널·인자에 따라 키를 바꾸지 않는다. actor ID, 대상 채널 ID, 명령 종류 정도만 감사에 쓰고 원문·자격·응답 token은 남기지 않는다.
2. 단일 문장의 `ON CONFLICT (discord_event_key) DO NOTHING RETURNING id`로 커밋된 신규 삽입 한 건을 확인한 호출만 진행한다. `src/db/discord_audit.rs:86-138`의 일반 stage는 UPSERT·로컬 spool도 성공할 수 있어 이 판정에 쓸 수 없다. 기존 clear 결과 감사와 키를 분리한다. 새 테이블·migration·완료 상태·조회 후 재실행 절차는 없다. 버튼·메뉴도 클릭마다 새 interaction ID로 같은 검사를 한다. 읽기 전용 자동완성은 감사 쓰기에서 제외한다.
3. 중복은 무응답으로 끝낸다. 공유 PG 부재, 삽입 실패·시간 초과·커밋 불명은 효과 0이다. 두 맥이 같은 유일성 제약을 사용하는지 배포 전에 확인한다. 단일 설치도 명령 실행에는 이 저장소가 필요하다. §3.2의 세션 조회 지연과 수락 기록 실패는 별개다. ID 생성 시각으로 만료를 먼저 거르고 수락 기록은 재수신 가능 시간 동안 삭제하지 않는다.
4. 수락한 쪽만 첫 응답을 보낸다. 명시적인 성공을 기한 내 확인해야 handler에 들어간다. 거절·불명 때는 오류 처리기도 새 첫 응답을 보내지 않는다. 권한·소유 변경을 발견하면 적용하지 않는다. 응답을 보낸 뒤에도 기존 명령의 ledger, 설정 소유권, revision, 실행 자격 검사를 생략하지 않는다.
5. 삽입 직후나 ACK 직후 죽으면 실행 0일 수 있다. 효과 직후 응답 유실·재시작·같은 ID 재수신에도 자동 재실행은 없다. 감사 키는 수락만 뜻하므로 완료 증거로 세지 않는다. 정상 실행은 실제 세션 변화로 확인한다. 별개 클릭 두 번은 다른 요청이다.

명령을 넘기는 HTTP endpoint, 수신 인증 경로, 노드 간 interaction token 전송이 없다. 사설 HTTP의 기밀성 판정이나 상대 노드 왕복 시간은 전환 조건에서 빠진다. 기존 `/stop`·`/resume`이 내부에서 쓰는 세션 작업 API에는 command interaction이나 응답 자격을 싣지 않는다.

## 5. 첫 응답과 후속 입력

[Discord의 응답 계약](https://docs.discord.com/developers/interactions/receiving-and-responding#interaction-response)은 최초 응답 3초, 후속 응답 token 유효 시간 15분이다. `src/services/discord/commands/autocomplete.rs:14-34,58-107`처럼 interaction 생성 시각에서 이미 지난 시간을 뺀 **2.3초**를 조회·검사 마감으로 잡는다. 남은 0.7초는 전송 여유다. 실측 지연값이 아니다. 노드 판정·cache 및 REST·권한 lock·§4 삽입을 포함해 한 기한을 공유하며 단계마다 초기화하지 않는다. 수신 시 만든 절대 기한과 검증한 채널 정책을 Poise invocation data로 넘긴다. guard에서 부모와 소유 대상을 다시 탐색하지 않는다. 실행에 필요한 검사가 늦으면 실행하지 않는다. 이미 3초가 지난 ID는 폐기한다.

### 5.1 슬래시와 자동완성

- 슬래시는 type 5 defer 성공 후 느린 조회·변경을 시작한다. Poise의 `command_check`에서 공통 검사를 끝내고 `defer_response` 결과를 확인한다. Poise 0.7의 `ApplicationContext::defer_response`가 설정한 `has_sent_initial_response`를 같은 호출에서 공유하면 기존 handler의 defer는 다시 보내지 않는다. 이 검사 실패와 거부 응답은 `on_error`가 중복 송신하지 않게 한다. 일반 거부는 한 줄로 끝낸다. 오류 로그와 안내에 응답 token이 포함될 수 있는 원본 HTTP 오류·URL을 싣지 않는다.
- 공개 범위를 첫 응답 때 정한다. `/sidecar`, `/usage-footer`, 일반 스킬 실행은 비공개다. `/skill` 내장 명령, `/tool-call`·`/thinking`의 status, `/compact`의 agy 경로는 기존 분기의 공개 범위 판정을 읽기 전용으로 분리해 공통 검사에서 defer한다. 판정 자체가 기한을 넘으면 비공개 실패로 끝낸다. 공개 defer 뒤 비공개 자료를 붙이지 않는다.
- 자동완성은 defer 없이 type 8 한 번만 보낸다. §3에서 선택한 노드의 실제 callback과 Poise checks를 쓴다. `/skill skill`은 로컬 cache, `/resume session_id`·`cwd`는 catalog와 작업 경로, `/effort level`은 모델별 단계, `/cancel-queued message_id`는 대기 입력이다. 마지막 두 callback의 `authorized` 대기도 공통 기한 안에 넣는다. catalog는 200ms 먼저 부분 결과를 내고 정렬·중복 제거·25개 상한을 지킨다.
- Poise 0.7의 `run_autocomplete`가 응답을 송신하기 전에 검사·후보 계산만 제한한다. 권한 거부·지연이면 빈 목록으로 확정하고 늦은 결과를 버린다. 송신을 시작한 future 전체를 취소한 뒤 두 번째 응답을 보내지 않는다. 다른 노드는 침묵한다. 소유 판단이 갈려 두 응답이 성공하더라도 자동완성은 세션·대기열을 변경하지 않는다.

### 5.2 패널 세 종류

command gateway에서 §3.3의 세 종류만 기존 component handler로 연결한다. 원래 채널로 현재 담당 노드를 먼저 고른다. **비담당 노드는 pending이 없어도 만료 응답을 보내지 않는다.** 담당 노드에서 command 앱·guild·message ID·원래 사용자·provider·자식 채널·권한·30분 TTL을 확인한다. 기존 pending에 빠진 대상 키만 보강한다. 재시작·소유 이동으로 해당 로컬 pending이 없거나 대상이 다르면 비공개로 새 명령을 안내한다. custom ID만으로 상태를 복원하지 않는다.

유효한 클릭은 §4를 거쳐 **type 6 Acknowledge 성공 뒤** pending 변경·저장·실제 작업을 한다. 기존 `create_response(UpdateMessage)`는 원본 편집으로, ACK 뒤 사용자 전용 오류는 비공개 followup으로 바꾼다. ACK 전 검증 실패는 비공개 첫 응답 한 번으로 끝낸다.

| 명령과 근거 | 최초 응답 뒤 | 새 interaction 처리 |
|---|---|---|
| `/model` · `src/services/discord/commands/model_picker.rs:45-95`, `src/services/discord/commands/config.rs:393-507`, `src/services/discord/model_picker_interaction.rs:158-332` | 실제 모델 목록으로 패널을 만들고 게시 ID를 shared에 보관 | 선택은 미리보기, 적용·초기화는 설정 소유 확인 후 저장, 취소는 패널 닫기 |
| `/node` · `src/services/discord/commands/node.rs:272-492` | 온라인 후보·현재 home revision을 읽어 패널 게시 | `agentdesk:node-picker`에서 후보를 재검증하고 기존 operation·revision CAS로 다음 세션 배정만 변경 |
| `/sidecar` · `src/services/discord/commands/sidecar.rs:20-49`, `src/services/discord/sidecar_interaction.rs:19-31,273-330,419-565` | **비공개 defer부터** 하고 로컬 기기 목록을 최대 **8초** 기다린다. 패널 ID·사용자·대상·허용 기기를 게시 프로세스에 보관 | `sidecar:mac`은 ACK 뒤 선택을 비우고 해당 Mac 목록을 최대 8초 조회한다. 선택이 바뀌면 늦은 결과를 버린다. `sidecar:device`는 허용 목록만 받는다. `sidecar:connect`·`sidecar:disconnect`는 ACK 뒤 기존 실행기로 최대 20초 대기해 결과를 편집하고 패널을 닫는다. 원격 결과 불명은 재시도하지 않는다. |

`/sidecar`에서 선택한 Mac은 기기 동작의 대상이다. 패널 처리 프로세스는 바뀌지 않는다. 나머지 20개 명령은 응답에 버튼·메뉴를 붙이지 않는다. provider의 일반 카드·페어링·의사결정·modal은 기존 이벤트 경로를 유지한다.

## 6. 명령 결과가 턴을 열지 않게 하기

1. `src/services/discord/formatting/text_reply.rs:42-72`의 native reply·edit·followup만 command 결과에 쓴다. `src/services/discord/formatting/delivery.rs:5-79`는 긴 글 두 번째 조각부터 일반 채널 글을 보낸다. 슬래시 경로를 기존 `send_long_message_reply_ctx`로 통합해 모든 조각에 응답 출처를 남긴다. 조각 간 기존 500ms는 유지한다. provider가 보내는 스킬 입력 확인 등은 §2의 별도 작업이다.
2. [Discord Message의 interaction_metadata](https://docs.discord.com/developers/resources/message#message-object)와 Serenity의 같은 필드를 사용한다. `src/services/discord/router/intake_gate/gate.rs:181-209`의 `turn_message_rejection`이 봇·앱이 쓴 interaction 결과를 거부한다. system 종류뿐 아니라 Regular·InlineReply, 후속 글·패널 편집도 포함한다. 앱 ID 하나, 표시 이름, 본문 패턴, 사용자가 전달한 snapshot만으로 결과로 판정하지 않는다.
3. 실시간·remote-agent·catch-up이 같은 판정을 소비한다(`src/services/discord/router/intake_gate.rs:308-322`, `src/services/discord/router/intake_gate/remote_agent.rs:55`, `src/services/discord/catch_up/classification.rs:5-30`). 원래 명령봇의 일반 운영 입력은 `src/services/discord/turn_admission.rs:37-53`을 유지한다. 실제 후속 글의 출처가 누락돼 이 구분이 깨지면 전환하지 않는다.

## 7. 환경과 실패 경로

아래는 구현 시 §9 시험에 넣을 조건이다. 별도 helper 시험을 늘리지 않는다.

| 의존성 또는 실패 | 기대 동작 | 시험에서 관측할 결과 |
|---|---|---|
| 환경 변수 상속 | 실제 앱과 instance 신원 검증, 시험 인스턴스 등록 차단 | 다른 앱·시험 환경으로 기동해 운영 등록 0 |
| 임시 디렉터리 | 노드 로컬 파일로 중복 여부를 판정하지 않음 | 서로 다른 임시 루트와 재시작에서도 동일 ID 효과 최대 1 |
| 노드 HTTP endpoint 부재 | command 전달 의존성 없음 | 상대 endpoint 없이 소유 노드의 상태 응답 성공 |
| Discord endpoint 단절·응답 유실 | 첫 응답 불명이면 실행 금지 | mock이 요청 수신 뒤 끊어도 변경 0 |
| provider gateway 대기 | 실제 command Context와 로컬 provider HTTP 사용 | 모든 provider가 standby인 소유 노드에서도 명령·후보 응답 |
| 부모 채널 권한 부족 | provider 조회로 보충, 전부 실패하면 거부 | command 403·provider 성공은 자식만 실행, 둘 다 403은 변경 0 |
| 소유 기록 지연·충돌 | §3.2의 복구와 활성 소유 보호 | stale·1초 지연 시 clear 성공, 활성 타 ledger면 거부 |
| 공유 저장소 실패·중복 | 삽입 확정 한 건만 진행 | 삽입 결과 불명은 실행 0, 두 후보의 같은 ID는 최대 1 |
| 권한 lock·후보 지연 | 원래 기한 적용 | 빈 자동완성 1회, 늦은 응답·쓰기 0 |
| CLI 링크·기기 실행기 없음 | 기존 미지원·실패 안내 | 다른 provider나 호스트에서 대신 실행 0 |
| 프로세스 종료·재시작 | 수락한 ID 재실행 금지, 사라진 패널 만료 | ACK 전후·효과 직후 재시작해도 중복 0 |
| 대상이 아닌 턴·텍스트 명령 | 일반 입력과 `!clear`·`!stop`·`!restart`는 provider가 계속 처리 | 명령 결과 턴 0, 같은 본문 운영 글 1, 기존 텍스트 동작 유지 |
| 잘못된 앱·guild·등록 실패 | 기존 등록 삭제 금지 | 실패 주입 시 기존 항목 유지, 무관한 앱 변경 0 |

## 8. 전환과 롤백

1. §0 통과 기록을 확인한다. 두 맥의 고정 노드 값·ID·공유 PG·앱 신원과 guild 범위, command 앱 설치·`applications.commands`·사용자의 명령 사용 권한·채널 override를 확인한다. 추가 관리자 권한을 전제하지 않는다. 시험 봇의 기존 등록 일회 정리는 별도 레인이다.
2. 첫 운영 배포에서 두 맥의 command 수신을 열고 고정 노드에서만 등록한다. provider의 신규 등록·global 정리를 중단하되 기존 Discord 등록과 기존 handler는 이 배포까지만 둔다. 구 binary가 다시 등록할 수 있는 기동 경로를 정리한다. 중첩 기간에 다른 앱을 각각 누르면 별개 요청이다.
3. command 항목을 직접 골라 §9의 세 provider·두 맥·스레드·패널·자동완성·권한·결과 차단을 확인한다. 실패하면 기존 등록을 지우지 않는다. 성공 후에만 승인된 운영자가 이전 provider·notify의 해당 guild 등록과 중복 global 등록을 한 번 제거한다. command 자체의 중복 global도 대조한다. 일부 실패 시 남은 대상만 다시 정리한다. `/clear` 한 항목을 화면으로 남긴다.
4. **정리 배포에서 provider 실행 경로를 끊는다.** `src/services/discord/runtime_bootstrap/gateway_runtime.rs:47-64,112-127`의 provider Poise options에는 명령을 넣지 않는다. slash·자동완성 guard와 오류 처리는 command 쪽에만 연결한다. `src/services/discord/framework_setup.rs:15-46`에는 등록과 무관하게 이름 집합과 기존 provider 기동 작업을 유지한다. 비어 있는 provider options에서 이름을 읽지 않고 공통 정의 목록에서 추출한다. `src/services/discord/router/intake_gate.rs:163-195`의 node·sidecar 분기와 `src/services/discord/router/intake_gate/component_events.rs:32-69`의 model 분기를 command 쪽으로 옮긴다. 예전 패널은 다시 열게 한다.
5. `src/services/discord/command_guard.rs:233-241,243-260`의 `target_provider`와 `guidance` **27줄** 및 호출을 제거한다. 한 봇만 있는 상태에서 다른 봇을 고르라는 안내는 없다. 최종 binary에서 provider 이벤트에 슬래시·자동완성·세 패널을 주입해 처리 0과 일반 카드·메시지 처리를 함께 확인한다.
6. 롤백은 필요하면 앞 배포의 provider 처리 경로를 먼저 복원하고 provider 재등록·실행을 확인한 다음 command 등록과 수신을 내린다. 정리·복원은 운영 절차다. 전환용 플래그, 호환 분기, 자동 삭제기, 별도 전환 모듈을 제품에 남기지 않는다.

## 9. 리뷰 판정과 완료 기준

‘닫힘’은 설계의 수정 여부다. 아래 시험은 **구현 때 수행할 계획**이다. 기존 slash dispatcher·picker·등록·intake 시험을 확장한다. 번호는 시험 정책의 ① 회귀, ② 전달 불변식, ④ 권한, ⑤ 외부 계약, ⑥ 실기·통합 범주다.

| 지적 | 판정·수정 절 | 대표 시험과 결과 단언 |
|---|---|---|
| P1-1 gateway 없는 실행 문맥 | 닫힘 §1–2 | ① `standby_owner_dispatches_with_command_gateway` — 두 모의 gateway 중 provider 연결이 하나도 없는 소유 노드에서 clear·skill 후보가 동작하고, 응답은 command 앱, 세션 효과는 provider 하나에만 발생 |
| P1-2 allowall 위치 | 닫힘 §3.2–3.3 | ④ `allowall_off_blocks_next_message_on_gateway` — 세션과 gateway를 서로 다른 맥에 두고 owner가 off한 직후 허용 목록 밖 사람의 글이 턴을 열지 않음. 비소유자 변경·보유자 불명 시 성공 응답 0, 대기 노드에 남은 공개 권한으로 실행 0 |
| P1-3 sidecar 누락 | 닫힘 §3.3, §5.2 | ⑤ `sidecar_ack_precedes_slow_devices_and_controls` — 기기 목록이 8초 대기 끝에 시간 초과해도 3초 안에 비공개 ACK, 정상 목록에서 Mac·기기 선택 후 연결·해제 각각 한 번, 만료·다른 사용자·ACK 실패 시 실행 0 |
| P2-1 기밀성 조건 | 닫힘 §2, §4 | ④ `interaction_credentials_stay_on_receiving_node` — 상대 HTTP 없이 소유 노드 명령 성공, 관측한 callback 외 요청·로그·감사에 interaction 자격 노출 0 |
| P2-2 clear 복구 | 닫힘 §3.2 | ① `clear_recovers_stale_or_slow_sessions_but_respects_ledger` — 실제 소유 노드 종료로 stale을 만들거나 sessions 읽기만 1초 넘게 지연한다. 활성 타 ledger가 없으면 고정 노드에서 한 번 초기화, 있으면 타 세션 불변 |
| P2-3 부모 채널 | 닫힘 §1, §3.1 | ④ `thread_uses_provider_parent_visibility` — 빈 cache·command 403에서 provider가 부모를 확인하면 자식만 실행, 부모 불일치·전부 거부 시 효과 0 |
| P2-4 잘못된 안내와 잔존 경로 | 닫힘 §8 | ⑤ `only_command_app_registers_and_handles_slash` — 양쪽 READY와 전환 후 구 앱 interaction을 재현한다. 명령봇 한 곳만 등록·처리, 무소속은 한 줄 안내, provider의 명령 응답 0과 일반 카드·텍스트 명령 정상 처리 |
| P2-5 응답 기한 | 닫힘 §4–5 | ⑤ `interaction_age_bounds_ack_and_choices` — 소비한 시간·느린 권한 조회·느린 catalog를 주입한다. 남은 기한으로 첫 응답 또는 빈 후보 하나만 보내고 늦은 callback·만료 후 실행 0 |

### 완료 기준별 증거

| 이슈 기준 | 구현·착지에서 남길 증거 |
|---|---|
| 1. `/clear` 하나 | P2-4와 guild·global 정리 후 command 앱 한 항목의 화면 갈무리 |
| 2. 세 provider와 스레드 | ① `bound_child_commands_leave_siblings_untouched` — 각 채널과 자식에서 clear·stop·status의 대상과 부모·형제 불변 확인. 무소속·미지원은 이유 한 줄과 효과 0 |
| 3. 두 맥에서 한 번 | ② `same_interaction_has_one_effect_across_owners_and_restart` — 실제 공유 제약을 쓰는 격리 fixture에서 소유 전환·시차로 두 후보를 만들고 모든 ACK에 성공하는 모의를 붙인다. 동일 ID 동시·순차 재수신에도 토글 결과 한 번, 수락·ACK·효과 직후 재시작해도 추가 실행 0. ACK 유실은 0, 새 ID는 별건. §0과 두 맥 실기 기록 병행 |
| 4. 선택 창·자동완성 | ⑤ `picker_and_choices_follow_channel_owner` — 두 노드에서 model 선택·적용, node 변경·revision 충돌, 소유 이동 후 패널 만료와 자동완성 5개 인자의 실제 후보·상한·권한 거부 확인. P1-3·P2-5 병행 |
| 5. 결과 글의 턴 차단 | ① `interaction_results_do_not_start_turns` — 초기·편집·분할 후속·component 결과를 실시간과 catch-up에 넣어 턴 0, 같은 본문 정상 command 운영 입력은 턴 1 |
| 6. 시험 인스턴스 | ⑥ 별도 레인의 기동 전·종료 후 목록 불증가와 시험 봇 잔여 등록 제거 증거 확인. §0의 임시 시험 등록을 정리한 상태에서 비교 |

### 착지 실기 시나리오

| Provider | 양쪽 맥에 번갈아 세션을 둔 시나리오 | 확인 결과 |
|---|---|---|
| Claude | clear·stop·status, model 적용, skill·resume 후보, allowall off | 해당 세션만 한 번 변경, 다음 비허용 글 차단 |
| Codex | clear·stop·status, model·node, skill·effort·cancel-queued 후보 | 실제 모델·대기열과 일치, 중복 적용 0 |
| agy | clear·stop·status, model·skill, 미지원 기능, sidecar 패널 | 지원 동작 한 번, 미지원 안내 한 줄, 느린 목록보다 ACK 우선 |
| 스레드 | 세 provider 각각에서 부모 설정·형제 세션을 두고 자식 clear·stop·status와 패널 조작 | 부모·형제 불변, command가 부모를 못 봐도 provider가 검증하면 자식만 적용 |

실기에는 interaction ID별 수신 노드·응답 결과·경과 시간과 실제 대상 변화만 남긴다. 이 문서 레인에서는 실기·빌드·시험 코드·상태 차트 변경이 없다.

## 10. 구현 예상 제품 줄 수

앞 설계 +391에서 리뷰는 전달·수신 -96, migration -14, HTTP 전용 문맥·자동완성 중계 -26, 소유 판단·선응답 +40, 안내 삭제 -27을 반영해 +268을 추정했다. 아래는 최신 코드에서 다시 나눈 최종 상태 추정이다. 이동한 코드는 원래 위치의 삭제까지 세고, 시험기·운영 정리·문서·시험 코드는 제외했다.

| 파일·작업 | 추가 | 삭제 | 순증 |
|---|---:|---:|---:|
| dcserver, gateway_runtime, framework_setup · 두 연결과 고정 등록, provider 명령 옵션 제거 | 78 | 23 | +55 |
| command_guard, health · 부모·provider·권한 확인 통합, 잘못된 안내 27줄 포함 삭제 | 105 | 58 | +47 |
| session_owner, gateway_holder 연동 · 실행 노드와 clear 복구 분기 | 58 | 4 | +54 |
| discord_audit · 기존 고유 키로 중복 수락 차단 | 19 | 0 | +19 |
| Poise dispatch, autocomplete, text_reply · 공통 기한과 첫 응답·공개 범위 | 86 | 34 | +52 |
| intake_gate, component_events, model_picker_interaction, node · 패널 경로 이동 및 ACK 뒤 편집 | 73 | 78 | -5 |
| sidecar 명령·interaction · 비공개 선응답, 대상 검증과 메뉴 처리 | 18 | 5 | +13 |
| provider 작업 · 명령별 HTTP 사용처, restore, QueueTransport, headless 입력 공통화 | 83 | 31 | +52 |
| delivery, gate, catch_up · 긴 글 통합과 결과 차단 | 23 | 38 | -15 |
| **합계** | **543** | **271** | **+272** |

더 작은 안은 소유 노드 선택과 ACK만으로 처리하는 +253줄이다. 두 첫 응답이 모두 성공할 때 경합·재시작 중 중복을 막지 못하므로 채택하지 않는다. 선택한 +272줄에는 §0 시험 결과와 무관하게 필요한 +19줄과 sidecar +13줄이 들어 있다. 구현 예상이 1.5배인 +408줄을 넘을 전망이면 완성 전에 원인과 함께 보고한다.

<!-- doc-path-refs: removed C/autocomplete.rs C/config.rs C/control.rs C/control/clear_audit.rs C/diagnostics/mod.rs C/model_picker.rs C/node.rs C/session.rs C/session/autocomplete.rs C/session_owner.rs C/skill.rs C/text_commands.rs C/tui_passthrough.rs D/bot_runtime.rs D/catch_up/classification.rs D/discord_io.rs D/formatting/text_reply.rs D/health.rs D/health/runtime_resolve.rs D/model_picker_interaction.rs D/queue_io/transport.rs D/router/intake_gate.rs D/router/intake_gate/gate.rs D/runtime_bootstrap.rs D/runtime_bootstrap/framework_setup.rs D/runtime_bootstrap/gateway_lease.rs D/runtime_bootstrap/gateway_lease/admission.rs D/runtime_bootstrap/gateway_runtime.rs D/runtime_bootstrap/gateway_runtime/command_guard.rs D/session_runtime.rs D/settings/validation.rs D/turn_admission.rs -->

<!-- doc-path-refs: removed src/services/discord/command_guard.rs src/services/discord/framework_setup.rs -->
