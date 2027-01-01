# 설계: AI 연결을 부르는 자리(2절)와 옮기는 순서(4절) (#13252)

기준: origin/main `9562296b1410e16342ed6369c93f9cbd833de0f6`. #13248, #13251, #13254, #13256, #13259가 모두 들어 있다.
C=src/services/chat, D=src/services/discord, S=src/services. 줄 번호는 모두 이 커밋의 것이다.
앞 설계의 2절과 4절을 대신한다.

## 결론
- 함수 표 `AgentConnection`을 만들지 않는다. 일마다 들어가는 함수가 이미 있다. 남은 일은 그 둘레의 이름 조건을 걷는 것이다. **새 함수와 새 형은 0개다.**
- 저장 형식은 바꾸지 않는다. 5-2의 목표는 지금 형식으로 된다.
- HTTP 재시도의 답(C/status/headless_turn.rs:245)은 지금 결과를 그대로 둔다.
- 지금 바로 시작할 수 있는 조각은 **5-2a 하나**다. 나머지는 #13264(Discord 2번 묶음)나 다른 것을 기다린다.
- 확인하다 새로 찾은 것: 대기열에서 끼운 글을 멈춘 뒤 되돌리면 **글이 사라질 수 있다**. 5-2b는 이것을 함께 고쳐야 한다(아래 "되돌리기").

---

## 2. 연결을 부르는 자리

### 규칙
1. 대화 엔진은 일마다 아래 표의 함수로만 들어간다. 새 표, trait, 종류 형, 감싸는 파일을 만들지 않는다.
2. 구조화와 터미널로 갈라지는 곳은 표의 "갈림" 칸뿐이다.
3. 갈림은 AI 이름을 묻지 않는다. **새로 시작할 때는 정책**, **이미 있는 것은 그것이 남긴 증거**를 본다.

| 일 | 들어가는 함수 | 부르는 자리 | 갈림과 근거 | 구조화된 연결 | 터미널 |
|---|---|---|---|---|---|
| 시작, 글 보내기, 이어 가기 | `TurnStart::launch` (C/input/start/intake_turn.rs:1384) | intake_turn.rs:534, headless_turn.rs:584 | intake_turn.rs:1454. `lane_review`, `resident`, `recorded` 가운데 하나가 있거나 `uses_relay` | `candidate.prepare`(1479) 뒤 `RecordedTurn::run`(999) 또는 `open`(1523) | `provider_dispatch::execute`(1586) |
| 끼워 넣기 1: 바로 제안 | 새 글: `offer_body` (C/input/busy_send/acp_steer.rs:99). 이미 잡은 턴: `offer_seat`(44). 맨 안쪽: `submit`(71) | `offer_body`: acp_steer.rs:32, headless_turn/replay_start.rs:62. `offer_seat`: C/status/turn_deliver/prepared.rs:264. `submit`: C/status/routine_ports.rs:279 | `steerable`(39) = `uses_relay`이고 맡은 답 기록이 있음. 이미 잡은 턴은 `active_for`가 준 자리 | `submit` → `seat.offer` | 바로 제안할 자리가 없다. 글은 대기열로 가고 아래 줄이 이어받는다 |
| 끼워 넣기 2: 대기열에서 넘김 | `owner_drive` (C/input/start/provider_dispatch/owner_input.rs:159) | `drive`(924). `wake_owner_drive`(946)와 `steer_waiting`(C/queue/input_owner/drive.rs:612)이 이것을 돌린다 | owner_input.rs:312의 `uses_relay`. 334에서 갈린다 | `wait_for_turn`(owner_input/acp_input.rs:56) → `submit`(83) | 도는 턴은 `busy_target`(463), 재시작을 넘긴 턴은 `survived_restart`(owner_input/busy_source.rs:36)로 찾는다. `owned_busy::handoff`(intake_turn/owned_busy.rs:40) → `hand_running`(owner_input.rs:513) → `paste_busy`(606) |
| 멈추기 | 사람: `begin_user_stop`, `begin_slash_stop` (C/stop/judged_stop.rs:204, 216), `hosted_user_stop`(256). 에이전트: `hosted_agent_stop`(227) | D/commands/text_commands/native_stop.rs:12, C/actions/stop.rs:276, 293, 313 | 사람의 도는 턴: `stop_current`(576)가 `stop.hosted()`를 본다. 재시작 뒤 사람의 멈춤: `restarted_stop`(441)이 구조화를 먼저 묻고 `Ok(None)`일 때만 터미널. 에이전트는 아래 글 | `cancel_user`(144), `cancel_restarted_agy` (C/answer/agy/recovery_ports.rs:243) | `hosted_command_stop_on_row` (C/stop/codex_stop_delivery.rs:420), `stop_restarted`(103) |
| 물음에 답하기 | `deliver` (C/questions/deliver.rs:261). 그 안에서 `send`(65) | D/session_choice.rs:965 | `window.record`, `window.location` | `turn.pick`(106) | `hook_server::decide`(96), `press_in`(190) |
| 끝내기 | `end_target` (C/session/terminate.rs:289). 밖에서는 `terminate_explicit_session`(497), `close_execution`(1198) | terminate.rs:1101, 1221 | `record.is_recorded()`(297) | `relay_ended`(265) → `close_relay` (S/agy_acp/idle.rs:124). 이어서 남은 실행도 끝내고 확인한다 | `CoreExecution::end`, `end_scoped(true)`, `end_left`(316~320) |

