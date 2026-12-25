# Discord Claude `/compact` 전달
<!-- doc-path-refs: removed src/services/claude_tui/readiness/compact.rs src/services/claude_tui/readiness/compact/completion.rs -->

Refs #8128

> - [ ] 전수표의 사용자 수준 행에서 '다름'이 0이거나, 남은 행마다 불가피한 사유가 적혀 있고 사용자가 확인함
> - [ ] 같은 E2E 시나리오 묶음이 tmux 채널과 herdr 채널 양쪽에서 통과함(#8120)
> - [ ] 이슈 없는 차이 1~3 각각 수리되거나 별도 이슈로 분리됨

```mermaid
stateDiagram-v2
    [*] --> Resolve
    Resolve --> Refused: 소유권 또는 현재 실행 미확인
    Resolve --> Wait: 현재 Claude 실행 확인
    Wait --> Refused: 첫 키 전에 실행 교체
    Wait --> Timeout: 준비 시한 초과
    Wait --> Text: 승인된 실행에 명령 입력
    Wait --> Unknown: 입력 결과 불명
    Text --> Submitted: 같은 실행에 Enter 한 번
    Text --> Unknown: 실행 교체 또는 Enter 결과 불명
    Submitted --> Observed: 같은 실행의 로컬 출력 관측
    Unknown --> Observed: 같은 실행의 로컬 출력 관측
```

`ClaudeReadinessDiscordCompact.cfg`는 CI의 `expected.tsv`에 등록했다. 이 설정은 승인된 실행에만 키를 보내는지, 최대 한 번 제출하는지, 미확인·거절·시한 초과 시 키가 0회인지, 현재 실행의 완료 증거를 사용하는지, 합성 턴이 0건인지 검사한다. 기존 `InputPathReadyCompactCompletion.cfg`는 자동 compact 이후 다음 입력이 진행되는지 확인한다. 위 도식은 일반 턴·대기열 전이를 생략한다.

첫 키는 현재 실행의 대화 기록이 idle로 끝났을 때(`src/services/claude_tui/readiness/mod.rs`의 `control_ready`) composer 잠금을 얻은 뒤 입력 게이트를 통과해 보낸다. #8081부터 화면은 읽지 않는다. 입력창에 남은 글 뒤에 명령이 붙지 않도록 입력창을 비우는 키, `/compact`, Enter를 차례로 보낸다. 그래서 사람이 입력창에 쓰던 글은 지워진다. Enter 직전에 원래 실행을 다시 확인한다. 아래 표에서 tmux로 적은 부분은 tmux 호스트를 없애기 전의 이력이다.

| 모델 전이와 사용자 결과 | 코드 좌표 |
| --- | --- |
| `CompactApprove` — Discord 채널 또는 스레드 자신의 현재 Claude 실행과 설정 소유권 확인 | `src/services/discord/commands/tui_passthrough/compact.rs:16`, `src/services/discord/commands/config/provider_settings.rs:89`, `src/services/discord/commands/tui_passthrough/herdr_settings.rs:25` |
| `CompactReplaceExecution`, `CompactRefuse` — 승인 후 교체되거나 미확인인 대상에 키 0회. 이전 실행에 문자 입력이 이미 닿았으면 결과 불명 | `src/services/discord/commands/tui_passthrough/compact.rs:71`, `src/services/claude_tui/input/compact.rs`, [T3 이전 guarded](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/tui_input/submission_tmux/guarded.rs#L175) |
| `CompactWriteText` — 준비 확인 후 composer 잠금 안에서 tmux 붙여넣기 또는 Herdr 문자 입력 | [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L160), [T3 이전 stash](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/busy_inject/stash.rs#L24), `src/services/claude_tui/input/compact.rs:60`, `src/services/claude_tui/host_input.rs:300` |
| `CompactSubmit` — 같은 실행에 Enter 한 번 | tmux는 [T3 이전 stash](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/busy_inject/stash.rs)의 `submit_control` → `submit_with_keys`와 [T3 이전 input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/session_host/tmux_host/input.rs)의 `pinned`를 거친다. Herdr는 `src/services/claude_tui/input/compact.rs`의 `send_herdr`가 `src/services/claude_tui/host_input.rs`의 `run_plan`에 Enter를 포함한 명령을 넘긴다. |
| `CompactResultUnknown` — 전송 결과 불명 후 자동 재전송 0회 | [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L245), `src/services/claude_tui/host_input.rs:442`, `src/services/discord/commands/tui_passthrough/compact.rs:87` |
| `CompactReadinessTimeout` — 기존 재시도 안내 | `src/services/claude_tui/input.rs`, `src/services/claude_tui/input/compact.rs:60`, `src/services/discord/commands/tui_passthrough.rs:226` |
| `CompactCompletionEvidence` — 현재 소스에서 관측한 로컬 명령 출력, 합성 턴이나 ⏳ 생성 0회 | `src/services/tui_prompt_dedupe/hosted_source/observation.rs`, `src/services/discord/tui_prompt_relay.rs:279`, `src/services/discord/tui_prompt_relay/claude_idle_runtime.rs`, `src/services/discord/session_notice/observed_prompt_decision.rs:20` |
| `AutoCompactSubmit`, `FinishSelfCompactFence` — 기존 자동 compact의 진행 및 완료 처리 | `src/services/claude_tui/readiness/compact.rs:51`, `src/services/claude_tui/readiness/compact/completion.rs:14`, `src/services/claude_tui/readiness/compact/completion.rs:115` |

| 진입점 전수표 | 현재 실행 판정과 제출 경계 |
| --- | --- |
| Discord `/compact` | `src/services/discord/commands/tui_passthrough.rs:363` → `src/services/discord/commands/tui_passthrough/compact.rs:87`에서 승인 결과를 호출한다. |
| tmux | `src/services/claude_tui/input/compact.rs:52` → [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L30)에서 기존 follow-up 준비·취소를 공유한다. `src/services/session_host/traits.rs:10`과 [T3 이전 input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/session_host/tmux_host/input.rs#L191)을 거쳐 tmux 서버가 고정된 pane 및 PID 조건 아래 붙여넣기와 Enter를 각각 처리한다. |
| Herdr | `src/services/claude_tui/input/compact.rs:60` → `src/services/claude_tui/host_input.rs:421`에서 키별 `MutationGate`를 거친다. `src/services/session_host/traits.rs:10`과 `src/services/session_host/submit.rs`를 통해 대상 서버의 고정된 pane에 문자와 Enter를 전달한다. |

## 배포 후 #8120 관측 계획

배포 직후 #8120의 전용 Herdr Claude 테스트 채널에서 이전 턴이 끝나고 composer가 비었을 때 채널 ID, pane ID, 현재 실행 nonce와 명령 실행 시각을 기록한다. Discord에서 `/compact`를 한 번 실행하고 Claude의 로컬 명령 출력이 관측될 때까지 같은 실행의 Herdr 전송 기록과 Discord 채널의 메시지를 대조한다.

합격 기준은 같은 pane과 실행에 `/compact` 문자열 1건과 Enter 1건, 다른 pane 입력 0건, Discord 명령 전달 안내 1건, 합성 턴과 ⏳가 각각 0건이다. 로컬 명령 출력과 명령 전달 안내의 Discord 메시지 ID를 각각 기록한다. tmux 대조 채널에서도 붙여넣기 1건과 Enter 1건 및 같은 Discord 합격 기준을 확인한다.

`cargo test -p agentdesk --lib compact_targets_only_the_verified_claude_pane_pg`는 Herdr 부모 정책을 따르는 스레드와 tmux 채널을 사용한다. Herdr 스레드의 pane에 문자와 Enter가 한 번씩 전달되는지, 승인 뒤 교체된 실행에 키를 보내지 않는지, 로컬 출력이 합성 턴과 ⏳ 없이 Discord에 올라오는지 확인한다. tmux 채널에서는 `/compact` 붙여넣기와 Enter가 각각 한 번 발생하는지 확인한다.

TLC 재현 명령은 이 디렉터리에서 실행한다.

```sh
statechart ClaudeReadiness.tla --config ClaudeReadinessDiscordCompact.cfg --out "$(mktemp -d)"
statechart InputPath.tla --config InputPathReadyCompactCompletion.cfg --out "$(mktemp -d)"
```

## #10926 Core 호스트의 동일한 준비 경계

| 모델 전이 | 현재 코드 좌표 |
| --- | --- |
| `CompactWriteText`, `CompactSubmit` | `src/services/claude_tui/input/compact.rs:22-61`에서 두 경로의 시한·현재 실행·준비를 composer 잠금 안에서 다시 관측한다. `src/services/claude_tui/input/compact.rs:84`는 Herdr 키별 게이트, `src/services/session_host/hosted_run.rs:183`는 Core 단일 제출을 사용한다. |
| `CompactSubmit`, `FinishSelfCompactFence` | `src/services/claude_tui/readiness/mod.rs:488-520`은 확인된 제출에서 시작한 현재 소스의 경계를 기록하고 실제 후속 증거로 해제한다. |
| `CompactReplaceExecution` | 준비 판정의 소스가 실행 nonce에 귀속된다. `src/services/claude_tui/readiness/mod.rs:203-208,507-520`의 새 실행은 이전 소스의 경계를 계승하지 않는다. |

| 현행 진입점 | 경계 |
| --- | --- |
| Discord `/compact`, 채널 및 스레드 | `src/services/discord/commands/tui_passthrough/compact.rs:77-97` → 각 호스트의 공용 `submit`. |
| Claude 기존 실행의 입력, Herdr 및 HerdrCore/Rex | `src/services/claude/herdr_turn/first_input.rs:347-375,418`, `src/services/session_host/hosted_turn_launch.rs:519-546` → 동일한 소스 예약과 후속 관측. |
| Core 실행의 모델·ultra 변경에 따른 퇴역 | `src/services/session_host/hosted_turn_launch.rs:254-282` → `src/services/session_host/hosted_run.rs:375`의 준비 판정, 현재 저장 행 확인 후 다시 판정. |
| Claude live effort/fast 설정 | `src/services/session_host/hosted_run.rs:240-310`의 기존 동일 준비 판정을 유지한다. fast를 끌 때 지금 모델이 채널 모델과 다르면 명령을 보내지 않고 `/restart`와 같은 경로로 다시 띄우고, 옛 실행이 끝난 것을 확인한 뒤에만 끔으로 저장한다. |

성공한 compact 출력은 `tests/fixtures/claude_compact/local-command-2.1.322.jsonl:4-5`와 `tests/fixtures/claude_compact/local-command-2.1.333.jsonl:5-6`에 있다. 취소 후 종료 증거 없이 기록이 끝나는 실제 transcript는 확인하지 못했다. 종료 추측으로 경계를 풀지 않는다. Core의 합성 회귀 시험과 해당 TLC 설정은 착지 검증 대상으로 남긴다.
