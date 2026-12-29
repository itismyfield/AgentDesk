# 전환 중 받은 두 글

[전환 조건](../../design/i8834-official-protocol-relay.design.md#105-대화-파일과-전환)과 [차트](ModeInputs.chart.mmd)를 함께 본다. 전환이 확정되기 전에 열기 작업에서 오류가 나면 열지 못했다고 답한다. 시간이 지나도 열기 작업이 끝나지 않으면 아직 열리지 않았다고 답한다.

## 진입점과 전이 전수표

경로는 `src/services/discord/`를 기준으로 한다. 한 채널 또는 스레드에서 전환 명령을 승인한 때부터 아직 이전 턴에 제출하지 않은 두 글을 추적한다. 전환 직전에 도착해 아직 허가를 기다리는 글도 첫 번째 글이 될 수 있다.

| 상태와 사건 | 효과와 다음 상태 | 코드 |
|---|---|---|
| Init · 명령 확인 | 슬래시 명령과 시험 서버의 텍스트 명령은 같은 경로로 들어온다. 전환 명령은 이전 턴으로의 전달을 막고 조회는 현재 상태를 읽는다. | `commands/tuimode.rs:35–92,118–134,189–214`, `commands/text_commands.rs:174–190`, `queue_io/input_owner/restart_gate.rs:90–107` |
| Accept · 명령 확인 중 도착 | 접수와 실제 제출 모두에서 전환을 확인하고 새 글을 대기시킨다. | `router/intake_gate/busy_inject/acp_steer.rs:40–62`, `grant_fence.rs:43–50` |
| Switch · 전환 시작과 Accept · 열기 중 도착 | 잠금 표시를 유지하고 맨 앞 글도 넘기지 않는다. | `commands/restart/channel.rs:313–342`, `router/message_handler/provider_dispatch/owner_input.rs:184–197` |
| Resolve · 명령 거절 | 전달 제한을 해제하고 이전 방식에서 대기열을 깨운다. | `commands/tuimode.rs:201–214`, `queue_io/input_owner/restart_gate.rs:131–150` |
| 열기 중 이전 화면의 종료 | 공식 방식으로 전환하는 동안 같은 호스트에서 이전 화면의 종료가 늦게 알려져도 열기 상태를 유지한다. | `../session_host/hosted_turn_launch.rs:589–605`, `../session_host/thread_host.rs:56–63` |
| 열기 · 채널 식별 | Claude와 Codex는 별도 이름을 받지 않은 새 스레드를 부모 이름과 스레드 번호로 식별한다. 이미 저장한 키는 채널 번호로 조회한다. | `router/message_handler/headless_turn.rs:105–141,221–231,358–397`, `router/message_handler/headless_turn/entrypoints.rs:162–210`, `router/message_handler/intake_turn.rs:787–805`, `session_locator.rs:197–216` |
| Resolve · 열기 성공 및 모드 확정 | 공식 대화가 준비됐거나 새 화면이 해당 호스트에 도착하면 전환을 확정한다. 열기 작업도 성공하고 현재 방식이 목표와 같아야 바꿨다고 답한다. | `agy_delivery/projection.rs:169–187`, `../session_host/hosted_turn_launch.rs:589–605`, `../runtime_store/channel_prefs.rs:166–182`, `../session_host/terminal_switch.rs:186–207,357–384` |
| Resolve · 열기 실패 및 전환 취소 | 열기 작업이 오류로 끝나면 열지 못했다고 답한다. 열리지 않은 공식 세션의 전환이 취소되면 이전 방식을 조회할 수 있다. 전환 담당 작업이 끝날 때 대기열을 깨운다. | `commands/tuimode.rs:153–186`, `official_range.rs:203–217`, `commands/restart/hosted.rs:116–151,300–305`, `../session_host/terminal_switch.rs:186–207` |
| 판정 보류 | 열기 작업이 시간 제한을 넘거나 아직 전환 중이면 완료를 알리지 않는다. 미결 전환은 조회에서 구별한다. 이때는 Resolve 전이다. | `../session_host/terminal_switch.rs:186–207`, `commands/tuimode.rs:118–134` |
| Accept · 판정 뒤 도착 | 대기열 뒤에 붙는다. | `router/intake_gate/gate.rs:17–70` |
| Handoff · 전달 | 확정된 방식으로 맨 앞 글을 한 번 넘긴다. | `router/message_handler/provider_dispatch/owner_input.rs:241–293` |
| Start · 실행과 Finish · 완료 | 전달된 글의 결과를 기록한다. 남은 글이 있으면 다음 글로 돌아가고 두 글이 끝나면 종료한다. | `router/message_handler/provider_dispatch/owner_input/acp_input.rs:26–106`, `router/message_handler/intake_turn/owned_busy.rs:37–83` |
| Done · 종료 | 두 글 모두 완료된 상태를 유지한다. | `ModeInputs.tla:26–27` |

## 검사

`the_interrupted_screen_leaves_both_followups_to_the_official_session`은 이전 화면이 늦게 종료될 때 두 글이 공식 방식으로 순서대로 한 번씩 넘어가는지 검사한다. 이전 화면의 종료는 모델의 `Resolve`를 일으키지 않는다.

| 구성 | 상태 / 전이 | 이전 턴 합류 금지 · 총수 보존 · 순서 | 교착 없음 | 두 글 완료 |
|---|---|---|---|---|
| `before.cfg` | 45 / 65 | 세 규칙 모두 위반 | 통과 | 위반 |
| `ModeInputs.cfg` | 30 / 46 | 세 규칙 모두 통과 | 통과 | 통과 |

수정 전에는 명령 확인 중 첫 글이 이전 턴으로 넘어가는 한 단계에서 합류 금지와 총수 보존이 깨진다. 이어 전환으로 이전 턴을 중단하면 둘째 글만 완료될 수 있다. 수정 후 차트의 12개 상태와 18개 화살표에는 같은 이름의 상태 안에서 입력 개수만 바뀌는 전이와 종료 상태 유지 등 14개 전이가 생략됐다.

모델은 두 입력의 순서가 정해지고, 방식 결정이 끝나며, 진행 가능한 단계가 결국 실행되고 넘긴 글에 각각 답이 온다고 가정한다. 판정 뒤의 새 합류, 이미 제출된 글의 재전송, 프로세스 교체, 외부 모델의 무응답은 다루지 않는다. 실제 접수·중복 판정은 `registered_bot_steers_active_acp_turn_without_queue_or_duplicate_delivery_pg`, 전달 보류는 `official_first_input_after_boot_has_no_tui_effect_pg`, 열기 실패는 `switch_interrupts_answer_and_keeps_two_waiting_inputs`에서 확인한다.

이 디렉터리에서 다음 명령으로 두 구성을 각각 빈 경로에 출력한다. 첫 명령은 반례를 찾아 종료 코드 1을 돌려준다.

```sh
~/.codex/skills/statechart/scripts/statechart ModeInputs.tla --config before.cfg --view ModeInputs.view.mjs --out "$(mktemp -d)"
~/.codex/skills/statechart/scripts/statechart ModeInputs.tla --config ModeInputs.cfg --view ModeInputs.view.mjs --out "$(mktemp -d)"
```