### 일마다 지킬 것
- **시작**: 1454의 네 조건을 그대로 둔다. `uses_relay` 하나로 줄이지 않는다. 돌려주는 `Running`의 세 갈래도 그대로 둔다. 구조화된 턴은 부른 쪽이 돌린다(intake_turn.rs:556, headless_turn.rs:608).
- **바로 제안**: 자리를 찾는 일과 넣는 일을 합치지 않는다. 올린 파일은 받을 때가 돼서야 준비하므로 `offer_body`의 `impl Future`를 그대로 쓴다.
- **대기열에서 넘김**: 구조화된 쪽은 대기 글을 잡기 **전에** 자리를 본다(acp_input.rs:71). 터미널 쪽은 시작 직전에 도는 턴을 다시 보고 그 턴에 붙이기도 한다(`OwnerTurn::early`, owned_busy.rs:220, 부르는 곳 intake_turn.rs:370). 이 재확인은 터미널 구현 안에 둔다. Windows는 구조화된 쪽만 있다(`acp_input::dispatch`, 169).
- **멈추기**: 지금 채널의 방식으로 고르지 않는다. 반환형 `(CommandStop, Option<Arc<CancelToken>>)`도 그대로 둔다. `/stop`이 둘째 값을 쓴다. `cancel_user`가 `StopCancel::Hosted`를 돌려주면 `deferred_stop`으로 넘어가는 길(judged_stop.rs:604)도 남긴다.
- **에이전트가 지정한 실행 멈추기**: 사람의 길과 다르다. `hosted_agent_stop`은 토큰의 nonce, 주인, 실행, 배정이 모두 맞을 때만 `deferred_stop`을 부른다. 재시작 뒤에는 `Some(expected)`를 넘기므로 `restarted_stop`이 구조화를 먼저 묻지 않는다(450).
- **대화 지우기**: 두 단계다. 풀기 전에는 `settle_relay_before_clear`(C/actions/control/clear_teardown.rs:190, 부르는 곳 control.rs:283)가 지금 턴을 판단해 `cancel_user`를 부른다. 푼 뒤에는 `stop_released_turn`(486)이 상자에서 빠진 턴의 토큰을 정리한다. 뒤의 것은 멈추기 길에 넣지 않는다.
- **답하기**: 카드, 몇 번째 답, 닫힌 함수 셋을 받는 `send`는 `deliver` 안에서만 부른다.
- **끝내기**: `registry::execution_ended`(S/session_host/registry.rs:376)는 읽기만 한다. 끝내는 함수로 쓰지 않는다. `observe_only`, `idle`, `NotEnded`의 구분도 그대로 둔다. `retire_recorded`(C/answer/agy/producer.rs:508)와 쉬는 연결 접기(C/session/idle_cleanup.rs)는 연결 코드 안에 남긴다.

