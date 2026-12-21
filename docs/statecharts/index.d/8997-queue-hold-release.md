key: 8997-queue-hold-release
| Queue hold release (#8997) | fcd0d8031a | A blocked head misses the release and never starts without the timer. | Source release posts one coalesced wake; two heads drain even with competing transition lock acquisition. [Report](turn-mailbox/queue-hold-release.report.md) |
