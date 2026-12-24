# Claude 공용 준비 대기 만료 · #8081

기준 코드 `29c34199f8ea0ade1ef68ee411b533c44ef8a2f5` · 수정 코드 `a83f72d531b5268705dbd01301beb7108efcc823`

[ClaudeReadiness](ClaudeReadiness.tla#L594)는 같은 실행의 완료 전사에 메타데이터가 추가되어 짧은 대기 창을 여는 경우를 모델링한다. 수정 전에는 좁은 pane에 남은 오래된 footer가 선두를 계속 보류시켰다. 지금 코드는 화면을 읽지 않으므로 수정 전 갈래는 모델에서 지웠다. 수정 후에는 만료된 선두가 `Unproven(Refused)`로 정산된다. 뒤에 대기하던 입력은 새 준비 증거와 쓰기 조건을 충족한 뒤 한 번 실행된다. 실행 교체와 전사로 확인된 활성 턴은 그 대기의 보류 사유로 남는다. [InputPath](InputPath.tla#L534)는 공용 만료의 안전성과 선두 정산 진행성을 같은 대기열 규칙으로 검사한다.

모델은 첫 재평가와 최종 만료를 한 번의 짧은 창으로 표현한다. 3회 상한과 창을 여는 전사 변경은 Rust 회귀 시험에서 대조한다. 후속 입력의 준비 증거는 모델의 가정이며, 실제 전달 시간은 모델에 들어 있지 않다.

## TLC 수정 전후

`tla2tools` 1.7.4, `N = 2`. 두 설정 모두 안전성 5개와 진행성 1개를 실제로 검사했다.

| 설정 | 안전성 | 진행성 `ReadySharedExpiryReleasesFront` | 고유 상태 | TLC rc |
|---|---|---|---:|---:|
| [수정 전](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/docs/statecharts/input-single-path/InputPathReadySharedExpiryBefore.cfg)(지금은 삭제됨) | 통과 | 실패. 완료 전사 → 재평가 → 오래된 footer로 선두 보류 → 이후 상태 변화 없음 | 30 | 13 |
| [수정 후](InputPathReadySharedExpiryAfter.cfg) | 통과 | 통과. 선두가 거절로 정산되고 후속 입력은 조건이 갖춰지면 한 번 실행 | 56 | 0 |

기존 [Herdr 수정 전](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/docs/statecharts/input-single-path/InputPathReadyHerdrFooterBefore.cfg)은 `ReadyPendingEventuallySettles` 예상 위반을 재현했다. footer 갈래를 지운 뒤 남은 [Herdr 재실행 설정](InputPathReadyHerdrRelaunch.cfg)은 통과한다.

## 전이와 코드 좌표

아래 두 표는 #8081 수정 당시의 동작을 기록한다. #9284 이후에는 [tmux 제출](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs)과 [Herdr 후속 입력](../../../src/services/claude/herdr_turn/composer.rs)이 연결된 세션에서 `reserve_followup`으로 대상을 확인하고 턴 종료 증거를 기다리지 않는다.

| 전이 | 당시 코드 | 관찰 결과 |
|---|---|---|
| 창 열기 및 최종 만료 | [`wait::prepare`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/wait.rs#L80-L94), [`Watched::expired`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/watched.rs#L242-L258) | 첫 관찰 그대로인 idle은 `Retained`. 전사가 움직이면 `Requiet`. 이후 창이 조용하거나 상한에 닿으면 `Refused`. |
| 소스 교체 또는 스탬프 경합 | [`Watched::expired`의 소스 확인](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/watched.rs#L171-L201) | clear 증거, 실행, 시작 기록, 파일 정체성 및 길이를 검증한다. 교체는 `SourceMoved`, 읽기 중 변경은 `StampRace`. |
| 전사가 확인한 활성 턴 | [활성 턴 판정](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/watched.rs#L202-L221), [`current_stamp`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/watched.rs#L66-L77), [`warm_timeout`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/input/preparation_hold.rs#L106-L118) | 실행과 native ID가 맞는 활성 턴은 `ConfirmedTurn`. 증거는 현재 실행과 스탬프를 다시 확인한다. |
| continuation과 진행 중 작업 | [`Watched::expired`의 보류 판정](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/watched.rs#L223-L241), [`open_cause`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/watched.rs#L263) | continuation, 예약 및 compact가 열려 있으면 `Waits`. |
| 모달 또는 초안(#8081에서 삭제) | [`DialogWait::poll`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/dialog.rs#L29), [`before_paste`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/idle.rs#L38), [Herdr 화면 확인](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude/herdr_turn/composer.rs#L177) | 시작 대화상자는 준비 중에 관찰한다. 모달과 초안은 쓰기 전 관찰에서 보호한다. |
| 선두 정산 | [`warm_timeout`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/input/preparation_hold.rs#L96-L104), [`held`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/discord/queue_io/input_owner/effect.rs#L236) | owner는 `Unproven(Refused)`를 `Completion::Refused`로 정산한다. |

## 진입점 전수표

| 경로 | 당시 호출 | 만료기 진입 |
|---|---|---|
| 공용 준비, 세션에서 소스 결정 | [`wait_for_prompt_ready`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/input.rs#L347-L353) | [일반 마감](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/wait.rs#L84) |
| 공용 준비, 명시된 전사 | [`wait_for_prompt_ready_or_idle_transcript`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/input.rs#L355-L362) | [일반 마감](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/wait.rs#L84) |
| 공용 warm follow-up, owner 기한 | [관찰 전 확인](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/wait.rs#L70-L74) 및 [만료 시 확인](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/wait.rs#L81-L83) | [`at_owner_deadline`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/readiness/wait.rs#L29)에서 활성 턴 결과를 전달하고 그 외에는 owner 마감으로 정산 |
| Herdr 첫 키 | [첫 입력](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude/herdr_turn/first_input.rs#L349) → [`when_idle`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude/herdr_turn/composer.rs#L132) | [Herdr 만료 정산](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude/herdr_turn/composer.rs#L160) |

당시 [`wait_for_prompt_ready_inner`](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/input.rs#L390)가 `wait::prepare`를 호출했다. [일반 제출](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/input/submission.rs#L49)과 [Discord 스레드 intake](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/discord/router/message_handler/intake_turn.rs#L1523)는 세션 진입점을, [warm follow-up](https://github.com/itismyfield/AgentDesk/blob/a83f72d531b5268705dbd01301beb7108efcc823/src/services/claude_tui/hosting/warm_followup.rs#L248)은 전사 진입점을 사용했다.

| trait 메서드 | Herdr | hc | tmux |
|---|---|---|---|
| `InteractiveSessionHost::capture_screen` | 기존 모달·초안 관측 | 기존 모달·초안 관측 | 은퇴 대상 #8709 |

당시 세 호출 지점은 같은 `Watched::expired`를 사용했다. 이 함수에는 화면 관측과 호스트 분기가 없었다.
