# #11417: command 봇 단일 슬래시 진입점 설계

예상 제품 순증 +391줄(+501/-110), 400줄 이내. 이 문서만 변경하며 제품 코드 실측은 0줄이다.

- 기준: origin/main 0f33fc4de4a6ac372bd4bbe2801f9e6e1c3478e7 (초기 조사 07b25bfd49bed8ed8f5027ec7fc73e0ef1b62852 이후 병합). 관련 변경은 framework_setup.rs:71의 기존 stale session GC 호출 및 spawns 구현/시험으로, 신규 command 설계의 코드 좌표와 계약은 그대로다.
- #11417 본문 전체를 다시 읽었다. 본문 DoD 체크박스 6개이며, 미지원·무소속 채널 안내도 별도로 검증한다.
- #11416(commands/tool_call.rs, OPEN) 착지 뒤 실제 23개 명령의 개정 정의를 다시 확인하고 한 묶음으로 구현한다.
- 사용자 12-26 09:31: command bot의 연결 중단, 장애 대비, 다른 노드의 인계, 상태 점검 표시 및 그 시험은 범위 밖이다.
- 명령 전달 중 실행 노드/발신 노드 재시작과 동일 interaction 중복 실행 방지는 범위 안이다.
- 시험 인스턴스 등록 정리는 별도 i11417-test-bot-commands의 책임이다. 이 문서는 운영 단일 command app 설계만 다룬다.
- 기존 명령별 처리/권한/실행 계약을 재사용한다. 명령마다 새 처리 코드나 provider별 신규 실행 분기를 만들지 않는다.
- 코드를 읽어 얻은 시간 제약과 설계 추정만 적는다. Rust/Discord/운영 실측은 수행하지 않았다.

## 1. 현재 생산·소비 경계

D = src/services/discord/
C = D/commands/

| 경계 | 기준 file:line | 현재 동작과 변경 |
|---|---|---|
| 기동 | src/cli/dcserver.rs:717,824-852,898-914 | utility HTTP 초기화 및 provider run_bot. 지정 노드에서 command interaction gateway 하나만 시작 |
| 명령 정의 | D/runtime_bootstrap/framework_setup.rs:81-115 | Poise 정의 23개; 한 정의 목록 유지 |
| 등록 | D/runtime_bootstrap/framework_setup.rs:15-35,118-170 | ready.guilds마다 등록, global 별도 조회·정리; 역할별 등록 대상 구분 |
| framework | D/runtime_bootstrap/gateway_runtime.rs:47-64,112-127 | provider Data 고정 및 일반 event handler; command interaction 수신과 대상 Data 분리 |
| Utility HTTP | D/health.rs:256-279,460-484 | command/notify HTTP 및 ID 조회; 그대로 재사용 |
| 실행 Data | D/bot_runtime.rs:112-140 | SharedData, token, provider; 요청당 검증한 대상값 구성 |
| 실제 provider IO | D/health/runtime_resolve.rs:147-203,233-285,321-335 | 채널 runtime/credentials 해석; runner가 gateway context 없이도 실행 가능 |
| 채널 정책 | D/runtime_bootstrap/gateway_runtime/command_guard.rs:157-231 | payload/cache/REST, 부모 확인; 실제 대상 settings로 provider 유일 판정 |
| 권한 | D/discord_io.rs:10-57 | owner 존재·allow_all·허용 사용자·owner; 원래 사람 ID 유지 |
| 소유 노드 | C/session_owner.rs:17-86,88-105,131-188 | clear/설정 변경 foreign owner 보호, 소유 노드 조회; 기존 권위를 재사용 |
| 노드 전달 | src/services/session_forwarding.rs:127-179,235-263,301-340,622-657 | 등록 node/capability 검증 및 수신 owner fence; 공통 명령 전달 |
| 명령 응답 | D/formatting/text_reply.rs:42-72 | initial/followup native interaction 응답; command app만 응답 |
| 결과 수신 | D/router/intake_gate/gate.rs:181-209, D/catch_up/classification.rs:5-30 | 종류, self, 등록 slash, 인간 멘션 필터; 구조화된 interaction 결과 거절 |
| 텍스트 명령 | D/router/intake_gate.rs:607-614; C/text_commands.rs:33-108 | 기존 provider 메시지 진입점 유지 |

## 2. 어느 노드가 Command gateway를 연결하는가