### 이름 대신 물을 것
| 알고 싶은 것 | 쓰는 것 (이미 있음) |
|---|---|
| 새 글을 어느 연결로 시작하나 | `uses_relay(provider, channel)` (S/session_host/surface_policy.rs:126) |
| 이 실행은 구조화된 연결이 띄웠나 | `record.is_recorded()` (src/db/dispatched_sessions/hosted_execution/record.rs:266) |
| 묶인 실행 가운데 화면으로 띄웠지만 구조화된 쪽이 맡는 것인가 | `screen_record(record)` (C/answer/agy/recovery.rs:489). 묶이기 전이나 옛 등록에는 거짓이다 |
| 도는 턴이 터미널 것인가 | `stop.hosted()` (judged_stop.rs:273) |
| 터미널 연결이 있는 AI인가 | `provider.supports_tui_hosting()` (src/domain/provider/value_methods.rs:116) |
| 구조화된 말투의 작은 차이 | `Dialect` (S/agy_acp/dialect.rs) |

`== Antigravity`를 `!supports_tui_hosting()`으로 바꾸기 전에 `Unsupported`가 올 수 있는지 본다. 지원하지 않는 AI도 거짓을 돌려준다.

### 5-2에서 바꿀 함수
시그니처는 둘만 바뀐다. `save_steering`은 그대로다.

```rust
pub fn independent_task(text: &str) -> bool;            // 5-2a

pub async fn offer_seat(                                 // 5-2b
    shared: &Arc<SharedData>,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    input: (String, Option<String>),
) -> recorded_steering::SteeringOffer;
```

`input`은 `submit`이 이미 받는 모양과 같다. 둘째 값은 `save_steering`이 만든 저장 글이고, 없으면 `None`이다(prepared.rs:264).

**저장 형식을 안 바꾸는 법.** 지금 Antigravity는 글만, Claude와 Codex는 `[글, 원래 입력]`을 저장한다. 부르는 쪽은 세 AI 모두 `save_steering`의 결과를 넘기고, 저장하는 한 곳(S/agy_acp/actor/recorded_steering.rs:321)이 이미 있는 `streams`(299)로 고른다.

```rust
let original = saved
    .as_deref()
    .filter(|saved| streams || *saved == LANE_INPUT)
    .unwrap_or(&frame);
```

`LANE_INPUT`은 루틴이 세 AI에 쓰는 표지라 그대로 지나가야 한다(routine_ports.rs:278). 그래서 `projection::original`을 열거나 recovery.rs:570을 고칠 일이 없고, 화면으로 띄운 Antigravity의 복구도 지금 글을 그대로 견준다.

| 시험 | 5-2b에서 |
|---|---|
| C/input/start/intake_turn/agy_recorded_tests.rs:426, 1297, 3941 | `offer_seat`의 마지막 인자만 `(글, None)`으로. 기대값은 그대로 |
| 같은 파일 263~284, 1353~1365 (저장한 글을 읽는 곳) | 안 바뀐다 |
| D/answer_port/agy.rs:1020 (`save_steering`을 부르는 곳) | 안 바뀐다 |

