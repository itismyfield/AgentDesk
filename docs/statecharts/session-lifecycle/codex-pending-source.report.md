# Codex pending source (#8959)

Written against `002ea6f58c`. `CodexPendingSource.tla` models one execution whose first hook arrives before its rollout file.

| Config | Result |
|---|---|
| `CodexPendingSourceBefore` | `PendingBinds` breaks: the file is written, no later hook comes, and the binding stays pending. |
| `CodexPendingSourceAfter` | All rules hold. |

Transition added: `pending -> bound` on the five-second Codex source tick, once the rollout named by the Pending verifies.
Code: `resolve_pending_codex_sources` in `src/services/tui_prompt_dedupe/runtime_binding/codex_hook.rs`, called by `codex_source_phase`.
Regression: `a_first_turn_binds_its_late_rollout_without_another_hook`.

A rollout that is never written stays pending. The model does not cover execution replacement; `supersedes_pending` handles it.