- src/domain/bot_role.rs:4-35의 UtilityBotRole::Command 사용.
- command/notify는 D/health.rs:460-484의 REST client와 신원 확인만 있다. Notify는 변경하지 않는다.
- 기존 provider 연결 선택에는 두 계층이 있다. config/runtime_profile.rs:23-40의 gateway enabled profile과 D/runtime_bootstrap/gateway_lease.rs:27-66의 기존 선호 노드 설정 비교, 그리고 provider 전용 lease/실행 자격 관리.
- 다음 공통 값만 재사용: cluster.enabled, runtime_profile.modules().gateway, gateway_preferred_instance_id, 정규화한 실제 instance ID. src/services/cluster/node_registry.rs:443-459 및 gateway_lease/admission.rs:66-75에는 ID 조회 근거가 있다.
- 단일 노드 설치에서는 gateway profile의 로컬 인스턴스.
- cluster 설치에서는 명시된 gateway_preferred_instance_id와 검증된 로컬 instance ID가 일치하고 gateway profile인 노드 한 곳에서만 시작한다.
- 선호값이 없는 다중 노드 구성에는 기존 설정 키에 하나의 고정 대상 노드를 지정해야 한다(새 설정 키 없음). 안정적 ID를 확인할 수 없는 경우 hostname/PID 추정을 고정 대상의 근거로 사용하지 않는다.
- 이는 시작 시 고정 선택이지 다른 노드가 연결을 이어받는 설계가 아니다. 초기 설정을 바꾸려면 정상 배포 절차를 따른다.
- 현재 provider gateway runner를 통째로 command에 사용하지 않는다. D/runtime_bootstrap.rs:184-193에서 utility는 provider 실행을 건너뛴다.
- D/runtime_bootstrap/gateway_lease/admission.rs:26-64의 provider CLI/host 실행 자격, gateway_lease.rs:574-606의 writer/owner 정리 및 :657-702의 provider lease 루프를 command에 추가할 필요가 없다.
- src/cli/dcserver.rs의 provider 시작 옆에서 registry 및 command HTTP를 이용해 별도 interaction 전용 Serenity gateway 시작. 기존 provider reconcile barrier 수, queue/writer, host 실행 책임을 건드리지 않는다.
- 기존 Poise 명령 목록을 등록에 사용하며, interaction 수신 후 공통 adapter로 대상 Data를 구성하기 전 자동 provider handler를 호출하지 않는다.
- 두 노드의 고정 대상 설정이 같은지 배포 전에 확인한다. 초기 대상 노드 선택과 실제 command app 신원을 검증한다. 명령 실행의 1회성은 연결 수 추정이 아닌 제4절의 영속 claim으로 보장한다.

## 3. 공통 채널·provider·노드 전달

### 3.1 대상 provider와 채널

1. 수신한 interaction의 실제 app, guild, channel, 인간 actor 및 명령 종류를 확인.
2. command_guard.rs:157-231의 payload → cache → 제한 REST 경로를 재사용. 기존 DM 및 remote-agent 별도 제한 유지.
3. thread의 부모는 settings/agent/provider 정책 키로만 사용. 실제 execution/response/owner는 원래 child ID.
4. D/settings/validation.rs:72-105의 allowlist·agent role·provider match를 대상의 실제 settings로 검증.
5. 유일하게 검증되는 registry provider 및 runtime 선택. runtime resolver의 미바인딩 단일 후보 fallback을 실제 채널 권한의 증거로 사용하지 않는다. command_guard.rs:233-241의 default settings 기반 안내용 추정은 실행 권한 근거가 아니다.
6. 원격 노드에도 유효 바인딩을 검증하고 원래 요청 채널의 소유권을 확인하게 한다. gateway의 추정만으로 handler를 실행하지 않는다.
7. 대상 없음, 중복, 조회 실패, 미지원이면 실제 사용자에게 한 줄 이유를 알리고 효과 0.
8. 지원 여부는 기존 capability 검사 사용. C/model_picker.rs:54-68의 model override, C/tui_passthrough.rs:193-207의 compaction preflight 등. 새로운 provider별 if/match 없음.

### 3.2 실제 소유 노드

- C/session_owner.rs:131-147의 resolve_session_owner를 공통 entry에서도 사용. hosted execution/ledger 보호를 유지한다.
- 활성/유효 owner에 전달. 세션 없는 명령은 기존 배정/권위 있는 실행 노드 결정 사용. stale·ambiguous·unread는 로컬 임의 대체 금지.
- src/services/session_forwarding.rs:301-340의 일반 helper는 owner/local 공백을 Local로 돌려줄 수 있으므로 그 경우를 command 실행 권위로 삼지 않는다.
- 등록된 online target, capability, configured origin 및 pinned transport 확인을 재사용.
- receiver에서 고정 command gateway node 신원, 대상 provider, 원래 actor/채널, 현재 owner/fence/claim 재검증. forwarded header만으로 인증하지 않는다.
- 기존 /stop(C/control.rs:416-486)의 원격 취소와 로컬 재검증, /resume(C/session.rs:18-81)의 기존 dispatcher 재사용.
- /clear(C/control/clear_audit.rs:26-66)는 현재 foreign owner 거부. 검사 삭제가 아니라 올바른 owner로 전달한 뒤 원래 검사·처리 실행.
- /status(C/diagnostics/mod.rs:34-49, diagnostics/reports.rs:195-238)는 로컬 runtime 조회. /model, /node, /skill도 target runtime과 node-local 상태에 의존하므로 gateway node의 데이터를 대상 데이터로 오인하지 않는다.
- 하나의 typed command/component/choice 요청 경계를 추가한다. 새로운 일반 실행 API나 arbitrary URL·shell dispatch가 아니다.
- src/services/session_forwarding.rs:143-153,155-179,660-685의 실제 peer·owner 확인과 기존 node request 인증을 이용한다. 발신 인증과 capability/owner fence 유지; 다른 경로의 일반 전달 권한만 보유한 요청을 새 command 실행 권한으로 확대하지 않는다.

