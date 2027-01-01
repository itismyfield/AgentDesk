# 설계 고침: AI 연결을 부르는 자리(2절)와 옮기는 순서(4절) (#13252)

기준: origin/main `a650501978bb339a4e8284469df8ac8fe984be8e`. C=src/services/chat, D=src/services/discord, S=src/services.
이 문서는 앞 설계의 2절과 4절을 대신한다. 첫 조각(8절)은 그대로다.

## 먼저 물은 것: 함수 표 없이 되는가
**된다. 함수 표 `AgentConnection`을 버린다.** 리뷰가 낸 안에서 한 걸음 더 줄여, 새 파일과 새 종류 형(`ConnectionKind`)도 만들지 않는다.

- 일마다 들어가는 함수가 **이미 하나씩 있고**, 그 안에서 구조화와 터미널로 갈라지는 곳도 이미 있다. 다섯 일 모두 코드로 확인했다(2절 표).
- 그 갈림은 대부분 AI 이름이 아니라 채널의 방식, 도는 턴의 표지, 실행 기록을 본다. 남은 문제는 갈림 **둘레에 붙은 이름 조건**이다. 표를 세워도 이 조건은 저절로 없어지지 않는다.
- 두 연결은 모두 adk-chat에서 바로 부를 수 있어 함수 포인터로 거꾸로 이을 까닭이 없다. 메신저가 표를 쓰는 까닭(크레이트 사이를 거꾸로 부름)이 여기에는 없다.
- `ConnectionKind`를 따로 두지 않는 까닭: 일마다 갈림의 근거가 다르다. 한 값으로 미리 정해 두면 방식을 바꾼 직후 앞 방식의 턴을 못 멈추는 P1-1의 잘못이 그대로 생긴다. 이름이 비슷한 `Mode { Tui, Stream }`(S/session_host/terminal_choice.rs:8)도 쓰면 안 된다. 화면으로 띄운 Antigravity는 `Mode::Tui`지만 구조화된 쪽이 맡는다.

---

## 2. 연결을 부르는 자리 (고친 전문)

### 규칙
1. 대화 엔진은 일마다 아래 표의 함수로만 들어간다. 새 표, trait, 종류 형, 감싸는 파일을 만들지 않는다.
2. 구조화와 터미널로 갈라지는 곳은 표의 "갈림" 칸뿐이다.
3. 갈림은 AI 이름을 묻지 않는다. **새로 시작할 때는 정책**, **이미 있는 것은 그것이 남긴 증거**를 본다.

| 일 | 들어가는 함수 | 부르는 자리 | 갈림과 근거 | 구조화된 연결 | 터미널 |
|---|---|---|---|---|---|
| 시작, 글 보내기, 이어 가기 | `TurnStart::launch` (C/input/start/intake_turn.rs:1384) | intake_turn.rs:534, headless_turn.rs:584 | intake_turn.rs:1454. `lane_review`, `resident`, `recorded` 가운데 하나가 있거나 `uses_relay` | `candidate.prepare`(1479) 뒤 `RecordedTurn::run`(999) 또는 `open`(1523) | `provider_dispatch::execute`(1586) |
| 끼워 넣기 | 새 글: `offer_body` (C/input/busy_send/acp_steer.rs:99). 이미 잡은 턴: `offer_seat`(44). 맨 안쪽: `submit`(71) | `offer_body`: acp_steer.rs:32, headless_turn/replay_start.rs:62. `offer_seat`: C/status/turn_deliver/prepared.rs:267. `submit`: owner_input/acp_input.rs:83, C/status/routine_ports.rs:279 | `steerable`(39) = `uses_relay`이고 맡은 답 기록이 있음. 이미 잡은 턴은 `active_for`가 준 자리 | `submit` → `seat.offer` | 없음. 거짓이면 대기열로 간다. 지금과 같다 |
| 멈추기 | 사람: `begin_user_stop`, `begin_slash_stop` (C/stop/judged_stop.rs:204, 216), `hosted_user_stop`(256). 에이전트: `hosted_agent_stop`(227) | D/commands/text_commands/native_stop.rs:12, C/actions/stop.rs:276, 293, 313 | 도는 턴: `stop_current`(576)가 `stop.hosted()`를 본다. 재시작 뒤: `restarted_stop`(441)이 구조화를 먼저 묻고 `Ok(None)`일 때만 터미널 | `cancel_user`(144), `cancel_restarted_agy` (C/answer/agy/recovery_ports.rs:243) | `hosted_command_stop_on_row` (C/stop/codex_stop_delivery.rs:421), `stop_restarted`(103) |
| 물음에 답하기 | `deliver` (C/questions/deliver.rs:261). 그 안에서 `send`(65) | D/session_choice.rs:965 | `window.record`, `window.location` | `turn.pick`(106) | `hook_server::decide`(96), `press_in`(190) |
| 끝내기 | `end_target` (C/session/terminate.rs:289). 밖에서는 `terminate_explicit_session`(497), `close_execution`(1198) | terminate.rs:1101, 1221 | `record.is_recorded()`(297) | `relay_ended`(265) → `close_relay` (S/agy_acp/idle.rs:124). 이어서 남은 실행도 끝내고 확인한다 | `CoreExecution::end`, `end_scoped(true)`, `end_left`(316~320) |

