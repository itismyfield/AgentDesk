# Claude 백그라운드 Agent를 시작한 부모 턴의 정산 (#8691)

## 운영 사례와 재현

원창-cc에서 턴 A는 02:13:51Z에 비동기 `Agent` 실행을 시작했고, 부모 JSONL에는 `end_turn`, `stop_hook_summary`, `turn_duration`이 이어졌다. 02:13:56Z의 입력 B는 `busy_active_turn`으로 대기하기 시작했다. Herdr 판독에는 `screen=Idle`과 `busy_source_unavailable`이 함께 기록됐고, 02:14:35Z에야 inflight가 없어졌다. 02:15:12Z의 `queue-operation` enqueue/dequeue와 `<task-notification>`은 별도 턴을 열었다. [운영 기록과 제보](https://github.com/itismyfield/AgentDesk/issues/8691)

`src/services/discord/tmux_output_stream.rs:611`의 Stop 요약 후보는 레거시 watcher 판정이다. native 입력은 `src/services/discord/turn_finalizer/reconcile.rs:35`에서 일반 backstop의 정산 대상에서 제외된다. `src/services/tui_o/writer/rotation/owe.rs:690`에서 부모 소스의 native 증거를 제안하고 `src/services/discord/turn_finalizer/native_supply.rs:482`에서 해당 입력의 정산을 승인해야 inflight와 mailbox를 해제한다. 그전에는 `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:49`에서 `Busy` 소스에만 주입을 허용하므로 이미 `Idle`인 화면에서 B가 대기한다.

재현은 해당 순서에 비동기 시작 확인용 `tool_result`와 함께 전달되는 텍스트 블록을 넣는다. 수정 전 `src/services/tui_o/writer/input_facts/native.rs:41`이 이 혼합 행을 사람 프롬프트로 분류했고, `src/services/tui_o/writer/input_facts/native/projection/fold.rs:113`이 부모 입력에 foreign-prompt barrier를 세웠다. GCP 재현에서 닫힘 행을 읽은 뒤에도 정산 원장에 `Executed`가 없었다. 제보에는 시작 확인 문구와 시각만 있어 운영 transcript의 혼합 블록 여부는 아직 확인되지 않았다.

## 정산 신호

같은 부모 소스에서 해당 입력이 속한 턴에 이어지는 기존 transcript 종료 근거를 사용한다. `end_turn`은 부모 답문이 끝난 위치를 보여 주고, `stop_hook_summary`와 `turn_duration`은 native 투영의 기존 닫힘 행이다. 도구 결과의 보조 텍스트가 새 사람 입력으로 계산되는 경우를 막고 기존 source·membership·ticket 확인과 native cleanup을 거친다. B는 cleanup의 `QueueEligible`로 진행한다. 백그라운드 자식의 수명은 `background_agent_pending` 표시에서 다루며, 나중에 도착한 작업 알림은 자기 응답을 중계하고 부모 입력의 정산을 재발행하지 않는다.

## #8512 수리와의 경계

`origin/lane/i8512-ju`의 `9f876774399fd8ac5359d5587af02eeaa96b36c8`는 완료 응답 뒤의 요약·지속 시간과 세션 메타데이터를 `claude_meta::completed_tail`에서 판독하고, start-wait의 미확인 판독 기한을 다룬다. 이 레인은 부모 소스의 native 투영과 그 정산이 내보내는 대기열 재개를 다룬다. Herdr busy/readiness의 `observe_running`, `herdr/observation.rs`, `readiness/evidence.rs`는 #8512 판독 경로를 따른다. ✅ 반응 쓰기 소유권은 #8666의 범위다.