### 되돌리기: 대기열에서 끼운 글이 사라지는 문제 (새로 찾음)
- 대기열에서 끼우면 `hand_off_claimed`(acp_input.rs:88)가 그 글을 "끝난 글"로 적는다. 사람이 멈춰서 못 읽은 글을 되돌릴 때 `give_back`(C/answer/agy/projection.rs:62)이 다시 넣으면 대기열이 `claimed_since_observation`으로 거절한다. `give_back`은 이 거절을 성공으로 보고(113) 끼워 넣기 기록까지 지운다(117). 글이 어디에도 남지 않는다.
- 임시 시험으로 거절을 봤다: `hand_off_claimed` 뒤에는 대기 0개, 이미 있는 `transfer_claimed`(S/turn_orchestrator/queued_head/v2/control.rs:328) 뒤에는 대기 1개로 돌아온다.
- 지금은 이 길을 Antigravity만 쓴다. 5-2b는 Claude와 Codex에도 이 길을 열므로 **Discord 글은 `transfer_claimed`로 넘기는 것을 같은 변경에 넣는다.** 글의 종류는 이미 있는 `is_discord_key`(src/domain/human_input.rs:81)로 가른다. 중복은 끼운 기록(`dispatched::joined`)과 저장 행이 막는다.
- HTTP 글은 `hand_off_claimed`를 그대로 둔다. 접수표를 지우면 같은 요청을 다시 보냈을 때의 답이 바뀐다. HTTP 글은 바로 끼운 것도 지금 되돌리지 못하고 오류로 끝난다(C/queue/input_owner/ingress.rs:696, 임시 시험으로 확인). 이 조각이 만드는 문제가 아니므로 따로 이슈를 낸다.

### 시안으로 확인한 것
기준 커밋에 5-2a와 5-2b를 넣어 보고 모두 되돌렸다.
| 확인 | 결과 |
|---|---|
| `cargo check -p adk-chat` | 통과. 제품 코드 7파일, 34줄 늘고 49줄 줄어 **15줄 감소**(rustfmt 전, HTTP 글을 가르는 조건 넣기 전) |
| 저장 글을 읽는 시험을 포함한 `agy_recorded::tests`와 `settled_front` 45개(PostgreSQL) | 모두 통과. 고친 시험은 위의 인자 세 줄뿐. `hand_off_claimed` 그대로와 `transfer_claimed`로 바꾼 것 둘 다 돌렸다 |
| 이름에 steer, busy_send, drive_tests가 든 시험 9개(Codex 끼워 넣기 포함) | 모두 통과 |
| `agy_delivery`의 pending과 relay_tests 57개 | 56개 통과, 1개 실패. 실패한 `agy_answer_after_restart_reaches_discord_once_pg`는 한 프로세스에서 이어 돌릴 때만 실패하고 수정 전 코드에서도 똑같다. 혼자 돌리면 통과한다 |

### 나오는 일
글, 도구, 물음, 끝, 오류는 지금 길을 그대로 둔다. `StreamMessage`를 줄이는 일은 이 목표에 필요 없다.

---

## 4. 옮기는 순서

"줄어드는 조건"은 앞 설계의 335를 기준으로 한 **계획 수**다. 합계는 218이고 117이 남는다(5-2가 7에서 6으로 줄었다).

