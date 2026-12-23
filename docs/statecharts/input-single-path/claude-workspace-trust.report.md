# Claude workspace trust picker · #8653

## PollDialog transitions

| Transition | Implementation |
| --- | --- |
| Boot → No / Yes / Unread | `prepare` in [T3 이전 wait](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/readiness/wait.rs) calls `DialogWait::poll` in [T3 이전 dialog](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/readiness/dialog.rs). In `startup_dialog.rs`, `plan_startup_dialog_response` checks the workspace policy and `TrustMenu::read` reads the choices and selection. |
| No → Exited (before) | At `b8739b605e` the [workspace policy](https://github.com/itismyfield/AgentDesk/blob/b8739b605ecfe751cd2c85c16a85a87f90844355/src/services/claude_tui/startup_dialog.rs#L94-L100) allowed Enter for an approved path. The [dialog check](https://github.com/itismyfield/AgentDesk/blob/b8739b605ecfe751cd2c85c16a85a87f90844355/src/services/claude_tui/input/draft_hold.rs#L123-L138) did not check which option was selected. |
| No → Moved | [`confirm_workspace_trust`](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/startup_dialog.rs) takes the composer lock, rechecks the pane pin and menu, and sends the direction given by `TrustMenu::selection_order`. |
| Moved → No | If the menu is unchanged, `confirm_workspace_trust` returns `Ok(false)`. `DialogWait::poll` limits further navigation attempts. |
| Moved → Yes | After the settle interval, `confirm_workspace_trust` reads the menu again. `TrustMenu::confirmed_by` requires the same choices with Yes selected. |
| Moved → Unread / Replaced | A changed pane or dialog, failed capture or unreadable menu ends confirmation with an error. `pinned` in [T3 이전 input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/session_host/tmux_host/input.rs) also checks the pane at key submission. |
| Yes → Dismissed | `confirm_workspace_trust` checks owner approval, cancellation and the first-key gate before sending Enter. `DialogWait::poll` suppresses further trust keys after confirmation. |
| Dismissed → SessionStart → payload | `DialogWait::poll` waits for an unobstructed capture. `prepare` requires current readiness evidence before `send_inner` in `input/submission.rs` submits the payload. |

Relative paths within a row are under `src/services/claude_tui/` unless shown in full.

## Submission entry points

| Entry | Path through this change |
| --- | --- |
| tmux owner, first input | [T3 이전 fresh lifecycle](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/fresh_lifecycle.rs) → `submit_owned` → `submit_on_created_pane` → `submit` in [T3 이전 first input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/first_input.rs). `confirm_workspace_trust` in [T3 이전 startup dialog](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/startup_dialog.rs) uses the owner’s readiness and first-key gate. |
| tmux existing, first input | `submit` in [T3 이전 first input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/first_input.rs) → `send_prompt_with_readiness` in `input.rs` → `send_inner` in `input/submission.rs`. Both tmux entries send `PinnedInput::StartupKey` via `key` in [T3 이전 stash](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/busy_inject/stash.rs) and `pinned` in [T3 이전 input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/session_host/tmux_host/input.rs). |
| tmux existing, follow-up readiness | `src/services/discord/router/message_handler/intake_turn.rs` → `src/services/claude_tui/input.rs` (pre-T3 line 347) with Followup uses the same dialog wait. |
| tmux owner and existing, proven warm follow-up | [T3 이전 warm followup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/warm_followup.rs#L124) and [T3 이전 warm followup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/warm_followup.rs#L248) use ProvenWarmFollowup. [T3 이전 dialog](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/readiness/dialog.rs#L33) returns before startup handling. |
| Herdr owner and existing, first input | `src/services/claude/herdr_turn/first_input.rs:123` and `first_input.rs:74` use Herdr's own readiness. `src/services/session_host/submit.rs` routes typed Keys to the existing Herdr adapter. |
| Codex read-only comparison | [T3 이전 startup dialog](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/codex_tui/startup_dialog.rs#L60) reads the picker and gives an operator instruction at line 89. `src/services/codex_tui/input.rs` uses trust text as modal evidence. |

## Verification

- Rust regression, category ①. At `bcf82f3084`, GCP `i8653-red` returned 101 with `[Enter, Enter, Enter, Enter]` on 2.1.336 followed by a dead session. The fixed cases check key order for 2.1.336, the older numbered menu, missing or unread selection, and pane replacement.
- TLC, category ⑥. The repository checker ran the two trust configurations. Before violated only `TrustNoEnterOnNo`. Fixed passed all selected rules. Both configurations passed `TrustConfirmAtMostOnce`, `TrustNoPayloadBeforeConfirm`, and `TrustConfirmedEventuallySends`. The checker matched 2/2 expectation rows.
- The 2.1.336 sample was captured in a newly created workspace using an isolated tmux server. It showed `❯ No, exit` above an unnumbered Yes row.
- GCP workspace check and the category ① regression passed at `841e7fd27b715145d2c31d23ddc87f57d37cf3af`. The regression also covers blank rows below the 2.1.336 menu and an ignored first navigation key.
- WSL smoke, category ⑥. On Claude Code 2.1.336 and tmux 3.4, a new under-home directory showed the untrusted picker. The submitted sequence was Down, one trust Enter, one paste, and one payload Enter. Claude printed `● WORKSPACE_TRUST_SMOKE_OK` on its own response line. The captured output had zero undelivered notices, and tmux reported `pane_dead=0` before smoke cleanup.
- The smoke invoked the first-input entry with fixture SessionStart evidence and observed the real Claude TUI. Prompt suggestions were disabled for the smoke to produce an empty composer. The original log captured an opt-in harness false failure because its response matcher only accepted the older bullet glyph. The saved pane and key logs verified the result, and the harness now accepts both observed glyphs. Discord notice delivery was outside this smoke entry.
