# Manual Relay Recovery Under Enforce

Source issue: #5399 (item 4 — "`RelayRecoveryApplySource::Manual` fence 적용
문면"). Related: #5071 T3-A1 (#5398); design `design-t3t4-final.md` §5.1,
referenced from that PR's description.

Last refreshed: 2026-08-17

#8705 removed the test-only legacy Manual apply path described below. This is
historical context, not an operator procedure for the retired endpoint.
The retained fence applies at stale foreign-inflight watcher removal; see
[the current rollout scope](execution-identity-enforce-rollout.md#scope).

## The Apparent Contradiction

The T3/T4 design's §5.1 says the identity fence has **no effect on operator
paths**. The code says `RelayRecoveryApplySource::Manual` — the operator API —
reaches a fenced call site and is refused under `Enforce`. Both are true, about
different sets of "operator path". This document fixes which is true in which
scope, so a future reader does not resolve the tension by weakening either one.

## True: §5.1's Scope Is Process/Session Reset

`commands::control::reset_managed_process_session` (removes and terminates the
process session handle — or `process::kill_pid_tree` on a lingering pid — records
a tmux exit reason, `platform::tmux::kill_session`, then
`tmux_common::cleanup_session_temp_files`) and its hard-reset sibling
`recreate_tmux_session` never touch the fence, in any mode. Neither calls
`TmuxWatcherRegistry::under_identity_fence`, and neither appears in the
`registry_remove` category of `scripts/destructive_call_site_baseline.json` —
they are `tmux_kill`/`process_kill` sites. An operator who resets a session has
the same authority under `Enforce` as under `Legacy`. This is also why the reset
family is the recommended lever in the
[Enforce rollout runbook](execution-identity-enforce-rollout.md#3-clear-every-absent-session-before-the-flip):
it is the only operator action that both clears a stuck session and causes the
next spawn to mint a fresh `.spawn_nonce`.

## Also True: The Manual Apply Source Is Fenced

`relay_recovery::apply::apply_relay_recovery_decision` captures a
`WatcherIdentityFence` (`DEAD_FRONTIER_CANCEL_IDENTITY_SITE`) and routes the
dead-frontier destructive cancel through
`under_identity_fence(...).with_terminal_delivery_fence(...).cancel_and_remove_channel_if_current(...)`
(the delivery binder is required since #5071 relay-tail S4 r2). Under
`Enforce`, an absent or changed `.spawn_nonce` denies that removal.

That branch is guarded by `episode.is_none()`, and **only Manual can satisfy it**
for the `ReattachWatcher` action:

- `relay_recovery_auto_heal_apply::apply_relay_recovery_plan_with_seams` calls
  `circuit_breaker::should_use_durable_circuit(action, source)`, which is
  `action == ReattachWatcher && source != Manual`.
- For `ProbeAutoHeal` and `StallWatchdog` that is true, so an episode reservation
  runs and **every** non-`Reserved` outcome (`Open`, `StaleIdentity`,
  `MissingInflight`, `IoError`) returns early with `skipped: true` before
  `apply_relay_recovery_decision` is reached. A `Reserved` outcome passes
  `Some(episode)`, failing the `episode.is_none()` guard.
- For `Manual` the predicate is false, no episode is reserved, and
  `reserved_episode` stays `None`.

The design's vocabulary explains the collision: §5.1 described operator **reset**
authority, while T3-A1 fenced two **automatic watcher-registry removals** — and
one of those is reachable only from an operator API. "Automatic" there means "not
a human-authored cancel decision": the removal is planned by
`plan_relay_recovery` from health evidence, and the operator only authorizes the
plan. The tension is a naming overlap, not a behavioural surprise.

## Resolution

| Claim | Scope in which it is true |
|---|---|
| "operator 경로 영향 없음" (§5.1) | Process/tmux reset: `reset_managed_process_session`, `recreate_tmux_session`, and every `tmux_kill`/`process_kill` site. Unfenced in all modes. |

Neither generalizes. In particular:

- `POST /api/inflight/rebind` (`health_api::rebind_inflight_handler` →
  `recovery_engine::rebind_inflight_for_channel`) is a separate operator path
  with its own `registry_remove` entry and **no** fence. `Enforce` does not
  affect it.
- The idle-tmux-reattach branch of the same `ReattachWatcher` arm — also
  Manual-only, since it too requires `episode.is_none()` — performs
  `shared.tmux_watchers.remove(&channel)` unfenced. Even within one Manual apply,
  only one of the two destructive branches is fenced.

## Recovering Manually While Enforce Is Live

**1. Prefer the unfenced operator paths.** If the goal is to unstick a channel
rather than to run the dead-frontier cancel specifically, use a path the fence
does not touch: `POST /api/inflight/rebind` for a rebind/adoption, or the session
reset family for a hard reset — which additionally re-mints `.spawn_nonce` on the
next spawn. This is the recommended route: no config change, no window with the
fence off.

## Sign-Off

- Author: #5399 item 4, 2026-08-17 — interpretation recorded; no code or design
  change proposed.
- Design-doc owner: pending — §5.1's wording is left as-is. A future revision
  should narrow "operator 경로" to "process/session reset" rather than delete the
  claim.
