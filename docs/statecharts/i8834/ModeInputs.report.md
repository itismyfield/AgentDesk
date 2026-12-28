# 전환 중과 거절 뒤 받은 두 글

기존 전환 보호의 기준은 `65ce8698b9d3db4c13f1311c1ee4178dd22724a3`, 수리는 `fc27d9d536fe8475c027a865dc150407211aad22`이다. 이번 순서 판정의 기준은 `6448798432f08a51389cacf9c6ec90b09a8bb932`다. [전환 조건](../../design/i8834-official-protocol-relay.design.md#105-대화-파일과-전환)과 [차트](ModeInputs.chart.mmd)를 함께 본다.

## 진입점과 전이 전수표

경로는 `src/services/discord/` 기준이다. 같은 채널 또는 스레드에서 먼저 접수된, 합류할 수 있었던 두 사람 글을 추적한다. 전환 거절 뒤에도 이전 답변이 실행 중일 수 있고, 앞 글이 대기열에 확정 저장된 뒤 다음 합류를 판정하는 경우를 포함한다.

| 상태와 사건 | 효과와 다음 상태 | 코드 |
|---|---|---|
| 명령 확인 | 권한 확인 후 전환 전달을 막는다. 인자 없는 조회는 제외한다. | `commands/tuimode.rs:32–49`, `queue_io/input_owner/restart_gate.rs:90–109` |
| Accept: 확인·열기 중 도착 | 이전 수리의 전달 제한 아래 새 글을 대기시킨다. | `router/intake_gate/busy_inject/acp_steer.rs:55–69`, `grant_fence.rs:43–50` |
| Switch: 전환 시작 | 이전 턴을 더 이상 사용할 수 없도록 전환 중 보호를 유지한다. | `commands/restart/channel.rs:313–335`, `router/intake_gate.rs:655–662`, `router/message_handler/provider_dispatch/owner_input.rs:184–197` |
| Resolve: 확인 거절 | 전환 제한을 해제하고 이전 방식 대기열을 깨운다. 이전 답변은 계속 실행될 수 있다. | `commands/tuimode.rs:148–171`, `queue_io/input_owner/restart_gate.rs:131–150` |
| Resolve: 열기 성공 또는 실패 | 성공하면 새 방식, 실패하면 이전 방식. 이미 대기 중인 글의 순서를 지킨다. | `commands/restart/hosted.rs:116–149,293–301`, `official_range.rs:203–217` |
| Accept: 판정 뒤 도착 | 이전 답변이 아직 실행 중이고 앞에 확인된 사람 글이 저장돼 있으면 이번 글의 새 합류만 거절한다. 앞 글이 없으면 기존 합류 가능 경로를 사용한다. 이미 소유한 글의 재전달은 기존 판정을 유지한다. | `queue_io/waiting_inputs.rs:66–113`, `router/intake_gate/busy_inject/acp_steer.rs:48–69`, `src/services/agy_acp/steering.rs:43–59` |
| UnreadableQueue: 대기열 판독 실패 | 새 합류를 허가하지 않는다. 호명한 글은 기존 접수와 대기열 처리 경로로 반환한다. | `router/intake_gate/busy_inject/acp_steer.rs:48–69` |
| OldEnds: 이전 턴 종료 | 이전 턴에 이미 합류한 글은 이전 턴에서 완료된다. 앞에 남은 글은 기존 대기열에서 시작한다. | `router/message_handler/provider_dispatch/owner_input/acp_input.rs:28–46`, `router/message_handler/intake_turn/owned_busy.rs:36–81` |
| Handoff: 대기열 맨 앞 전달 | 확정된 방식으로 맨 앞 글을 한 번 넘긴다. | `router/message_handler/provider_dispatch/owner_input.rs:241–293` |
| Start·Finish: 실행 및 완료 | 전달된 글의 결과를 기록한다. 나머지는 대기열 순서를 따른다. | `router/message_handler/provider_dispatch/owner_input/acp_input.rs:28–47`, `router/message_handler/intake_turn/owned_busy.rs:36–81` |
| Done: 종료 | 두 글 모두 완료된 상태를 유지한다. | `ModeInputs.tla` |

## 세 진입점

| 진입점 | 신규 합류에 앞 글을 반영하는 위치 | 대기 경로 |
|---|---|---|
| Discord | `router/intake_gate.rs:645–658` → `busy_inject/acp_steer.rs:7–29,72–94` → `offer_seat:40–69` | 기존 입력 순서와 대기열 처리 |
| HTTP | `router/message_handler/headless_turn/replay_start.rs:43–80` → `offer_body` → `offer_seat` | 기존 `SteeringOffer::Queue` 및 `replay_start.rs:95–119` |
| iMessage | `health/turn_deliver/prepared.rs:174–205`의 정확한 기존 승인 출처 → `offer_seat` | `SteeringOffer::Queue`이면 기존 `deliver_with_ports` |

## 검사

TLC JAR가 실행 환경에 없고 외부 다운로드와 Rust 실행은 하지 않았다. 아래 결과는 TLA+와 동일한 초기 상태·전이·종료 조건의 Python 유한 전수 탐색 실제 결과다. TLC 수치 또는 Rust 시험 결과가 아니다. 노드 간 비정지 순환과 두 답 완료 전의 막힌 상태도 확인했다.

| 구성 | 고유 상태 / 이름 붙은 전이 / 고유 상태쌍 | 순서 | 전환 보호 · 총수 보존 · 각 글 한 번 | 막힌 상태 · 미완료 종료 · 비정지 순환 |
|---|---|---|---|---|
| `before.cfg` Ordered=FALSE | 43 / 70 / 70 | 위반 | 통과 | 0 / 0 / 없음 |
| `ModeInputs.cfg` Ordered=TRUE | 39 / 69 / 68 | 통과 | 통과 | 0 / 0 / 없음 |

수정 전 최단 반례는 ① 명령 확인 중 A 대기 ② 확인 거절, 이전 답 계속 ③ B 이전 답에 합류 ④ 이전 답 완료(완료 목록은 B만, A는 대기)다. `InOrder`가 깨진다. 수정 뒤 동일 분기에서 B도 대기하며, 종료 뒤 A부터 전달한다. 앞 글이 없을 때의 합류와 읽기 실패의 대기 전이를 함께 탐색했다. 차트의 18개 상태 이름과 33개 화살표는 수정 후 39개 고유 모델 상태의 유한 탐색 결과를 `ModeInputs.view.mjs`로 축약한 것이다.

기존 `registered_bot_steers_active_acp_turn_without_queue_or_duplicate_delivery_pg`의 `steer_bot` 픽스처에서 전환 중 거절한 A를 실제 제품 대기열에 넣은 뒤, B가 합류되지 않고 기존 합류한 글은 합류로 판정됨을 검사하도록 확장했다. 기존 합류·대기열 불변 단언도 그대로 두며, 추가 A는 제품 취소 경로로 정산한다. Rust RED/GREEN, TLC 및 배포 실기 결과는 미검증이다. `busy_http_start_with_source_steers_once_past_two_queued_inputs_pg`의 기대값은 변경하지 않았다.

## 모델의 범위

모델은 같은 채널의 확인된 두 사람 글, 이미 저장된 앞 글, 현재 이전 답변의 완료와 공정한 진행을 가정한다. 저장 처리 중 아직 owner mailbox에 들어가지 않은 글, 읽기와 실제 합류 허가 사이에 새로 저장되는 글, 다른 시스템의 임의 무응답은 추적하지 않는다. `intake_gate.rs:657–658` 순서 대기를 앞당기면 첨부와 평소 합류 지연에 영향을 줄 수 있어 옮기지 않았다. 대기 입력의 판정은 실제 Discord 출처 확인 또는 승인된 iMessage 출처를 사용하며, HTTP 대기열의 일반 시작과 자동화는 현재 저장 출처만으로 구별할 수 없다. 이미 합류한 글 재전송, P2-3의 붙여넣기 경계, 호스트 교체도 모델 밖이다.

P2-3: 대기열 handoff는 `owned_busy.rs:49,71–79`의 잠금과 `commands/restart/channel.rs:148–151`의 잠금이 같은 채널에서 직렬화된다. 실시간 화면 합류는 그 잠금을 직접 쓰지 않고 `grant_fence.rs:47`과 전환 모드의 `restart_gate.rs:91`이 허가 경계를 공유한다. 제공자의 화면 판정부터 입력까지가 원자적임을 이 근거로 단정할 수 없어 변경하지 않았다.

P2-5: `restart_gate.rs:7–12,38–61,90–109`의 활성 기록은 채널과 모드·시각만 보관하고 요청 ID를 보관하지 않는다. 이미 완료한 요청은 구분할 수 있지만 실행 중인 동일 요청과 다른 요청을 분리할 수 없다. 다른 요청에 즉시 바쁨을 반환하면서 동일 요청의 완료 대기를 유지하는 근거가 부족하므로 기존 판정을 변경하지 않았다.

TLC를 이용할 수 있는 환경에서는 아래 두 구성을 각각 빈 출력 경로에서 독립적으로 실행한다.

```sh
~/.codex/skills/statechart/scripts/statechart ModeInputs.tla --config before.cfg --view ModeInputs.view.mjs --out "$(mktemp -d)"
~/.codex/skills/statechart/scripts/statechart ModeInputs.tla --config ModeInputs.cfg --view ModeInputs.view.mjs --out "$(mktemp -d)"
```
