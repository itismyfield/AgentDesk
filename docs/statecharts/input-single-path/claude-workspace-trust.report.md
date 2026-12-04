# Claude workspace trust picker · #8653

## PollDialog transitions

| Transition | Implementation |
| --- | --- |
| Boot → No / Yes / Unread | `src/services/claude_tui/readiness/wait.rs:76` polls the dialog, `readiness/dialog.rs:40` observes pane identity and capture, `startup_dialog.rs:95` checks the existing home rule, and `startup_dialog.rs:116` reads the two options and selection. |
| No → Exited (before) | At `b8739b605e`, `src/services/claude_tui/startup_dialog.rs:94` plans unconditional approval for an allowed path and `src/services/claude_tui/input/draft_hold.rs:123` rechecks only the dialog identity before Enter. |
| No → Moved | `src/services/claude_tui/input/draft_hold.rs:156` takes the composer lock, `input/draft_hold.rs:185` checks the pin and the menu again, and `input/draft_hold.rs:189` sends the direction given by `startup_dialog.rs:152`. |
| Moved → No | `src/services/claude_tui/input/draft_hold.rs:194` returns to the bounded wait when the same menu still shows No. `readiness/dialog.rs:79` applies the retry cap before another navigation. |
| Moved → Yes | `src/services/claude_tui/input/draft_hold.rs:192` recaptures after the existing settle and `startup_dialog.rs:161` checks the same choices with Yes selected. |
| Moved → Unread / Replaced | `src/services/claude_tui/input/draft_hold.rs:162` checks pane identity around capture and compares the dialog. Lines 192–200 end the wait on a failed check. `src/services/session_host/tmux_host/input.rs:284` also checks the pin at key submission. |
| Yes → Dismissed | `src/services/claude_tui/input/draft_hold.rs:171` checks owner approval, cancellation and the first-key gate. Line 202 sends one Enter. `readiness/dialog.rs:79` suppresses another trust key once Enter is confirmed. |
| Dismissed → SessionStart → payload | `src/services/claude_tui/readiness/dialog.rs:64` admits an unobstructed capture after confirmation. `readiness/wait.rs:77` requires current readiness evidence, then `input/submission.rs:35` passes to the existing payload writer. An unconfirmed wait keeps payload writes at zero. |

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
- GCP workspace check and the category ① regression passed at `841e7fd27b715145d2c31d23ddc87f57d37cf3af`. The regression also covers blank rows below the 2.1.336 menu and an ignored first navigation key.
- WSL smoke, category ⑥. On Claude Code 2.1.336 and tmux 3.4, a new under-home directory showed the untrusted picker. The submitted sequence was Down, one trust Enter, one paste, and one payload Enter. Claude printed `● WORKSPACE_TRUST_SMOKE_OK` on its own response line. The captured output had zero undelivered notices, and tmux reported `pane_dead=0` before smoke cleanup.
- The smoke invoked the first-input entry with fixture SessionStart evidence and observed the real Claude TUI. Prompt suggestions were disabled for the smoke to produce an empty composer. The original log captured an opt-in harness false failure because its response matcher only accepted the older bullet glyph. The saved pane and key logs verified the result, and the harness now accepts both observed glyphs. Discord notice delivery was outside this smoke entry.
