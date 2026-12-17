# Claude 공용 준비 대기 만료 · #8081

기준 코드 `29c34199f8ea0ade1ef68ee411b533c44ef8a2f5` · 수정 코드 `a83f72d531b5268705dbd01301beb7108efcc823`

[ClaudeReadiness](ClaudeReadiness.tla#L594)는 같은 실행의 완료 전사에 메타데이터가 추가되어 짧은 대기 창을 여는 경우를 모델링한다. 좁은 pane의 오래된 footer는 두 모드에서 계속 남아 있다. 수정 후에는 만료된 선두가 `Unproven(Refused)`로 정산된다. 뒤에 대기하던 입력은 새 준비 증거와 쓰기 조건을 충족한 뒤 한 번 실행된다. 실행 교체와 전사로 확인된 활성 턴은 그 대기의 보류 사유로 남는다. 모달은 준비 증거가 있어도 입력을 가린다. [InputPath](InputPath.tla#L534)는 공용 만료의 안전성과 선두 정산 진행성을 같은 대기열 규칙으로 검사한다.

모델은 첫 재평가와 최종 만료를 한 번의 짧은 창으로 표현한다. 3회 상한과 창을 여는 전사 변경은 Rust 회귀 시험에서 대조한다. 후속 입력의 준비 증거와 모달 닫힘은 모델의 가정이며, 실제 전달 시간은 모델에 들어 있지 않다.

## TLC 수정 전후

`tla2tools` 1.7.4, `N = 2`. 두 설정 모두 안전성 5개와 진행성 1개를 실제로 검사했다.

| 설정 | 안전성 | 진행성 `ReadySharedExpiryReleasesFront` | 고유 상태 | TLC rc |
|---|---|---|---:|---:|
| [수정 전](InputPathReadySharedExpiryBefore.cfg) | 통과 | 실패. 완료 전사 → 재평가 → 오래된 footer로 선두 보류 → 이후 상태 변화 없음 | 30 | 13 |
| [수정 후](InputPathReadySharedExpiryAfter.cfg) | 통과 | 통과. 선두가 거절로 정산되고 후속 입력은 조건이 갖춰지면 한 번 실행 | 56 | 0 |

기존 [Herdr 수정 전](InputPathReadyHerdrFooterBefore.cfg)은 `ReadyPendingEventuallySettles` 예상 위반을 재현했고, [Herdr 수정 후](InputPathReadyHerdrFooterAfter.cfg)는 통과했다.

## 전이와 코드 좌표

| 전이 | 코드 | 관찰 결과 |
|---|---|---|
| 창 열기 및 최종 만료 | [readiness/wait.rs:80](../../../src/services/claude_tui/readiness/wait.rs#L80), [readiness/watched.rs:242](../../../src/services/claude_tui/readiness/watched.rs#L242), [readiness/watched.rs:258](../../../src/services/claude_tui/readiness/watched.rs#L258) | 첫 관찰 그대로인 idle은 `Retained`. 전사가 움직이면 `Requiet`. 이후 창이 조용하거나 상한에 닿으면 `Refused`. |
| 소스 교체 또는 스탬프 경합 | [readiness/watched.rs:171](../../../src/services/claude_tui/readiness/watched.rs#L171), [readiness/watched.rs:184](../../../src/services/claude_tui/readiness/watched.rs#L184), [readiness/watched.rs:199](../../../src/services/claude_tui/readiness/watched.rs#L199) | clear 증거, 실행, 시작 기록, 파일 정체성 및 길이를 검증한다. 교체는 `SourceMoved`, 읽기 중 변경은 `StampRace`. |
| 전사가 확인한 활성 턴 | [readiness/watched.rs:202](../../../src/services/claude_tui/readiness/watched.rs#L202), [readiness/watched.rs:66](../../../src/services/claude_tui/readiness/watched.rs#L66), [input/preparation_hold.rs:106](../../../src/services/claude_tui/input/preparation_hold.rs#L106) | 실행과 native ID가 맞는 활성 턴은 `ConfirmedTurn`. 증거는 현재 실행과 스탬프를 다시 확인한다. |
| continuation과 진행 중 작업 | [readiness/watched.rs:223](../../../src/services/claude_tui/readiness/watched.rs#L223), [readiness/watched.rs:263](../../../src/services/claude_tui/readiness/watched.rs#L263) | continuation, 예약 및 compact가 열려 있으면 `Waits`. |
| 모달 또는 초안 | [readiness/dialog.rs:29](../../../src/services/claude_tui/readiness/dialog.rs#L29), [readiness/idle.rs](../../../src/services/claude_tui/readiness/idle.rs) `before_paste`, [herdr_turn/composer.rs:177](../../../src/services/claude/herdr_turn/composer.rs#L177) | 시작 대화상자는 준비 중에 관찰한다. 모달과 초안은 쓰기 전 관찰에서 보호한다. |
| 선두 정산 | [input/preparation_hold.rs:101](../../../src/services/claude_tui/input/preparation_hold.rs#L101), [input_owner/effect.rs:236](../../../src/services/discord/queue_io/input_owner/effect.rs#L236) | owner는 `Unproven(Refused)`를 `Completion::Refused`로 정산한다. |

## 진입점 전수표

| 경로 | 호출 | 만료기 진입 |
|---|---|---|
| 공용 준비, 세션에서 소스 결정 | [input.rs:347](../../../src/services/claude_tui/input.rs#L347) → [input.rs:390](../../../src/services/claude_tui/input.rs#L390) | [readiness/wait.rs:84](../../../src/services/claude_tui/readiness/wait.rs#L84) 일반 마감 |
| 공용 준비, 명시된 전사 | [input.rs:355](../../../src/services/claude_tui/input.rs#L355) → [input.rs:390](../../../src/services/claude_tui/input.rs#L390) | [readiness/wait.rs:84](../../../src/services/claude_tui/readiness/wait.rs#L84) 일반 마감 |
| 공용 warm follow-up, owner 기한 | [readiness/wait.rs:70](../../../src/services/claude_tui/readiness/wait.rs#L70) 및 [readiness/wait.rs:81](../../../src/services/claude_tui/readiness/wait.rs#L81) | [readiness/wait.rs:29](../../../src/services/claude_tui/readiness/wait.rs#L29) 활성 턴 결과를 전달하고 그 외에는 owner 마감으로 정산 |
| Herdr 첫 키 | [herdr_turn/first_input.rs:349](../../../src/services/claude/herdr_turn/first_input.rs#L349) → [herdr_turn/composer.rs:132](../../../src/services/claude/herdr_turn/composer.rs#L132) | [herdr_turn/composer.rs:160](../../../src/services/claude/herdr_turn/composer.rs#L160) 기존 Herdr 만료 정산 |

`wait::prepare`의 제품 호출 지점은 `wait_for_prompt_ready_inner` 한 곳이다. 세션 진입점은 일반 제출과 Discord 스레드 intake에서 호출한다. 전사 진입점은 warm follow-up에서 호출한다. [input/submission.rs:49](../../../src/services/claude_tui/input/submission.rs#L49), [router/message_handler/intake_turn.rs:1523](../../../src/services/discord/router/message_handler/intake_turn.rs#L1523), [hosting/warm_followup.rs:248](../../../src/services/claude_tui/hosting/warm_followup.rs#L248)

| trait 메서드 | Herdr | hc | tmux |
|---|---|---|---|
| `InteractiveSessionHost::capture_screen` | 기존 모달·초안 관측 | 기존 모달·초안 관측 | 은퇴 대상 #8709 |

`Watched::expired`는 세 호출 지점에서 같은 시그니처를 사용하며 화면 관측과 호스트 분기가 없다.