### 일마다 지킬 것
- **시작**: 1454의 네 조건을 그대로 둔다. `uses_relay` 하나로 줄이지 않는다. 갈림 뒤의 공통 단계(1496~1519: 위임 잇기, 시작 알림, 시작 기록)는 지금처럼 한 번만 있으므로 `send`로 묶거나 둘로 나눌 일이 없다. 돌려주는 `Running`의 세 갈래도 그대로 둔다. 구조화된 턴은 부른 쪽이 돌려야 하기 때문이다(intake_turn.rs:556, headless_turn.rs:608).
- **끼워 넣기**: 자리를 찾는 일과 넣는 일을 합치지 않는다. acp_input.rs:71은 대기 글을 잡기 **전에** 자리가 있는지 봐야 한다. 올린 파일은 받을 때가 돼서야 준비하므로 `offer_body`의 `impl Future`를 그대로 쓴다.
- **멈추기**: 지금 채널의 방식으로 고르지 않는다. 반환형 `(CommandStop, Option<Arc<CancelToken>>)`을 그대로 둔다. `/stop`이 둘째 값을 쓴다.
- **대화 지우기의 멈춤은 이 길이 아니다**: `stop_released_turn`(C/actions/control/clear_teardown.rs:486)은 대기 상자에서 이미 빠진 턴의 `CancelToken`을 정리한다(C/actions/control.rs:337, 365). 이때 `ChannelStop::judge`는 멈출 턴을 찾지 못한다. 그대로 둔다. 앞 설계가 이것을 `stop`에 넣으라고 한 것은 틀렸다.
- **답하기**: 이 문서를 쓰는 동안 #13256이 합쳐져 `send`, `Sent`와 답 접수가 D/session_choice.rs에서 C/questions/의 `deliver.rs`, `accept.rs`로 옮겨졌다. 들어가는 함수가 이미 공통 대화 쪽에 하나로 있으므로 할 일이 없다. 카드, 몇 번째 답, 닫힌 함수 셋을 받는 `send`는 `deliver` 안에서만 부른다.
- **끝내기**: `registry::execution_ended`(S/session_host/registry.rs:376)는 끝났는지 읽기만 한다. 끝내는 함수로 쓰면 안 된다. 거절, 아직 돎, 답 없음(`NotEnded`)의 구분과 `observe_only`, `idle`도 그대로 둔다.
- **끝내기와 비슷하지만 다른 일**: 스스로 시작한 턴의 연결을 접고 기록을 물리는 `retire_recorded`(C/answer/agy/producer.rs:508, 부르는 곳 504와 clear_teardown.rs:376), 쉬는 연결을 접는 `end_agy_relay`(C/session/idle_cleanup.rs)와 `leave_quiet`는 연결 코드 안에 남긴다. 이름이 아니라 기록으로 갈라진다.

