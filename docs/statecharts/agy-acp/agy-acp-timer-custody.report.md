# ACP schedule-only timer custody (#10196)

[State chart](agy-acp-timer-custody.chart.mmd) · [Model](AgyAcpTimerCustody.tla)

The foreground answer can be published without cancelling the native timer. A
later prompt can take over a still-running timer, but cannot overtake output
the timer already produced. The model explores up to three foreground turns,
a foreground RPC F, and one optional steering RPC S per turn. Either reply may
arrive first. The parked segment inherits the *outstanding* IDs rather than
the original foreground ID used to address controls.

The first body and active schedule are assumed. Quiet represents one full
three-second interval; there is no wall clock or socket. A new tool call
invalidates usage, and a restart can discard the sampled quiet interval.
A wake can contain text or activity only. Recovery and the next input contend
for the mailbox. A crash can release the transition lock after its same-nonce
row claim but before journal reservation. LaterBoundary represents the next
valid park or accepted foreground that ends an inherited interval.

| Configuration | Expected counterexample |
|---|---|
| Before | Without parking, body plus final usage and quiet need not publish the parent. |
| OnlyF | F replies before parking, leaving S outstanding. S replies after wake; waiting for F again never settles the follow-up. |
| StaleUsage | A new schedule arrives after usage. A subsequent quiet interval incorrectly parks without a fresh body and usage. |
| ClosedSkip | Timer output and its reply both arrive before admission. Checking for an open RPC lets the next input overtake unposted output. |
| EmptyFailure | An activity-only follow-up ends without text and produces a spurious failure. |
| Mailbox | The next input claims the mailbox after the first observation. Recovery takes the transition lock without rechecking the claim. |
| RejectSameNonce | Crash after claiming the row. Refusing that same nonce on retry prevents journal reservation forever. |
| Unfinished | Recovery reserves the child journal before the sealed parent has settled the same nonce. |
| Fixed | No safety violations. A ready parent publishes, each pending wake settles, and a queued input behind a parked turn proceeds. |

Liveness assumes fair publication, replies, lock acquisition, reservation and
settlement. It does not assume a timer fires or a new input arrives. The model
does not test provider output classification, explicit cancellation, socket or
database code, Discord transport, or repeated failures of those dependencies.

WSL2, TLC 1.7.4, repository checker restricted to this module and its nine
configs: 9/9 matched, 0 incomplete, 23.8 s, exit 0. Fixed: five safety
invariants and three temporal properties passed. The eight variants broke
only the rules in the [expectations](../expected/agy-acp/AgyAcpTimerCustody.tsv).
