# Discord Claude `/compact` 전달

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

`ClaudeReadinessDiscordCompact.cfg`의 TLC 검증은 7,245개 상태에서 승인된 실행에만 키 전송, 최대 한 번 제출, 미확인·거절·시한 초과 시 키 0회, 현재 실행의 완료 증거, 합성 턴 0을 통과했다. 기존 자동 compact 완료 설정 `InputPathReadyCompactCompletion.cfg`도 1,966개 상태에서 통과했다. 위 도식은 명령에 영향이 없는 일반 턴·대기열 전이를 생략한다. 호스트별 화면·프로세스 관측은 전수표의 Rust 검증 지점으로 대응한다.

| 모델 전이와 사용자 결과 | 코드 좌표 |
| --- | --- |
| `CompactApprove` — Discord 채널 또는 스레드 자신의 현재 Claude 실행과 설정 소유권 확인 | `src/services/discord/commands/tui_passthrough/compact.rs:16`, `src/services/discord/commands/config/provider_settings.rs:89`, `src/services/discord/commands/tui_passthrough/herdr_settings.rs:25` |
| `CompactReplaceExecution`, `CompactRefuse` — 승인 후 교체되거나 미확인인 대상에 키 0회. 이전 실행에 문자 입력이 이미 닿았으면 결과 불명 | `src/services/discord/commands/tui_passthrough/compact.rs:71`, `src/services/claude_tui/input/compact.rs:165`, `src/services/tui_input/submission_tmux/guarded.rs:175` |
| `CompactComposerReady`, `CompactWriteText` — composer 잠금 안에서 준비 확인 후 tmux 붙여넣기 또는 Herdr 문자 입력 | `src/services/claude_tui/input/submission.rs:160`, `src/services/claude_tui/busy_inject/stash.rs:24`, `src/services/claude_tui/input/compact.rs:114`, `src/services/claude_tui/host_input.rs:300` |
| `CompactSubmit` — 같은 실행에 Enter 한 번 | `src/services/claude_tui/busy_inject/stash.rs:142`, `src/services/session_host/tmux_host/input.rs:300`, `src/services/claude_tui/host_input.rs:331`, `src/services/session_host/herdr_gate.rs:511` |
| `CompactResultUnknown` — 전송 결과 불명 후 자동 재전송 0회 | `src/services/claude_tui/input/submission.rs:245`, `src/services/claude_tui/host_input.rs:442`, `src/services/discord/commands/tui_passthrough/compact.rs:87` |
| `CompactReadinessTimeout` — 기존 재시도 안내 | `src/services/claude_tui/input.rs:405`, `src/services/claude_tui/input/compact.rs:114`, `src/services/discord/commands/tui_passthrough.rs:226` |
| `CompactCompletionEvidence` — 현재 소스에서 관측한 로컬 명령 출력, 합성 턴이나 ⏳ 생성 0회 | `src/services/tui_prompt_dedupe/hosted_source.rs:317`, `src/services/discord/tui_prompt_relay.rs:292`, `src/services/discord/tui_prompt_relay/claude_idle_runtime.rs:318`, `src/services/discord/session_notice/observed_prompt_decision.rs:20` |
| `AutoCompactSubmit`, `FinishSelfCompactFence` — 기존 자동 compact의 진행 및 완료 처리 | `src/services/claude_tui/readiness/compact.rs:51`, `src/services/claude_tui/readiness/compact/completion.rs:14`, `src/services/claude_tui/readiness/compact/completion.rs:115` |

| 진입점 전수표 | 현재 실행 판정과 제출 경계 |
| --- | --- |
| Discord `/compact` | `src/services/discord/commands/tui_passthrough.rs:363` → `src/services/discord/commands/tui_passthrough/compact.rs:87`에서 승인 결과를 호출한다. |
| tmux | `src/services/claude_tui/input/compact.rs:52` → `src/services/claude_tui/input/submission.rs:30`에서 기존 follow-up 준비·취소를 공유한다. `src/services/session_host/traits.rs:10`과 `src/services/session_host/tmux_host/input.rs:191`을 거쳐 tmux 서버가 고정된 pane 및 PID 조건 아래 붙여넣기와 Enter를 각각 처리한다. |
| Herdr | `src/services/claude_tui/input/compact.rs:114` → `src/services/claude_tui/host_input.rs:421`에서 키별 `MutationGate`를 거친다. `src/services/session_host/traits.rs:10`과 `src/services/session_host/submit.rs:259`를 통해 대상 서버의 고정된 pane에 문자와 Enter를 전달한다. |

수용 증거는 #8120에서 동일한 E2E 시나리오 묶음의 tmux 채널 결과와 Herdr 채널 결과를 각각 기록한다. 이 변경의 표적 PostgreSQL 회귀 시험과 TLC 결과는 이 레그의 검증에 해당한다.

Discord 명령 모듈의 표적 시험은 `cargo test -p agentdesk --lib compact_targets_only_the_verified_claude_pane_pg`로 선택한다.

TLC 재현 명령은 이 디렉터리에서 실행한다.

```sh
statechart ClaudeReadiness.tla --config ClaudeReadinessDiscordCompact.cfg --out "$(mktemp -d)"
statechart InputPath.tla --config InputPathReadyCompactCompletion.cfg --out "$(mktemp -d)"
```
