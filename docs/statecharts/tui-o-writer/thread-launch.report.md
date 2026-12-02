# New reserved Claude thread: launch registration and the held body's row

Base: `84678bfa2d` (verify-8118 on deployed `78f24fa0da`, test thread …4303, 12-03 00:12 KST).

A new Claude thread under a reserved parent launches on tmux. Its writer posts the
body from the launch source only after a hook verifies that source, and the hook
is refused (425, retried) until the pane's runtime binding exists. Before the
repair, only a rehydrate pass registered the pane; in the incident the pass ran and
the writer still never got a source, so the model gives that pass no fairness. The
bridge's terminal meanwhile finds the body held from Legacy (`ChildDeliveryHeld`)
and kept its inflight row for a cleanup retry that nothing runs, so the next turn
was refused while no turn was active.

Repair: the launch registers the pane before its first input (`Early`), and the
bridge settles a held body's turn as an owned channel's, because the writer posts
that body from its source (`Handoff`).

| Config | Breaks | Meaning |
| --- | --- | --- |
| Before | NoIdleRow, BodyPosted, NextTurnStarts | the incident: idle row blocks the next turn; no body |
| After | - | GREEN |
| MutNoEarly | BodyPosted | without early registration the body still depends on the pass |
| MutKeepRow | NoIdleRow, NextTurnStarts | without the handoff an ended turn's row holds the channel |

Assumptions: a refused hook is retried until accepted (the relay retries 425 for up
to an hour), and the writer, once owning, posts the ended turn from the source's
first byte (`existing_tmux_thread_holds_buffered_body_until_previous_sources_are_proven_pg`).
Not modelled: why the incident's rehydrate registration left the writer unbound
(the PG binding log was not read), a writer that never commits after early
registration (its body stays unposted, the `tui_o:halted` alarm stays raised, but
the next turn is no longer blocked), and Legacy transport deduplication.
Chart output (`.chart.mmd`) was not rendered: the `statechart` skill is not
installed on this host; TLC was run with `scripts/ci/statecharts_tlc.py`.