### 3.3 전송의 신뢰 경계

- src/services/session_forwarding/trusted_target.rs:287-310는 명시적 private HTTP 예외를 지원한다. Interaction token은 응답 권한이므로 private 주소만으로 기밀성을 가정할 수 없다.
- 최소안: 인증·기밀성이 입증된 trusted node transport에 한해 해당 interaction의 제한된 응답 권한을 메모리로 전달하여 기존 Poise dispatch 사용. 인증서/peer 검증, pinned target 및 no redirect 규칙을 완화하지 않는다.
- node config/운영 endpoint를 읽지 않았으므로 현재 mac 두 대의 이 조건 충족 여부는 미확인. 승인된 보안 경로를 실기 착지의 선행 조건으로 확인한다.
- token, 전체 bot credential, private 요청 본문을 로그·receipt에 쓰거나 제3의 노드에 넘기지 않는다. 원래 actor, app, guild, child, 명령 종류 등 필요한 식별·상태만 저장한다.
- 기밀성이 입증되지 않으면 민감 데이터 전달과 실행을 하지 않는다. 그 구성에서는 command 등록 전환을 하지 않는다.
- token을 gateway에만 두는 범용 원격 response port가 대안이나 후속 응답·menu ID의 왕복 연결이 추가되어 별도 예산 산정이 필요하다. 이 최소안은 이미 있는 안전한 node 전달을 전제로 한다.

### 3.4 기존 handler, HTTP-only runner

- gateway_runtime/slash_command_tests.rs:189-206,225-265,289-298은 ApplicationContext와 FrameworkContext를 조립하여 poise::dispatch::dispatch_interaction 등을 직접 호출하는 기존 시험 근거다. Poise 0.7.0의 기존 definitions/dispatch를 사용한다.
- 공통 adapter는 원래 actor/arguments/app/interaction ID 및 원래 child를 그대로 보존하고 해당 runtime의 Data(shared, token, provider)를 구성한다.
- interaction reply는 command app의 검증된 HTTP 및 response context, provider 효과는 대상 provider의 HTTP/cache/token/shared만 사용한다. 전역 Data 교체, command bot을 가짜 provider로 사용, provider 앱으로 command interaction 응답 금지.
- registry에는 대상 runtime이 있지만 그것이 gateway를 실행한다는 보장은 없다. D/health/runtime_resolve.rs:385-425의 worker 시험은 cached_serenity_ctx가 없어도 실제 채널의 owner credentials로 실행함을 검증한다.
- D/health.rs:354-362, D/health/runtime_resolve.rs:147-203,233-285의 유일한 target runtime, owner HTTP와 cached token 해석을 재사용한다. 명령마다 독립적인 runtime 탐색을 만들지 않는다.
- D/queue_io/transport.rs:7-38의 QueueTransport/IntakeDeps는 provider gateway context를 선택적으로 갖는다. /skill(C/skill.rs:123-153,186-208)의 기존 restore 및 intake 효과를 이 실제 owner transport에 붙인다.
- D/session_runtime.rs:113-161의 auto_restore_session 및 auto_restore_session_force가 현재 Context를 HTTP/cache 조회용으로 쓴다. 공용 HTTP/optional cache 경계를 추출하고 기존 provider 호출부는 같은 함수를 계속 사용하며 HTTP-only owner도 같은 동작을 얻도록 한다.
- C/control.rs:588-619 등의 provider 부수효과 호출은 실제 target HTTP로 유지. model_picker.rs:79-95 및 node.rs:324-348의 posted message ID는 native command app interaction 결과를 사용.
- 원격 수신자는 같은 등록 명령의 Poise dispatch 및 기존 command guard/handler 인증을 유지한다. ctx.defer와 최초 ACK 상태가 중복되지는 않는지 모의 시험으로 검증한다.
- 상대 노드에서 별도 command gateway 연결을 만들지 않는다. command app 응답 context는 기존 utility HTTP로 구성하고, provider context를 요구하는 동작은 실제 owner HTTP/cache 경계를 사용한다.
- 여기에는 기존 command 23개에 대한 reply/side-effect IO 사용처 전수 검토가 포함된다. 실제 provider별 본문 처리 복제 없음.

## 4. 명령 하나의 실행 1회와 전달 도중 재시작

