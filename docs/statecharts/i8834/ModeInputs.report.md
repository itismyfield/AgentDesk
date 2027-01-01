# 전환 중 받은 두 글

[전환 조건](../../design/i8834-official-protocol-relay.design.md#105-대화-파일과-전환)과 [차트](ModeInputs.chart.mmd)를 함께 본다. 명령 응답과 조회는 전환 중인지 먼저 확인한다. 전환이 끝났으면 현재 방식으로 성공과 취소를 구분한다. 전환 작업의 반환 시각과 전환 확정 시각은 다를 수 있다.

## 진입점과 전이 전수표

경로는 `./`를 기준으로 한다. 한 채널 또는 스레드에서 전환 명령을 승인한 때부터 아직 이전 턴에 제출하지 않은 두 글을 추적한다. 전환 직전에 도착해 아직 허가를 기다리는 글도 첫 번째 글이 될 수 있다.

| 상태와 사건 | 효과와 다음 상태 | 코드 |
|---|---|---|
| Init · 명령 확인 | 슬래시 명령과 시험 서버의 텍스트 명령은 같은 경로로 들어온다. 전환 명령은 이전 턴으로의 전달을 막고 조회는 현재 상태를 읽는다. | `src/services/discord/commands/tuimode.rs:25–170,248–271,294–368`, `src/services/discord/commands/text_commands.rs:158–169`, `src/services/chat/queue/input_owner/restart_gate.rs:175–251` |
| Accept · 명령 확인 중 도착 | 접수와 실제 제출 모두에서 전환을 확인하고 새 글을 대기시킨다. | `src/services/chat/input/busy_send/acp_steer.rs:71–97`, `src/services/chat/stop/grant_fence.rs:43–50` |
| Switch · 전환 시작과 Accept · 열기 중 도착 | 잠금 표시를 유지하고 맨 앞 글도 넘기지 않는다. | `src/services/discord/commands/restart/channel.rs:136–178`, `src/services/session_host/terminal_switch.rs:266–293,485–507`, `src/services/chat/input/start/provider_dispatch/owner_input.rs:220–233` |
| Resolve · 명령 거절 | 전달 제한을 해제하고 이전 방식에서 대기열을 깨운다. | `src/services/discord/commands/tuimode.rs:131–134,164–167`, `src/services/chat/queue/input_owner/restart_gate.rs:351–385` |
| 열기 중 이전 화면의 종료 | 공식 방식으로 전환하는 동안 같은 호스트에서 이전 화면의 종료가 늦게 알려져도 열기 상태를 유지한다. | `src/services/session_host/hosted_turn_launch.rs:591–607`, `src/services/session_host/thread_host.rs:73–77` |
| 열기 · 채널 식별 | Claude와 Codex는 별도 이름을 받지 않은 새 스레드를 부모 이름과 스레드 번호로 식별한다. 부모가 캐시에 없으면 직접 조회한 뒤에만 번호로 대체한다. 이미 저장한 키는 채널 번호로 조회한다. | `src/services/chat/input/start/headless_turn.rs:121–158,252–262,401–438`, `src/services/chat/input/start/headless_turn/entrypoints.rs:168–228`, `src/services/chat/session/runtime/channel_routing.rs:387–411`, `src/services/chat/input/start/intake_turn.rs:857–884`, `src/services/chat/session/locator.rs:197–216` |
| Resolve · 열기 성공 및 모드 확정 | 공식 대화가 준비됐거나 새 화면이 해당 호스트에 도착하면 전환을 확정한다. 후속 확인이 실패하거나 늦어져도 이미 확정된 모드를 알린다. 이때 대화가 이어졌는지는 확인할 수 없다고 덧붙인다. | `src/services/chat/answer/agy/projection.rs:216–232`, `src/services/session_host/hosted_turn_launch.rs:591–607`, `src/services/runtime_store/channel_prefs.rs:238–253`, `src/services/session_host/terminal_switch.rs:278–291,544–578` |
| Resolve · 미개설 확인 및 전환 취소 | 대상이 없거나 종료됐으면 전환을 취소한다. 화면 모드의 이어가기 등록은 보존한다. 공식 세션이 살아 있으면 기존 교체 절차까지 성공해야 취소한다. 취소 뒤에는 열지 못한 방식과 다음 입력을 받을 방식을 알리며 재시도를 허용한다. | `src/services/discord/commands/tuimode.rs:282–292,325–360`, `src/services/chat/session/official_range.rs:223–241`, `src/services/chat/actions/restart_hosted.rs:113–148,300–305`, `src/services/session_host/terminal_switch.rs:278–291,544–578` |
| 열기 중 판정 보류 | 개설 여부를 알 수 없거나 취소가 실패해 전환이 남으면 열기 상태에 머문다. 확인 질문은 그대로 전달한다. 조회는 전환 중임을 알리고 같은 채널의 다른 전환은 거절한다. 대기열이 깨어나면 다음 입력이 열기를 이어 갈 수 있다. 모델의 Handoff는 방식이 결정된 뒤 실제로 글을 넘기는 단계다. | `src/services/session_host/terminal_switch.rs:278–291,371–390,544–547`, `src/services/discord/commands/tuimode.rs:248–271`, `src/services/session_host/surface_policy.rs:29–31,55–105`, `src/services/chat/queue/input_owner/restart_gate.rs:351–385` |
| 열기 중 재시작 | 전환을 저장한 노드의 새 프로세스가 전환을 되살리고 열기 상태에 머문다. 저장한 때부터 120초가 지나도 같은 전환이 남아 있으면 다음 글이 이어 간다고 한 번 알린다. 이미 알렸거나 그 전에 끝난 전환은 알리지 않는다. 상태는 바뀌지 않는다. | `src/bootstrap.rs:177`, `src/services/chat/recovery/boot/owner_execution.rs:108`, `src/services/session_host/terminal_switch.rs:43–115,286–290,497–505`, `src/services/runtime_store/channel_prefs.rs:137–158` |
| Accept · 판정 뒤 도착 | 대기열 뒤에 붙는다. | `src/services/discord/receive/gate.rs:18–59,111–134` |
| Handoff · 전달 | 확정된 방식으로 맨 앞 글을 한 번 넘긴다. | `src/services/chat/input/start/provider_dispatch/owner_input.rs:306–366` |
| Start · 실행과 Finish · 완료 | 전달된 글의 결과를 기록한다. 남은 글이 있으면 다음 글로 돌아가고 두 글이 끝나면 종료한다. | `src/services/chat/input/start/provider_dispatch/owner_input/acp_input.rs:34–217`, `src/services/chat/input/start/intake_turn/owned_busy.rs:40–91` |
| Done · 종료 | 두 글 모두 완료된 상태를 유지한다. | `ModeInputs.tla:26–27` |

## 검사

`the_interrupted_screen_leaves_both_followups_to_the_official_session`은 이전 화면이 늦게 종료될 때 두 글이 공식 방식으로 순서대로 한 번씩 넘어가는지 검사한다. 이전 화면의 종료는 모델의 `Resolve`를 일으키지 않는다.

| 구성 | 상태 / 전이 | 이전 턴 합류 금지 · 총수 보존 · 순서 | 교착 없음 | 두 글 완료 |
|---|---|---|---|---|
| `before.cfg` | 45 / 65 | 세 규칙 모두 위반 | 통과 | 위반 |
| `ModeInputs.cfg` | 30 / 46 | 세 규칙 모두 통과 | 통과 | 통과 |

수정 전에는 명령 확인 중 첫 글이 이전 턴으로 넘어가는 한 단계에서 합류 금지와 총수 보존이 깨진다. 이어 전환으로 이전 턴을 중단하면 둘째 글만 완료될 수 있다. 수정 후 차트의 12개 상태와 18개 화살표에는 같은 이름의 상태 안에서 입력 개수만 바뀌는 전이와 종료 상태 유지 등 14개 전이가 생략됐다.

모델은 두 입력의 순서가 정해지고, 방식 결정이 끝나며, 진행 가능한 단계가 결국 실행되고 넘긴 글에 각각 답이 온다고 가정한다. 판정 뒤의 새 합류, 이미 제출된 글의 재전송, 프로세스 교체, 외부 모델의 무응답은 다루지 않는다. 실제 접수·중복 판정은 `registered_bot_steers_active_acp_turn_without_queue_or_duplicate_delivery_pg`, 전달 보류는 `official_first_input_after_boot_has_no_tui_effect_pg`, 열기 실패는 `switch_interrupts_answer_and_keeps_two_waiting_inputs`, 재시작 뒤 안내는 `a_switch_restored_past_its_wait_is_told_once`에서 확인한다.

이 디렉터리에서 다음 명령으로 두 구성을 각각 빈 경로에 출력한다. 첫 명령은 반례를 찾아 종료 코드 1을 돌려준다.

```sh
~/.codex/skills/statechart/scripts/statechart ModeInputs.tla --config before.cfg --view ModeInputs.view.mjs --out "$(mktemp -d)"
~/.codex/skills/statechart/scripts/statechart ModeInputs.tla --config ModeInputs.cfg --view ModeInputs.view.mjs --out "$(mktemp -d)"
```