### 이름 대신 물을 것
| 알고 싶은 것 | 쓰는 것 (이미 있음) |
|---|---|
| 새 글을 어느 연결로 시작하나 | `uses_relay(provider, channel)` (S/session_host/surface_policy.rs:126) |
| 이 실행은 구조화된 연결이 띄웠나 | `record.is_recorded()` (src/db/dispatched_sessions/hosted_execution/record.rs:266) |
| 화면으로 띄웠지만 구조화된 쪽이 맡나 | `screen_record(record)` (C/answer/agy/recovery.rs:489) |
| 도는 턴이 터미널 것인가 | `stop.hosted()` (judged_stop.rs:273) |
| 터미널 연결이 있는 AI인가 | `provider.supports_tui_hosting()` (src/domain/provider/value_methods.rs:116) |
| 구조화된 말투의 작은 차이 | `Dialect` (S/agy_acp/dialect.rs) |

`== Antigravity`를 `!supports_tui_hosting()`으로 바꿀 때는 그 자리에 `Unsupported`가 올 수 있는지 먼저 본다. 지원하지 않는 AI도 거짓을 돌려준다. `matches!(Claude | Codex)`를 `supports_tui_hosting()`으로 바꾸는 쪽은 지금 기능표에서 답이 완전히 같다.

### 바꿀 함수 (새 함수와 새 형은 0개)
끼워 넣기에서만 시그니처가 셋 바뀐다.

```rust
pub async fn offer_seat(
    shared: &Arc<SharedData>,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    (frame, item): (String, Option<PendingQueueItem>),
) -> recorded_steering::SteeringOffer;

pub fn save_steering(frame: &str, item: &PendingQueueItem) -> Option<String>;

pub fn independent_task(text: &str) -> bool;
```

| 함수 | 지금 자리 | 부르는 자리 |
|---|---|---|
| `offer_seat` | acp_steer.rs:44 | acp_steer.rs:138, prepared.rs:267(원래 글은 `None`) |
| `save_steering` | C/answer/agy/projection.rs:26 | acp_steer.rs:141에서 `offer_seat` 안으로 옮김, acp_input.rs:83 앞에 더함 |
| `independent_task` | S/agy_acp/plan.rs:50 | acp_steer.rs:110, C/queue/input_owner/origin.rs:40 |

여기에 `projection::original`(projection.rs:35)을 `pub(super)`로 열어 C/answer/agy/recovery.rs:570에서 부른다. **빠뜨리면 고장이 난다.** 화면으로 띄운 Antigravity의 복구는 저장한 글을 화면의 글과 그대로 견준다(S/agy_acp/relay/recorded_turn.rs:833, 847). 저장 모양이 세 AI 공통(글 + 원래 입력)이 되면 먼저 글만 꺼내야 한다.

### 나오는 일
글, 도구, 물음, 끝, 오류는 지금 길을 그대로 둔다. 앞 설계의 "`StreamMessage` 통로를 `Result`로 줄이기"는 뺀다. 이 목표에 필요 없고, intake_turn.rs, writer_turn.rs, provider_dispatch.rs 말고도 S/session_host/hosted_turn_launch.rs, S/claude/hosted_turn.rs, S/codex/hosted_turn.rs까지 고쳐야 한다. 하려면 따로 이슈를 낸다.

### 빌드에서 확인한 것
시험 코드를 넣고 위 기준 커밋에서 `cargo check -p adk-chat`을 돌린 뒤 모두 되돌렸다. 아래 셋을 한꺼번에 넣고 통과했다(1분 57초, 경고 10개).
| 시험 | 결과 |
|---|---|
| 위 시그니처 셋, 부르는 자리, `next_grant`(C/queue/input_owner/drive.rs:877~904)와 acp_input.rs:71의 이름 조건 제거 | 통과 |
| `restarted_stop`(judged_stop.rs:471), `screen_record`, projection.rs:187, 208, 221을 `supports_tui_hosting()`으로 | 통과 |
| C, D, S/session_host의 `matches!(Claude \| Codex)` 한 줄짜리 15곳을 `supports_tui_hosting()`으로 | 통과. 안 쓰게 된 가져오기 경고 1개(C/stop/everything.rs:9). 옮길 때 지운다 |

