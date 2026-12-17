# Quiet Unbound presence (#8781)

Base: `9aeb1e75de`. [Chart](turn-presence.chart.mmd) and [model](TurnPresenceUnboundWake.tla).

The local mailbox and inventory check keeps its three-second tick. Only the 15-second unconditional remote refresh changes. A committed update or listener reconnect wakes the supervisor. Channels share the listener generation's database index, compare their own keys, and collect again on a difference or a failed comparison. The digest is not authority: publication, start and effect fences still revalidate PG.

The model covers one relevant commit, with or without a notification, and one optional reconnect. They can interleave with the read. `BeginRead` samples the generation before I/O, as in `Supervisor::tick` and `Stamp::remote_db_unchanged`. `FinishRead` acknowledges only that generation. Without a wake, the next read is due 60 seconds after the prior sample. The bound counts scheduled ticks; it assumes progress of reads and the scheduler and does not bound an outage or query latency.

TLC 1.7.4 checked only [this configuration](TurnPresenceUnboundWake.cfg): safety and `RemoteEventuallyVisible` passed (2 runs, 2.0 s). In temporary negative controls, acknowledging the end-of-read generation violated `NoLostWake` on reconnect → begin read → commit → finish read; waiting 75 seconds violated `WithinFallback` after a silent commit. Both failed with exit 12.
