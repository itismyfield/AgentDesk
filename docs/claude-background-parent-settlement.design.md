# Claude 백그라운드 Agent를 시작한 부모 턴의 정산 (#8691)

## 운영 사례와 재현

사용자 Claude 채널에서 턴 A는 02:13:51Z에 비동기 `Agent` 실행을 시작했고, 부모 JSONL에는 `end_turn`, `stop_hook_summary`, `turn_duration`이 이어졌다. 02:13:56Z의 입력 B는 `busy_active_turn`으로 대기하기 시작했다. Herdr 판독에는 `screen=Idle`과 `busy_source_unavailable`이 함께 기록됐고, 02:14:35Z에야 inflight가 없어졌다. 02:15:12Z의 `queue-operation` enqueue/dequeue와 `<task-notification>`은 별도 턴을 열었다. [운영 기록과 제보](https://github.com/itismyfield/AgentDesk/issues/8691)

`src/services/discord/tmux_output_stream.rs:611`의 Stop 요약 후보는 레거시 watcher 판정이다. native 입력은 `src/services/discord/turn_finalizer/reconcile.rs:35`에서 일반 backstop의 정산 대상에서 제외된다. `src/services/tui_o/writer/rotation/owe.rs:690`에서 부모 소스의 native 증거를 제안하고 `src/services/discord/turn_finalizer/native_supply.rs:482`에서 해당 입력의 정산을 승인해야 inflight와 mailbox를 해제한다. 그전에는 `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:49`에서 `Busy` 소스에만 주입을 허용하므로 이미 `Idle`인 화면에서 B가 대기한다.

운영 관측에서 지연된 비동기 Agent 턴과 정상 대조의 시작 확인은 모두 최상위 `tool_result` 한 블록이었다. 정상 대조의 inflight는 종료 기록 뒤 1.9초에, 지연 사례 세 건은 34.3~43.0초에 해제됐다. 지연 사례 중 한 건은 비동기 Agent 호출이 없었다. 같은 행 모양을 기준 코드로 읽은 GCP 대조 시험 `i8691-pure-control`은 첫 native 정산 poll에서 `Executed`와 `QueueEligible`을 냈다. 운영 원인은 미확정이다. [운영 관측 요약](https://github.com/itismyfield/AgentDesk/issues/8691)

## 정산 신호

같은 부모 소스에서 해당 입력이 속한 턴에 이어지는 기존 transcript 종료 근거를 사용한다. `end_turn`은 부모 답문이 끝난 위치를 보여 주고, `stop_hook_summary`와 `turn_duration`은 native 투영의 기존 닫힘 행이다. 기존 source·membership·ticket 확인을 통과한 부모 정산은 `QueueEligible`을 발행한다. 백그라운드 자식의 수명은 `background_agent_pending` 표시에서 다루며, 나중에 도착한 작업 알림은 자기 응답을 중계한다. 부모 입력의 정산은 한 번이다.

## #8512 수리와의 경계

`origin/lane/i8512-ju`의 `9f876774399fd8ac5359d5587af02eeaa96b36c8`는 완료 응답 뒤의 요약·지속 시간과 세션 메타데이터를 `claude_meta::completed_tail`에서 판독하고, start-wait의 미확인 판독 기한을 다룬다. 이 레인은 부모 소스의 native 투영과 그 정산이 내보내는 대기열 재개를 다룬다. Herdr busy/readiness의 `observe_running`, `herdr/observation.rs`, `readiness/evidence.rs`는 #8512 판독 경로를 따른다. ✅ 반응 쓰기 소유권은 #8666의 범위다.

## 배포 후 확인

배포 뒤 Herdr Claude 채널에서 다음 비동기 Agent 실행을 관측한다. 부모 답문이 끝난 뒤 2초 이내에 B를 보낸 사례에서 A·B 메시지 ID와 transcript 종료 시각을 기록한다. 합격 기준은 부모의 `turn_duration` 기록 후 2초 안에 A의 inflight 해제, B에 해당하는 provider 수신 또는 다음 턴 입력 귀속 1회, B에 대한 `busy_source_unavailable` 및 ⏳ 안내 0건, A의 ✅ 추가 1회와 제거 0건이다. B가 A 해제 전에 도착한 사례에서는 B 도착 → A 해제 → B 수신을 확인한다. 자식이 완료되면 그 알림의 응답도 관측하고 A·B의 반응 및 답 앵커에 알림이 귀속되지 않았는지 확인한다.

### 정산 타이밍 로그

INFO 이벤트 `claude_native_settlement_timing`은 완료된 live Claude primary `Executed` 정산마다 한 줄이다. `channel_id`와 `turn_id`로 A를 찾는다. 단계별 `*_ms`는 관측한 첫 단계 기준의 단조 시계 경과값이다. 로그 시각에서 `total_ms`를 빼면 첫 단계의 시각을 추정할 수 있다. `None`은 해당 프로세스가 그 단계를 관측하지 않았음을 뜻한다. 원시 EOF 복구는 닫힘 증거가 writer에 처음 제시된 시각을 기록한다.

- 부모 transcript의 종료 기록과 `closed_ms` 사이가 길면 writer의 부모 transcript 읽기·캡처 지연을 본다. `membership_ms` 또는 `closed_ms` 뒤 `evidence_ready_ms`까지 길면 native membership·닫힘 귀속과 receipt 대기를 본다.
- `evidence_ready_ms`부터 `first_executed_offer_ms`, `result_saved_ms`까지 길면 offer 생성, 검증 또는 결과 저장 구간을 본다.
- `result_saved_ms` 뒤에는 `mailbox_released_ms`, `inflight_cas_ms`, `queue_eligible_ms`를 비교한다. CAS의 최종 성공 여부와 `detail.reason`은 `inflight_cas_succeeded`, `inflight_cas_reason`이며, 재시도에서 앞선 실패는 `first_inflight_cas_failure_ms`와 `first_inflight_cas_failure_reason`에 남는다.

타이밍 로그가 없는 재발도 표본에 넣는다. 해당 턴의 native receipt·offer 보류 사유와 inflight 제거를 찾는다. 타이밍 로그 부재만으로 증거가 생성되지 않았다고 판정할 수 없다. `inflight_cas_reason=not_found`이면 CAS 관측 시각과 실제 제거 시각을 분리하고 제거 로그로 후자를 확인한다.
