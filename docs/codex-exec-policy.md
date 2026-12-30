# Codex Exec Policy After Direct TUI Hosting

Issue: #2175

This policy classifies every AgentDesk Codex runtime path after direct TUI
hosting. The decision point is whether the path may invoke
`codex exec --json`, which is the legacy JSONL/headless contract.

Managed turns use a verified hc or rex session. Only a bounded one-shot
call may invoke `codex exec --json`.

## Runtime Kinds

| Runtime kind | Code path | `codex exec --json` policy | Reason |
| --- | --- | --- | --- |
| Direct TUI | `codex::hosted_turn::execute_on` | Disallowed | Hosted panes launch Codex as a TUI and read the rollout, not process stdout. |
| Remote direct | none (no code path takes a remote profile) | Not allowed now | AgentDesk has no remote SSH runtime and must not grow a silent `codex exec --json` implementation without a new policy decision. |
| Simple headless | `codex::execute_command_simple_cancellable` | Allowed (bounded) | Short-lived maintenance, probe, and batch callers parse the final assistant message from `codex exec --json`. See "Bounded calls and CI" below. |

## Decision

Direct TUI hosting must not use `codex exec --json`. A managed Codex turn
uses its selected TUI host or is refused; it does not silently fall back to the
wrapper or to a headless run. Both wrapper commands and FIFO transport are
retired (#8705).

## Caller-facing interface

- `src/services/chat/input/start/provider_dispatch.rs` constructs the hosted
  Codex turn. `codex` in `src/services/session_host/hosted_turn_launch.rs`
  passes it to `codex::hosted_turn::execute_on`.
- Bounded, non-streaming calls go through
  `provider_exec::execute_simple_with_timeout` or
  `provider_exec::execute_simple_with_timeout_and_context`. New code MUST NOT
  call `codex::execute_command_simple_cancellable` directly.

Adding another top-level Codex entrypoint requires a follow-up ADR.

## Bounded calls and CI

- Every bounded call carries a timeout. When it expires, `provider_exec` cancels
  the `CancelToken`, and the Codex process group is terminated.
- CI is a *caller*, not a runtime. CI-specific behavior (no TTY, fixed budgets,
  no resume) comes from this entrypoint and the timeout the caller supplies.

If a future scenario requires streaming, a resumed session or a long-running
background JSON exec, it requires its own runtime kind and ADR amendment before
it ships.

## Observability

The one-shot call emits the info log `codex runtime kind selected` with:

- `provider`
- `runtime_kind` (`simple-headless`)
- `uses_codex_exec_json`
- `entrypoint`
