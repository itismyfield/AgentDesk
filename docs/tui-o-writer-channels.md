# TUI writer channel selection

`agentdesk.yaml` is the only membership source:

```yaml
tui_o:
  writer:
    channels: []
```

An omitted or empty `channels` list defaults to `all_tui: true`. A non-empty list selects only the listed IDs. Each ID must be a nonzero unsigned integer registered in `agents[].channels`. Duplicates count once. Both modes select Claude and Codex bindings whose runtime resolves to TUI, plus `agy` or `antigravity` bindings regardless of runtime. `late_adopt` defaults to true.

With clustering enabled, a non-empty selection needs a local `cluster.instance_id`. Resolve each channel's O home using the first nonblank value in this order:

1. `agents[].channels.*.o_home` on the channel
2. `agents[].o_home` on its agent
3. `cluster.gateway_preferred_instance_id`

Only the node whose instance ID matches that home can adopt the channel. Without clustering every node is home. In a cluster, any agy binding with an effective `o_home` requires a matching `cluster.gateway_preferred_instance_id`. A different or unset preferred ID rejects startup even if the binding is outside the selection.

If the implicit default cannot resolve a selected channel's home, lacks the required local ID, or encounters invalid or conflicting TUI bindings, it disables selection and logs `[tui_o] default writer selection is off on this node`. Explicit selection fails startup in those cases. While the default is off this way, Legacy sends no body for a TUI binding: the body is held, the turn's row is kept for retry, and the channel raises `tui_o:halted:<channel>` with `TUI-bound channel is outside the O writer selection`.

Legacy no longer posts the body of a TUI binding, so an explicit setting that would leave one to Legacy refuses startup. A TUI binding is an `agents[].channels` binding whose Claude or Codex runtime resolves to TUI (`tui_binding_ids` in `src/services/provider_hosting.rs`). The check runs at boot install after the O store is read (`refuse_explicit_off` in `src/services/tui_o/channel_policy.rs`), for these settings:

- `all_tui: false` with no list, while any TUI binding exists, whatever the store holds;
- a non-empty `channels` list that leaves out a TUI binding, unless the node retains its committed store (see below),
- `late_adopt: false`, while any TUI binding exists, whatever the store holds.

The error names the setting and the channels: `<setting> leaves TUI-bound channels [<ids>] without the O writer, and Legacy no longer posts TUI bodies; remove the setting`. To start the node, remove the setting, list every TUI binding, or move each binding that should stay off O to a non-TUI runtime (for example `runtime: pipe`).

Explicit `all_tui: true` skips bindings outside the supported kinds. It rejects a non-empty `channels` list, invalid Claude or Codex runtime settings, ambiguous provider settings and conflicting bindings on one channel. The Legacy safeguard above applies only to Claude and Codex TUI bindings. The writer tracks agy selections separately.

The process validates and captures this membership at boot. Reloading the file reports `tui_o.writer.channels` as restart-required whenever the selection changes, in either mode, and keeps the applied membership unchanged, including when the pending file is saved again. Reverting the file to the applied list clears that pending change. The snapshot is the shared policy input for output ownership and for the gateway writer host, which creates a new channel's first store only when the checks in the [canary runbook](tui-o-writer-canary-runbook.md) pass.

For Claude and Codex, output responsibility is `channels.contains(destination) && TUI(kind) && adopted(destination)`. The destination is the actual Discord channel, independent of the watcher lease owner. Only its O home adopts it. A channel whose store exists at boot is adopted, and a new one is adopted by its first `init` unless a placement or a Legacy body reached it first in that process. A selected channel moves to O only through the checks in the canary runbook.

If a non-empty selection omits a committed channel (`o_store/<channel>/init` exists or `o_era` names it), only the preferred node retains it on restart, or every node without clustering. A per-channel home override cannot protect an omitted channel. If still registered, the channel must have a TUI or agy binding or startup fails. A retained TUI binding logs `[tui_o] committed channel missing from writer selection` and raises `tui_o:selection_missing:<channel>`. Without a TUI binding it gets no writer and raises `tui_o:binding_missing:<channel>`, except that an unregistered channel with a readable `init` is only counted in the startup log. Keep the channel selected on every node (see the runbook, §2).

This setting does not provide managed drain, lossless handback, or safe reuse of a previous canary channel. The initial canary uses a disposable new channel; see the [canary runbook](tui-o-writer-canary-runbook.md).

## Transcript turn mode

```yaml
tui_o:
  turn:
    channels: []
```

`tui_o.turn.channels` (or `all_owned: true`, the default when the list is empty or omitted) selects channels whose direct and autonomous TUI turns stop creating Legacy synthetic turns: no inflight row, pending start, prompt anchor or lease, only the prompt notice, and a `/stop` with no Discord turn interrupts the session's open transcript turn. Discord-originated turns stay on Legacy. The list is read at boot; `all_owned: false` with no list changes nothing. A selected channel is confirmed only when O owns its output: at boot for a channel whose store was committed, otherwise right after its first activation commits. Confirmation first retires the channel's synthetic rows, pending starts and abort markers; a channel whose retirement fails or leaves residue keeps Legacy turns until the next restart and logs `[tui_o] turn mode refused; Legacy keeps turns`. To turn it off, remove the channel from the list (or set `all_owned: false`) and restart.

## Claude TUI follow-up retry boundary

Claude TUI warm follow-ups are automatically requeued by default when the
failure is proven to be a pre-submit busy timeout: the readiness wait timed out
before AgentDesk sent the prompt into the pane. That path is safe to retry
because the provider never received the follow-up text. Set
`AGENTDESK_CLAUDE_TUI_FOLLOWUP_REQUEUE=0` (also accepts `false`, `off`, `no`,
`disable`, or `disabled`) only as an emergency opt-out.

Do not auto-requeue post-submit or ambiguous failures as a fresh prompt. Once
the prompt may have reached the pane, retrying can double-send user input; those
paths must keep the existing terminal/finalize or manual-recovery behavior.

This applies to Claude TUI follow-ups regardless of writer channel selection.
The flag is parsed in `src/services/claude.rs`; the pre-submit retry gate is
`claude_tui_followup_wait_error_requeue_for_retry` in [T3 이전 warm followup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/warm_followup.rs).
