# Verified late thread ownership after the legacy adoption cut

L1①c drops the pre-deployment turn rather than modeling a transfer or a receipt for
it. A verified parent and exact channel authority permit a child to enter
Deferred. The child can activate only after its own transcript boundary closes,
its current revision matches its pin, and its actual pending start and active
delivery have settled. A rebind invalidates the pin; readiness from the previous
revision does not count. A hold or missing verification never grants a send.

`BootAgain` is confined to the old or broken variant. After checks both the
initially live and initially stopped cases without boot churn. `BeginRead` and
`FinishRead` check that the adoption may not change underneath an active owner
read. The waiting phase and pin establishment do not depend on an old sender.
Fairness covers current observation, pending resolution, send settlement, pin,
owner read, activation and the next O publication. It does not require a new bind
or fabricate a transport ACK.

| Target | TLC rule |
| --- | --- |
| BeforeBody | `CurrentRunAnswered` RED without transcript-only admission |
| BeforeBoot and MutantBoot | `NoBootChurn` RED |
| MutantBoundary and MutantRefresh | `BoundaryProgress` RED |
| MutantOwner and OwnerBefore | `AtomicOwner` RED |
| PendingBefore and MutantPending | `ReleasedResolves` RED |
| DebtAfter, FreshAfter, PendingAfter, OwnerAfter, ProposedBody, ProposedBoot | GREEN |

The former A-delivery and successor-borrowing mutants are deleted because this
model no longer hands off an old turn. This does not remove W20 retained-response
evidence, checked separately in `WriterAdoption.tla`.
