# Discord Session Lifecycle

AgentDesk separates Discord session lifecycle actions into four categories:

- `soft clear`: clear visible conversation state and provider session reuse. User action such as `/clear`.
- `hard reset`: reset provider/model state.
- `force-kill`: immediately terminate unhealthy runtime state. Use this for deadlock, auth failure, prompt-too-long, and comparable hard-stop reasons.
- `auto cleanup`: system-driven cleanup for stale or expired sessions. This is distinct from `force-kill` even if it shares the same low-level stop path.

Current contract:

- `/stop`, `!stop`, `/skill stop`, and turn-cancel APIs cancel the active turn.
- Idle cleanup closes a session after `session_idle.close_minutes` (90 by default) without checking the terminal composer, so text typed there but not sent can be lost. The conversation is kept.
- Repeated lifecycle alerts are deduped in `message_outbox` by `(target, reason_code, session_key)` within a short TTL.

## Permission requests and questions (Refs #8603)

A session choice card follows a provider prompt. Only Claude with a database pool starts the card
handler (`src/services/discord/session_choice.rs`, `spawn`). **실물 남음**
means the repository lacks a capture of that prompt from the running provider.
The tests below supply their own events.

| Target | Permission request | Question | What to verify in a test session |
| --- | --- | --- | --- |
| Claude | 실물 남음 · OSC 7501 reports `state=blocked`, `kind=permission`. Match the displayed tool and target to `PreToolUse` and `PermissionRequest` for the same execution. | 실물 남음 · `kind=question`. Match the title and ordered labels to both hooks for `AskUserQuestion` (one single-select question, 1–9 options). | Trigger a short Bash approval and a two-option question. Check that each card gains buttons only when the hooks identify one matching call. |
| Codex | OSC 7501 reported `state=blocked`, `kind=permission`. A recent `PermissionRequest` also holds input for two seconds. | An isolated Codex 0.180.0 run on Linux, without hc, rex or Discord, reported `kind=question`. Only a verified run that skips approvals can accept a reply while blocked on a question. | Check that approval holds the message and an explicit question accepts it only when approvals are skipped. |
| agy | 실물 남음 · The ACP relay answers `session/request_permission` using the session ID, cancellation state and offered options (`agy_acp/relay/recorded_turn.rs`, `reply`). | 실물 남음 · The relay has no separate question handler. It replies with `METHOD_NOT_FOUND` to other incoming request methods. | Trigger both prompts separately and record the ACP method and outcome, or whether the question arrived as ordinary text. |
| 스레드 | 실물 남음 · Claude can use the parent binding for an unbound child thread and checks the current execution owner before sending a choice. | 실물 남음 · The same Claude hook and window checks apply inside the thread. | In a bound test thread, answer each prompt once and check that only the thread execution receives the answer. |

The captured hooks in `tests/fixtures/hook_payload/claude-2.1.283.json` and
`codex-0.169.0.json` show ordinary turn events such as `UserPromptSubmit` and
`Stop`. The `permission_request` entry in `codex-0.157.1.json` appears in
`trusted_hashes`. None of these records shows a permission request or a question.

The following tests supply the signals used above.

- Claude and threads in `src/services/discord/chat_cards/tests.rs` — `a_permission_window_is_one_card_that_allows_once_or_refuses_pg`, `a_question_card_gains_its_real_options_when_the_details_arrive_pg` and `a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg`.
- Codex in `src/services/codex/hosted_turn/busy_tests.rs` — `a_codex_question_accepts_input_only_when_approvals_are_skipped` varies the OSC kind, launch options and permission hook.
- agy in `src/services/agy_acp/relay/tests/streams.rs` — `permission_during_an_autonomous_turn_is_answered_once` uses a simulated ACP peer.
