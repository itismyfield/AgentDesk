key: 8997-turn-mailbox-queue-hold-release
| Turn mailbox release edges (#8997) | 03983560d2 | Without a backstop, a missed release strands a queued item or a restored dispatch marker. | QueueHoldRelease checks recovery on release and reconnect, including early release and repeated wakes. [Report](turn-mailbox/QueueHoldRelease.report.md) |