| 조각 | 하는 일 | 줄어드는 조건 | 기능 변화 | 시작할 때 |
|---|---|---|---|---|
| 1 | 종류 변환 복사본을 있는 함수로 바꾸고 PR 검사를 넓힌다 | 계획 14, 실제 12 | 없음 | **끝남** (#13259) |
| 5-2a | `DISPATCH:`로 시작하는 글을 세 AI의 구조화된 연결에서 따로 시작한다: S/agy_acp/plan.rs:51, acp_steer.rs:110, C/queue/input_owner/origin.rs:40 | 1 | 있음. Claude와 Codex | **바로** |
| 5-2b | 끼워 넣기 순서를 세 AI가 같은 규칙으로: acp_steer.rs:54, 117, 137, acp_input.rs:71, prepared.rs:232, 그리고 drive.rs:877~904. "되돌리기"를 함께 고친다 | 5 (drive.rs는 335에 안 잡힌 이름) | 있음. 아래 글 | 5-2a와 #13264 뒤 |
| 2 | 반대 방향 변환, 실행 파일 찾기 세 벌을 하나로 | 21 | 없음 | #13264, #13257, #13261 뒤 |
| 3 | 터미널 연결이 있는 AI인지를 `supports_tui_hosting()`으로 묻는다. projection.rs:187, 208, 221, judged_stop.rs:471, `screen_record`(recovery.rs:489)를 포함한다 | 25 | 없음. Claude만 보는 2곳은 따로 확인 | #13264, #13236 뒤 |
| 4 | 기능표로 값 옮기기 | 약 45 | 없음 | 나중. 대상 파일 목록이 아직 없다. 목록을 만든 뒤 #13264, #13257을 기다리고, 3과 나란히 할지도 그때 정한다 |
| 5-1 | 멈추기와 복구 안의 이름 조건 여섯 | 6 | 있음 | 나중. 자리마다 물을 증거가 달라 하나로 못 바꾼다(아래 표). 3 뒤 |
| 5-3 | 구조화된 연결 안의 나머지 이름 조건. 5-1과 5-2가 끝난 뒤 남은 목록을 먼저 고정한다 | 48 | 있음 | 나중. 48은 뺄셈으로 나온 수이고 위치 목록이 없다 |
| 6 | Antigravity 연결 스위치 없애기 | 12 | 꺼 둔 설치본이 켜진다 | 사용자가 정한 뒤 |
| 7 | 물음을 읽는 쪽의 이름 조건: C/questions/prompt.rs:278, 432. 글자로 견주는 287(`"claude"`)도 여기서 본다 | 2 (287은 수에 안 잡힘) | 없음 | Discord 4번 묶음 뒤 |
| 8 | 일반 대화 파일에 남은 진짜 차이를 터미널 구현, `Dialect`, 기능표로 옮긴다 | 39 | 없음 | 5-3 뒤 |
| 미룸 | HTTP 재시도의 답: C/status/headless_turn.rs:245 | 0 (원래 5-2의 1) | 없음 | "맡아 둠"과 "전달 확인"의 뜻을 세 AI에 하나로 정한 뒤. 지금 합치면 Claude와 Codex의 `injected`가 오류로 바뀐다 |

- 조각마다 기준 커밋, 지운 자리와 대신 물은 것, 실제 줄어든 수, 남긴 까닭을 적는다. `Dialect::Agy`로 이름만 바꾼 자리와 `supports_tui_hosting()`으로 바꿔 갈림이 그대로 남은 자리는 "갈림을 없앤 수"에 넣지 않는다.
- PR 검사는 `ProviderKind::이름`과 몇 가지 글자 비교만 센다. 맨 이름(drive.rs:866, 922, S/agents/input_result.rs:86, 101), `matches!(id, "codex")`, `Dialect::Agy`는 0으로 센다. 새 이름이 생겼는지는 사람이 위치로 견준다.
- 3에서 `matches!(Claude | Codex)` 한 줄짜리는 16곳이다. C/input/start/writer_turn.rs:8처럼 정책과 출력 주인을 함께 보는 자리는 이름 부분만 바꾼다.
- 5의 어느 조각이든 제품 코드가 순증이면 멈추고 다시 본다.
- 조각별 합격 기준은 두 번째 리뷰의 5절 표를 쓴다. 거기서 5-2의 HTTP 응답 통일만 뺀다.

### 5-2에서 사용자가 겪는 변화
모두 **구조화된 연결만**의 변화다. 터미널로 도는 Claude와 Codex가 대기 글을 도는 턴에 붙이는 길(`owned_busy::handoff`)은 `DISPATCH:` 글까지 지금 그대로 둔다.
- **5-2a**: `DISPATCH:` 글은 세 AI 모두 끼워 넣지 않고 따로 시작한다. 지금은 Antigravity만 그렇다.
- **5-2b**: 지금 Claude와 Codex는 기다리는 글이 하나라도 있으면 새 글도 대기열로 보낸다(acp_steer.rs:117). 앞으로는 Antigravity처럼 **끼울 수 있는** 기다리던 글부터 넣고 새 글을 잇는다.
- 전체 순서를 지키는 것은 아니다. 첨부를 기다리는 글, 빈 글, 명령, `DISPATCH:` 글은 건너뛰고 대기열에 남는다(origin.rs:25~41, drive.rs:908~917).
- Claude와 Codex도 대기 글을 살피기 전에 올린 파일을 준비한다. 못 끼우면 그 준비는 버려진다. 지금 Antigravity와 같다.
- iMessage의 범위는 넓어지지 않는다. prepared.rs:232의 이름 조건이 없어져도 `ADMITTED_DELIVERY`가 있어야 하고, 그것은 Antigravity의 승인된 길에서만 만들어진다(S/imsg_reply/agy_input.rs). 승인 검사는 그대로 둔다.
- drive.rs는 이름을 `shared.provider`로 바꾸고, 잠근 뒤 같은 주인과 같은 자리인지 다시 보는 것(896~904)을 남긴다. 922의 세 이름은 남는다.

확인할 시나리오:
1. 끼울 수 있는 대기 글 둘이 있을 때 새 글을 보낸다. 셋이 순서대로 한 번씩 들어간다.
2. 첫 대기 글이 `DISPATCH:`이거나 첨부를 기다리면 그 글만 남고 나머지가 들어간다.
3. 대기열에서 끼운 Discord 글과 바로 끼운 Discord 글을 각각 넣고 바로 멈춘다. 못 읽은 글이 대기열로 한 번만 돌아온다.
4. 화면으로 띄운 Antigravity에 끼우고 서버를 다시 켠다. 그 글이 두 번 가지 않는다.
5. Claude와 Codex에 `DISPATCH:`로 맡긴 일이 끝까지 가고 결과가 한 번 돌아온다(5-2a).
6. 터미널로 도는 Claude와 Codex: C/finish/native_receipt_tests.rs:191, 238, 448, 2618과 C/finish/native_root_tests.rs:2369가 그대로 통과한다.

### 5-1의 여섯 자리 (나중)
| 자리 | 지금 하는 일 | 바꾸기 전에 정할 것 |
|---|---|---|
| C/answer/agy/recovery_ports.rs:175 | 기록을 읽기 전에 화면 복구를 시작 | 물을 기록이 아직 없다. 옛 등록은 `screen_record`가 거짓이어도 복구된다(autonomous/screens.rs:60) |
| recovery_ports.rs:252 | 보이는 턴이 없을 때 스스로 시작한 실행은 멈추지 않음 | 화면의 스스로 시작한 턴을 무엇으로 알아볼지 |
| recovery_ports.rs:280 | 실행이 아직 안 묶인 턴을 정리 | `screen_record`는 묶인 것만 참이라 못 쓴다 |
| recovery_ports.rs:386 | 호스트가 끝났는지 따로 읽음 | 세 AI가 같이 읽어도 결과가 같은지 |
| boot_recovery.rs:660 | 지우기 전에 화면에 신호를 보냄 | 다른 AI가 같은 채널에 있을 때 신호가 새지 않는지 |
| boot_recovery.rs:743 | 빈 예약의 nonce가 맞는지 봄 | 세 AI 모두 허용해도 되는지. nonce 검사는 남긴다 |

### 열린 PR과 겹치는 파일
2027-01-01에 PR 파일 목록을 직접 봤다. 조각을 시작할 때 다시 본다.
| PR | 겹치는 파일 | 기다리는 조각 |
|---|---|---|
| #13264 (Discord 2번 묶음) | 앞 설계가 적은 2번 묶음 24파일 전부. 그 밖에 acp_input.rs, drive.rs | 2, 3, 4, 5-1, 5-2b, 5-3 |
| #13257 | C/models.rs, C/models/auto.rs, S/provider_usage/pressure.rs | 2, 4 |
| #13261 | C/models/auto.rs, D/button_cards/auto.rs | 2, 4 |
| #13236 | C/answer/agy/의 producer.rs, recovery.rs, live.rs, replay.rs, autonomous.rs | 3, 5-1, 5-3. 5-2는 recovery.rs를 안 고치게 돼 빠진다 |

5-2a의 세 파일(plan.rs, acp_steer.rs, origin.rs)은 위 네 PR에 없다. Discord 3번~6번 묶음의 파일 목록은 저장소에 없어 확인하지 못했다.

### 바로 시작할 조각과 기다릴 조각
| 바로 | 기다림 | 나중 (까닭) |
|---|---|---|
| 5-2a | 5-2b: 5-2a, #13264 | 4: 대상 목록이 없다 |
| | 3: #13264, #13236 | 5-1: 자리마다 증거를 정해야 한다 |
| | 2: #13264, #13257, #13261 | 5-3: 남은 위치 목록이 없다 |
| | 7: Discord 4번 묶음 | 6: 사용자 결정 |
| | 8: 5-3 | HTTP 재시도: 답의 뜻을 정해야 한다 |

---

## 다른 절에서 고칠 줄
| 자리 | 고친 글 |
|---|---|
| 1절 갈래 표 | projection.rs:187, 208, 221은 "터미널을 쓸 수 있는 AI인가"로 옮긴다(22→25). "구조화된 연결 안에서 Antigravity만 따로 감"은 67→64이고 대표 자리는 acp_steer.rs:117이다 |
| 3절 이름 | 메신저의 최종 이름은 묶음이 끝난 뒤의 것이다. 지금은 `outbound`, `deliver_card`, `typing`(C/state/parts.rs:219, 225, 235)을 읽는다 |
| 10절 1번 | "대화 처리 코드가 AI에게 글 보내기, 끼워 넣기(**바로 제안과 대기열에서 넘김**), 멈추기, 물음에 답하기, 끝내기를 시킬 때 들어가는 함수는 2절 표에 적힌 것뿐이다(코드 확인)." 켜져 있는 터미널에 모델, 추론 강도, `/compact`(C/actions/tui_passthrough/compact.rs:61)를 바로 넣는 일은 터미널 구현에 둔다 |
| 10절 2번 | "공통 인터페이스"는 표가 아니라 2절의 함수들이라고 읽는다 |

## 지적마다 답
| 지적 | 판정 | 한 일 |
|---|---|---|
| P1-1 대기열에서 터미널로 가는 길이 빠짐 | 맞음 | 끼워 넣기를 두 줄로 나눴다. 둘째 줄의 들머리는 `owner_drive`다. 5-2의 변화는 구조화된 연결만이라고 적었다 |
| P1-2 HTTP 재시도의 답 | 맞음 | headless_turn.rs:245를 5-2에서 뺐다. 7→6 |
| P1-3 저장 형식과 시험 | 맞음 | 형식 변경을 지웠다. 바뀌는 시험은 인자 모양 세 줄뿐이다 |
| P2-1 멈추기의 두 길 | 맞음 | 표를 사람의 길로 한정하고 에이전트와 지우기 전 단계를 적었다 |
| P2-2 5-1의 여섯 자리 | 맞음 | 자리마다 정할 것을 표로 적고 나중으로 미뤘다 |
| P2-3 순서와 iMessage 범위 | 맞음 | 건너뛰는 글과 승인 범위를 적었다 |
| P2-4 선후 관계 | 대부분 맞음 | PR 표를 고쳤다. "5-2도 #13236을 기다린다"는 형식 변경이 없어져 해당하지 않는다 |
| P2-5 7의 글자 조건 | 맞음 | prompt.rs:287을 7에 넣었다 |
| P2-6 세는 법 | 맞음 | 계획 수와 실제 수를 나누고 검사가 못 세는 모양을 적었다 |

## 확인하지 못한 것
- Claude와 Codex가 대기열에서 끼우는 흐름을 처음부터 끝까지 돌리지 않았다. 5-2b를 만들 때 시나리오 1~3을 시험으로 넣는다.
- 멈춘 뒤 Discord 글이 사라지는 일은 대기열의 거절까지 시험으로 봤고, 그다음(기록 지우기)은 코드로 읽었다. 실서비스의 Antigravity에서 재현하지 않았다.
- 1의 실제 수 12는 두 번째 리뷰가 잰 값이다. 세는 모집단이 335와 달라 바로 빼지 않는다.
- clippy, Windows 빌드, 실서비스 확인은 하지 않았다.