합쳐서 24파일, 63줄 늘고 85줄 줄었다(**22줄 감소**, rustfmt 뒤). 내 방식으로 센 조건 줄은 356에서 330으로 26 줄었다(#13256이 합쳐지기 전 main에서 셈). 시험까지 넣은 빌드, 시험 실행, clippy, Windows 빌드는 하지 않았다. `offer_seat`와 `save_steering`을 부르는 시험 네 곳(intake_turn/agy_recorded_tests.rs:426, 1297, 3941, D/answer_port/agy.rs:1020)도 조각 5-2에서 함께 고쳐야 한다.

---

## 4. 옮기는 순서 (고친 전문)

"줄어드는 조건"은 앞 설계의 335를 기준으로 한다. 합계는 219로 전과 같고 약 115가 남는다.

| 조각 | 하는 일 | 줄어드는 조건 | 기능 변화 | 시작할 때 |
|---|---|---|---|---|
| 1 | 종류 변환 복사본을 있는 함수로 바꾸고 PR 검사를 넓힌다 | 14 (335→321) | 없음 | 시작함 |
| 2 | 나머지 지울 것: 반대 방향 변환, 실행 파일 찾기 세 벌을 하나로 | 21 | 없음 | Discord 2번 묶음과 #13257(오토) 뒤 |
| 3 | 터미널 연결이 있는 AI인지를 `supports_tui_hosting()`으로 묻는다. projection.rs:187, 208, 221도 여기서 한다 | 25 | 없음(Claude만 보는 2곳은 따로 확인) | 2번 묶음 뒤 |
| 4 | 기능표로 값 옮기기 | 약 45 | 없음 | 2번 묶음, #13254, #13257 뒤. 3과 나란히 |
| 5-1 | 멈추기와 복구 안의 이름 조건: recovery_ports.rs:175, 252, 280, 386, boot_recovery.rs:660, 743. 화면 실행인지를 기록으로 묻거나 세 AI가 같은 길을 쓴다 | 6 | 있음. 재시작 뒤 멈추기를 세 AI로 확인 | 2번 묶음과 #13236 뒤 |
| 5-2 | 끼워 넣기를 세 AI가 같은 규칙으로: acp_steer.rs:54, 117, 137, acp_input.rs:71, prepared.rs:235, plan.rs:51, C/status/headless_turn.rs:245, 그리고 drive.rs:877~904 | 7 (drive.rs는 335에 안 잡힌 이름) | **있음.** 아래 글 참고 | 2번 묶음과 #13251 뒤 |
| 5-3 | 구조화된 연결 안의 나머지 이름 조건을 하나씩 보고 합치거나 `Dialect`, `screen_record`로 보낸다 | 48 | 있음. 자리마다 세 AI로 확인 | Discord 3번 묶음과 5-2 뒤 |
| 6 | Antigravity 연결 스위치 없애기 | 12 | 꺼 둔 설치본이 켜진다 | 사용자가 정한 뒤 |
| 7 | 물음에 답하기의 남은 이름 조건: C/questions/prompt.rs:278, 432. 물음을 읽는 쪽이고 답을 보내는 쪽에는 이름 조건이 없다 | 2 | 없음 | Discord 4번 묶음 뒤 |
| 8 | 일반 대화 파일에 남은 진짜 차이를 터미널 구현, `Dialect`, 기능표로 옮긴다 | 39 | 없음 | 5-3 뒤 |

- `AgentConnection`을 만드는 일은 없어졌다. 조각 5는 이름 조건만 걷는다. 5-1, 5-2, 5-3은 따로 합칠 수 있다.
- 조각마다 줄 수를 재고, 5의 어느 조각이든 제품 코드가 순증이면 멈추고 다시 본다.
- 기능표 77 가운데 32는 남긴다. 표 자체이거나 값이 아니라 서로 다른 읽기 코드다.

### 5-2에서 사용자가 겪는 변화
- 지금 Antigravity는 답하는 중에 **먼저 기다리던 글부터** 차례로 끼워 넣고 새 글을 잇는다. Claude와 Codex는 기다리는 글이 하나라도 있으면 새 글도 대기열로 보낸다(acp_steer.rs:117). 세 AI 모두 앞의 규칙을 쓴다.
- `DISPATCH:`로 시작하는 글은 세 AI 모두 끼워 넣지 않고 따로 시작한다. 지금은 Antigravity만 그렇다. Claude와 Codex로 위임한 일이 끝까지 가는지 실측한다.
- Claude와 Codex도 대기 글을 살피기 전에 올린 파일을 준비한다. 대기 글 때문에 못 끼우면 그 준비는 버려진다. 지금 Antigravity와 같다.
- 확인할 시나리오: 대기 글 둘이 있는 상태에서 새 글을 보낸다. 셋이 순서대로 한 번씩 들어간다. 끼운 뒤 바로 멈추면 못 읽은 글이 대기열로 한 번만 돌아온다. 화면으로 띄운 Antigravity에 글을 끼우고 서버를 다시 켜면 그 글이 두 번 가지 않는다.

### 열린 PR과 겹치는 파일
2027-01-01에 PR 파일 목록을 직접 봤다. 조각을 시작할 때 다시 본다.
| PR | 상태 | 겹치는 파일 | 기다리는 조각 |
|---|---|---|---|
| #13248 | 합쳐짐 | C/recovery/boot/owner_execution.rs | 없음 |
| #13254 (#13110) | 열림 | C/models.rs, D/commands/model_ui.rs, D/commands/help.rs | 4 |
| #13257 (#13110) | 열림 | C/models/auto.rs, C/models.rs, S/provider_usage/pressure.rs | 2, 4 |
| #13251 (#13246) | 열림 | acp_input.rs, prepared.rs, S/imsg_reply/agy_input.rs | 5-2, 5-3 |
| #13236 (#13203) | 열림 | C/answer/agy/의 producer.rs, recovery.rs, live.rs, replay.rs, autonomous.rs | 3, 5-1, 5-3 |
| #13256 | 합쳐짐 | D/session_choice.rs의 접수와 전달을 C/questions/로 옮김 | 없음 |

### Discord 묶음과 겹치는 파일
늘 Discord가 먼저다.
- **2번 묶음: 24파일.** C/actions/control.rs, control/clear_teardown.rs, actions/provider_settings.rs, answer/agy/projection.rs, answer/agy/recovery_ports.rs, handoff.rs, input/start/headless_turn.rs, headless_turn/entrypoints.rs, input/start/intake_turn.rs, models/auto.rs, queue/input_owner/delay_notice.rs, recovery/boot/queued.rs, session/adopt.rs, session/adopt/binding.rs, state/parts.rs, status/thread_turn.rs, status/turn_deliver/prepared.rs, terminal.rs, watch/activity/unbound.rs, D/answer_host.rs, D/catch_up.rs, D/connect.rs, D/connect/spawns.rs, D/session_choice.rs.
  - 리뷰는 다섯 파일이 0개라 19파일이라고 했지만 모두 제품 코드에 조건이 있다: control.rs:184, intake_turn.rs:524와 1098, queued.rs:144, parts.rs:663, D/connect.rs:220. 그래서 24파일을 그대로 둔다. 조건 수는 세는 법에 따라 다르다(앞 설계 51, 리뷰 50, 내가 넓게 세면 59).
- **3번 묶음**: C/input/start/intake_turn.rs. 5-3이 뒤따른다.
- **4번 묶음**: D/session_choice.rs. 조각 7이 고칠 두 줄은 #13256으로 C/questions/prompt.rs에 옮겨졌다. 묶음이 그 파일도 고치는지 시작할 때 본다.
- **5번, 6번 묶음**: 대상 파일 목록을 보지 못했다.

---

## 다른 절의 표에서 고칠 줄 (P2)
| 자리 | 고친 글 |
|---|---|
| 1절 갈래 표 | C/answer/agy/projection.rs:187, 208은 "연결 방식"의 대표에서 빼고 "터미널을 쓸 수 있는 AI인가"로 옮긴다(22→25, 221 포함). "구조화된 연결 안에서 Antigravity만 따로 감"은 67→64다. 대표 자리는 C/input/busy_send/acp_steer.rs:117로 바꾼다 |
| 1절 "오늘 나가는 수리" | 위 "열린 PR" 표로 바꾼다 |
| 3절 이름 | 메신저의 최종 이름은 묶음이 끝난 뒤의 것이다. 지금 `RuntimePorts`의 이름은 `outbound`, `deliver_card`, `typing`이고(C/state/parts.rs:219, 225, 235) 2번 묶음 동안은 이 이름을 읽는다. 대응은 `outbound`, `deliver_card` → `deliver`, `typing` → `working`이고 `draw_card`는 4번 묶음에서 새로 생긴다(이름의 뜻과 리뷰의 글로 맞춘 것). 안쪽 연결에는 표가 없으므로 이름이 부딪힐 곳도 없다 |
| 10절 1번 고칠 글 | "대화 처리 코드가 AI에게 글 보내기, 끼워 넣기, 멈추기, 물음에 답하기, 끝내기를 시킬 때 들어가는 함수는 2절 표에 적힌 것뿐이다(코드 확인). 켜져 있는 터미널에 모델, 추론 강도, `/compact`를 바로 넣는 일은 터미널 구현에 둔다." `/compact`의 자리는 C/actions/tui_passthrough/compact.rs:61이다 |
| 10절 2번 | 구현이 둘뿐인 것은 그대로 맞다. "공통 인터페이스"는 표가 아니라 2절의 함수들이라고 읽는다 |

**첫 조각을 맡은 쪽에 알릴 것** (8절은 고치지 않았다): `use ProviderKind::{Antigravity, Claude, Codex};`로 가져온 뒤 맨 이름으로 쓰면 `ProviderKind::이름`을 세는 검사에 안 잡힌다. 지금 C/queue/input_owner/drive.rs:866과 S/agents/input_result.rs:86이 그렇다.

---

## 지적마다 답
| 지적 | 판정 | 한 일 |
|---|---|---|
| P1-1 `connection_for`가 세 경로에서 오동작 | 맞음 | 고침. 함수를 없앴다. 시작은 1454의 네 조건, 나머지는 증거로 가른다 |
| P1-2 `TERMINAL.end`가 읽기 함수 | 맞음 | 고침. `end_target`을 그대로 쓴다. 리뷰가 낸 `EndInput` 형은 지금 인자로 충분해 만들지 않는다 |
| P1-3 `stop`, `answer` 시그니처 불일치 | 맞음 | 고침. 지금 시그니처를 그대로 쓴다. 대화 지우기는 이 길에서 뺐고, 답하기는 #13256이 만든 `deliver`를 그대로 쓴다 |
| P1-4 `send`, `steer`의 경계 불일치 | 맞음 | 고침. 시작은 `launch` 그대로, 끼워 넣기는 자리 확인과 넣기를 나눈 지금 모양에서 이름 조건만 걷는다 |
| P2-5 PR 검사 규칙 미명시 | 이번 범위 아님 | 안 고침. 첫 조각은 이미 시작했다. 새로 본 빈틈 하나만 위에 적었다 |
| P2-6 진행 중인 PR과 묶음 목록 | 절반 맞음 | PR 표를 고쳤다. #13248과 #13256은 그사이 합쳐졌다. 2번 묶음 19파일은 틀려서 24파일을 둔다 |
| P2-7 `/compact`와 메신저 이름 | 맞음 | 표를 고침. 메신저의 최종 이름은 이 저장소에 없어 확인하지 못했다 |
| P2-8 `projection.rs`, `StreamMessage`, 허브 경고 | 앞의 둘 맞음 | 갈래를 옮기고 `StreamMessage` 축소를 뺐다. 허브 경고는 첫 조각 일이라 안 고침 |
| 6절 대안 | 받아들임 | 더 줄였다. 새 파일과 `ConnectionKind`도 만들지 않는다 |

## 확인하지 못한 것
- 바꾼 모양은 `cargo check`까지만 봤다. 동작은 시험으로 보지 않았다.
- 5-3의 48곳은 자리마다 판정하지 않았다. 앞 설계가 67곳의 목록을 남기지 않아 48은 뺄셈으로 나온 수다.
- 2번~6번 묶음의 지시서는 이 저장소에 없다. 묶음의 범위는 앞 설계와 리뷰의 글을 따랐다.
