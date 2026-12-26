# Discord Session Lifecycle

AgentDesk separates Discord session lifecycle actions into four categories:

- `soft clear`: clear visible conversation state and provider session reuse. User action such as `/clear`.
- `hard reset`: reset provider/model state.
- `force-kill`: immediately terminate unhealthy runtime state. Use this for deadlock, auth failure, prompt-too-long, and comparable hard-stop reasons.
- `auto cleanup`: system-driven cleanup for stale or expired sessions. This is distinct from `force-kill` even if it shares the same low-level stop path.

Current contract:

- `/stop`, `!stop`, `/skill stop`, and turn-cancel APIs cancel the active turn.
- Repeated lifecycle alerts are deduped in `message_outbox` by `(target, reason_code, session_key)` within a short TTL.
