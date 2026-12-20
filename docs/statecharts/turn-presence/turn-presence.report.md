# Turn presence

[TurnPresence](TurnPresence.tla) models the execution binding, source identity
and publication checks in `activity/unbound/live_publication.rs` and
`live_ownership.rs`. Source progress may advance between observations of the
same binding. A new execution, an ownership change or a restart invalidates
the old proof. The model checks admission and publication separately.
Its historical controls vary the identity comparison and final observation.

The restart scenarios recheck the execution record, scoped inventory and
ownership before inferring absence. A disconnected session can accept input
after both observations agree on absence. A read failure, changed evidence or
ownership conflict keeps the result unknown. Waiting for input is required
before a notice is eligible.

The retirement scenarios track the hosted execution and its runtime marker.
Only a retired execution with a matching nonce and a vacant host can lose its
marker. The foreign and live controls check that a replacement execution
keeps its marker. A settled retired marker must allow the next input to start.

[Chart](turn-presence.chart.mmd) · [Unbound wake](turn-presence-unbound-wake.report.md)
