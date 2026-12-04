# Claude workspace trust picker · #8653

## PollDialog transitions

| Transition | Implementation |
| --- | --- |
| Boot → No / Yes / Unread | `src/services/claude_tui/readiness/wait.rs:76` polls the dialog, `readiness/dialog.rs:39` observes pane identity and capture, `startup_dialog.rs:95` checks the existing home rule, and `startup_dialog.rs:116` reads the two options and selection. |
| No → Exited (before) | At `b8739b605e`, `src/services/claude_tui/startup_dialog.rs:94` plans unconditional approval for an allowed path and `src/services/claude_tui/input/draft_hold.rs:123` rechecks only the dialog identity before Enter. |
| No → Moved | `src/services/claude_tui/input/draft_hold.rs:156` takes the composer lock, `input/draft_hold.rs:185` checks the pin and the menu again, and `input/draft_hold.rs:189` sends the direction given by `startup_dialog.rs:152`. |
| Moved → Yes | `src/services/claude_tui/input/draft_hold.rs:192` recaptures after the existing settle and `startup_dialog.rs:161` checks the same choices with Yes selected. |
| Moved → Unread / Replaced | `src/services/claude_tui/input/draft_hold.rs:162` checks pane identity around capture and compares the dialog. Lines 192–195 end the wait on a failed check. `src/services/session_host/tmux_host/input.rs:284` also checks the pin at key submission. |
| Yes → Dismissed | `src/services/claude_tui/input/draft_hold.rs:171` checks owner approval, cancellation and the first-key gate. Line 197 sends one Enter. `readiness/dialog.rs:62` suppresses another trust key once Enter is confirmed. |
| Dismissed → SessionStart → payload | `src/services/claude_tui/readiness/dialog.rs:47` admits an unobstructed capture after confirmation. `readiness/wait.rs:77` requires current readiness evidence, then `input/submission.rs:35` passes to the existing payload writer. An unconfirmed wait keeps payload writes at zero. |

Relative paths within a row are under `src/services/claude_tui/` unless shown in full.

## Submission entry points

| Entry | Path through this change |
| --- | --- |
| tmux owner, first input | `src/services/claude_tui/hosting/fresh_lifecycle.rs:202` → `src/services/claude/first_input.rs:71` reserves the owner's frame and execution → `first_input.rs:18` → fresh readiness. The menu uses the existing owner readiness and first-key record at `src/services/claude_tui/input/draft_hold.rs:171`. |
| tmux existing, first input | `src/services/claude_tui/hosting/fresh_lifecycle.rs:210` → `src/services/claude/first_input.rs:18` → `src/services/claude_tui/input.rs:223` → `input/submission.rs:35` → fresh readiness. Both tmux first-input entries send menu keys through `busy_inject/stash.rs:118` → `src/services/session_host/traits.rs:10` → `src/services/session_host/tmux_host/input.rs:284`. |
| tmux existing, follow-up readiness | `src/services/discord/router/message_handler/intake_turn.rs:1530` → `src/services/claude_tui/input.rs:347` with Followup uses the same dialog wait. |
| tmux owner and existing, proven warm follow-up | `src/services/claude_tui/hosting/warm_followup.rs:124` and `hosting/warm_followup.rs:248` use ProvenWarmFollowup. `readiness/dialog.rs:33` returns before startup handling. |
| Herdr owner and existing, first input | `src/services/claude/herdr_turn/first_input.rs:123` and `first_input.rs:74` use Herdr's own readiness. `src/services/session_host/submit.rs:273` routes typed Keys to the existing Herdr adapter. |
| Codex read-only comparison | `src/services/codex_tui/startup_dialog.rs:60` reads the picker and gives an operator instruction at line 89. `src/services/codex_tui/input.rs:1113` uses trust text as modal evidence. |

## Verification

- Rust regression, category ①. At `bcf82f3084`, GCP `i8653-red` returned 101 with `[Enter, Enter, Enter, Enter]` on 2.1.336 followed by a dead session. The fixed cases check key order for 2.1.336, the older numbered menu, missing or unread selection, and pane replacement.
- TLC, category ⑥. The repository checker ran the two trust configurations. Before violated only `TrustNoEnterOnNo`. Fixed passed all selected rules. Both configurations passed `TrustConfirmAtMostOnce`, `TrustNoPayloadBeforeConfirm`, and `TrustConfirmedEventuallySends`. The checker matched 2/2 expectation rows.
- The 2.1.336 sample was captured in a newly created workspace using an isolated tmux server. It showed `❯ No, exit` above an unnumbered Yes row.
