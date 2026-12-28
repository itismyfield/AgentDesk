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

## Turn state signals (Refs #8081, #8603)

AgentDesk reads turn state from provider signals and does not read the terminal screen. Claude and Codex report
OSC 7501 through the session host. agy uses its recorded ACP turn. `GET /api/cluster/nodes` shows the result as
`working`, `done`, `idle` or `blocked` in `channel_presence`.

- **Server** means a running AgentDesk server showed the state in that API or in its log.
- **Signal only** means the provider emitted the signal in an isolated Herdr Core session without an AgentDesk server.
- **No situation** means the prompt never appeared, so the cell is not counted as a pass.
- **실물 남음** means the repository lacks a capture from the running provider.

| Target | Working | Finished | Permission request | Question |
| --- | --- | --- | --- | --- |
| Claude | Server, hc and rex · `osc_working` | Server, hc and rex · `osc_done` | Server, hc · `blocked`, `kind=permission` (`osc_permission`), with a permission request card, when an `ask` rule in the folder's `.claude/settings.local.json` matched the command. No situation in default sessions without such a rule, because they start with `--dangerously-skip-permissions`. Not measured on a server with rex; a test instance does not load folder settings, so an `ask` rule there had no effect. | Server, hc and rex · `blocked`, `kind=question`. |
| Codex | Server, hc and rex · `osc_working` | Server, hc and rex · `osc_done` | Server, rex · `blocked`, `kind=permission`, in a read-only session (`--sandbox read-only`) after Codex asked to run outside the sandbox. No situation in default sessions, which skip approvals. Not measured on a server with hc; signal only there. | Server, hc and rex · `request_user_input_async` ends the turn, and the recorded question keeps the state `blocked` (`osc_question`). Signal only · the synchronous `request_user_input` reported `blocked`, `kind=question`. |
| agy | Server · ACP turn `working` | Server · ACP turn `done` | No situation on a server, because agy starts with permission checks skipped. If a request arrives, the relay answers it (`agy_acp/relay/recorded_turn.rs`, `reply`) and shows `blocked` only until the reply is sent. | Unsupported. agy asks in ordinary text and ends the turn, so the state is `done`. The relay replies `METHOD_NOT_FOUND` to request methods other than `session/request_permission`. |
| 스레드 | Same signals as the provider. The server measurements above ran in threads. | Same as the provider. | 실물 남음 · Claude can use the parent binding for an unbound child thread and checks the current execution owner before sending a choice. | Same as the provider. Answering from a card in a thread is 실물 남음. |

### Prompt cards

A session choice card follows a provider prompt. Claude and Codex start the card handler when a database pool exists
(`src/services/discord/session_choice.rs`, `spawn`). A Codex card appears only on a project item.

- A Claude permission card gains buttons when the displayed tool and target match one `PermissionRequest` for the same execution.
- A Claude question card gains buttons when its title and ordered labels match `AskUserQuestion` (one single-select question, 1–9 options).
- A recent Codex `PermissionRequest` also holds input for two seconds. A Codex reply is accepted while blocked on a question only in a verified run that skips approvals.

The captured hooks in `tests/fixtures/hook_payload/claude-2.1.283.json` and
`codex-0.169.0.json` show ordinary turn events such as `UserPromptSubmit` and
`Stop`. The `permission_request` entry in `codex-0.157.1.json` appears in
`trusted_hashes`. None of these records shows a permission request or a question.

The following tests supply the signals used above.

- Claude and threads in `src/services/discord/chat_cards/tests.rs` — `a_permission_window_is_one_card_that_allows_once_or_refuses_pg`, `a_question_card_gains_its_real_options_when_the_details_arrive_pg` and `a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg`.
- Codex in `src/services/codex/hosted_turn/busy_tests.rs` — `a_codex_question_accepts_input_only_when_approvals_are_skipped` varies the OSC kind, launch options and permission hook.
- agy in `src/services/discord/agy_delivery/relay_tests/streams.rs` — `permission_during_an_autonomous_turn_is_answered_once` uses a simulated ACP peer.
