# Session binding: deterministic tmux ↔ Discord channel naming

Status: foundational contract. Source: epic #2285, E1 (issue #2343).

This document is the **public, operator-facing contract** for how AgentDesk
names the session of a Discord channel. The work that first used the convention
to adopt sessions by name (E2 discovery, E3 registry/supervisor, E4 relay) was
removed with the legacy tmux host and the old relay (#7651). AgentDesk no longer
adopts a session because its name matches.

## Continue an outside conversation in a new thread

When the original process exits, AgentDesk continues the conversation without asking for permission on each action. To cancel, use `/unbind-agentdesk` before exiting. Codex uses `$unbind-agentdesk`. In agy, ask the session to run `agentdesk unbind`.

In Claude, run `/bind-agentdesk [channel]`. In Codex, run `$bind-agentdesk [channel]`. In agy, ask the session to run `agentdesk bind [channel]`. Supply a parent channel name or ID if the workspace has no unique match. If another computer runs that channel, the refusal names the computer. The reply links to the new thread. These skills call `agentdesk bind [channel]` and `agentdesk unbind` from the running session. An operator can also run `agentdesk bindings` and `agentdesk unbind <thread-id>`.

For Codex, start an interactive conversation with `codex`. AgentDesk checks that it can resume the session before creating the thread. A session started with `codex exec` fails this check.

If the conversation is already connected or still disconnecting, AgentDesk rejects another binding before creating a thread. If two requests race, only one can claim the conversation. AgentDesk archives and locks any unused thread created during the race. Once the disconnect finishes, you can bind the conversation again.

For agy, choose a parent channel hosted on the same node. The thread uses the parent’s official (ACP) or screen mode. AgentDesk needs to identify one open conversation in the local profile. If a shared server hides that information, reopen the conversation with `agy --no-server --conversation <id>` before binding. If the recording is missing or another process has the conversation open, the thread waits.

If the thread can still receive messages, AgentDesk finishes posting a reply to a Discord message once, even if you disconnect during the reply and the server restarts. After you bind an agy window, prompts you type directly in the window and their replies are shared with the Discord thread. Anyone who can read the thread can see them. AgentDesk skips earlier history. When you request a disconnect, AgentDesk finishes sharing the current reply. New prompts typed after the request and their replies stay in the window. The disconnect notice tells you if a prompt was missed.

AgentDesk leaves the original window alone, whether it is a regular terminal or hosted. Thread messages wait in order until the provider exits. Using `/exit` is enough. Keep the conversation closed in other windows while AgentDesk runs it. A request to disconnect during a reply survives a server restart. If the thread still exists, AgentDesk sends a final notice after delivery settles. The notice reports how many pieces could not be delivered when the count is known. If Discord refused a post and the rest of that message was skipped, the notice says that some content could not be posted. The window remains usable. Use a new thread for a later connection.

When AgentDesk can verify that the original window still has the conversation open, the waiting notice tells you to close that window to deliver your message. You get the usual waiting notice if another window holds the conversation or AgentDesk cannot identify the window.

In agy screen mode, you can keep using the window after disconnecting. In official mode, AgentDesk waits for the reply to finish and shuts down the relay and agy process it started for the thread. To reconnect, open the same conversation with `agy --conversation <id>` and run `agentdesk bind`. The disconnect notice fills in the conversation ID when available.

Deleting the bound thread in Discord also requests a disconnect. For Claude and Codex, AgentDesk continues tracking the current reply even if Discord refuses an intermediate post. For agy, AgentDesk can stop trying to post the remaining reply once Discord confirms the thread is gone, even after a server restart. A temporary error or missing permissions leave delivery pending. Once the disconnect finishes, the binding stops blocking `/node` in the parent channel.

AgentDesk can miss the request if it was offline when you deleted the thread or if a database error prevented it from saving the request. Once service is restored, run `/unbind-agentdesk` in the conversation's terminal (`$unbind-agentdesk` in Codex, `agentdesk unbind` in agy).

While the original window is open, answer its permission prompts and questions in that window. Messages sent to the thread still wait in order, but `!stop` in the thread does not reach that window. After you close it and AgentDesk continues the conversation, `!stop` in the thread stops work that is waiting on a prompt.

If you use `/resume` inside a window to open another channel's conversation, both channels follow it. Continue that conversation in the channel it came from instead.

## TL;DR

```text
AgentDesk-{provider_id}-{sanitized_channel}
```

Examples:

| Channel       | Provider | Expected session name              |
| ------------- | -------- | ---------------------------------- |
| `agent-cc`    | claude   | `AgentDesk-claude-agent-cc`        |
| `dev-cdx`     | codex    | `AgentDesk-codex-dev-cdx`          |

`ProviderKind::build_tmux_session_name` computes these names.

## Convention details

The session name has three segments joined by `-`:

1. **Fixed prefix** `AgentDesk` (constant `TMUX_SESSION_PREFIX` in
   `src/domain/provider/naming.rs`).
2. **Provider id** — the lowercase id from the provider registry:
   `claude` | `codex` | `antigravity`.
3. **Sanitized channel** — the Discord channel name / stable channel
   identifier with:
   - every character that is not `[A-Za-z0-9_-]` replaced by `-`,
   - the result prefix-truncated to **44 bytes** (UTF-8 safe),
   - a trailing `-t{thread_id}` suffix preserved across truncation so
     unified-thread guards (`is_unified_thread_channel_name_active`) can still
     extract the thread id.

There is currently **no nonce / no per-run salt**. Two distinct channels that
sanitize+truncate to the same string would collide; the channel directory
guarantees uniqueness at source, and the sanitizer is deterministic, so the
mapping `(provider, channel) → session_name` is one-to-one in practice.

The reverse function `parse_provider_and_channel_from_tmux_name` recovers
`(provider, channel_id)` losslessly for any channel id that survives
sanitize+truncate unchanged.

## PostgreSQL canonical Discord identity

The deterministic tmux name remains a runtime locator; it is not semantic
Discord ownership. PostgreSQL-capable session hooks may additionally identify an
ordinary Discord channel or thread with this tuple:

```text
(provider, discord_token_hash, channel_id, identity_kind=discord_channel)
```

`channel_id` is the exact Discord snowflake receiving the turn. A thread uses
its own snowflake, never its parent's. `discord_token_hash` is AgentDesk's
existing `discord_<16 lowercase hex>` bot namespace; raw Discord bot tokens are
never persisted or sent in a session hook.

Current and previous `session_key` locators remain attached to one durable
`sessions.id` through `session_key_aliases`. Resolution checks the exact current
key, then an exact alias, then a supplied unique canonical identity. Every piece
of evidence must converge on the same row. Sanitization/truncation collisions or
ambiguous legacy rows therefore return a typed conflict instead of selecting,
merging, deleting, renaming, or killing a session.

Scheduled snapshots use the explicit `scheduled_snapshot` identity kind and are
excluded from ordinary-channel uniqueness. Migration and runtime legacy
promotion share the database-owned
`agentdesk_legacy_discord_locator_is_ordinary` classifier, so a generated
`AgentDesk-{provider}-scheduled-*` locator cannot be promoted into the ordinary
channel tuple even when provider, token namespace, and channel metadata overlap.

The columns are nullable and hook fields optional for rolling upgrades. A legacy
writer may update an exact locator only when its provider/channel ownership agrees
with the durable row. If its locator is already an alias, the current write path
converges on the alias owner; a truly old direct SQL writer is rejected by the
cross-table `session_locator_namespace` invariant rather than creating a second
primary row. Provider, channel, token-namespace, canonical-evidence, and
primary/alias collisions are closed conflict categories and never use
last-writer-wins recovery.

Operator remediation is non-destructive: upgrade the stale writer, verify the
provider plus exact Discord channel/thread snowflake and `discord_<16hex>` bot
namespace, then retry through the canonical hook or `/resume` path. Token rotation
creates a distinct canonical namespace; it is not proof that an existing row can
be reassigned. Do not delete aliases, rewrite identity columns, rename tmux, or
kill a live turn to force convergence. Raw Discord tokens remain outside every
row, hook body, metric, and diagnostic. This foundation does not rename live tmux
sessions or change the operator-facing naming convention above.

## The name is not proof

A matching name does not prove that a pane belongs to AgentDesk or that it runs
the expected provider. Cancellation and kill decisions require separate
verification of the provider process and, when applicable, the current turn.

## What this contract does **not** promise

- It does not prevent name collisions for adversarial / malformed channel ids.
  Same-host implicit trust holds; cross-host spoofing is out of scope (see the
  epic's "Migration / risk" section).
- It does not include the rollout / jsonl file format. Today both Claude and
  Codex wrappers write their structured stream to
  `runtime_root/runtime/sessions/agentdesk-<runtime>-<host>-<session>.jsonl`;
  `expected_rollout_path_for(session_name)` is the canonical helper. The path
  is session-scoped, not provider-scoped.
- It does not commit to a stable session name across major refactors.

## Cross-references

- Rollout path helper: `expected_rollout_path_for`
  (`src/services/cluster/session_matcher.rs`).
- Naming primitive: `ProviderKind::build_tmux_session_name`
  (`src/domain/provider/naming.rs`).
- Reverse parser: `parse_provider_and_channel_from_tmux_name`
  (`src/domain/session_identity/naming.rs`).
- Epic: #2285. This document: E1 (#2343).
