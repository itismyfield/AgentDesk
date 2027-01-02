# Discord typing (Refs #10926)

For each execution and source, `tui_o/turn_mode.rs` tracks the latest instruction position plus one (M) and the last one closed (K). Both start at zero. Discord typing is active while M > K. Input admission and queue ownership still use their own turn evidence.

| Signal | Effect | Entry point under `src/services` |
|---|---|---|
| Claude parent prompt, task notification or manual compaction, Codex turn start or continuation | Advance M. Local settings, Poll results and child queue entries leave it unchanged. | `tui_o/writer/input_facts.rs` · `fold` |
| End record, matching final Stop or root entering rest | Set K to M. Ignore repeated rest and reports older than the instruction. | `chat/watch/activity.rs` · `HostReading::observe` |
| Restart or partial read | Preserve the last display for the same source during a reload. Apply current rest once after catching up. | `chat/watch/activity.rs` · `judge_with_policy` |
| No bound source yet | Advance M only on a directly observed rest to working transition. | `chat/watch/activity.rs` · `HostReading::observe` |
| Confirmed ACP write or matching agy screen input | Advance M. Close on terminal result, completed screen reply or controller loss. | `agy_acp/relay/recorded_turn.rs` · `TurnDisplay`, `TypingOwner` |
| Relay recovery | Only the owning bot can refresh an open public turn. Missing bot information and silent turns stay off. | `chat/watch/supervisor.rs` · `LiveEffects::relay_typing` |

`chat/watch/supervisor.rs` cancels pending sends and retries on close or replacement. The six-second refresh interval never decides when a turn ends.

[Discord session lifecycle](../discord-session-lifecycle.md)