- Discord interaction ID를 요청 정본으로 하여 공유 PG의 영속 receipt를 원자 claim한다.
- 레코드는 app ID, guild, execution channel, actor, 명령/interaction 종류, 정규화된 검증 인자의 digest 및 target owner/fence에 바인딩한다. 사용자 원문이나 token은 저장하지 않는다.
- 기존 C/control/clear_audit.rs:82-100은 매 호출 임의 UUID를 만들며 src/db/discord_audit.rs:72-138은 감사 UPSERT/스풀이라 기존 receipt의 대체 근거가 아니다.
- PG가 없거나 claim/owner proof가 실패하면 새 실행을 허용하지 않는다. 최초 claim 성공한 하나의 실행 경로만 해당 slash/component의 응답 권한을 맡는다. 같은 ID 중복은 새 handler 진입 또는 새 부작용 없음. 같은 ID에 바인딩 불일치는 거부.
- 수신/전달/권한/현재 owner 검증 전에는 실행하지 않는다. 검증된 실행 노드가 ACK 및 claim 상태를 확인하고 claimed→executing CAS로 handler에 진입한다.
- 초기 응답 실패 시 아직 시작하지 않은 실행은 effect 0으로 종료. 성공한 ACK와 실제 실행 완료 상태는 구별한다.
- 원격 수신 전에 발신 노드 재시작: 전송되지 않았다는 추정만으로 자동 실행하지 않는다. receipt가 실행 전인지 확정되는 경우에만 명시적으로 같은 작업을 재배치할 수 있다.
- 원격 실행 후 응답 유실 또는 실행 노드 재시작: 실행이 시작됐거나 완료됐으면 같은 ID 자동 재실행 금지.
- 효과가 실제 발생했는지 확인되지 않는 executing 기록은 후속 조회/중복 요청에서 indeterminate로 처리한다. 별도 장애 감시/재시도 서비스 추가 금지.
- 완료 시 필요한 정산 상태를 receipt에 기록한다. 응답 유실 때문에 이미 수행한 /clear 등의 효과를 반복하지 않는다.
- 만료된 interaction을 새 요청으로 다시 받지 않는다. receipt retention은 기존 interaction 처리/중복 허용 기간보다 짧지 않게 한다. 절대 interaction age에 따른 신규 claim 거부를 먼저 강제하고, 만료된 영속 기록은 같은 DB helper의 제한된 정리로 제거해 별도 관리 루프 없이 누적을 제한한다.
- 새 사용자의 새 interaction ID는 새로운 의도이므로 기존 검사를 다시 거친다.

정상 1회 실행; 중복/경합 및 불확실한 재시작의 최대 1회 효과를 보장하는 경계다. DB 완료와 외부 효과 사이 crash에서 무조건 exactly-once 성공을 약속하지 않는다. 미확정은 확인되지 않은 성공으로 표시하지 않는다.

## 5. Discord 3초와 선택 화면·자동완성

[Discord Receiving and Responding](https://docs.discord.com/developers/interactions/receiving-and-responding): 최초 응답 3초, 후속 응답 15분, 자동완성 최대 25개.

| 단계 | 현재 코드와 시간 제약 | 설계 |
|---|---|---|
| ingress budget | C/autocomplete.rs:14-34,58-107: interaction age를 뺀 2.3초 | 최초 age/deadline 보존, 전달 후 리셋 금지 |
| binding | command_guard.rs:29-90,157-231: 같은 deadline에서 payload/cache/REST | 동일 예산 내 확인; unknown 거부 |
| actor | D/discord_io.rs:10-46: settings lock 대기 | 권한 대기 포함 |
| /model | C/model_picker.rs:45-95: 메뉴 생성·전송 후 pending | authorized ACK 먼저, owner에서 menu 생성·후속 응답 |
| /node | C/node.rs:273-350: PG 목록/revision 및 menu 생성 | ACK 먼저, 기존 operation CAS 유지 |
| /skill | C/skill.rs:61-84: 권한·skills cache; :123-183: 실행 defer 늦음 | owner cache 선택, 실행은 ACK 먼저 |
| /resume | C/session/autocomplete.rs, docs/discord-slash-autocomplete.md:39-43: catalog 조기 200ms | owner의 실제 catalog, 기존 두 option/상한 |
| /effort | C/tui_passthrough.rs:228-244: auth가 complete timeout 밖 | auth도 전체 예산 안, 늦으면 empty |
| forward | src/services/session_forwarding/trusted_target.rs:12,302-310: 기본 10초 | deadline의 남은 시간, 10초 대기는 autocomplete에 금지 |

- 일반 slash 및 component: 처리 노드를 먼저 확정하고 기존 권한·claim 확인 뒤 ACK/defer. 메뉴 조회나 실제 mutation을 기다려 ACK를 늦추지 않는다.
- 원격 slash는 확인된 owner에게 초기 응답 책임도 한 번만 승격한다. gateway가 전달한 요청의 결과가 모호하면 동시에 별도의 ACK 또는 효과를 실행하지 않는다.
- 이미 처리 노드에 넘겨준 요청이 기한을 넘었다면 재실행하지 않는다. 전달 전에 확정된 실패는 gateway에서 한 줄 안내.
- 허용된 원래 공개/ephemeral 응답 정책을 유지. command effect는 ACK 성공 후만 시작. ACK state를 기존 Poise defer와 일치시켜 첫 응답 중복 0.
- autocomplete는 read-only이며 선 defer 불가. gateway가 최초 응답의 유일한 소유자로 남고 실제 owner에서 인증된 choices만 반환.
- Poise 0.7.0의 공개 [CommandParameter](https://docs.rs/poise/0.7.0/poise/structs/struct.CommandParameter.html) autocomplete_callback은 CreateAutocompleteResponse를 반환한다. 기존 callback 함수를 그대로 써 owner에서 결과만 조회한다. 이 read-only 요청은 interaction token 없이 actor/app/channel/선택 인자만 전달하며, owner가 실제 Discord callback을 송신하지 않도록 한다.
- callback을 호출하기 전에 공통 command_guard의 실제 route 검증, 기존 authorization 및 각 command의 추가 checks를 유지한다. checks를 건너뛰는 context rerun은 사용하지 않는다. #11416 이후 정의에 추가 제한이 생겼으면 같이 보존하는지 전수 시험한다.
- 현재 23개 poise::command 선언은 slash_command/rename이며 관련 autocomplete 함수가 각자 권한 검증을 한다(C/autocomplete.rs:48-55, skill.rs:65-67, session/autocomplete.rs, tui_passthrough.rs:232-235). route 판단(거절 시 기존 command_guard의 직접 송신을 호출하지 않는 공통 결과 형태)과 결과 callback을 분리해 gateway만 실제 autocomplete 응답을 송신한다. autocomplete의 모든 추가 권한 검사가 유지되고 owner의 non-callback HTTP write가 없음을 단언한다.
- 기존 callback과 정제/정렬/25개 상한을 재사용. 노드 조회/인증/실제 callback이 남은 2.3초 안에 반환하지 않으면 gateway는 빈 목록 한 번. 늦은 결과 무시. 실제 owner에 mutation 없음.
- 0.7초는 3초에서 2.3초를 뺀 전송 여유이며, 측정한 네트워크 성능이 아니다. 임의로 timeout 창을 늘리지 않는다.
- D/model_picker_interaction.rs:158-230,273-298 및 C/node.rs:27-58,352-409,436-478의 pending message ID·사용자 owner·target·TTL·revision CAS 유지.
- picker의 후속 component는 새 interaction ID로 claim하고 실제 command app 및 원래 message/actor/channel을 확인한 뒤 owner에게 보낸다. owner가 바뀌었거나 재시작 뒤 pending 없다면 만료 안내 및 새 명령 요청. custom ID 추측으로 복원하지 않는다.
- D/router/intake_gate.rs:123-170 및 component_events.rs:32-69의 기존 provider 카드 처리는 그대로 유지한다.
- 실제 지연은 미측정. 구현 시험에서 정상·지연·old interaction age를 구분하여 ACK 및 autocomplete callback 각 1회, late callback 0 단언. 실기에서 age/lookup/auth/remote RTT/ACK timestamp를 별도 측정한다(내용·token 제외).

## 6. 명령 결과 에코 차단

- D/turn_admission.rs:37-53은 command bot의 정상 메시지를 에이전트 입력으로 허용한다. 이 계약은 유지.
- D/formatting/text_reply.rs:42-72의 native interaction initial/follow-up 응답과 Discord [Message Resource](https://docs.discord.com/developers/resources/message)의 interaction_metadata를 사용.
- 텍스트·접두사·표시 이름·작성자 ID만으로 거르지 않는다.
- 모든 command 결과는 native reply/edit/followup 경로를 통과하게 한다. 원래 provider 쪽 부수 알림 및 정상 운영 입력은 기존 transport.
- D/router/intake_gate/gate.rs:181-209의 공통 turn_message_rejection에 bot/application-authored interaction result의 typed rejection 추가.
- 현재 system-kind 거절을 유지하고 Regular/InlineReply 결과도 확인. interaction_metadata가 없는 일반 command bot 운영 입력은 그대로 규칙에 따라 허용.
- command ID 조회 실패가 결과 provenance를 없애지 않게 구조화된 metadata 증거 이용. application_id 하나만 있는 일반 webhook을 결과로 오인하지 않는다.
- 소비 경로: D/router/intake_gate.rs:308-322, router/intake_gate/remote_agent.rs:55, catch_up/classification.rs:5-30 및 recovery.rs의 classification match.
- 최신 main #11393 forwarded message 변환(D/router/intake_gate/gate.rs:216-253 및 catch_up/recovery.rs:265-282)은 유지한다. 원래 메시지의 interaction provenance를 공통 gate에서 판정하며, 사용자가 정상 전달한 메시지를 snapshot의 내용만 보고 거르지 않는다.
- initial, followup, component, catch-up 모두 동일 typed rejection 적용. 기존 mention/operational alert/등록 slash text 정책 유지.
- 상이 출처의 동일한 본문에 대해 결과 turn 0, 일반 운영 입력 1을 검증한다. 실제 Discord 결과 metadata의 제공 여부를 착지 실기에서 확인.

## 7. 텍스트 명령과 사람 권한

- !clear·!stop·!restart는 D/router/intake_gate.rs:607-614, router/message_handler/control.rs:3 및 C/text_commands.rs:33-108의 기존 provider 메시지 진입점 경유.
- command interaction gateway를 이 텍스트 명령의 처리 조건으로 만들지 않는다. 기존 provider message 처리와 실행 계약을 변경하지 않는다.
- D/discord_io.rs:10-57의 check_auth 및 check_owner 유지. owner 미설정 시 allow_all도 승인하지 않는다.
- 원래 사람 Discord ID와 실제 대상 provider의 settings/allowlist, thread 부모 정책, 현재 owner를 검증한다. command app 권한으로 사람 권한을 대체하지 않는다.
- 요청/수신 노드 양쪽에서 원래 명령 actor와 허가된 gateway node/대상 channel을 확인하고 실제 대상 settings에 따른 기존 검사를 적용.
- C/config.rs:542,552 등 기존 owner-only 조건, picker 사용자/target/TTL, node revision 및 remote-agent 예외 범위를 유지한다.
- 기존 명령이 요구하는 승인 절차, grant 및 capability에 새로운 예외를 넣지 않는다.

## 8. 전환 및 롤백

- #11416 착지 후 한 묶음으로 제품을 구현한다. 시험 인스턴스 등록 정리는 별도 레인에서 먼저 해결한다.
- 실제 command app과 제거 대상 provider/notify app의 신원 및 의도한 guild 범위를 각각 확인한다. 동일 신원/미확인일 때 삭제하지 않는다.
- 지정 node의 command app에 기존 full command definitions를 등록한 뒤 제한된 실기 채널에서 기능과 응답을 확인한다.
- Claude/Codex/agy 및 thread, 두 노드, 사용자 권한, 결과 provenance, picker/autocomplete가 확인되기 전 provider 등록을 제거하지 않는다.
- 두 등록이 검증 중 공존하는 동안 실제로 두 app의 항목을 각각 누르면 서로 다른 interaction ID의 별개 요청이다. 같은 ID의 duplicate 실행만 막고, 서로 다른 인간 의도를 임의로 합치지 않는다.
- 새 provider 시작에서는 신규 등록 및 빈 목록 덮어쓰기를 모두 하지 않으므로 검증 중에는 이미 Discord에 있는 등록이 사라지지 않는다. 기존 정의와 handler는 공용 dispatcher 및 known_slash_commands에 유지되어 중첩 기간에도 같은 처리 계약을 쓴다. 예전 binary를 쓰는 재시작 경로를 정상 운영 전환 절차로 정리한 뒤 승인된 이전 provider/notify guild 등록을 일회성 운영 정리로 제거한다.
- framework_setup.rs:15-35의 known_slash_commands는 실제 등록과 독립 유지. 등록 성공/실패를 사실대로 기록.
- global 등록은 framework_setup.rs:118-170의 별도 감사 및 명시적 정리 대상. provider 시작 시 global을 자동 삭제하지 않는다. 새 command app의 기존 global 감사/정리 정책은 유지한다. 자동 전환용 삭제기나 상시 cleanup 플래그는 추가하지 않는다. 승인된 이전 등록과 app/guild scope만 제거하며 무차별 삭제 금지.
- 최종 상태: command app 한 곳만 슬래시 등록. provider의 기존 non-slash 역할, provider 카드 component 및 notify REST 전송은 유지.
- 롤백은 provider 명령 재등록 → 실기 실행/권한 확인 → command 신규 등록 종료 및 command 등록 제거 순서로 한다. 등록 0개인 공백을 만들지 않는다.
- 이중 등록 전환기는 운영 절차로만 다룬다. 영구적인 이중 fallback/전환 모듈을 남기지 않는다.

### 사람의 작업

- 기존 gateway_preferred_instance_id가 cluster에서 비어 있으면 기존 키에 고정 대상 지정 및 양쪽의 안정적 instance ID 확인.
- 원격 interaction 응답 권한을 전달하는 node 경로의 기밀성·인증 확인. 현재 실제 endpoint 읽지 않음.
- command app이 의도한 guild에 설치돼 있는지, bot + applications.commands scope가 허가됐는지 확인. [Discord OAuth2](https://docs.discord.com/developers/topics/oauth2)의 bot scope는 applications.commands를 포함한다.
- 기존 channel/thread 접근 및 사용자 Use Application Commands, app/role/channel override 확인. [Discord app permissions](https://support-apps.discord.com/hc/en-us/articles/26501864012951-Moderating-Apps-on-Discord).
- 실제 app 권한을 조회하지 않았으므로 재초대가 꼭 필요하다고 단정하지 않는다. 신규 Administrator 또는 Message Content privileged intent는 슬래시 전용 gateway를 위해 요구하지 않는다.
- 어떤 앱의 권한을 올리거나 실제 registration/API 요청을 보내지 않는 문서다.

## 9. 상태 차트 및 실행 실패 경로

`docs/statecharts/command-interaction/CommandInteraction.tla` (제안)은 구현 단계에서 추가한다. 이 모델은 하나의 interaction을 수신해 소유 노드로 전달하고 실행·응답하는 과정에서 발생하는 경합을 다룬다.
기존 docs/statecharts/chat-cards/ChatCardInteraction.tla: picker 상태·owner/TTL/revision 경합 검토·갱신.
기존 docs/statecharts/catch-up-frontier/CatchUpCommandReplay.tla: 처리된 명령 replay 의미를 유지하고, command interaction 결과에 대한 non-turn 검증을 별도 모델에 연결. 기존 reply 증거를 약화하지 않는다.
기존 GatewayLease/GatewayBootShutdown 계열은 이번 변경의 대상이 아니다. 모델 및 cfg, expected TSV는 구현 때 갱신한다.

| 전이 | 생산/소비 경계 | 불변식 |
|---|---|---|
| Received→Resolved→Authorized | command_guard.rs:29-90,157-231; discord_io.rs:10-57 | 부모 정책·자식 실행 분리, unknown/거부 효과 0 |
| Authorized→Claimed | 공통 command adapter·영속 receipt | app/ID immutable, duplicate 새 claim 0 |
| Claimed→OwnerValidated→Acked→Executing | session_owner.rs:131-188; session_forwarding.rs:155-179,301-340; receiver | 현재 owner/fence, ACK 1회, CAS로 효과 1회 |
| Executing→Settled→Responded | 기존 handler와 text_reply.rs:42-72 | 정상 1회 완료·응답 |
| Claimed→Denied / Executing→Indeterminate | receipt guarded transition | 발신/실행 노드 재시작 중 모르던 결과 자동 실행 0 |
| AutocompleteQuery→Returned/Empty | autocomplete.rs:14-34,58-107과 공통 callback 반환 | 동일 원래 deadline, 실제 callback 1회, mutation 0 |
| PickerPending→Applied/Expired | model_picker_interaction.rs:158-230,273-298; node.rs:352-409,436-478 | 잘못된 actor/target/owner/revision/TTL 적용 0 |
| Response→IgnoredInput | gate.rs:181-209; classification.rs:5-30 | 결과 turn 0, 정상 운영 입력 1 |

| 환경/실패 | 기대 동작 | 구현 시험 |
|---|---|---|
| 환경 변수 상속·tmp 별개 runtime | 기존 credential/instance 격리 유지, 임의 상속 권한으로 실행 0 | cross-instance authority fixture |
| endpoint 없음·stale/불명확 owner | 명령 실행 전 거부, 임의 로컬 fallback 0 | trusted forwarding mock |
| 전달 기밀성 미입증 | token 전달·효과 0 | insecure endpoint 거부 |
| target runtime의 provider gateway context 없음 | owner의 기존 HTTP/cache(optional)/token 사용 | worker without gateway context mock |
| CLI/link/host 없음 | 기존 capability/refusal, 다른 provider 자동 선택 0 | fake provider 상태 |
| 실행/전달 노드 재시작·owner 경합 | claim/fence, 모호한 실행 재시도 없음, pending 만료 | 동일 interaction before/after restart |
| 권한 거부·settings lock/REST 지연 | 안내/빈 autocomplete, 효과 0 | 기존 사용자 권한 및 2.3초 deadline |
| 명령 아닌 턴 또는 무소속 채널 | 기존 정상 입력, 대상 없는 명령 한 줄/효과 0 | same-text ops vs result, no binding |
| Discord ACK 거부·interaction 만료 | 아직 실행 전이면 효과 0, 중복 callback 금지 | delayed callback / receipt |
| 잘못된 app/guild 등록 대상·구 binary | 승인되지 않은 삭제 0, 등록 전환 순서 유지 | register/rollback mock |

구현 뮤턴트: duplicate claim 허용, receiver fence 제거, parent를 execution ID로 사용, deadline reset, typed provenance 제거가 각 시험에서 실패해야 한다.
변경 모델/cfg 범위만 TLC 실행 후 STEP_RC=0 및 기대 TSV 일치 검증. 이번 설계에는 모델 실행 0.

## 10. 예산·DoD

| 파일/조각(앞 표의 기존 함수 좌표) | 예상 추가 | 삭제 | 순증 |
|---|---:|---:|---:|
| cli/dcserver.rs, discord/runtime_bootstrap.rs, gateway_runtime.rs, framework_setup.rs: 기존 선호 노드 값·profile 기반 command 초기 기동, 단일 등록 | 70 | 23 | 47 |
| gateway_runtime/command_guard.rs, bot_runtime.rs, 새 공통 command_interaction adapter, 기존 runtime resolver 접근: provider/route/context | 88 | 20 | 68 |
| commands/session_owner.rs, services/session_forwarding.rs와 trusted_target.rs, server/routes/domains/runtime.rs와 인증된 command receiver, DB receipt helper: 전달/fence/claim | 118 | 22 | 96 |
| commands/autocomplete.rs, model_picker.rs, node.rs, skill.rs, tui_passthrough.rs, model_picker_interaction.rs, intake_gate.rs와 component_events.rs: ACK·공통 callback 결과·picker/followup/deadline | 100 | 15 | 85 |
| router/intake_gate/gate.rs, catch_up/classification.rs/recovery.rs, remote_agent.rs 등 rejection match: provenance | 23 | 13 | 10 |
| 기존 command handlers, formatting/text_reply.rs, session_runtime.rs 및 기존 QueueTransport: reply/실제 provider 부수효과/HTTP-only owner context 분리(앞 행의 ACK/route 중복 제외) | 88 | 17 | 71 |
| 새 PG receipt migration | 14 | 0 | 14 |
| 합계 | 501 | 110 | 391 |

이전 예상 +488 대비 공통 gateway 생명주기/health +170 범위를 제거하고 고정 초기 기동 +47, HTTP-only runner 실제 경로 +16, gateway callback 단일 소유 +10을 반영: +391.
제품 예상 +391로 400 이내이나 여유 9줄이므로 구현 시 추가 요구를 섞지 않는다. 전송 기밀성 미충족으로 별도 response port가 필요하거나 실설계가 +400을 넘으면 구현 전에 보고한다.
LEAN_PROD_NET=+391 (설계 예상).
LEAN_SMALLER=기존 선호 gateway 설정·provider runtime/QueueTransport·Poise callback 그대로 재사용하고 초기 기동만 추가; 명령별 구현 복제 없음.
현재 문서 과제의 제품 실측=0.

### DoD와 회귀시험 계획(기존 시험 파일 확장 우선)

| 원문 DoD | 시험 이름·기준 위치 | RED → GREEN |
|---|---|---|
| 1 command bot 한 항목 | command_registration_cutover_requires_verified_ready, framework_setup.rs:173-185 | provider 23개 등록, command 0 → 초기 지정 node만 command full 등록, provider 등록/삭제 호출 0, 확인 뒤 일회성 이전 등록 제거와 rollback은 실기 절차 |
| 2 provider·thread | command_router_executes_only_bound_provider_and_child, gateway_runtime/slash_command_tests.rs:225-307, router/intake_gate/live_entry_tests.rs | 고정 Data/parent 오적용/remote local 조회 → 실제 child runtime의 clear/stop/status |
| 3 두 노드 1회 | same_interaction_id_executes_once_across_request_restart, server/routes/api_transport_tests.rs 및 queue_api_forwarding_tests.rs | 공통 owner dispatch/영속 claim 없음 → 실제 owner 1회, 발신/수신 재시작·중복·stale/unknown 효과 0 |
| 4 picker·autocomplete | remote_model_node_picker_and_autocomplete_respect_deadline, gateway_runtime/slash_command_tests.rs:225-307 및 기존 picker/node tests | 지역 view/늦은 ACK/10초 전달 → actual owner pending, 원래 deadline, 결과 하나/expiry |
| 5 결과 turn 0 | interaction_result_never_admitted_but_ops_message_is, router/intake_gate/live_entry_tests.rs와 catch_up 기존 tests | command author Regular 결과 입력 후보 → metadata rejection, 동일 본문 정상 운영 입력 허용 |
| 6 시험 인스턴스 목록 불증가 | 별도 i11417-test-bot-commands의 착지/실기 기록 | 본 문서에서 구현·시험 추가하지 않음, #11417 최종 점검에서 선행 기록 확인 |
| 본문 미지원 안내 | missing_or_unsupported_provider_refuses_without_side_effect, gateway_runtime/slash_command_tests.rs | 고정 provider·안내 추정 → 무소속/미지원 한 줄·실행 0 |

추가: command_gateway_starts_only_on_configured_node(초기 고정 노드 판정), command_dispatch_uses_owner_http_without_provider_gateway, command_text_entry_preserved.
fixture는 synthetic app/user IDs 및 mock/격리 node만 사용. 실제 provider/command credentials를 사용하지 않는다.
기존 23개 명령의 handler·ACL·실행·결과 계약 전수 시험 보존. #11416 이후 명령 목록/인자를 최신화한다.

### 착지 후 실기(이 문서 단계에서는 실행하지 않음)

| Provider | 시나리오 | 기대 |
|---|---|---|
| Claude | 두 노드의 clear/stop/status/model/node/skill/resume/effort, 허용·거부, 동일 interaction 중복 | command 한 앱, 올바른 실행 노드/채널, 정상 1회, 3초 이내 최초 응답·autocomplete |
| Codex | 동일, 실제 Codex option/capability 유지 | 같은 계약, 새 provider별 분기 0 |
| agy | 동일, 미지원 명령 포함 | 정의된 실행 또는 한 줄 미지원, 효과 0 |
| 스레드 | 부모 allowlist, child ID, remote owner, picker 및 다른 스레드 동시 요청 | 정확한 child만 적용, 부모/형제 불변 |

코디 착지 단계에서 /clear 목록 화면 갈무리, 두 노드의 interaction/실행 receipt 1회 및 ACK/자동완성 timestamp, 동일 정상 운영 command 입력 대조, 시험 인스턴스 분리 레인의 증거를 확인한다.
이 문서 작성 중 Rust build/test/check/clippy/nextest/TLC, 실제 Discord API, 운영 설정·키·DB 접근, 운영 서버 조작 0.

<!-- doc-path-refs: removed C/autocomplete.rs C/config.rs C/control.rs C/control/clear_audit.rs C/diagnostics/mod.rs C/model_picker.rs C/node.rs C/session.rs C/session/autocomplete.rs C/session_owner.rs C/skill.rs C/text_commands.rs C/tui_passthrough.rs D/bot_runtime.rs D/catch_up/classification.rs D/discord_io.rs D/formatting/text_reply.rs D/health.rs D/health/runtime_resolve.rs D/model_picker_interaction.rs D/queue_io/transport.rs D/router/intake_gate.rs D/router/intake_gate/gate.rs D/runtime_bootstrap.rs D/runtime_bootstrap/framework_setup.rs D/runtime_bootstrap/gateway_lease.rs D/runtime_bootstrap/gateway_lease/admission.rs D/runtime_bootstrap/gateway_runtime.rs D/runtime_bootstrap/gateway_runtime/command_guard.rs D/session_runtime.rs D/settings/validation.rs D/turn_admission.rs -->
